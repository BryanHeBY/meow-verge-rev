#[cfg(test)]
use super::claim_core_readiness_generation;
use super::{CoreManager, PROFILE_SELECTIONS_PENDING_COMMIT, RunningMode};
use crate::{
    AsyncHandler,
    config::Config,
    core::{handle, logger::Logger, manager::CLASH_LOGGER, proxy_control, service},
    logging,
    utils::dirs,
};
use anyhow::{Context as _, Result};
use clash_verge_logging::Type;
use clash_verge_task::retry::{RetryError, RetryPolicy, retry};
use futures::{
    FutureExt as _,
    future::{Map, Shared},
};
use log::Level;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use tauri_plugin_mihomo::{Mihomo, MihomoExt as _, models::Protocol};
use tauri_plugin_shell::ShellExt as _;
use tauri_plugin_shell::process::CommandChild;
use tokio::task::{JoinError, JoinHandle};

#[cfg(any(target_os = "windows", test))]
pub(super) fn explain_core_occupancy(error: anyhow::Error) -> anyhow::Error {
    let detail = error.to_string();
    if detail.starts_with("process verge-mihomo") && detail.ends_with("; refusing a second core") {
        error.context(clash_verge_i18n::t!("core.alreadyRunning").into_owned())
    } else {
        error
    }
}

/// The pinned controller client sends Bearer only over HTTP, not over local
/// sockets. Bind Meow to a private loopback port using a per-launch random token.
struct SidecarControl {
    addr: std::net::SocketAddr,
    secret: String,
    secret_file: std::path::PathBuf,
}

impl SidecarControl {
    fn new(config_dir: &Path) -> Result<Self> {
        use std::io::Write as _;

        let mut random = [0_u8; 40];
        getrandom::fill(&mut random).context("failed to generate Meow controller token")?;
        fn hex(bytes: &[u8]) -> String {
            const HEX: &[u8] = b"0123456789abcdef";
            bytes
                .iter()
                .flat_map(|&byte| [HEX[(byte >> 4) as usize] as char, HEX[(byte & 15) as usize] as char])
                .collect()
        }
        let secret = hex(&random[..32]);
        let nonce = hex(&random[32..]);
        let addr = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
        let secret_file = config_dir.join(format!(".meow-api-{}-{nonce}.token", std::process::id()));
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&secret_file)
        }
        .context("failed to create Meow token file")?;
        #[cfg(windows)]
        let file = crate::core::owner_identity::create_private_current_user_file(&secret_file)
            .context("failed to create Meow token file")?;
        let control = Self {
            addr,
            secret,
            secret_file,
        };
        // Close the file before propagating a write error so Drop can also
        // remove incomplete files on Windows.
        let write_result = { file }.write_all(control.secret.as_bytes());
        write_result.context("failed to write Meow token file")?;
        Ok(control)
    }
}

impl Drop for SidecarControl {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.secret_file);
    }
}

fn retire_sidecar_controller() {
    let client = handle::Handle::mihomo();
    // Setting None would revert to the plugin's default 9090.
    client.update_external_port(Some(0));
    client.update_secret(None);
}

fn select_service_controller(client: &Mihomo, path: &Path) -> Result<()> {
    // Stage the fixed owner socket before publishing LocalSocket. While still
    // HTTP, the staged path is inert; protocol and client switch together.
    client.update_socket_path(dirs::path_to_str(path)?.to_owned())?;
    client.update_protocol(Protocol::LocalSocket)?;
    Ok(())
}

fn select_idle_controller(client: &Mihomo) -> Result<()> {
    // LocalSocket ignores HTTP credentials and port. Stage the inert endpoint
    // before changing transports so no client can reach a stale sidecar port.
    client.update_external_port(Some(0));
    client.update_secret(None);
    client.update_protocol(Protocol::Http)?;
    Ok(())
}

fn publish_sidecar_controller(client: &Mihomo, port: u16, secret: &str) {
    // The lifecycle already staged Http/0. Publish credentials before the
    // nonzero port becomes usable by the shared GUI/controller consumers.
    client.update_secret(Some(secret));
    client.update_external_port(Some(port));
}

const SIDECAR_READINESS_ATTEMPTS: usize = 30;

#[cfg(target_os = "windows")]
async fn retry_service_start<Start, StartFuture>(
    attempts: usize,
    retry_delay: std::time::Duration,
    mut start: Start,
) -> Result<()>
where
    Start: FnMut() -> StartFuture + Send,
    StartFuture: std::future::Future<Output = Result<()>> + Send,
{
    let attempts = NonZeroUsize::new(attempts).ok_or_else(|| anyhow::anyhow!("service start failed"))?;
    retry(RetryPolicy::fixed(attempts, retry_delay), |attempt| {
        // The Windows Service IPC future would otherwise inflate every enclosing lifecycle future.
        let future = Box::pin(start());
        async move {
            future.await.map_err(|error| {
                logging!(
                    warn,
                    Type::Core,
                    "service start attempt {}/{} failed: {error:#}",
                    attempt + 1,
                    attempts
                );
                if error
                    .downcast_ref::<service::ServiceStartRefusal>()
                    .is_some_and(|refusal| service::StageRequest::is_about_the_bundle(refusal.code))
                {
                    RetryError::Stop(error)
                } else {
                    RetryError::Retry(error)
                }
            })
        }
    })
    .await
}

impl CoreManager {
    /// Restores profile selections before callers enable the system proxy.
    /// The bounded first pass continues in the background, and later calls supersede earlier ones.
    async fn restore_selected_nodes(&self) {
        if PROFILE_SELECTIONS_PENDING_COMMIT
            .try_with(|pending| *pending)
            .unwrap_or(false)
        {
            return;
        }
        crate::config::profiles::restore_selected_nodes().await;
    }
}

const SIDECAR_READINESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
const SIDECAR_READINESS_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

async fn poll_sidecar_readiness<F, Fut>(
    max_attempts: usize,
    retry_delay: std::time::Duration,
    mut probe: F,
) -> Result<()>
where
    F: FnMut() -> Fut + Send,
    Fut: std::future::Future<Output = Result<()>> + Send,
{
    let attempts = NonZeroUsize::new(max_attempts)
        .context("sidecar readiness was configured with no attempts")
        .context("Meow API did not become ready")?;
    retry(RetryPolicy::fixed(attempts, retry_delay), |attempt| {
        let future = probe();
        async move {
            future.await.map_err(|error| {
                logging!(
                    debug,
                    Type::Core,
                    "sidecar readiness probe {}/{} failed: {error:#}",
                    attempt + 1,
                    max_attempts
                );
                RetryError::Retry(error)
            })
        }
    })
    .await
    .context("Meow API did not become ready")
}

fn should_clear_terminated_sidecar(
    running_mode: &RunningMode,
    current_generation: Option<u64>,
    terminated_generation: u64,
) -> bool {
    matches!(running_mode, RunningMode::Sidecar) && current_generation == Some(terminated_generation)
}

type ShareExitResult = fn(Result<(), JoinError>) -> Result<(), Arc<JoinError>>;
type SidecarExit = Shared<Map<JoinHandle<()>, ShareExitResult>>;

fn share_exit(exit: JoinHandle<()>) -> SidecarExit {
    let share_error: ShareExitResult = |result| result.map_err(Arc::new);
    exit.map(share_error).shared()
}

#[derive(Debug, Default)]
pub(super) struct SidecarSession {
    process: Option<SidecarProcess>,
    exit: Option<SidecarExit>,
}

#[derive(Debug)]
struct SidecarProcess {
    generation: u64,
    child: CommandChild,
    #[cfg(target_os = "windows")]
    job: OwnedHandle,
}

#[cfg(target_os = "windows")]
use {
    std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    windows_sys::Win32::{
        Foundation::HANDLE,
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
            },
            Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE},
        },
    },
};

impl CoreManager {
    pub(in crate::core) fn retire_lost_service_controller(&self, client: &Mihomo) -> bool {
        if matches!(*self.get_running_mode(), RunningMode::Sidecar) {
            return false;
        }
        if let Err(error) = select_idle_controller(client) {
            logging!(
                warn,
                Type::Core,
                "failed to retire the displaced service controller: {error:#}"
            );
        }
        if let Err(error) = client.clear_all_ws_connections() {
            logging!(
                warn,
                Type::Core,
                "failed to close displaced service controller streams: {error:#}"
            );
        }
        true
    }

    pub async fn get_clash_logs(&self) -> Result<Vec<String>> {
        match *self.get_running_mode() {
            RunningMode::Service => service::get_clash_logs_by_service().await,
            RunningMode::Sidecar => Ok(CLASH_LOGGER.get_logs()),
            RunningMode::NotRunning => Ok(Vec::new()),
        }
    }

    #[tracing::instrument(skip_all, level = "info", fields(pid = tracing::field::Empty))]
    pub(super) async fn start_core_by_sidecar(&self) -> Result<()> {
        self.wait_for_sidecar_exit().await?;
        self.core_stopped();

        let yaml = Config::sidecar_runtime_config_yaml().await?;
        let config_file = Config::write_runtime_file(&yaml).await?;
        let app_handle = handle::Handle::app_handle();
        select_idle_controller(app_handle.mihomo())?;
        let clash_core = crate::config::IVerge::MEOW_CORE;
        let config_dir = dirs::app_home_dir()?;
        let control = SidecarControl::new(&config_dir)?;
        let address = control.addr.to_string();
        let command = app_handle
            .shell()
            .sidecar(clash_core)
            .map_err(|error| anyhow::anyhow!("failed to build sidecar command for {clash_core}: {error:#}"))?;
        let command = command.args([
            "-d",
            dirs::path_to_str(&config_dir)?,
            "-f",
            dirs::path_to_str(&config_file)?,
            "--ext-ctl",
            &address,
            "--secret-file",
            dirs::path_to_str(&control.secret_file)?,
        ]);
        let (mut rx, child) = command.spawn().map_err(|error| {
            anyhow::anyhow!(
                "failed to start sidecar core {clash_core:?} with config {} and data directory {}: {error:#}",
                config_file.display(),
                config_dir.display()
            )
        })?;
        let (terminated, termination) = tokio::sync::oneshot::channel();
        self.sidecar.lock().exit = Some(share_exit(tokio::spawn(async move {
            let _ = termination.await;
        })));
        #[cfg(target_os = "windows")]
        let job = {
            match create_and_assign_sidecar_job(child.pid()) {
                Ok(job) => job,
                Err(job_error) => {
                    let pid = child.pid();

                    let error = match child.kill() {
                        Ok(()) => job_error,
                        Err(kill_error) => anyhow::anyhow!(
                            "failed to configure Job Object for sidecar PID {pid}: \
                            {job_error:#}; failed to terminate child: {kill_error:#}"
                        ),
                    };

                    logging!(error, Type::Core, "Failed to start sidecar: {error:#}");
                    return Err(error);
                }
            }
        };

        let client = app_handle.mihomo();
        publish_sidecar_controller(client, control.addr.port(), &control.secret);

        let pid = child.pid();
        tracing::Span::current().record("pid", pid);

        // The sidecar has to be drained from the moment it starts. tauri-plugin-shell buffers a
        // single event, so an unread channel stalls its reader threads and the core blocks on a
        // full stdout pipe before it ever creates the API socket.
        let core_readiness_generation = self.mark_core_ready();
        AsyncHandler::spawn(move || async move {
            while let Some(event) = rx.recv().await {
                match event {
                    tauri_plugin_shell::process::CommandEvent::Stdout(line)
                    | tauri_plugin_shell::process::CommandEvent::Stderr(line) => {
                        let message = String::from_utf8_lossy_owned(line);
                        Logger::global().writer_sidecar_log(Level::Error, &message);
                        CLASH_LOGGER.append_log(message);
                    }
                    tauri_plugin_shell::process::CommandEvent::Terminated(term) => {
                        let _ = terminated.send(());
                        let manager = Self::global();
                        let _ = manager.invalidate_core_readiness_if(core_readiness_generation);
                        let message = if let Some(code) = term.code {
                            format!("Process terminated with code: {}", code)
                        } else if let Some(signal) = term.signal {
                            format!("Process terminated by signal: {}", signal)
                        } else {
                            String::from("Process terminated")
                        };
                        Logger::global().writer_sidecar_log(Level::Info, &message);
                        CLASH_LOGGER.clear_logs();
                        manager.clear_terminated_sidecar(core_readiness_generation).await;
                        break;
                    }
                    _ => {}
                }
            }
        });

        let readiness = poll_sidecar_readiness(SIDECAR_READINESS_ATTEMPTS, SIDECAR_READINESS_INTERVAL, || async {
            tokio::time::timeout(SIDECAR_READINESS_PROBE_TIMEOUT, async {
                handle::Handle::mihomo().get_version().await
            })
            .await
            .context("Meow readiness probe timed out")??;
            Ok(())
        })
        .await;
        if let Err(readiness_error) = readiness {
            proxy_control::stop_guard().await;
            self.core_stopped();
            retire_sidecar_controller();
            return match child.kill() {
                Ok(()) => Err(readiness_error),
                Err(kill_error) => Err(anyhow::anyhow!(
                    "{readiness_error:#}; failed to terminate unready sidecar PID {pid}: {kill_error:#}"
                )),
            };
        }

        self.sidecar.lock().process = Some(SidecarProcess {
            generation: core_readiness_generation,
            child,
            #[cfg(target_os = "windows")]
            job,
        });
        self.core_started(RunningMode::Sidecar);
        self.restore_selected_nodes().await;

        Ok(())
    }

    /// Terminates the sidecar after its caller has successfully cleared the
    /// system proxy.
    pub(super) async fn stop_core_by_sidecar_unprepared(&self) -> Result<()> {
        let mut reaped = false;
        let process = self.sidecar.lock().process.take();
        if let Some(process) = process {
            let pid = process.child.pid();
            #[cfg(target_os = "windows")]
            drop(process.job);

            match process.child.kill() {
                Ok(()) => reaped = true,
                Err(error) => logging!(warn, Type::Core, "failed to terminate sidecar PID {pid}: {error:#}"),
            }
        }
        let result = if cfg!(target_os = "macos") && reaped && handle::Handle::global().is_exiting() {
            // kill() has already waited for the child. At native exit, waiting for
            // the shell's Terminated event can stall behind its pipe readers.
            drop(self.sidecar.lock().exit.take());
            Ok(())
        } else {
            self.wait_for_sidecar_exit().await
        };
        retire_sidecar_controller();
        self.core_stopped();
        result
    }

    async fn wait_for_sidecar_exit(&self) -> Result<()> {
        // The lifecycle lock serializes callers. Keep a receipt in the session across timeouts.
        let exit = self.sidecar.lock().exit.clone();
        if let Some(exit) = exit {
            tokio::time::timeout(std::time::Duration::from_secs(5), exit)
                .await
                .context("Sidecar has not exited; core handoff is blocked")?
                .context("Sidecar exit monitoring failed")?;
            self.sidecar.lock().exit.take();
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    pub(super) async fn start_core_by_service(&self) -> Result<()> {
        self.start_core_by_service_with_boot_intent(false).await
    }

    pub(super) async fn start_core_by_service_with_boot_intent(&self, supersede_boot_restore: bool) -> Result<()> {
        self.core_starting();
        let yaml = Config::runtime_config_yaml().await?;
        if Config::verge().await.latest_arc().enable_tun_mode == Some(true) {
            let validation = crate::core::validate::CoreConfigValidator::global()
                .validate_config_outcome_with(&yaml)
                .await?;
            if !validation.is_valid() {
                anyhow::bail!("TUN runtime configuration is invalid: {validation}");
            }
        }
        let config_file = Config::write_runtime_file(&yaml).await?;
        self.start_core_by_service_with_config_and_boot_intent(&config_file, supersede_boot_restore)
            .await
    }

    pub(super) async fn start_core_by_service_with_config(&self, config_file: &Path) -> Result<()> {
        self.start_core_by_service_with_config_and_boot_intent(config_file, false)
            .await
    }

    #[tracing::instrument(skip_all, level = "info", fields(config_file = %config_file.display()))]
    async fn start_core_by_service_with_config_and_boot_intent(
        &self,
        config_file: &Path,
        supersede_boot_restore: bool,
    ) -> Result<()> {
        if Config::verge().await.latest_arc().enable_tun_mode == Some(true) && !Config::trusted_tun_service_ready() {
            anyhow::bail!("TUN requires the trusted Meow Verge service to be ready");
        }
        let verified_replacement = service::requires_verified_tun(config_file).await?
            && matches!(*self.get_running_mode(), RunningMode::Service);
        let client = handle::Handle::mihomo();
        select_service_controller(client, &dirs::ipc_path()?)?;
        // The private controller must be selected for both startup and config
        // replacement. Consumer readiness is published only after it answers.
        #[cfg(target_os = "windows")]
        let started = retry_service_start(
            crate::constants::timing::SERVICE_START_RETRIES,
            crate::constants::timing::SERVICE_START_RETRY_DELAY,
            || service::run_core_by_service(config_file, supersede_boot_restore),
        )
        .await;
        #[cfg(not(target_os = "windows"))]
        let started = service::run_core_by_service(config_file, supersede_boot_restore).await;
        if let Err(error) = started {
            if verified_replacement && service::verified_tun_refused_before_replacement(&error) {
                return Err(error);
            }
            if verified_replacement {
                self.invalidate_core_readiness();
            }
            select_idle_controller(client)?;
            return Err(error);
        }
        if verified_replacement {
            self.invalidate_core_readiness();
        }
        let readiness = poll_sidecar_readiness(SIDECAR_READINESS_ATTEMPTS, SIDECAR_READINESS_INTERVAL, || async {
            tokio::time::timeout(SIDECAR_READINESS_PROBE_TIMEOUT, client.get_version())
                .await
                .context("private service controller probe timed out")??;
            Ok(())
        })
        .await;
        if let Err(error) = readiness {
            return Err(self
                .cleanup_failed_service_readiness(error, service::stop_core_by_service(), || {
                    select_idle_controller(client)
                })
                .await);
        }
        self.publish_ready_service(service::start_owner_monitor);
        self.restore_selected_nodes().await;
        service::request_runtime_provider_sync(crate::constants::timing::RUNTIME_PROVIDER_SYNC_DELAY);
        Ok(())
    }

    /// Join a retained Linux service without invoking Start, Stop, reload or
    /// proxy mutation. The observer is still inert until every fence passes.
    #[cfg(target_os = "linux")]
    pub(crate) async fn try_reattach_recovered_service(
        &self,
        epoch: u64,
        owner_generation: u64,
        desired_generation: u64,
        core_pid: Option<u32>,
        read_only_controller: &reqwest::Client,
    ) -> Result<Option<(u64, u64)>> {
        use crate::core::{boot_observation::BootCorePhase, runstate::RUN_STATE};
        let Ok(_lifecycle) = self.lifecycle_lock.try_lock() else {
            return Ok(None);
        };
        let still_current = || {
            *self.get_running_mode() == RunningMode::NotRunning
                && RUN_STATE.boot_observation(epoch).is_some_and(|current| {
                    current.generation == owner_generation
                        && current.desired_generation == desired_generation
                        && current.phase == BootCorePhase::RecoveredUnmanaged
                })
        };
        if !still_current() {
            return Ok(None);
        }
        let Some(recovered) = service::verify_saved_recovered_session().await else {
            return Ok(None);
        };
        let evidence = &recovered.evidence;
        if evidence.active_generation != owner_generation
            || evidence.desired_generation != desired_generation
            || Some(evidence.core_pid) != core_pid
        {
            return Ok(None);
        }
        // The daemon can come up after this desktop recorded ServiceUnavailable.
        // Refresh the same trusted-install and version probe used by ordinary
        // startup. The private proof alone must not promote service health.
        if RUN_STATE.observe_current_health().await != crate::core::runstate::ServiceHealth::Ready {
            return Ok(None);
        }

        // Prove the controller is usable without touching the shared client.
        let version = read_only_controller
            .get("http://localhost/version")
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await?;
        if !version
            .get("version")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| !value.is_empty())
            || !recovered.unchanged().await
            || !still_current()
        {
            return Ok(None);
        }

        // Both the controller and the original proof are staged before any
        // readiness notification; nothing in this synchronous tail awaits.
        let client = handle::Handle::mihomo();
        if let Err(error) = select_service_controller(client, &dirs::ipc_path()?) {
            select_idle_controller(client)?;
            return Err(error);
        }
        recovered.publish();
        self.publish_ready_service(service::start_owner_monitor);
        Ok(self
            .current_core_readiness_generation()
            .map(|generation| (generation, service::owner_monitor_generation())))
    }

    /// Restore only a committed ON preference after the read-only handoff.
    /// Lock order matches preference changes, and a successor core or owner
    /// must not inherit a late restore from this recovered session.
    #[cfg(target_os = "linux")]
    pub(crate) async fn restore_proxy_for_recovered_service(&self, readiness: u64, owner: u64) -> Result<()> {
        let _config_write = Config::lock_config_write().await;
        let _lifecycle = self.lifecycle_lock.lock().await;
        let enabled = Config::verge()
            .await
            .latest_arc()
            .enable_system_proxy
            .unwrap_or_default();
        if !should_restore_recovered_proxy(
            handle::Handle::global().is_exiting(),
            *self.get_running_mode(),
            enabled,
            (
                self.current_core_readiness_generation(),
                service::owner_monitor_generation(),
            ),
            (readiness, owner),
        ) {
            return Ok(());
        }
        self.apply_proxy_after_start().await
    }

    fn publish_ready_service(&self, arm_owner_monitor: impl FnOnce()) {
        self.mark_core_ready();
        self.core_started(RunningMode::Service);
        // A provisional core can take longer to answer than the monitor's first
        // sample. An early monitor would exit while RunningMode is NotRunning.
        arm_owner_monitor();
    }

    /// The candidate can be owned even though its private controller never became ready.
    /// Do not publish NotRunning on a refused or unconfirmed Stop.
    async fn cleanup_failed_service_readiness(
        &self,
        error: anyhow::Error,
        stop_owned_candidate: impl std::future::Future<Output = Result<()>>,
        select_idle: impl FnOnce() -> Result<()>,
    ) -> anyhow::Error {
        self.invalidate_core_readiness();
        let error = error.context("private service controller did not become ready");
        match self.stop_service_and_publish(stop_owned_candidate, select_idle).await {
            Ok(()) => error,
            Err(cleanup) => error.context(format!(
                "could not complete service cleanup after failed readiness: {cleanup:#}"
            )),
        }
    }

    async fn stop_service_and_publish(
        &self,
        stop_owned_service: impl std::future::Future<Output = Result<()>>,
        select_idle: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        stop_owned_service.await?;
        self.core_stopped();
        select_idle()
    }

    pub(super) async fn stop_core_by_service(&self) -> Result<()> {
        self.stop_service_and_publish(service::stop_core_by_service(), || {
            select_idle_controller(handle::Handle::mihomo())
        })
        .await
    }

    async fn clear_terminated_sidecar(&self, terminated_generation: u64) {
        let _life = self.lifecycle_lock.lock().await;
        let process = {
            let mut session = self.sidecar.lock();
            let current = session.process.as_ref().map(|process| process.generation);
            if !should_clear_terminated_sidecar(&self.get_running_mode(), current, terminated_generation) {
                return;
            }
            session.process.take()
        };
        drop(process);
        retire_sidecar_controller();
        proxy_control::stop_guard().await;
        self.core_stopped();
        #[cfg(target_os = "macos")]
        crate::utils::resolve::dns::sync_public_dns().await;
    }
}

#[cfg(any(target_os = "linux", test))]
fn should_restore_recovered_proxy(
    exiting: bool,
    mode: RunningMode,
    enabled: bool,
    current: (Option<u64>, u64),
    recovered: (u64, u64),
) -> bool {
    !exiting && mode == RunningMode::Service && enabled && current == (Some(recovered.0), recovered.1)
}

#[cfg(test)]
#[test]
fn recovered_proxy_restore_requires_saved_on_and_the_same_ready_service() {
    let service = RunningMode::Service;
    let owned = (Some(7), 3);
    let recovered = (7, 3);
    assert!(should_restore_recovered_proxy(false, service, true, owned, recovered));
    assert!(!should_restore_recovered_proxy(false, service, false, owned, recovered));
    assert!(!should_restore_recovered_proxy(true, service, true, owned, recovered));
    assert!(!should_restore_recovered_proxy(
        false,
        RunningMode::NotRunning,
        true,
        owned,
        recovered
    ));
    assert!(!should_restore_recovered_proxy(
        false,
        service,
        true,
        (None, 3),
        recovered
    ));
    assert!(!should_restore_recovered_proxy(
        false,
        service,
        true,
        (Some(8), 3),
        recovered
    ));
    assert!(!should_restore_recovered_proxy(
        false,
        service,
        true,
        (Some(7), 4),
        recovered
    ));
}

#[cfg(test)]
mod readiness_tests {
    use super::{claim_core_readiness_generation, poll_sidecar_readiness, should_clear_terminated_sidecar};
    use crate::core::manager::{CoreManager, RunningMode};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU64, AtomicUsize, Ordering},
        },
        time::Duration,
    };

    #[cfg(target_os = "linux")]
    async fn expect_controller_request<S>(
        stream: S,
        request: &str,
        body: &str,
        expected_auth: Option<&str>,
    ) -> anyhow::Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        assert!(line.starts_with(request), "{line}");
        let mut auth = None;
        let mut length = 0;
        loop {
            line.clear();
            if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("authorization") {
                    auth = Some(value.trim().to_owned());
                }
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse::<usize>()?;
                }
            }
        }
        assert_eq!(auth.as_deref(), expected_auth);
        anyhow::ensure!(length <= 4096, "unexpected fixture request body size");
        let mut request_body = vec![0_u8; length];
        stream.read_exact(&mut request_body).await?;
        if request.starts_with("PUT /configs") {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&request_body)?["path"],
                "/synthetic/config.yaml"
            );
        }
        if request.starts_with("PUT /proxies") {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&request_body)?["name"],
                "synthetic-node"
            );
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        stream.get_mut().write_all(response.as_bytes()).await?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn service_controller_uses_private_unix_socket_for_inventory_and_delay() -> anyhow::Result<()> {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        use tauri_plugin_mihomo::{Mihomo, MihomoContext, models::Protocol};

        let mut suffix = [0_u8; 8];
        getrandom::fill(&mut suffix)?;
        let directory = std::env::temp_dir().join(format!("mvc-{:016x}", u64::from_ne_bytes(suffix)));
        std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let socket = directory.join("core.sock");
        let listener = tokio::net::UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        // This listener models only the existing Sidecar's reserved loopback
        // controller. It never represents an externally enabled Service port.
        let sidecar = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let sidecar_port = sidecar.local_addr()?.port();
        let client = Mihomo::new(MihomoContext::new(
            Protocol::Http,
            Some("127.0.0.1".into()),
            Some(0),
            None,
            None,
            Duration::from_secs(2),
            MihomoContext::build_client(&Protocol::Http, None)?,
        ));
        let fixture = async {
            for (request, body) in [
                ("GET /version ", r#"{"meta":true,"version":"service"}"#),
                ("GET /proxies ", r#"{"proxies":{}}"#),
                ("GET /providers/rules ", r#"{"providers":{}}"#),
                ("GET /proxies/example/delay?", r#"{"delay":37}"#),
                ("PUT /configs?force=true", "{}"),
                ("PUT /proxies/group ", "{}"),
            ] {
                let (stream, _) = listener.accept().await?;
                expect_controller_request(stream, request, body, None).await?;
            }
            let (stream, _) = sidecar.accept().await?;
            expect_controller_request(
                stream,
                "GET /version ",
                r#"{"meta":true,"version":"sidecar"}"#,
                Some("Bearer fixture-secret"),
            )
            .await
        };
        let requests = async {
            super::select_service_controller(&client, &socket)?;
            assert_eq!(client.get_version().await?.version, "service");
            assert!(client.get_proxies().await?.proxies.is_empty());
            assert!(client.get_rule_providers().await?.providers.is_empty());
            assert_eq!(
                client
                    .delay_proxy_by_name("example", "https://example.invalid", 200)
                    .await?
                    .delay,
                37
            );
            client.reload_config(true, "/synthetic/config.yaml").await?;
            client.select_node_for_group("group", "synthetic-node").await?;
            super::select_idle_controller(&client)?;
            assert!(client.get_version().await.is_err());
            super::publish_sidecar_controller(&client, sidecar_port, "fixture-secret");
            assert_eq!(client.get_version().await?.version, "sidecar");
            super::select_idle_controller(&client)?;
            assert!(client.get_version().await.is_err());
            Ok::<_, anyhow::Error>(())
        };
        let result = tokio::time::timeout(Duration::from_secs(8), async { tokio::try_join!(fixture, requests) }).await;
        std::fs::remove_file(&socket)?;
        std::fs::remove_dir(&directory)?;
        result??;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires MVR_TEST_MEOW_BIN pointing to the exact packaged Meow executable"]
    async fn private_service_controller_drives_pinned_meow_core() -> anyhow::Result<()> {
        use anyhow::Context as _;
        use std::os::unix::fs::DirBuilderExt as _;
        use std::process::Stdio;
        use tauri_plugin_mihomo::{Mihomo, MihomoContext, models::Protocol};
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let binary =
            std::env::var_os("MVR_TEST_MEOW_BIN").ok_or_else(|| anyhow::anyhow!("MVR_TEST_MEOW_BIN is required"))?;
        let binary = std::path::PathBuf::from(binary).canonicalize()?;
        let mut suffix = [0_u8; 8];
        getrandom::fill(&mut suffix)?;
        let dir = std::env::temp_dir().join(format!("mvr-{:016x}", u64::from_ne_bytes(suffix)));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let fixture = Fixture(dir);
        let socket = fixture.0.join("core.sock");
        let config = fixture.0.join("config.yaml");
        let log = fixture.0.join("core.log");
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = proxy.local_addr()?.port();
        std::fs::write(fixture.0.join("rules.yaml"), "payload: [localcheck.invalid]\n")?;
        std::fs::write(
            &config,
            format!(
                "port: 0\nsocks-port: 0\nmixed-port: 0\nallow-lan: false\nexternal-controller: \"\"\n\
             ipv6: false\nmode: rule\ntun: {{enable: false}}\ndns: {{enable: false}}\n\
             proxies:\n  - {{name: localcheck, type: http, server: 127.0.0.1, port: {port}}}\n\
             rule-providers:\n  localrules: {{type: file, behavior: domain, path: ./rules.yaml}}\n\
             rules: [\"RULE-SET,localrules,REJECT\", \"MATCH,REJECT\"]\n"
            ),
        )?;
        let log_file = std::fs::File::create(&log)?;
        let mut core = tokio::process::Command::new(binary)
            .arg("-d")
            .arg(&fixture.0)
            .arg("-f")
            .arg(&config)
            .arg("--ext-ctl-unix")
            .arg(&socket)
            .current_dir(&fixture.0)
            .env_clear()
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(log_file.try_clone()?)
            .stderr(log_file)
            .spawn()?;
        let client = Mihomo::new(MihomoContext::new(
            Protocol::Http,
            Some("127.0.0.1".into()),
            Some(0),
            None,
            None,
            Duration::from_secs(2),
            MihomoContext::build_client(&Protocol::Http, None)?,
        ));
        let result = tokio::time::timeout(Duration::from_secs(18), async {
            super::select_service_controller(&client, &socket)?;
            let version = super::poll_sidecar_readiness(30, Duration::from_millis(100), || async {
                tokio::time::timeout(Duration::from_secs(1), client.get_version()).await??;
                Ok(())
            })
            .await;
            version?;
            assert!(!client.get_version().await?.version.is_empty());
            assert!(client.get_proxies().await?.proxies.contains_key("localcheck"));
            assert!(client.get_rule_providers().await?.providers.contains_key("localrules"));
            let serve = async {
                let (stream, _) = proxy.accept().await?;
                let mut stream = BufReader::new(stream);
                for (expected, response) in [
                    (
                        "CONNECT 127.0.0.1:1 ",
                        &b"HTTP/1.1 200 Connection established\r\n\r\n"[..],
                    ),
                    (
                        "HEAD /generate_204 ",
                        &b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"[..],
                    ),
                ] {
                    let mut line = String::new();
                    stream.read_line(&mut line).await?;
                    anyhow::ensure!(
                        line.starts_with(expected)
                            || expected.starts_with("HEAD") && line.starts_with("GET /generate_204 "),
                        "unexpected local proxy request: {line:?}"
                    );
                    loop {
                        line.clear();
                        if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    if !expected.starts_with("CONNECT") {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    stream.get_mut().write_all(response).await?;
                }
                Ok::<(), anyhow::Error>(())
            };
            let delay = client.delay_proxy_by_name("localcheck", "http://127.0.0.1:1/generate_204", 2000);
            let (_, delay) = tokio::try_join!(serve, async { Ok(delay.await?) })?;
            anyhow::ensure!(delay.delay > 0, "Meow did not report successful local proxy delay");
            Ok::<_, anyhow::Error>(())
        })
        .await;
        let _ = core.kill().await;
        let _ = core.wait().await;
        let result = result.map_err(anyhow::Error::from).and_then(std::convert::identity);
        result.with_context(|| {
            format!(
                "isolated Meow core log: {}",
                std::fs::read_to_string(&log).unwrap_or_default()
            )
        })
    }

    #[test]
    fn core_occupancy_explanation_preserves_the_original_error() {
        for detail in [
            "process verge-mihomo remains after IPC failure; refusing a second core",
            "process verge-mihomo-alpha.exe (PID 123) is still running; refusing a second core",
        ] {
            let error = super::explain_core_occupancy(anyhow::anyhow!(detail));
            assert_eq!(error.to_string(), clash_verge_i18n::t!("core.alreadyRunning"));
            assert_eq!(error.root_cause().to_string(), detail);
        }
        let error = super::explain_core_occupancy(anyhow::anyhow!("could not inspect remaining cores"));
        assert_eq!(error.to_string(), "could not inspect remaining cores");
    }

    #[test]
    fn controller_is_loopback_and_token_uses_private_temporary_file() -> anyhow::Result<()> {
        let control = super::SidecarControl::new(&std::env::temp_dir())?;
        assert_eq!(control.addr.ip(), std::net::Ipv4Addr::LOCALHOST);
        assert_ne!(control.addr.port(), 0);
        assert_eq!(control.secret.len(), 64);
        assert!(control.secret.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(std::fs::read_to_string(&control.secret_file)?, control.secret);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&control.secret_file)?.permissions().mode() & 0o777,
                0o600
            );
        }
        let path = control.secret_file.clone();
        drop(control);
        assert!(!path.exists());
        Ok(())
    }

    #[tokio::test]
    async fn sidecar_readiness_poll_is_bounded_and_accepts_a_real_api_response() -> anyhow::Result<()> {
        let attempts = Arc::new(AtomicUsize::new(0));
        let probe_attempts = Arc::clone(&attempts);
        poll_sidecar_readiness(3, Duration::ZERO, move || {
            let attempt = probe_attempts.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if attempt == 3 {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("not ready"))
                }
            }
        })
        .await?;
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        let failed_attempts = Arc::new(AtomicUsize::new(0));
        let probe_attempts = Arc::clone(&failed_attempts);
        assert!(
            poll_sidecar_readiness(3, Duration::ZERO, move || {
                probe_attempts.fetch_add(1, Ordering::SeqCst);
                async { Err(anyhow::anyhow!("still unavailable")) }
            })
            .await
            .is_err()
        );
        assert_eq!(failed_attempts.load(Ordering::SeqCst), 3);
        Ok(())
    }

    #[test]
    fn only_the_current_sidecar_termination_clears_local_state() {
        assert!(should_clear_terminated_sidecar(&RunningMode::Sidecar, Some(42), 42));
        assert!(!should_clear_terminated_sidecar(&RunningMode::Sidecar, Some(43), 42));
        assert!(!should_clear_terminated_sidecar(&RunningMode::Service, Some(42), 42));
        assert!(!should_clear_terminated_sidecar(&RunningMode::NotRunning, None, 42));
    }

    #[test]
    fn core_readiness_generation_can_only_be_claimed_once() {
        let generation = AtomicU64::new(7);

        assert!(claim_core_readiness_generation(&generation, 7));
        assert_eq!(generation.load(Ordering::Acquire), 8);
        assert!(!claim_core_readiness_generation(&generation, 7));
    }

    #[tokio::test]
    async fn failed_service_replacement_readiness_clears_mode_only_after_candidate_stop() {
        use std::cell::Cell;

        for stop_succeeds in [true, false] {
            let manager = CoreManager::isolated();
            manager.mark_core_ready();
            manager.core_started(RunningMode::Service);
            assert!(manager.current_core_readiness_generation().is_some());
            let redirected = Cell::new(false);

            let error = manager
                .cleanup_failed_service_readiness(
                    anyhow::anyhow!("fixture controller timeout"),
                    async {
                        assert_eq!(*manager.get_running_mode(), RunningMode::Service);
                        assert_eq!(manager.current_core_readiness_generation(), None);
                        anyhow::ensure!(stop_succeeds, "fixture Stop refused");
                        Ok(())
                    },
                    || {
                        assert_eq!(*manager.get_running_mode(), RunningMode::NotRunning);
                        redirected.set(true);
                        Ok(())
                    },
                )
                .await;

            assert_eq!(manager.current_core_readiness_generation(), None);
            assert_eq!(redirected.get(), stop_succeeds);
            assert_eq!(error.root_cause().to_string(), "fixture controller timeout");
            if stop_succeeds {
                assert_eq!(*manager.get_running_mode(), RunningMode::NotRunning);
            } else {
                assert_eq!(*manager.get_running_mode(), RunningMode::Service);
                assert!(error.to_string().contains("fixture Stop refused"));
            }
        }
    }

    #[test]
    fn invalidated_core_readiness_cannot_be_recaptured_from_stale_mode() {
        let manager = CoreManager::isolated();
        manager.mark_core_ready();
        manager.core_started(RunningMode::Service);

        manager.invalidate_core_readiness();

        assert_eq!(*manager.get_running_mode(), RunningMode::Service);
        assert_eq!(manager.current_core_readiness_generation(), None);
    }
    #[test]
    fn owner_monitor_is_armed_after_service_readiness_is_published() {
        let manager = CoreManager::isolated();
        assert_eq!(*manager.get_running_mode(), RunningMode::NotRunning);
        assert_eq!(manager.current_core_readiness_generation(), None);
        let mut armed = false;
        manager.publish_ready_service(|| {
            assert_eq!(*manager.get_running_mode(), RunningMode::Service);
            assert!(manager.current_core_readiness_generation().is_some());
            armed = true;
        });
        assert!(armed);
    }

    #[test]
    fn owner_loss_retires_service_controller_without_touching_sidecar() -> anyhow::Result<()> {
        use reqwest::{Method, header::AUTHORIZATION};
        use std::path::Path;
        use tauri_plugin_mihomo::{Mihomo, MihomoContext, models::Protocol};

        #[cfg(windows)]
        let socket = Path::new(r"\\.\pipe\mvr-owner-fixture");
        #[cfg(not(windows))]
        let socket = Path::new("/tmp/mvr-owner-fixture.sock");
        let manager = CoreManager::isolated();
        let client = Mihomo::new(MihomoContext::new(
            Protocol::Http,
            Some("127.0.0.1".into()),
            Some(0),
            None,
            None,
            Duration::from_secs(2),
            MihomoContext::build_client(&Protocol::Http, None)?,
        ));

        // Ownership can be revoked after Start succeeds but before readiness.
        for mode in [RunningMode::NotRunning, RunningMode::Service] {
            manager.core_started(mode);
            super::select_service_controller(&client, socket)?;
            assert_eq!(
                client
                    .load_ctx()
                    .build_request(Method::GET, "/version")?
                    .build()?
                    .url()
                    .as_str(),
                "http://localhost/version"
            );
            assert!(manager.retire_lost_service_controller(&client));
            let request = client.load_ctx().build_request(Method::GET, "/version")?.build()?;
            assert_eq!(request.url().as_str(), "http://127.0.0.1:0/version");
            assert!(!request.headers().contains_key(AUTHORIZATION));
        }

        let service_readiness = manager.mark_core_ready();
        manager.core_stopped();
        let sidecar_readiness = manager.mark_core_ready();
        manager.core_started(RunningMode::Sidecar);
        super::publish_sidecar_controller(&client, 4143, "synthetic-sidecar-secret");
        assert!(!manager.invalidate_core_readiness_if(service_readiness));
        assert!(!manager.retire_lost_service_controller(&client));
        assert_eq!(manager.current_core_readiness_generation(), Some(sidecar_readiness));
        let request = client.load_ctx().build_request(Method::GET, "/version")?.build()?;
        assert_eq!(request.url().as_str(), "http://127.0.0.1:4143/version");
        assert_eq!(request.headers()[AUTHORIZATION], "Bearer synthetic-sidecar-secret");
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn create_and_assign_sidecar_job(child_pid: u32) -> Result<OwnedHandle> {
    unsafe {
        let raw_job: HANDLE = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw_job.is_null() {
            return Err(last_win32_error("CreateJobObjectW failed"));
        }
        let job = OwnedHandle::from_raw_handle(raw_job);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let set_info_result = SetInformationJobObject(
            job.as_raw_handle() as HANDLE,
            JobObjectExtendedLimitInformation,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if set_info_result == 0 {
            return Err(last_win32_error("SetInformationJobObject failed"));
        }

        let raw_process_handle = OpenProcess(
            PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION,
            0,
            child_pid,
        );
        if raw_process_handle.is_null() {
            return Err(last_win32_error("OpenProcess failed"));
        }
        let process_handle = OwnedHandle::from_raw_handle(raw_process_handle);

        let assign_result = AssignProcessToJobObject(job.as_raw_handle(), process_handle.as_raw_handle());
        if assign_result == 0 {
            return Err(last_win32_error("AssignProcessToJobObject failed"));
        }

        Ok(job)
    }
}

#[cfg(target_os = "windows")]
fn last_win32_error(operation: &'static str) -> anyhow::Error {
    anyhow::Error::new(std::io::Error::last_os_error()).context(operation)
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::create_and_assign_sidecar_job;
    use anyhow::Result;
    use std::{
        process::{Child, Command, Stdio},
        thread::sleep,
        time::{Duration, Instant},
    };

    // Use ping directly as a long-lived process without a cmd.exe intermediary.
    fn spawn_long_lived() -> Result<Child> {
        let child = Command::new("ping")
            .args(["-n", "999", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(child)
    }

    fn wait_until_exited(child: &mut Child, timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if child.try_wait()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn job_kills_child_on_handle_drop() -> Result<()> {
        let mut child = spawn_long_lived()?;

        let job = create_and_assign_sidecar_job(child.id())?;

        assert!(
            child.try_wait()?.is_none(),
            "child should still be running after being assigned to the job"
        );

        drop(job);

        assert!(
            wait_until_exited(&mut child, Duration::from_secs(5))?,
            "child should be terminated after the job handle is dropped"
        );

        Ok(())
    }

    #[test]
    fn returns_err_for_invalid_pid() {
        // Windows PIDs are multiples of four; this one is effectively impossible.
        let result = create_and_assign_sidecar_job(0xFFFF_FFFC);
        assert!(result.is_err(), "expected Err for a non-existent PID");
    }
}
