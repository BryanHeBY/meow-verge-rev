//! Linux boot recovery for the packaged Meow core. The management daemon is
//! available while the child has not yet obtained a physical outbound route.
use super::desired::{ActiveOwnerState, ensure_owner_read_fence, load_active_owner, load_owner_desired_state};
use super::manager::{CORE_MANAGER, InitialCoreExit};
use super::runtime_generation::validate_core_path;
use super::state::set_core_lifecycle_state;
use crate::{ClashConfig, ServiceLifecycleState, linux_package, management::sha256_file};
use anyhow::{Context as _, Result, ensure};
use parking_lot::Mutex;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::watch;
use tracing::warn;

const EXIT_NO_PHYSICAL_EGRESS: i32 = 75;
const ROUTE_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct BootRestore {
    active: ActiveOwnerState,
    generation: u64,
    config: ClashConfig,
    cancelled: watch::Sender<bool>,
    settled: watch::Sender<bool>,
}

static PENDING: Mutex<Option<Arc<BootRestore>>> = Mutex::new(None);

pub(super) async fn arm() -> Result<Option<Arc<BootRestore>>> {
    let Some(active) = load_active_owner().await? else {
        return Ok(None);
    };
    let state = load_owner_desired_state(&active.owner_key).await?;
    if !state.core_should_be_running {
        return Ok(None);
    }
    let Some(mut config) = state.last_clash_config else {
        return Ok(None);
    };
    if let Some(writer) = state.last_writer_config {
        config.log_config = writer;
    }
    let pending = Arc::new(BootRestore {
        active,
        generation: state.generation,
        config,
        cancelled: watch::channel(false).0,
        settled: watch::channel(false).0,
    });
    *PENDING.lock() = Some(pending.clone());
    set_core_lifecycle_state(ServiceLifecycleState::RecoveringCore);
    Ok(Some(pending))
}

fn same_owner(left: &ActiveOwnerState, right: &ActiveOwnerState) -> bool {
    left.owner_key == right.owner_key
        && left.generation == right.generation
        && left.session_token_hash == right.session_token_hash
}

pub(super) fn is_pending(owner: &ActiveOwnerState) -> bool {
    PENDING
        .lock()
        .as_ref()
        .is_some_and(|pending| same_owner(owner, &pending.active))
}

pub(super) fn cancel(expected: Option<&ActiveOwnerState>) {
    let pending = PENDING.lock();
    if let Some(pending) = pending.as_ref()
        && expected.is_none_or(|owner| same_owner(owner, &pending.active))
    {
        pending.cancelled.send_replace(true);
    }
}

/// Captures only the formerly authorized owner and exact desired generation.
/// Its completion covers launch admission, not whether a retained child was reaped.
#[cfg_attr(not(test), expect(dead_code, reason = "the staged OFF command will use the ticket"))]
pub(super) fn cancel_launch_for_intent(
    owner: &ActiveOwnerState,
    desired_generation: u64,
) -> Option<watch::Receiver<bool>> {
    let pending = PENDING.lock();
    let launch = pending.as_ref()?;
    if !same_owner(owner, &launch.active) || desired_generation != launch.generation {
        return None;
    }
    let completion = launch.settled.subscribe();
    launch.cancelled.send_replace(true);
    Some(completion)
}

/// Await outside the owner lifecycle lock: a cancelling boot task can already
/// be queued for that lock and needs to recheck the fence before it finishes.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the staged OFF command will await the ticket")
)]
pub(super) async fn await_cancelled_launch(
    mut completion: watch::Receiver<bool>,
    deadline: tokio::time::Instant,
) -> Result<()> {
    tokio::time::timeout_at(deadline, completion.wait_for(|settled| *settled))
        .await
        .context("timed out waiting for the boot launch to settle")?
        .context("boot launch ended before reporting settlement")?;
    Ok(())
}

impl BootRestore {
    async fn still_desired(&self) -> Result<bool> {
        if *self.cancelled.borrow() || ensure_owner_read_fence(Some(&self.active)).await.is_err() {
            return Ok(false);
        }
        let state = load_owner_desired_state(&self.active.owner_key).await?;
        Ok(desired_generation_is_current(
            state.core_should_be_running,
            state.generation,
            self.generation,
        ))
    }

    pub(super) async fn run(self: Arc<Self>) {
        let result = self.recover().await;
        let mut pending = PENDING.lock();
        if pending.as_ref().is_some_and(|current| Arc::ptr_eq(current, &self)) {
            pending.take();
            if let Err(error) = result
                && !*self.cancelled.borrow()
            {
                set_core_lifecycle_state(ServiceLifecycleState::Fatal);
                warn!("Boot core restore failed: {error:#}");
            }
        }
        // PENDING must not go from matching to absent until the same launch
        // can no longer start or publish. This send also wakes existing tickets.
        self.settled.send_replace(true);
    }

    async fn recover(&self) -> Result<()> {
        let mut cancelled = self.cancelled.subscribe();
        let mut wait_for_route = false;
        // The initial child is unconditional; it did not consume a route hint.
        let mut attempted = unconsumed_route_hint();
        loop {
            if !self.still_desired().await? {
                return Ok(());
            }
            if wait_for_route {
                tokio::select! {
                    _ = cancelled.wait_for(|cancelled| *cancelled) => return Ok(()),
                    _ = tokio::time::sleep(ROUTE_SAMPLE_INTERVAL) => {}
                }
                // This is only a wake-up hint. The real core must successfully
                // bind physical egress itself before it may expose its IPC.
                if !admit_route_change(&mut attempted, sample_routes().await?) {
                    continue;
                }
            }
            let _lifecycle = super::server::OWNER_LIFECYCLE_LOCK.lock().await;
            if !self.still_desired().await? {
                return Ok(());
            }
            let core_path = self.config.core_config.core_path.clone();
            let digest = tokio::task::spawn_blocking(move || verify_packaged_core(&core_path)).await?;
            if !self.still_desired().await? {
                return Ok(());
            }
            let mut config = self.config.clone();
            // The saved digest records the previous verified Start, not a user
            // version pin. A trusted package upgrade can replace it for this
            // boot only; start_boot_core still opens and verifies the held inode.
            refresh_boot_digest(&mut config.core_config.expected_core_sha256, digest)?;
            let mut manager = CORE_MANAGER.lock().await;
            let result = manager
                .start_boot_core(config, &self.active, self.generation, &mut cancelled)
                .await;
            drop(manager);
            match result {
                Ok(()) => return Ok(()),
                Err(_) if *cancelled.borrow() => return Ok(()),
                Err(error) if retryable_initial_exit(&error) => {
                    set_core_lifecycle_state(ServiceLifecycleState::RecoveringCore);
                    wait_for_route = true;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

fn desired_generation_is_current(should_run: bool, current: u64, expected: u64) -> bool {
    should_run && current == expected
}

fn refresh_boot_digest(expected: &mut Option<String>, verified_package: Result<String>) -> Result<()> {
    *expected = Some(verified_package?);
    Ok(())
}

fn verify_packaged_core(core_path: &str) -> Result<String> {
    ensure!(
        linux_package::binaries_are_trusted(),
        "boot core restore requires the trusted packaged Meow installation"
    );
    let approved = validate_core_path(linux_package::CORE)?;
    ensure!(
        supported_persisted_path(core_path, approved.executable()),
        "the restored core is not the packaged or canonical approved Meow executable"
    );
    matching_boot_digest(
        sha256_file(Path::new(linux_package::CORE)),
        sha256_file(approved.executable()),
    )
}

fn matching_boot_digest(packaged: Result<String>, approved: Result<String>) -> Result<String> {
    let packaged = packaged?;
    ensure!(
        packaged == approved?,
        "the approved Meow core does not match the packaged executable; repair before restoring"
    );
    Ok(packaged)
}

fn supported_persisted_path(path: &str, approved: &Path) -> bool {
    path == linux_package::CORE || approved.to_str() == Some(path)
}

fn retryable_initial_exit(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<InitialCoreExit>()
        .is_some_and(|exit| exit.0.code() == Some(EXIT_NO_PHYSICAL_EGRESS))
}

type RouteHint = Vec<(String, u32, u64)>;

fn unconsumed_route_hint() -> RouteHint {
    Vec::new()
}

async fn sample_routes() -> Result<RouteHint> {
    let table = tokio::fs::read_to_string("/proc/net/route")
        .await
        .context("read Linux routes while waiting for physical egress")?;
    Ok(default_route_hint(&table))
}

fn admit_route_change(attempted: &mut RouteHint, observed: RouteHint) -> bool {
    if *attempted == observed {
        return false;
    }
    let usable_hint = !observed.is_empty();
    *attempted = observed;
    usable_hint
}

fn default_route_hint(routes: &str) -> RouteHint {
    let mut rows: Vec<_> = routes
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.split_ascii_whitespace();
            let interface = parts.next()?;
            let destination = parts.next()?;
            let gateway = u32::from_str_radix(parts.next()?, 16).ok()?;
            let flags = u32::from_str_radix(parts.next()?, 16).ok()?;
            let metric = parts.nth(2)?.parse::<u64>().ok()?;
            let mask = parts.next()?;
            (destination == "00000000" && mask == "00000000" && flags & 1 != 0)
                .then(|| (interface.to_owned(), gateway, metric))
        })
        .collect();
    rows.sort_unstable();
    rows.dedup();
    rows
}

#[cfg(test)]
mod tests {
    use super::{
        InitialCoreExit, admit_route_change, default_route_hint, desired_generation_is_current, matching_boot_digest,
        refresh_boot_digest, retryable_initial_exit, supported_persisted_path, unconsumed_route_hint,
    };
    use std::path::Path;

    #[tokio::test]
    #[serial_test::serial]
    async fn cancelling_intent_cannot_touch_a_different_lease_or_generation() -> anyhow::Result<()> {
        let active = super::ActiveOwnerState {
            owner_key: "boot-intent-regression".into(),
            identity: crate::OwnerIdentity::Unix { uid: 10, gid: 20 },
            app_data_root: "/synthetic".into(),
            generation: 12,
            session_token_hash: "synthetic-fixture".into(),
            start_request_hash: None,
            start_proxy_outcome: None,
        };
        let launch = std::sync::Arc::new(super::BootRestore {
            active: active.clone(),
            generation: 7,
            config: crate::ClashConfig::default(),
            cancelled: tokio::sync::watch::channel(false).0,
            settled: tokio::sync::watch::channel(false).0,
        });
        {
            let mut pending = super::PENDING.lock();
            anyhow::ensure!(pending.is_none(), "unexpected concurrent boot fixture");
            *pending = Some(launch.clone());
        }
        let mut other = active.clone();
        other.generation += 1;
        let wrong_owner = super::cancel_launch_for_intent(&other, 7);
        let wrong_intent = super::cancel_launch_for_intent(&active, 8);
        let still_running = !*launch.cancelled.borrow();
        let ticket = super::cancel_launch_for_intent(&active, 7);
        // Restore the isolated global fixture before any assertion or await.
        super::PENDING.lock().take();
        assert!(wrong_owner.is_none());
        assert!(wrong_intent.is_none());
        assert!(still_running);
        assert!(*launch.cancelled.borrow());
        let ticket = ticket.expect("exact cancellation yields a settlement ticket");
        let soon = tokio::time::Instant::now();
        assert!(super::await_cancelled_launch(ticket.clone(), soon).await.is_err());
        // Delayed completion and receiver creation may race. The same ticket
        // identifies the old launch; a later request cannot satisfy it.
        launch.settled.send_replace(true);
        super::await_cancelled_launch(ticket, soon + std::time::Duration::from_secs(1)).await?;
        Ok(())
    }

    #[test]
    fn durable_new_intent_fences_preexisting_boot_attempt_even_when_enabled_again() {
        let boot_generation = 7;
        assert!(desired_generation_is_current(true, 7, boot_generation));
        // OFF then ON may leave the final requested state enabled, but the old
        // attempt must still not publish a child with the superseded config.
        assert!(!desired_generation_is_current(false, 8, boot_generation));
        assert!(!desired_generation_is_current(true, 9, boot_generation));
        assert!(desired_generation_is_current(true, 9, 9));
    }

    #[test]
    fn boot_refresh_adopts_only_the_matching_verified_package_identity() {
        let old = "a".repeat(64);
        let new = "b".repeat(64);
        for saved in [None, Some(old.clone()), Some(new.clone())] {
            let mut expected = saved;
            refresh_boot_digest(&mut expected, matching_boot_digest(Ok(new.clone()), Ok(new.clone()))).unwrap();
            assert_eq!(expected.as_deref(), Some(new.as_str()));
        }
        for rejected in [
            matching_boot_digest(Ok(new.clone()), Ok(old.clone())),
            matching_boot_digest(Err(anyhow::anyhow!("package missing")), Ok(new.clone())),
            matching_boot_digest(Ok(new), Err(anyhow::anyhow!("approved core missing"))),
        ] {
            let mut expected = Some(old.clone());
            assert!(refresh_boot_digest(&mut expected, rejected).is_err());
            assert_eq!(expected.as_deref(), Some(old.as_str()));
        }
    }

    #[test]
    fn stopped_or_new_generation_cannot_adopt_boot_package_identity() {
        assert!(desired_generation_is_current(true, 7, 7));
        assert!(!desired_generation_is_current(true, 8, 7));
        assert!(!desired_generation_is_current(false, 7, 7));
    }

    #[test]
    fn restores_canonical_approved_path_written_by_prepare_runtime() {
        let approved = Path::new("/var/lib/meow-verge-service/cores/verge-meow");
        assert!(supported_persisted_path(approved.to_str().unwrap(), approved));
        assert!(supported_persisted_path(crate::linux_package::CORE, approved));
        for other in [
            "/var/lib/meow-verge-service/cores/./verge-meow",
            "/var/lib/meow-verge-service/cores/verge-meow.staged",
            "/tmp/verge-meow",
        ] {
            assert!(!supported_persisted_path(other, approved));
        }
    }
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;

    #[test]
    fn only_a_real_startup_exit_75_qualifies_for_retry() {
        for (raw, expected) in [
            (75 << 8, true),
            (1 << 8, false),
            (2 << 8, false),
            (9, false),
            (0, false),
        ] {
            assert_eq!(
                retryable_initial_exit(&InitialCoreExit(ExitStatus::from_raw(raw)).into()),
                expected
            );
        }
        assert!(!retryable_initial_exit(&anyhow::anyhow!("pretend status=75")));
    }

    #[test]
    fn interface_or_split_route_alone_cannot_wake_boot_restore() {
        let header = "Iface Destination Gateway Flags RefCnt Use Metric Mask\n";
        for row in [
            "",
            "wlan0 00000000 01000000 0002 0 0 600 00000000",
            "wlan0 00000000 01000000 0003 0 0 600 00000080",
        ] {
            assert!(default_route_hint(&format!("{header}{row}")).is_empty());
        }
        assert_eq!(
            default_route_hint(&format!("{header}wlan0 00000000 01000000 0003 0 0 600 00000000")).len(),
            1
        );
    }

    #[test]
    fn route_seen_before_initial_launch_can_return_before_first_retry_sample() {
        let pre_launch_route = "Iface Destination Gateway Flags RefCnt Use Metric Mask\n\
            wlan0 00000000 01000000 0003 0 0 600 00000000";
        let returned = default_route_hint(pre_launch_route);
        assert!(!returned.is_empty());
        // The unconditional child saw no default and exited 75. A returns
        // before our first post-exit scan, with exactly the same fields.
        let mut attempted = unconsumed_route_hint();
        assert!(admit_route_change(&mut attempted, returned.clone()));
        assert!(!admit_route_change(&mut attempted, returned));
    }

    #[test]
    fn unchanged_route_generation_does_not_relaunch() {
        let header = "Iface Destination Gateway Flags RefCnt Use Metric Mask\n";
        let wlan = "wlan0 00000000 01000000 0003 0 0 600 00000000";
        let ethernet = "eth0 00000000 02000000 0003 0 0 30 00000000";
        let initial = default_route_hint(&format!("{header}{wlan}\n{ethernet}"));
        let reordered_with_counters =
            default_route_hint(&format!("{header}{ethernet}\n{}", wlan.replace(" 0 0 ", " 8 987 ")));
        let mut attempted = initial.clone();
        assert!(!admit_route_change(&mut attempted, reordered_with_counters));
        assert!(!admit_route_change(&mut attempted, Vec::new()));
        assert!(admit_route_change(&mut attempted, initial.clone()));
        assert!(!admit_route_change(&mut attempted, initial));
        let changed = default_route_hint(&format!("{header}{wlan}"));
        assert!(admit_route_change(&mut attempted, changed));
    }
}
