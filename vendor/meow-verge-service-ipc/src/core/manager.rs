use crate::OwnerIdentity;
use crate::core::ClashConfig;
use crate::core::held_core::{self, HeldCore};
use crate::core::logger::{LOG_RING, MAX_CORE_LINE_BYTES, set_or_update_writer, write_core_line};
use crate::core::process::process_identity;
use crate::core::reconcile::ensure_startup_reconciled;
use crate::core::runtime::{CoreRuntimeRecord, remove_core_runtime_record, write_core_runtime_record};
use crate::core::state::set_core_lifecycle_state;
use crate::core::structure::ServiceLifecycleState;
use anyhow::{Context as _, Result, anyhow};
use once_cell::sync::Lazy;
use std::process::Stdio;
use std::sync::Arc;
#[cfg(feature = "test")]
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncBufReadExt;
use tokio::{io::BufReader, process::Command};
use tokio::{
    process::Child,
    sync::{Mutex, oneshot},
    task::JoinHandle,
};
use tracing::{error, info, warn};

pub(super) const CORE_IPC_READY_TIMEOUT: Duration = Duration::from_secs(15);
const CORE_IPC_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Time the core gets after SIGTERM to shut down before SIGKILL.
pub(super) const CORE_TERM_GRACE: Duration = Duration::from_secs(3);
/// Bound on reading an exited core's remaining output.
pub(super) const CORE_OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

/// Grace left before `kill_by`, evaluated when the core is actually stopped; `None` is the full grace.
fn term_grace(kill_by: Option<Instant>) -> Duration {
    kill_by.map_or(CORE_TERM_GRACE, |kill_by| {
        kill_by.saturating_duration_since(Instant::now()).min(CORE_TERM_GRACE)
    })
}

// Enable only in the same integration commit that pins a core which
// supports shutdown while waiting and resumes TUN after egress returns.
const ENABLE_RETAINED_BOOT_CORE: bool = true;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupReadiness {
    Bounded,
    RetainedBoot,
}

impl StartupReadiness {
    fn ipc_deadline(self) -> Option<tokio::time::Instant> {
        (self == Self::Bounded).then(|| tokio::time::Instant::now() + CORE_IPC_READY_TIMEOUT)
    }
}

#[derive(Debug)]
pub struct CoreExitInfo {
    pub exit_code: Option<i32>,
    #[cfg(unix)]
    pub signal: Option<i32>,
    pub uptime: Duration,
}

impl CoreExitInfo {
    pub fn diagnosis(&self) -> &'static str {
        #[cfg(unix)]
        {
            if let Some(sig) = self.signal {
                return match sig {
                    9 => "Killed by OOM killer or admin (SIGKILL)",
                    11 => "Segmentation fault (SIGSEGV)",
                    15 => "Graceful shutdown (SIGTERM)",
                    6 => "Aborted (SIGABRT)",
                    _ => "Terminated by signal",
                };
            }
        }
        match self.exit_code {
            Some(0) => "Normal exit",
            Some(_) => "Abnormal exit",
            None => "Unknown exit reason",
        }
    }
}

pub struct ChildGuard {
    child: Option<Child>,
    readers: Vec<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    startup_progress: Option<startup_progress::TrackedProgress>,
    #[cfg(target_os = "linux")]
    scoped_tun_cancel: Option<tokio::net::unix::pipe::Sender>,
}

#[derive(Debug)]
pub(super) struct InitialCoreExit(pub(super) std::process::ExitStatus);

impl std::fmt::Display for InitialCoreExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "core exited before its IPC endpoint became ready: {}", self.0)
    }
}

impl std::error::Error for InitialCoreExit {}

impl ChildGuard {
    fn inner(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    fn id(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    fn take(mut self) -> Option<Child> {
        self.child.take()
    }

    async fn await_ipc(&mut self, path: String, owner: OwnerIdentity, readiness: StartupReadiness) -> Result<()> {
        #[cfg(target_os = "linux")]
        let progress = self.startup_progress.as_mut();
        #[cfg(target_os = "linux")]
        let allow_offer = self.scoped_tun_cancel.is_some();
        let child = self
            .child
            .as_mut()
            .context("core process is unavailable during startup")?;
        let pid = child.id();
        let secure = async {
            #[cfg(target_os = "linux")]
            let deadline = match progress {
                Some(reader) => {
                    debug_assert_eq!(readiness, StartupReadiness::RetainedBoot);
                    Some(
                        startup_progress::bootstrap_deadline_for_launch(reader, CORE_IPC_READY_TIMEOUT, allow_offer)
                            .await?,
                    )
                }
                None if readiness == StartupReadiness::Bounded => readiness.ipc_deadline(),
                None => anyhow::bail!("retained boot child has no startup progress pipe"),
            };
            #[cfg(not(target_os = "linux"))]
            let deadline = readiness.ipc_deadline();
            secure_core_ipc_socket(path, owner, pid, deadline).await
        };
        tokio::select! {
            biased;
            status = child.wait() => {
                let status = status.context("failed to wait for the starting core")?;
                self.drain_output().await;
                Err(InitialCoreExit(status).into())
            }
            result = secure => result,
        }
    }

    #[cfg(target_os = "linux")]
    async fn resume_scoped_ipc(&mut self, path: String, owner: OwnerIdentity) -> Result<()> {
        let reader = self
            .startup_progress
            .as_mut()
            .context("missing retained progress transcript")?;
        let child = self.child.as_mut().context("core process is unavailable")?;
        let pid = child.id();
        let ready = async {
            let deadline =
                startup_progress::bootstrap_deadline_for_launch(reader.replay(), CORE_IPC_READY_TIMEOUT, true).await?;
            secure_core_ipc_socket(path, owner, pid, Some(deadline)).await
        };
        tokio::select! {
            biased;
            status = child.wait() => Err(InitialCoreExit(status?).into()),
            result = ready => result,
        }
    }

    // A Linux child may already own TUN routes before the controller socket
    // or runtime record is secured. Let this owned child undo its state before
    // escalating; authorization/readiness failure still fails closed.
    async fn terminate_failed_start(&mut self) -> Result<()> {
        let grace = if cfg!(target_os = "linux") {
            CORE_TERM_GRACE
        } else {
            Duration::ZERO
        };
        self.terminate(grace).await
    }

    /// Stops the core and drains its output; a zero `grace` kills at once.
    async fn terminate(&mut self, grace: Duration) -> Result<()> {
        self.terminate_with_status(grace).await.map(|_| ())
    }

    async fn terminate_with_status(&mut self, grace: Duration) -> Result<Option<std::process::ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            self.drain_output().await;
            info!("No running core process found");
            return Ok(None);
        };
        let child_id = child.id();
        let result = stop_child(child, grace)
            .await
            .with_context(|| format!("failed to kill child {child_id:?}"));
        if result.is_err() {
            for reader in self.readers.drain(..) {
                reader.abort();
            }
        }
        let status = result?;
        self.child.take();
        self.drain_output().await;
        info!("Core ({:?}) stopped", child_id);
        Ok(Some(status))
    }

    async fn drain_output(&mut self) {
        let deadline = tokio::time::Instant::now() + CORE_OUTPUT_DRAIN_TIMEOUT;
        // Awaited in place so a cancelled drain leaves the readers for `Drop` to abort.
        while let Some(reader) = self.readers.first_mut() {
            match tokio::time::timeout_at(deadline, &mut *reader).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => warn!("Failed to finish reading exited core output: {error}"),
                Err(_) => {
                    warn!("Core output stayed open after the core exited; dropping the rest");
                    reader.abort();
                    let _ = reader.await;
                }
            }
            self.readers.remove(0);
        }
    }
}

fn check_boot_start_allowed(cancelled: Option<&tokio::sync::watch::Receiver<bool>>) -> Result<()> {
    anyhow::ensure!(
        !cancelled.is_some_and(|signal| *signal.borrow()),
        "boot restore cancelled"
    );
    Ok(())
}

async fn await_core_start_readiness(
    readiness: impl std::future::Future<Output = Result<()>>,
    cancelled: Option<&mut tokio::sync::watch::Receiver<bool>>,
) -> Result<()> {
    let Some(signal) = cancelled else {
        return readiness.await;
    };
    tokio::select! {
        biased;
        _ = signal.wait_for(|cancelled| *cancelled) => Err(anyhow!("boot restore cancelled")),
        result = readiness => result,
    }
}

/// SIGTERM, then SIGKILL after `grace`; Windows has no SIGTERM.
async fn stop_child(child: &mut Child, grace: Duration) -> std::io::Result<std::process::ExitStatus> {
    #[cfg(not(unix))]
    let _ = grace;
    // `id()` is `None` once reaped, so the PID cannot have been reused.
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok())
        && !grace.is_zero()
    {
        if unsafe { platform_lib::kill(pid, platform_lib::SIGTERM) } == 0 {
            info!("Sent SIGTERM to core ({pid})");
            match tokio::time::timeout(grace, child.wait()).await {
                Ok(Ok(status)) => {
                    info!("Core ({pid}) exited after SIGTERM: {status}");
                    return Ok(status);
                }
                Ok(Err(error)) => warn!("Failed to wait for core ({pid}) after SIGTERM: {error}"),
                Err(_) => warn!("Core ({pid}) did not exit within {grace:?} of SIGTERM, sending SIGKILL"),
            }
        } else {
            warn!(
                "Failed to send SIGTERM to core ({pid}): {}",
                std::io::Error::last_os_error()
            );
        }
    }
    child.kill().await?;
    child.wait().await
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        for reader in self.readers.drain(..) {
            reader.abort();
        }
        if let Some(mut child) = self.child.take() {
            if let Err(error) = child.start_kill() {
                warn!("Failed to initiate core termination ({:?}): {error}", child.id());
            }
        } else {
            info!("No running core process found");
        }
    }
}

#[derive(Clone, Copy)]
struct WatchdogConfig {
    max_restarts: u32,
    restart_window: Duration,
    max_backoff: Duration,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            max_restarts: 10,
            restart_window: Duration::from_secs(600),
            max_backoff: Duration::from_secs(30),
        }
    }
}

#[cfg(feature = "test")]
#[derive(Clone, Copy)]
pub struct CoreWatchdogTestConfig {
    pub max_restarts: u32,
    pub restart_window: Duration,
    pub max_backoff: Duration,
}

#[cfg(feature = "test")]
static WATCHDOG_CONFIG_OVERRIDE: Lazy<StdMutex<Option<WatchdogConfig>>> = Lazy::new(|| StdMutex::new(None));

#[cfg(feature = "test")]
pub fn set_core_watchdog_config_for_tests(config: Option<CoreWatchdogTestConfig>) {
    let mut guard = WATCHDOG_CONFIG_OVERRIDE.lock().unwrap();
    *guard = config.map(|config| WatchdogConfig {
        max_restarts: config.max_restarts,
        restart_window: config.restart_window,
        max_backoff: config.max_backoff,
    });
}

fn watchdog_config() -> WatchdogConfig {
    #[cfg(feature = "test")]
    if let Some(config) = *WATCHDOG_CONFIG_OVERRIDE.lock().unwrap() {
        return config;
    }

    WatchdogConfig::default()
}

fn backoff_delay(attempt: u32, max: Duration) -> Duration {
    if attempt == 0 {
        return Duration::ZERO;
    }

    let base = Duration::from_secs(1u64 << (attempt - 1).min(5));
    base.min(max)
}

mod launch_args;
mod pending_ipc;
#[cfg(target_os = "linux")]
pub(super) mod qualified_off;
#[cfg(target_os = "linux")]
pub(super) mod startup_progress;

fn core_args(config: &ClashConfig, readiness: StartupReadiness) -> Vec<String> {
    let mut args = launch_args::core_argv(
        &config.core_config.config_dir,
        &config.core_config.config_path,
        &config.core_config.core_ipc_path,
        cfg!(windows),
    );
    if readiness == StartupReadiness::RetainedBoot {
        args.push("--wait-for-physical-route".to_owned());
    }
    args
}

fn log_core_exit(status: &std::process::ExitStatus, uptime: Duration) -> String {
    let exit_info = CoreExitInfo {
        exit_code: status.code(),
        #[cfg(unix)]
        signal: {
            use std::os::unix::process::ExitStatusExt;
            status.signal()
        },
        uptime,
    };

    error!(
        "Core exited unexpectedly - code: {:?}, diagnosis: {}, uptime: {:.1}s",
        exit_info.exit_code,
        exit_info.diagnosis(),
        exit_info.uptime.as_secs_f64()
    );

    #[cfg(unix)]
    if let Some(sig) = exit_info.signal {
        error!("Core terminated by signal: {}", sig);
    }

    format!("{} (code: {:?})", exit_info.diagnosis(), exit_info.exit_code)
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

async fn write_runtime_record_for_config(pid: Option<u32>, config: &ClashConfig, context: &'static str) -> Result<()> {
    let pid = pid.context("spawned core did not expose a process ID")?;
    let identity =
        process_identity(pid)?.with_context(|| format!("core process {pid} exited before runtime record {context}"))?;
    write_core_runtime_record(&CoreRuntimeRecord {
        pid,
        ipc_path: config.core_config.core_ipc_path.clone(),
        identity,
    })
    .await
    .with_context(|| format!("failed to write core runtime record {context}"))
}

pub struct CoreManager {
    status: Arc<parking_lot::RwLock<CoreStatusSnapshot>>,
    running_config: Option<ClashConfig>,
    watchdog_shutdown: Option<oneshot::Sender<Option<Instant>>>,
    #[cfg(target_os = "linux")]
    next_boot_launch: Option<retained_stop::LaunchIdentity>,
    #[cfg(target_os = "linux")]
    retained_stop: Option<tokio::sync::mpsc::Sender<retained_stop::Request>>,
    #[cfg(target_os = "linux")]
    qualified_off: Option<tokio::sync::mpsc::Sender<qualified_off::Request>>,
    #[cfg(target_os = "linux")]
    qualified_off_offer: Option<Arc<std::sync::atomic::AtomicBool>>,

    watchdog_handle: Option<JoinHandle<Result<()>>>,
    failed_child: Arc<Mutex<Option<ChildGuard>>>,
    execution: Option<Arc<crate::execution::CoreExecutionGuard>>,
    proxy: Arc<crate::core::proxy::ProxyScope>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct CoreStatusSnapshot {
    pub(super) core_pid: Option<u32>,
    pub(super) core_started_at: Option<u64>,
    pub(super) last_core_exit_reason: Option<String>,
    pub(super) restart_count: u32,
    pub(super) last_recovery_at: Option<u64>,
    pub(super) pending_boot_ipc: bool,
    #[cfg(target_os = "linux")]
    pub(super) retained_boot_core: bool,
}

impl CoreStatusSnapshot {
    fn started(&mut self, pid: Option<u32>) {
        self.core_pid = pid;
        self.core_started_at = Some(unix_timestamp_secs());
    }

    fn stopped(&mut self) {
        self.core_pid = None;
        self.core_started_at = None;
        self.pending_boot_ipc = false;
        #[cfg(target_os = "linux")]
        {
            self.retained_boot_core = false;
        }
    }
}

static CORE_STATUS: Lazy<Arc<parking_lot::RwLock<CoreStatusSnapshot>>> =
    Lazy::new(|| Arc::new(parking_lot::RwLock::new(CoreStatusSnapshot::default())));

pub(super) fn core_status_snapshot() -> CoreStatusSnapshot {
    CORE_STATUS.read().clone()
}

impl CoreManager {
    fn new() -> Self {
        Self {
            status: Arc::clone(&CORE_STATUS),
            running_config: None,
            watchdog_shutdown: None,
            #[cfg(target_os = "linux")]
            next_boot_launch: None,
            #[cfg(target_os = "linux")]
            retained_stop: None,
            #[cfg(target_os = "linux")]
            qualified_off: None,
            #[cfg(target_os = "linux")]
            qualified_off_offer: None,
            watchdog_handle: None,
            failed_child: Arc::new(Mutex::new(None)),
            execution: None,
            proxy: Arc::new(crate::core::proxy::ProxyScope::default()),
        }
    }

    pub(super) fn proxy_scope(&self) -> Arc<crate::core::proxy::ProxyScope> {
        Arc::clone(&self.proxy)
    }

    pub(super) fn restore_proxy_scope(&mut self, active: crate::core::desired::ActiveOwnerState) {
        self.proxy = crate::core::proxy::ProxyScope::restored(active);
    }

    pub(super) fn running_core_config(&self) -> Option<(u32, ClashConfig)> {
        let status = self.status.read();
        if status.pending_boot_ipc {
            return None;
        }
        let pid = status.core_pid?;
        self.running_config.clone().map(|config| (pid, config))
    }

    pub async fn start_core(&mut self, config: ClashConfig, owner: OwnerIdentity) -> Result<()> {
        let prepared = held_core::prepare(&config.core_config).await?;
        self.start_core_with_prepared(config, owner, prepared).await
    }

    pub(super) async fn start_core_with_prepared(
        &mut self,
        config: ClashConfig,
        owner: OwnerIdentity,
        prepared: Option<HeldCore>,
    ) -> Result<()> {
        self.start_core_with_cancel(config, owner, prepared, None).await
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn start_boot_core(
        &mut self,
        config: ClashConfig,
        owner: &crate::core::desired::ActiveOwnerState,
        desired_generation: u64,
        cancelled: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        let prepared = held_core::prepare(&config.core_config).await?;
        self.next_boot_launch = Some(retained_stop::LaunchIdentity {
            owner_key: owner.owner_key.clone(),
            owner_generation: owner.generation,
            desired_generation,
        });
        let result = self
            .start_core_with_cancel(config, owner.identity.clone(), prepared, Some(cancelled))
            .await;
        // If startup failed before watchdog hand-off, discard the launch scope.
        self.next_boot_launch = None;
        result
    }

    #[cfg(target_os = "linux")]
    pub(super) async fn reap_retained_for_intent(
        &self,
        expected: retained_stop::ExpectedChild,
        deadline: tokio::time::Instant,
    ) -> std::result::Result<retained_stop::ScopedReap, retained_stop::ReapError> {
        use retained_stop::{ReapError, Request, wait_for_reap};
        let sender = self.retained_stop.as_ref().ok_or(ReapError::Unknown)?;
        let (reply, receipt) = oneshot::channel();
        tokio::time::timeout_at(
            deadline,
            sender.send(Request {
                expected,
                kill_by: deadline,
                reply: Some(reply),
            }),
        )
        .await
        .map_err(|_| ReapError::TimedOut)?
        .map_err(|_| ReapError::Unknown)?;
        wait_for_reap(receipt, deadline).await
    }

    #[cfg(target_os = "linux")]
    pub(super) fn has_qualified_off_offer(&self) -> bool {
        self.qualified_off_sender().is_some()
            && self
                .qualified_off_offer
                .as_ref()
                .is_some_and(|offer| offer.load(std::sync::atomic::Ordering::Acquire))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn qualified_off_sender(&self) -> Option<tokio::sync::mpsc::Sender<qualified_off::Request>> {
        self.qualified_off
            .as_ref()
            .filter(|sender| !sender.is_closed())
            .cloned()
    }

    async fn start_core_with_cancel(
        &mut self,
        config: ClashConfig,
        owner: OwnerIdentity,
        prepared: Option<HeldCore>,
        cancelled: Option<&mut tokio::sync::watch::Receiver<bool>>,
    ) -> Result<()> {
        ensure_startup_reconciled()?;
        set_core_lifecycle_state(ServiceLifecycleState::Starting);
        if self.status.read().core_pid.is_some() || self.execution.is_some() {
            info!("Core is already running, stopping existing instance");
            self.stop_core().await?;
        }

        self.proxy = match crate::core::desired::load_active_owner().await? {
            Some(active) if active.identity == owner => crate::core::proxy::ProxyScope::restored(active),
            _ => Arc::new(crate::core::proxy::ProxyScope::default()),
        };
        let execution = std::sync::Arc::new(crate::execution::CoreExecutionGuard::acquire()?);
        let result = self
            .start_reserved_core(config, owner, execution.clone(), prepared, cancelled)
            .await;
        if result.is_ok() || self.status.read().core_pid.is_some() {
            self.execution = Some(execution);
        }
        result
    }

    async fn start_reserved_core(
        &mut self,
        config: ClashConfig,
        owner: OwnerIdentity,
        execution: Arc<crate::execution::CoreExecutionGuard>,
        prepared: Option<HeldCore>,
        mut cancelled: Option<&mut tokio::sync::watch::Receiver<bool>>,
    ) -> Result<()> {
        info!("Starting core with config: {:?}", config);

        prepare_core_ipc_socket(&config.core_config.core_ipc_path, &owner)?;
        let startup = if cfg!(target_os = "linux") && ENABLE_RETAINED_BOOT_CORE && cancelled.is_some() {
            StartupReadiness::RetainedBoot
        } else {
            StartupReadiness::Bounded
        };
        let args = core_args(&config, startup);

        set_or_update_writer(&config.log_config).await?;
        check_boot_start_allowed(cancelled.as_deref())?;
        let mut child_guard = run_with_logging(&config.core_config, &args, &owner, prepared, startup).await?;
        let child_pid = child_guard.id();

        let ready = if startup == StartupReadiness::RetainedBoot {
            // An offline child must be recorded before releasing the manager
            // and owner locks, but it has not yet earned controller readiness.
            check_boot_start_allowed(cancelled.as_deref())
        } else {
            await_core_start_readiness(
                child_guard.await_ipc(config.core_config.core_ipc_path.clone(), owner.clone(), startup),
                cancelled.as_deref_mut(),
            )
            .await
            .and_then(|()| check_boot_start_allowed(cancelled.as_deref()))
        };
        if let Err(error) = ready {
            if let Err(kill_error) = child_guard.terminate_failed_start().await {
                self.status.write().started(child_pid);
                self.running_config = Some(config.clone());
                if let Err(record_error) =
                    write_runtime_record_for_config(child_pid, &config, "after failed initial cleanup").await
                {
                    warn!("Failed to record unconfirmed core cleanup: {record_error:#}");
                }
                *self.failed_child.lock().await = Some(child_guard);
                set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                return Err(anyhow!(
                    "failed to secure core IPC: {error:#}; failed to terminate spawned core: {kill_error:#}"
                ));
            }
            return Err(error);
        }

        let record = write_runtime_record_for_config(child_pid, &config, "after start").await;
        let record_written = record.is_ok();
        if let Err(record_error) = record.and_then(|()| check_boot_start_allowed(cancelled.as_deref())) {
            if let Err(kill_error) = child_guard.terminate_failed_start().await {
                self.status.write().started(child_pid);
                self.running_config = Some(config.clone());
                *self.failed_child.lock().await = Some(child_guard);
                set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                return Err(anyhow!(
                    "{record_error:#}; failed to terminate unrecorded core: {kill_error:#}"
                ));
            }
            if record_written {
                remove_core_runtime_record().await;
            }
            return Err(record_error);
        }

        {
            let mut status = self.status.write();
            *status = CoreStatusSnapshot::default();
            status.started(child_pid);
            status.pending_boot_ipc = startup == StartupReadiness::RetainedBoot;
            #[cfg(target_os = "linux")]
            {
                status.retained_boot_core = status.pending_boot_ipc;
            }
        }
        self.running_config = Some(config.clone());

        set_core_lifecycle_state(if startup == StartupReadiness::RetainedBoot {
            ServiceLifecycleState::RecoveringCore
        } else {
            ServiceLifecycleState::Running
        });
        self.start_watchdog(child_guard, config, owner, execution, startup);

        Ok(())
    }

    pub async fn stop_core(&mut self) -> Result<()> {
        self.stop_core_by(None).await
    }

    /// Stops the core; IPC handlers pass the deadline by which it must be SIGKILLed.
    pub(super) async fn stop_core_by(&mut self, kill_by: Option<Instant>) -> Result<()> {
        let proxy_result = self.proxy.finish().await;
        self.stop_after_proxy_cleanup(proxy_result, kill_by).await
    }

    async fn stop_after_proxy_cleanup(&mut self, proxy_result: Result<()>, kill_by: Option<Instant>) -> Result<()> {
        info!("Stopping core");
        LOG_RING.clear_logs();

        let watchdog_result = self.stop_watchdog(kill_by).await;
        let mut recovered_failed_child = false;
        // Bound first: an `if let` scrutinee would keep the lock through the block.
        let failed_child = self.failed_child.lock().await.take();
        if let Some(mut child_guard) = failed_child {
            if let Err(error) = child_guard.terminate(term_grace(kill_by)).await {
                *self.failed_child.lock().await = Some(child_guard);
                return Err(error.context("failed to retry termination of tracked core"));
            }
            recovered_failed_child = true;
        }
        if !recovered_failed_child {
            watchdog_result?;
        }

        self.status.write().stopped();
        let start_clash = self.running_config.take();
        let core_ipc_path = start_clash
            .as_ref()
            .map(|config| config.core_config.core_ipc_path.clone());
        if let Some(config) = start_clash {
            info!("Clearing running config: {:?}", config);
        } else {
            info!("No running config to clear");
        }

        remove_core_runtime_record().await;
        self.after_stop(core_ipc_path).await;
        set_core_lifecycle_state(ServiceLifecycleState::Running);

        proxy_result.context("core stopped but its proxy cleanup remains pending")
    }

    fn start_watchdog(
        &mut self,
        child_guard: ChildGuard,
        config: ClashConfig,
        owner: OwnerIdentity,
        execution: Arc<crate::execution::CoreExecutionGuard>,
        startup: StartupReadiness,
    ) {
        let proxy = Arc::clone(&self.proxy);
        let shared_status = Arc::clone(&self.status);
        let failed_child_arc = Arc::clone(&self.failed_child);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let watchdog_config = watchdog_config();
        #[cfg(target_os = "linux")]
        let qualified = child_guard.scoped_tun_cancel.is_some();
        #[cfg(target_os = "linux")]
        let mut qualified_off = None;
        #[cfg(target_os = "linux")]
        {
            self.qualified_off = None;
            self.qualified_off_offer = None;
        }
        #[cfg(target_os = "linux")]
        let scoped_stop = match self.next_boot_launch.take() {
            Some(launch) if startup == StartupReadiness::RetainedBoot && qualified => {
                let (sender, receiver) = tokio::sync::mpsc::channel(1);
                self.retained_stop = None;
                self.qualified_off = Some(sender);
                self.qualified_off_offer = child_guard
                    .startup_progress
                    .as_ref()
                    .map(startup_progress::TrackedProgress::scoped_offer_witness);
                qualified_off = Some((launch, receiver));
                None
            }
            Some(launch) if startup == StartupReadiness::RetainedBoot => {
                let (sender, receiver) = tokio::sync::mpsc::channel(1);
                self.retained_stop = Some(sender);
                Some((launch, receiver))
            }
            _ => {
                self.retained_stop = None;
                None
            }
        };

        let handle = tokio::spawn(async move {
            let _execution = execution;
            let mut recovery_exhausted = false;
            let mut child_guard = Some(child_guard);
            let mut shutdown_rx = shutdown_rx;
            let mut restart_timestamps: Vec<Instant> = Vec::new();
            let mut consecutive_attempt = 0u32;
            let mut core_started = Instant::now();

            if startup == StartupReadiness::RetainedBoot {
                let mut pending = child_guard.take().expect("initial watchdog child");
                use pending_ipc::PendingIpc;
                #[cfg(target_os = "linux")]
                let pid = pending.id();
                #[cfg(target_os = "linux")]
                let transition = if let Some((launch, mut requests)) = qualified_off {
                    let mut replay = false;
                    loop {
                        let path = config.core_config.core_ipc_path.clone();
                        let ready_owner = owner.clone();
                        let readiness = pending_ipc::wait(
                            async {
                                if replay {
                                    pending.resume_scoped_ipc(path, ready_owner).await
                                } else {
                                    pending.await_ipc(path, ready_owner, startup).await
                                }
                            },
                            &mut shutdown_rx,
                        );
                        let selected = qualified_off::select(readiness, &mut requests, &launch, pid).await;
                        match selected {
                            std::ops::ControlFlow::Continue(transition) => break transition,
                            std::ops::ControlFlow::Break(request) => {
                                match qualified_off::act(&mut pending, request, &launch).await {
                                    qualified_off::Next::Exited => {
                                        pending.drain_output().await;
                                        shared_status.write().stopped();
                                        remove_core_runtime_record().await;
                                        return Ok(());
                                    }
                                    qualified_off::Next::RouteWon => {
                                        drop(requests);
                                        let readiness = secure_core_ipc_socket(
                                            config.core_config.core_ipc_path.clone(),
                                            owner.clone(),
                                            pending.id(),
                                            Some(tokio::time::Instant::now() + CORE_IPC_READY_TIMEOUT),
                                        );
                                        break pending_ipc::wait(readiness, &mut shutdown_rx).await;
                                    }
                                    qualified_off::Next::Resume => {
                                        drop(requests);
                                        let readiness = pending
                                            .resume_scoped_ipc(config.core_config.core_ipc_path.clone(), owner.clone());
                                        break pending_ipc::wait(readiness, &mut shutdown_rx).await;
                                    }
                                    qualified_off::Next::Retry => {
                                        replay = true;
                                        continue;
                                    }
                                    qualified_off::Next::Uncertain => {
                                        // No generic Term/kill fallback for an OFF attempt.
                                        // Leave the owned process available for independent recovery/stop.
                                        *failed_child_arc.lock().await = Some(pending);
                                        set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                                        return Err(anyhow!("scoped TUN outcome requires explicit recovery"));
                                    }
                                }
                            }
                        }
                    }
                } else if let Some((launch, mut requests)) = scoped_stop {
                    let readiness = pending_ipc::wait(
                        pending.await_ipc(config.core_config.core_ipc_path.clone(), owner.clone(), startup),
                        &mut shutdown_rx,
                    );
                    use retained_stop::{ObservedChild, ReapError, ScopedReap, authorize_reap};
                    use std::ops::ControlFlow;
                    let decision =
                        retained_stop::await_readiness_or_scoped_stop(readiness, &mut requests, |request| {
                            if tokio::time::Instant::now() >= request.kill_by {
                                request.finish(Err(ReapError::TimedOut));
                                return false;
                            }
                            let observation = pid
                                .and_then(|pid| process_identity(pid).ok().flatten().map(|identity| (pid, identity)));
                            let candidate = observation.as_ref().map_or(ObservedChild::Unknown, |(pid, process)| {
                                ObservedChild::Held { pid: *pid, process }
                            });
                            match authorize_reap(&request.expected, &launch, candidate) {
                                Ok(None) => true,
                                Ok(Some(receipt)) => {
                                    request.finish(Ok(receipt));
                                    false
                                }
                                Err(error) => {
                                    request.finish(Err(error));
                                    false
                                }
                            }
                        })
                        .await;
                    match decision {
                        ControlFlow::Continue(transition) => transition,
                        ControlFlow::Break(mut request) => {
                            // No async work takes place between accepting the
                            // held child and beginning termination through it.
                            let exit = match pending
                                .terminate_with_status(term_grace(Some(request.kill_by.into_std())))
                                .await
                            {
                                Ok(exit) => exit,
                                Err(error) => {
                                    request.finish(Err(ReapError::TerminationFailed));
                                    *failed_child_arc.lock().await = Some(pending);
                                    set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                                    return Err(error.context("could not reap the scoped retained core"));
                                }
                            };
                            let stopped_before_resources = match (exit, pending.startup_progress.as_mut()) {
                                (Some(exit), Some(progress)) => {
                                    progress.prove_stopped_before_resources(exit, request.kill_by).await
                                }
                                _ => false,
                            };
                            shared_status.write().stopped();
                            remove_core_runtime_record().await;
                            request.finish(Ok(if stopped_before_resources {
                                ScopedReap::PreResourceStopped
                            } else {
                                ScopedReap::Reaped
                            }));
                            // The receipt is a reap only. The future IPC
                            // caller still owns socket/routing/proxy cleanup.
                            return Ok(());
                        }
                    }
                } else {
                    let readiness = pending_ipc::wait(
                        pending.await_ipc(config.core_config.core_ipc_path.clone(), owner.clone(), startup),
                        &mut shutdown_rx,
                    );
                    readiness.await
                };
                #[cfg(not(target_os = "linux"))]
                let transition = {
                    let readiness = pending_ipc::wait(
                        pending.await_ipc(config.core_config.core_ipc_path.clone(), owner.clone(), startup),
                        &mut shutdown_rx,
                    );
                    readiness.await
                };

                match transition {
                    PendingIpc::Ready(Ok(())) => {
                        #[cfg(target_os = "linux")]
                        drop(pending.scoped_tun_cancel.take());
                        shared_status.write().pending_boot_ipc = false;
                        set_core_lifecycle_state(ServiceLifecycleState::Running);
                        child_guard = Some(pending);
                    }
                    transition => {
                        let (grace, error) = match transition {
                            PendingIpc::Stopped(deadline) => (term_grace(deadline), None),
                            PendingIpc::Ready(Err(error)) => (CORE_TERM_GRACE, Some(error)),
                            PendingIpc::Ready(Ok(())) => unreachable!(),
                        };
                        if let Err(terminate_error) = pending.terminate(grace).await {
                            *failed_child_arc.lock().await = Some(pending);
                            set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                            return Err(terminate_error.context("failed to terminate the pending boot core"));
                        }
                        {
                            let mut status = shared_status.write();
                            status.stopped();
                            if let Some(exit) = error.as_ref().and_then(|error| error.downcast_ref::<InitialCoreExit>())
                            {
                                status.last_core_exit_reason = Some(log_core_exit(&exit.0, core_started.elapsed()));
                            }
                        }
                        remove_core_runtime_record().await;
                        if let Some(error) = error {
                            set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                            warn!("Pending boot core did not become ready: {error:#}");
                        }
                        return Ok(());
                    }
                }
            }

            'watchdog: loop {
                let Some(mut current_guard) = child_guard.take() else {
                    break;
                };

                let wait_result = {
                    let Some(child) = current_guard.inner() else {
                        break;
                    };

                    tokio::select! {
                        kill_by = &mut shutdown_rx => {
                            info!("Core watchdog received shutdown signal");
                            let grace = term_grace(kill_by.unwrap_or(None));
                            if let Err(error) = current_guard.terminate(grace).await {
                                *failed_child_arc.lock().await = Some(current_guard);
                                set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                                return Err(error.context(
                                    "failed to terminate core during watchdog shutdown",
                                ));
                            }
                            break 'watchdog;
                        }
                        wait_result = child.wait() => wait_result,
                    }
                };

                let status = match wait_result {
                    Ok(status) => status,
                    Err(error) => {
                        warn!("Failed to wait for core process: {}", error);
                        recovery_exhausted = true;
                        break;
                    }
                };

                let exit_reason = log_core_exit(&status, core_started.elapsed());
                {
                    let mut status = shared_status.write();
                    status.last_core_exit_reason = Some(exit_reason);
                    status.stopped();
                }
                set_core_lifecycle_state(ServiceLifecycleState::RecoveringCore);

                // Dropping the guard cancels its readers.
                current_guard.drain_output().await;
                let _ = current_guard.take();
                remove_core_runtime_record().await;

                let now = Instant::now();
                restart_timestamps.retain(|t| now.duration_since(*t) < watchdog_config.restart_window);
                if restart_timestamps.is_empty() {
                    consecutive_attempt = 0;
                }
                restart_timestamps.push(now);

                loop {
                    if restart_timestamps.len() as u32 > watchdog_config.max_restarts {
                        error!(
                            "Core restarted {} times in {}s, giving up",
                            restart_timestamps.len(),
                            watchdog_config.restart_window.as_secs()
                        );
                        recovery_exhausted = true;
                        break 'watchdog;
                    }

                    let delay = backoff_delay(consecutive_attempt, watchdog_config.max_backoff);
                    info!(
                        "Restart attempt #{} after {}ms backoff",
                        consecutive_attempt + 1,
                        delay.as_millis()
                    );

                    if !delay.is_zero() {
                        tokio::select! {
                            _ = &mut shutdown_rx => break 'watchdog,
                            _ = tokio::time::sleep(delay) => {}
                        }
                    }

                    if let Err(error) = prepare_core_ipc_socket(&config.core_config.core_ipc_path, &owner) {
                        error!("Failed to prepare core IPC before restart: {error:#}");
                        consecutive_attempt += 1;
                        let now = Instant::now();
                        restart_timestamps
                            .retain(|timestamp| now.duration_since(*timestamp) < watchdog_config.restart_window);
                        restart_timestamps.push(now);
                        continue;
                    }
                    let args = core_args(&config, StartupReadiness::Bounded);
                    match run_with_logging(&config.core_config, &args, &owner, None, StartupReadiness::Bounded).await {
                        Ok(mut new_guard) => {
                            let new_pid = new_guard.id();
                            if let Err(error) = new_guard
                                .await_ipc(
                                    config.core_config.core_ipc_path.clone(),
                                    owner.clone(),
                                    StartupReadiness::Bounded,
                                )
                                .await
                            {
                                error!("Failed to secure restarted core IPC: {error:#}");
                                if let Err(kill_error) = new_guard.terminate_failed_start().await {
                                    error!("Failed to terminate core after IPC hardening failure: {kill_error:#}");
                                    shared_status.write().started(new_pid);
                                    if let Err(record_error) = write_runtime_record_for_config(
                                        new_pid,
                                        &config,
                                        "after failed restart cleanup",
                                    )
                                    .await
                                    {
                                        warn!("Failed to record unconfirmed restarted core cleanup: {record_error:#}");
                                    }
                                    *failed_child_arc.lock().await = Some(new_guard);
                                    set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                                    return Err(kill_error
                                        .context("failed to terminate restarted core after IPC hardening failure"));
                                }
                                consecutive_attempt += 1;
                                let now = Instant::now();
                                restart_timestamps.retain(|timestamp| {
                                    now.duration_since(*timestamp) < watchdog_config.restart_window
                                });
                                restart_timestamps.push(now);
                                continue;
                            }
                            if let Err(record_error) =
                                write_runtime_record_for_config(new_pid, &config, "after restart").await
                            {
                                error!("Failed to commit restarted core runtime: {record_error:#}");
                                if let Err(kill_error) = new_guard.terminate_failed_start().await {
                                    shared_status.write().started(new_pid);
                                    *failed_child_arc.lock().await = Some(new_guard);
                                    set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                                    return Err(anyhow!(
                                        "{record_error:#}; failed to terminate unrecorded restarted core: {kill_error:#}"
                                    ));
                                }
                                recovery_exhausted = true;
                                break 'watchdog;
                            }
                            core_started = Instant::now();
                            {
                                let mut status = shared_status.write();
                                status.started(new_pid);
                                status.restart_count = status.restart_count.saturating_add(1);
                                status.last_recovery_at = Some(unix_timestamp_secs());
                            }
                            consecutive_attempt += 1;
                            info!("Core restarted successfully (attempt #{})", consecutive_attempt);
                            set_core_lifecycle_state(ServiceLifecycleState::Running);
                            child_guard = Some(new_guard);
                            continue 'watchdog;
                        }
                        Err(error) => {
                            error!("Failed to restart core: {}", error);
                            consecutive_attempt += 1;
                            let now = Instant::now();
                            restart_timestamps.retain(|t| now.duration_since(*t) < watchdog_config.restart_window);
                            restart_timestamps.push(now);
                        }
                    }
                }
            }

            shared_status.write().stopped();
            remove_core_runtime_record().await;
            if recovery_exhausted {
                set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                if let Err(error) = proxy.finish().await {
                    error!("Failed to clear exhausted core's proxy; retaining its recovery receipt: {error:#}");
                }
            }
            Ok(())
        });

        self.watchdog_shutdown = Some(shutdown_tx);
        self.watchdog_handle = Some(handle);
    }

    async fn stop_watchdog(&mut self, kill_by: Option<Instant>) -> Result<()> {
        if let Some(shutdown_tx) = self.watchdog_shutdown.take() {
            let _ = shutdown_tx.send(kill_by);
        }

        if let Some(task) = self.watchdog_handle.as_mut() {
            let result = task.await;
            self.watchdog_handle.take();
            result.context("watchdog task failed to join")??;
            info!("Watchdog stopped");
        }

        Ok(())
    }

    async fn after_stop(&mut self, core_ipc_path: Option<String>) {
        self.execution.take();
        #[cfg(unix)]
        if let Some(core_ipc_path) = core_ipc_path
            && let Err(error) = cleanup_owned_core_socket(std::path::Path::new(&core_ipc_path)).await
        {
            warn!("Failed to clean up core socket: {error:#}");
        }
        #[cfg(not(unix))]
        {
            let _ = core_ipc_path;
        }
        LOG_RING.clear_logs();
    }
}

/// Remove only the service-prepared endpoint of an already reaped child.
/// The caller must still hold the owner lifecycle lock and authenticate its
/// tracked child; absence of the socket is not process reaping evidence.
#[cfg(unix)]
async fn cleanup_owned_core_socket(target: &std::path::Path) -> Result<()> {
    use std::io::ErrorKind::NotFound;
    use std::os::unix::fs::FileTypeExt as _;

    match tokio::fs::symlink_metadata(target).await {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.file_type().is_socket(),
                "refusing to unlink a non-socket core endpoint"
            );
        }
        Err(error) if error.kind() == NotFound => return Ok(()),
        Err(error) => return Err(error).context("failed to inspect the stopped core socket"),
    }
    match tokio::fs::remove_file(target).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == NotFound => Ok(()),
        Err(error) => Err(error).context("failed to unlink the stopped core socket"),
    }
}

#[cfg(target_os = "linux")]
fn scope_cancel_pipe(
    command: &mut Command,
    startup: StartupReadiness,
    qualified_held_core: bool,
) -> std::io::Result<(
    Option<tokio::net::unix::pipe::Receiver>,
    Option<tokio::net::unix::pipe::Sender>,
)> {
    if startup == StartupReadiness::RetainedBoot && qualified_held_core {
        let (reader, writer) = startup_progress::tun_cancel_candidate::attach(command)?;
        Ok((Some(reader), Some(writer)))
    } else {
        Ok((None, None))
    }
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn scoped_cancel_pipe_requires_retained_start_and_qualified_held_core() -> std::io::Result<()> {
    for (mode, qualified, attached) in [
        (StartupReadiness::Bounded, false, false),
        (StartupReadiness::Bounded, true, false),
        (StartupReadiness::RetainedBoot, false, false),
        (StartupReadiness::RetainedBoot, true, true),
    ] {
        let mut command = Command::new("never-spawn");
        let (reader, writer) = scope_cancel_pipe(&mut command, mode, qualified)?;
        assert_eq!(reader.is_some(), attached);
        assert_eq!(writer.is_some(), attached);
        assert_eq!(
            command.as_std().get_args().any(|arg| arg == "--startup-cancel-fd"),
            attached
        );
    }
    Ok(())
}

async fn run_with_logging(
    config: &crate::CoreConfig,
    args: &[String],
    owner: &OwnerIdentity,
    prepared: Option<HeldCore>,
    startup: StartupReadiness,
) -> Result<ChildGuard> {
    // Every spawn is checked here rather than at the IPC boundary alone: desired-state
    // restoration and watchdog restarts reach this point without passing through
    // `prepare_runtime`, and state written by an older build can name a path this build refuses.
    let prepared = match prepared {
        Some(held) => Some(held),
        None => held_core::prepare(config).await?,
    };
    // The pathname is not revisited for an attested launch: an atomic
    // replacement can remove the old name while its protected inode is held.
    let ordinary_binary = if prepared.is_none() {
        Some(crate::core::runtime_generation::validate_core_path(&config.core_path)?)
    } else {
        None
    };
    let mut command = if let Some(ordinary) = ordinary_binary.as_ref() {
        Command::new(ordinary.executable())
    } else {
        #[cfg(target_os = "linux")]
        {
            Command::from(
                prepared
                    .as_ref()
                    .context("verified core launch lost its executable")?
                    .command(),
            )
        }
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("verified core launch is not supported on this platform");
    };

    command.args(args);
    #[cfg(target_os = "linux")]
    let (progress_writer, progress_reader) = if startup == StartupReadiness::RetainedBoot {
        let (writer, reader) = startup_progress::attach(&mut command)?;
        (Some(writer), Some(reader))
    } else {
        (None, None)
    };
    // The approved ELF is still held; the package's independent protocol
    // qualification must match it before a cancel descriptor can cross exec.
    #[cfg(target_os = "linux")]
    let (cancel_reader, cancel_writer) = scope_cancel_pipe(
        &mut command,
        startup,
        prepared.as_ref().is_some_and(HeldCore::qualifies_scoped_tun_off),
    )?;
    #[cfg(not(target_os = "linux"))]
    let _ = startup;

    #[cfg(windows)]
    let child = {
        let OwnerIdentity::Windows { sid } = owner else {
            return Err(anyhow!("Windows core requires a Windows owner identity"));
        };
        command
            .kill_on_drop(true)
            .env("LISTEN_NAMEDPIPE_SDDL", windows_owner_pipe_sddl(sid))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?
    };

    #[cfg(unix)]
    let child = unsafe {
        let _ = owner;
        command
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .pre_exec(|| {
                platform_lib::umask(0o007);
                Ok(())
            })
            .spawn()?
    };

    #[cfg(target_os = "linux")]
    drop((progress_writer, cancel_reader));
    let mut child_guard = ChildGuard {
        child: Some(child),
        readers: Vec::new(),
        #[cfg(target_os = "linux")]
        startup_progress: progress_reader.map(startup_progress::TrackedProgress::new),
        #[cfg(target_os = "linux")]
        scoped_tun_cancel: cancel_writer,
    };
    #[cfg(target_os = "linux")]
    if let Some(held) = prepared.as_ref() {
        let confirmed = child_guard
            .id()
            .context("spawned verified core did not expose a PID")
            .and_then(|pid| held.confirm_pid(pid).context("verify the spawned core executable"));
        if let Err(error) = confirmed {
            child_guard
                .terminate(Duration::ZERO)
                .await
                .context("failed to stop a child with unverified executable identity")?;
            return Err(error);
        }
    }
    drop(prepared); // keep the chosen FD alive through the exec and PID inode checks

    let (Some(stdout), Some(stderr)) = (
        child_guard.inner().and_then(|c| c.stdout.take()),
        child_guard.inner().and_then(|c| c.stderr.take()),
    ) else {
        return Err(anyhow!("Failed to capture child output"));
    };

    child_guard.readers.push(spawn_line_reader(stdout, log::Level::Info));
    child_guard.readers.push(spawn_line_reader(stderr, log::Level::Error));

    Ok(child_guard)
}

fn spawn_line_reader<R>(reader: R, level: log::Level) -> JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let epoch = LOG_RING.reader_epoch();
    tokio::spawn(async move {
        read_core_lines(reader, |line| write_core_line(&epoch, level, line)).await;
    })
}

pub(super) async fn read_core_lines<R: tokio::io::AsyncRead + Unpin>(reader: R, mut emit: impl FnMut(String)) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::with_capacity(MAX_CORE_LINE_BYTES);
    let mut truncated = false;
    loop {
        let available = match reader.fill_buf().await {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!("Failed to read core output; retaining the bounded log tail: {error}");
                break;
            }
        };
        if available.is_empty() {
            if !line.is_empty() || truncated {
                emit(bounded_core_line(&line, truncated));
            }
            break;
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let length = newline.map_or(available.len(), |index| index + 1);
        let content = if newline.is_some() { length - 1 } else { length };
        let retained = content.min(MAX_CORE_LINE_BYTES - line.len());
        line.extend_from_slice(&available[..retained]);
        truncated |= retained < content;
        reader.consume(length);
        if newline.is_some() {
            emit(bounded_core_line(&line, truncated));
            line.clear();
            truncated = false;
        }
    }
}

fn bounded_core_line(bytes: &[u8], truncated: bool) -> String {
    const MARKER: &str = " [truncated]";
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let mut line = String::from_utf8_lossy(bytes).into_owned();
    let limit = MAX_CORE_LINE_BYTES - if truncated { MARKER.len() } else { 0 };
    let mut end = line.len().min(limit);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line.truncate(end);
    if truncated {
        line.push_str(MARKER);
    }
    line
}

fn prepare_core_ipc_socket(core_ipc_path: &str, owner: &OwnerIdentity) -> Result<()> {
    crate::core::runtime_generation::prepare_owner_ipc_directory(owner)
        .map_err(|error| anyhow!("failed to prepare owner IPC directory: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;

        let OwnerIdentity::Unix { uid, .. } = owner else {
            anyhow::bail!("Unix core IPC path received a non-Unix owner");
        };
        let target = std::path::Path::new(core_ipc_path);
        let directory = target.parent().context("core IPC path has no parent directory")?;
        let directory_c = std::ffi::CString::new(directory.as_os_str().as_bytes())
            .map_err(|_| anyhow::anyhow!("core IPC directory contains NUL"))?;
        let fd = unsafe {
            platform_lib::open(
                directory_c.as_ptr(),
                platform_lib::O_RDONLY | platform_lib::O_DIRECTORY | platform_lib::O_NOFOLLOW | platform_lib::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("failed to open core IPC directory {directory:?}"));
        }

        let result = (|| -> Result<()> {
            let mut stat = unsafe { std::mem::zeroed::<platform_lib::stat>() };
            if unsafe { platform_lib::fstat(fd, &mut stat) } != 0 {
                return Err(std::io::Error::last_os_error()).context("failed to inspect core IPC directory");
            }
            let effective_uid = unsafe { platform_lib::geteuid() };
            if stat.st_mode & platform_lib::S_IFMT != platform_lib::S_IFDIR
                || (stat.st_uid != 0 && stat.st_uid != *uid && stat.st_uid != effective_uid)
            {
                anyhow::bail!("core IPC directory has an unexpected owner or file type");
            }
            if unsafe { platform_lib::fchmod(fd, 0o700 as platform_lib::mode_t) } != 0 {
                return Err(std::io::Error::last_os_error()).context("failed to make core IPC directory private");
            }
            if effective_uid == 0 && unsafe { platform_lib::fchown(fd, 0, 0) } != 0 {
                return Err(std::io::Error::last_os_error()).context("failed to take ownership of core IPC directory");
            }

            let file_name = target.file_name().context("core IPC path has no file name")?;
            let file_name_c = std::ffi::CString::new(file_name.as_bytes())
                .map_err(|_| anyhow::anyhow!("core IPC file name contains NUL"))?;
            if unsafe { platform_lib::unlinkat(fd, file_name_c.as_ptr(), 0) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(error).context("failed to clear stale core IPC entry");
                }
            }
            Ok(())
        })();
        unsafe { platform_lib::close(fd) };
        result
    }

    #[cfg(windows)]
    {
        let _ = (core_ipc_path, owner);
        Ok(())
    }
}

#[cfg(unix)]
fn grant_core_ipc_directory_to_owner(target: &std::path::Path, uid: u32, gid: u32) -> Result<()> {
    use std::os::unix::ffi::OsStrExt as _;

    let directory = target.parent().context("core IPC path has no parent directory")?;
    let directory_c = std::ffi::CString::new(directory.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("core IPC directory contains NUL"))?;
    let fd = unsafe {
        platform_lib::open(
            directory_c.as_ptr(),
            platform_lib::O_RDONLY | platform_lib::O_DIRECTORY | platform_lib::O_NOFOLLOW | platform_lib::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("failed to reopen core IPC directory");
    }
    let result = if unsafe { platform_lib::geteuid() } == 0 && unsafe { platform_lib::fchown(fd, uid, gid) } != 0 {
        Err(std::io::Error::last_os_error()).context("failed to grant core IPC directory to owner")
    } else if unsafe { platform_lib::fchmod(fd, 0o700 as platform_lib::mode_t) } != 0 {
        Err(std::io::Error::last_os_error()).context("failed to secure granted core IPC directory")
    } else {
        Ok(())
    };
    unsafe { platform_lib::close(fd) };
    result
}

async fn secure_core_ipc_socket(
    core_ipc_path: String,
    owner: OwnerIdentity,
    expected_pid: Option<u32>,
    deadline: Option<tokio::time::Instant>,
) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::FileTypeExt as _;

        let _ = expected_pid;
        let OwnerIdentity::Unix { uid, gid } = owner else {
            anyhow::bail!("Unix core IPC path received a non-Unix owner");
        };
        let target = std::path::PathBuf::from(core_ipc_path);
        let mut found = false;
        loop {
            match tokio::fs::symlink_metadata(&target).await {
                Ok(metadata) if metadata.file_type().is_socket() => {
                    found = true;
                    break;
                }
                Ok(_) => {
                    anyhow::bail!("core IPC path {target:?} is not a socket");
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
                        break;
                    }
                    tokio::time::sleep(CORE_IPC_POLL_INTERVAL).await;
                }
                Err(error) => {
                    return Err(error.into());
                }
            }
        }
        if !found {
            anyhow::bail!("core IPC socket did not appear at {target:?} within {CORE_IPC_READY_TIMEOUT:?}");
        }
        let path = std::ffi::CString::new(target.as_os_str().as_bytes())
            .map_err(|_| anyhow::anyhow!("core IPC socket path contains NUL"))?;
        let chown_ok =
            unsafe { platform_lib::geteuid() } != 0 || unsafe { platform_lib::lchown(path.as_ptr(), uid, gid) } == 0;
        let chmod_ok = unsafe {
            platform_lib::fchmodat(
                platform_lib::AT_FDCWD,
                path.as_ptr(),
                0o600 as platform_lib::mode_t,
                platform_lib::AT_SYMLINK_NOFOLLOW,
            )
        } == 0;
        let os_error = (!chown_ok || !chmod_ok).then(std::io::Error::last_os_error);
        if !chown_ok || !chmod_ok {
            return Err(os_error.unwrap_or_else(std::io::Error::last_os_error).into());
        }
        grant_core_ipc_directory_to_owner(&target, uid, gid)?;
        info!("Secured core IPC socket {:?} for uid {}", target, uid);
        Ok(())
    }

    #[cfg(windows)]
    {
        let _ = deadline;
        use std::os::windows::ffi::OsStrExt as _;
        use std::os::windows::io::FromRawHandle as _;
        use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, LocalFree};
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_KERNEL_OBJECT, SetSecurityInfo,
        };
        use windows_sys::Win32::Security::{
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
        };
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;

        let OwnerIdentity::Windows { sid } = owner else {
            anyhow::bail!("Windows core IPC path received a non-Windows owner");
        };
        let mut pipe: Vec<u16> = std::ffi::OsStr::new(&core_ipc_path).encode_wide().collect();
        pipe.push(0);
        let deadline = tokio::time::Instant::now() + CORE_IPC_READY_TIMEOUT;
        let handle_value = loop {
            let handle_value = unsafe {
                CreateFileW(
                    pipe.as_ptr(),
                    READ_CONTROL | WRITE_DAC,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                )
            } as isize;
            if handle_value != INVALID_HANDLE_VALUE as isize {
                break handle_value;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("core IPC pipe did not become ready within {CORE_IPC_READY_TIMEOUT:?}"));
            }
            tokio::time::sleep(CORE_IPC_POLL_INTERVAL).await;
        };
        let handle = handle_value as *mut std::ffi::c_void;
        let _pipe = unsafe { std::fs::File::from_raw_handle(handle) };
        let mut server_pid = 0u32;
        if unsafe { GetNamedPipeServerProcessId(handle_value as _, &mut server_pid) } == 0 {
            return Err(std::io::Error::last_os_error()).context("failed to identify core IPC pipe server");
        }
        if Some(server_pid) != expected_pid {
            anyhow::bail!("core IPC pipe server PID {server_pid} did not match spawned core PID {expected_pid:?}");
        }

        let sddl = windows_owner_pipe_sddl(&sid);
        let mut wide: Vec<u16> = sddl.encode_utf16().collect();
        wide.push(0);
        let mut descriptor = std::ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        } == 0
            || descriptor.is_null()
        {
            return Err(std::io::Error::last_os_error().into());
        }
        struct LocalDescriptor(*mut std::ffi::c_void);
        impl Drop for LocalDescriptor {
            fn drop(&mut self) {
                unsafe { LocalFree(self.0) };
            }
        }
        let descriptor_guard = LocalDescriptor(descriptor);
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl = std::ptr::null_mut();
        if unsafe { GetSecurityDescriptorDacl(descriptor_guard.0, &mut present, &mut dacl, &mut defaulted) } == 0
            || present == 0
            || dacl.is_null()
        {
            anyhow::bail!("failed to read owner core IPC DACL");
        }
        let status = unsafe {
            SetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        };
        if status != 0 {
            anyhow::bail!("failed to secure core IPC pipe: Windows error {status}");
        }
        info!("Secured core IPC pipe for owner SID");
        Ok(())
    }
}

#[cfg(any(windows, test))]
fn windows_owner_pipe_sddl(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)(A;;GA;;;BA)")
}

pub static CORE_MANAGER: Lazy<Arc<Mutex<CoreManager>>> = Lazy::new(|| Arc::new(Mutex::new(CoreManager::new())));

#[cfg(all(test, unix))]
mod tests {
    #[cfg(target_os = "linux")]
    #[cfg(unix)]
    #[tokio::test]
    async fn core_socket_cleanup_refuses_a_replacement_and_handles_absence() -> anyhow::Result<()> {
        let directory = std::env::temp_dir().join(format!("mvr-socket-cleanup-{}", std::process::id()));
        std::fs::create_dir(&directory)?;
        let target = directory.join("owned.sock");
        super::cleanup_owned_core_socket(&target).await?;
        let listener = std::os::unix::net::UnixListener::bind(&target)?;
        drop(listener);
        super::cleanup_owned_core_socket(&target).await?;
        assert!(!target.exists());

        let unrelated = directory.join("unrelated");
        std::fs::write(&unrelated, b"keep")?;
        std::os::unix::fs::symlink(&unrelated, &target)?;
        assert!(super::cleanup_owned_core_socket(&target).await.is_err());
        assert_eq!(std::fs::read(&target)?, b"keep");
        std::fs::remove_file(&target)?;
        std::fs::write(&target, b"keep too")?;
        assert!(super::cleanup_owned_core_socket(&target).await.is_err());
        assert_eq!(std::fs::read(&target)?, b"keep too");
        std::fs::remove_file(&target)?;
        std::fs::remove_file(&unrelated)?;
        std::fs::remove_dir(&directory)?;
        Ok(())
    }

    #[tokio::test]
    async fn boot_cancel_wins_over_ready_ipc_and_blocks_late_publication() {
        use super::{await_core_start_readiness, check_boot_start_allowed};
        use std::future::{pending, ready};
        use tokio::sync::watch;

        let (cancel, mut signal) = watch::channel(false);
        assert!(
            await_core_start_readiness(ready(Ok(())), Some(&mut signal))
                .await
                .is_ok()
        );
        assert!(check_boot_start_allowed(Some(&signal)).is_ok());

        let (waiting, ()) = tokio::join!(await_core_start_readiness(pending(), Some(&mut signal)), async {
            cancel.send_replace(true);
        },);
        assert!(waiting.is_err());
        assert!(
            await_core_start_readiness(ready(Ok(())), Some(&mut signal))
                .await
                .is_err()
        );
        assert!(check_boot_start_allowed(Some(&signal)).is_err());
        assert!(await_core_start_readiness(ready(Ok(())), None).await.is_ok());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn failed_start_grants_the_owned_linux_child_term_before_escalation() -> anyhow::Result<()> {
        use super::{ChildGuard, Command};
        use std::{process::Stdio, time::Duration};
        use tokio::io::{AsyncBufReadExt as _, BufReader};

        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                r#"trap 'printf "%s\n" term-cleanup; exit 0' TERM
printf "%s\n" ready
while read -r input; do :; done"#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let _stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("fixture stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("fixture stdout"))?;
        let mut lines = BufReader::new(stdout).lines();
        let mut guard = ChildGuard {
            child: Some(child),
            readers: Vec::new(),
            #[cfg(target_os = "linux")]
            startup_progress: None,
            #[cfg(target_os = "linux")]
            scoped_tun_cancel: None,
        };

        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                .await??
                .as_deref(),
            Some("ready")
        );
        guard.terminate_failed_start().await?;
        assert_eq!(lines.next_line().await?.as_deref(), Some("term-cleanup"));
        assert!(guard.id().is_none());
        Ok(())
    }

    #[test]
    fn proxy_cleanup_fixture_child() {
        if std::env::var_os("CVS_PROXY_CLEANUP_FIXTURE_CHILD").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    #[cfg(feature = "test")]
    #[tokio::test]
    #[serial_test::serial]
    async fn proxy_cleanup_failure_still_joins_and_reaps_the_owned_core() -> anyhow::Result<()> {
        assert_native_watchdog_stop(super::StartupReadiness::Bounded).await
    }

    #[cfg(all(target_os = "linux", feature = "test"))]
    #[tokio::test]
    #[serial_test::serial]
    async fn stop_reaps_the_retained_offline_child_without_waiting_for_ipc() -> anyhow::Result<()> {
        assert_native_watchdog_stop(super::StartupReadiness::RetainedBoot).await
    }

    #[cfg(feature = "test")]
    async fn assert_native_watchdog_stop(startup: super::StartupReadiness) -> anyhow::Result<()> {
        use super::*;
        let child = Command::new(std::env::current_exe()?)
            .args(["--exact", "core::manager::tests::proxy_cleanup_fixture_child"])
            .env("CVS_PROXY_CLEANUP_FIXTURE_CHILD", "1")
            .kill_on_drop(true)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let pid = child.id().unwrap();
        #[cfg(target_os = "linux")]
        let (mut progress_writer, progress_receiver) = tokio::net::unix::pipe::pipe()?;
        #[cfg(target_os = "linux")]
        if startup == StartupReadiness::RetainedBoot {
            use tokio::io::AsyncWriteExt as _;
            progress_writer.write_all(b"waiting\n").await?;
        }
        let guard = ChildGuard {
            child: Some(child),
            readers: Vec::new(),
            #[cfg(target_os = "linux")]
            startup_progress: (startup == StartupReadiness::RetainedBoot)
                .then(|| startup_progress::TrackedProgress::new(progress_receiver)),
            scoped_tun_cancel: None,
        };
        let directory = std::env::temp_dir().join(format!("proxy-core-stop-{}", std::process::id()));
        let config = ClashConfig {
            core_config: crate::CoreConfig {
                expected_core_sha256: None,
                core_path: String::new(),
                core_ipc_path: directory.join("core.sock").to_string_lossy().into_owned(),
                config_path: String::new(),
                config_dir: directory.to_string_lossy().into_owned(),
            },
            log_config: crate::WriterConfig {
                directory: directory.to_string_lossy().into_owned(),
                max_log_size: 1024,
                max_log_files: 1,
            },
        };
        let mut manager = CoreManager::new();
        {
            let mut status = manager.status.write();
            status.started(Some(pid));
            status.pending_boot_ipc = startup == StartupReadiness::RetainedBoot;
        }
        manager.running_config = Some(config.clone());
        assert_eq!(
            manager.running_core_config().is_none(),
            startup == StartupReadiness::RetainedBoot
        );
        let reservation = Arc::new(crate::execution::CoreExecutionGuard::acquire()?);
        manager.start_watchdog(
            guard,
            config,
            OwnerIdentity::Unix {
                uid: unsafe { platform_lib::geteuid() },
                gid: unsafe { platform_lib::getegid() },
            },
            reservation,
            startup,
        );
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            manager.stop_after_proxy_cleanup(Err(anyhow!("fixture native proxy clear failed")), None),
        )
        .await?
        .unwrap_err();
        assert!(format!("{error:#}").contains("fixture native proxy clear failed"));
        assert!(process_identity(pid)?.is_none());
        assert!(manager.watchdog_handle.is_none());
        assert!(manager.status.read().core_pid.is_none());
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "test"))]
    #[tokio::test]
    #[serial_test::serial]
    async fn retained_watchdog_refuses_a_stale_request_then_reaps_the_held_child() -> anyhow::Result<()> {
        use super::{retained_stop::*, *};
        use tokio::io::AsyncWriteExt as _;
        let child = Command::new(std::env::current_exe()?)
            .args(["--exact", "core::manager::tests::proxy_cleanup_fixture_child"])
            .env("CVS_PROXY_CLEANUP_FIXTURE_CHILD", "1")
            .kill_on_drop(true)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let pid = child.id().context("fixture child PID")?;
        let identity = process_identity(pid)?.context("fixture child identity")?;
        let (mut progress_writer, progress_receiver) = tokio::net::unix::pipe::pipe()?;
        progress_writer.write_all(b"waiting\n").await?;
        let guard = ChildGuard {
            child: Some(child),
            readers: Vec::new(),
            startup_progress: Some(startup_progress::TrackedProgress::new(progress_receiver)),
            scoped_tun_cancel: None,
        };
        let launch = |desired_generation| LaunchIdentity {
            owner_key: "isolated-fixture".into(),
            owner_generation: 5,
            desired_generation,
        };
        let mut manager = CoreManager::new();
        manager.next_boot_launch = Some(launch(7));
        {
            let mut status = manager.status.write();
            status.started(Some(pid));
            status.pending_boot_ipc = true;
        }
        let reservation = Arc::new(crate::execution::CoreExecutionGuard::acquire()?);
        manager.start_watchdog(
            guard,
            ClashConfig::default(),
            OwnerIdentity::Unix {
                uid: unsafe { platform_lib::geteuid() },
                gid: unsafe { platform_lib::getegid() },
            },
            reservation,
            StartupReadiness::RetainedBoot,
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let stale = ExpectedChild {
            launch: launch(6),
            pid,
            process: identity.clone(),
        };
        assert_eq!(
            manager.reap_retained_for_intent(stale, deadline).await,
            Err(ReapError::StaleLaunch)
        );
        let replaced = ExpectedChild {
            launch: launch(7),
            pid,
            process: crate::core::process::ProcessIdentity {
                started_at: identity.started_at + 1,
                ..identity.clone()
            },
        };
        assert_eq!(
            manager.reap_retained_for_intent(replaced, deadline).await,
            Err(ReapError::StaleChild)
        );
        assert_eq!(process_identity(pid)?, Some(identity.clone()));
        let expected = ExpectedChild {
            launch: launch(7),
            pid,
            process: identity,
        };
        assert_eq!(
            manager.reap_retained_for_intent(expected, deadline).await,
            Ok(ScopedReap::Reaped)
        );
        manager.stop_watchdog(None).await?;
        assert!(process_identity(pid)?.is_none());
        assert!(manager.status.read().core_pid.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn core_output_bounds_long_lines_and_continues_after_invalid_utf8() {
        let mut input = vec![b'x'; super::MAX_CORE_LINE_BYTES * 32];
        input.extend_from_slice(b"\ninvalid-\xff\xfe\nvalid\nunterminated");
        let mut lines = Vec::new();
        super::read_core_lines(input.as_slice(), |line| lines.push(line)).await;
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].len(), super::MAX_CORE_LINE_BYTES);
        assert!(lines[0].ends_with(" [truncated]"));
        assert!(lines[1].contains('\u{fffd}'));
        assert_eq!(lines[2], "valid");
        assert_eq!(lines[3], "unterminated");
        let input = vec![b'x'; super::MAX_CORE_LINE_BYTES * 32];
        let mut tail = Vec::new();
        super::read_core_lines(input.as_slice(), |line| tail.push(line)).await;
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].len(), super::MAX_CORE_LINE_BYTES);
    }
    use super::{prepare_core_ipc_socket, secure_core_ipc_socket};
    use crate::OwnerIdentity;
    use serial_test::serial;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Duration;

    #[tokio::test]
    #[serial]
    async fn owner_core_socket_is_private() -> anyhow::Result<()> {
        let directory = std::env::temp_dir().join(format!("cvs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir(&directory)?;
        let path = directory.join("verge-meow.sock");
        let listener = tokio::net::UnixListener::bind(&path)?;
        let owner = OwnerIdentity::Unix {
            uid: unsafe { platform_lib::geteuid() },
            gid: unsafe { platform_lib::getegid() },
        };

        prepare_core_ipc_socket(&path.to_string_lossy(), &owner)?;
        drop(listener);
        let listener = tokio::net::UnixListener::bind(&path)?;
        secure_core_ipc_socket(
            path.to_string_lossy().into_owned(),
            owner,
            None,
            super::StartupReadiness::Bounded.ipc_deadline(),
        )
        .await?;

        let mut mode = 0;
        for _ in 0..40 {
            mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
            if mode == 0o600 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(mode, 0o600);
        drop(listener);
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }
}

#[cfg(test)]
mod windows_pipe_tests {
    use super::windows_owner_pipe_sddl;

    #[test]
    fn windows_owner_pipe_dacl_excludes_everyone_and_authenticated_users() {
        let sddl = windows_owner_pipe_sddl("S-1-5-21-1-2-3-1001");

        assert!(sddl.contains(";;;S-1-5-21-1-2-3-1001)"));
        assert!(sddl.contains(";;;SY)"));
        assert!(sddl.contains(";;;BA)"));
        assert!(!sddl.contains(";;;WD)"));
        assert!(!sddl.contains(";;;AU)"));
    }
}

#[cfg(target_os = "linux")]
pub(super) mod retained_stop;
