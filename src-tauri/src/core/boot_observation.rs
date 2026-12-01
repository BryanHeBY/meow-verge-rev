//! Observing a service-owned cold boot does not confer its session token.
#[cfg(any(target_os = "linux", test))]
use clash_verge_service_ipc::{ServiceLifecycleState, ServiceStatusSnapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "The desktop wire contract includes Linux-only boot phases")
)]
pub enum BootCorePhase {
    Recovering,
    RecoveredUnmanaged,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BootCoreObservation {
    pub(super) generation: u64,
    pub(super) desired_generation: u64,
    pub(super) phase: BootCorePhase,
    pub(super) tun_verified: bool,
    pub(super) scoped_off_offer: Option<[u8; 64]>,
}

#[cfg(any(target_os = "linux", test))]
impl BootCoreObservation {
    pub(super) const fn same_lease(self, other: Self) -> bool {
        self.generation == other.generation && self.desired_generation == other.desired_generation
    }
}

#[cfg(any(target_os = "linux", test))]
fn classify_boot(status: &ServiceStatusSnapshot) -> Option<BootCoreObservation> {
    if !status.is_active || !status.desired_core_should_be_running {
        return None;
    }
    let generation = status.active_generation?;
    let phase = match status.service_state {
        ServiceLifecycleState::Starting
        | ServiceLifecycleState::RecoveringCore
        | ServiceLifecycleState::RecoveringIpc => BootCorePhase::Recovering,
        ServiceLifecycleState::Running if status.core_pid.is_some() => BootCorePhase::RecoveredUnmanaged,
        ServiceLifecycleState::Running | ServiceLifecycleState::Fatal => BootCorePhase::Unavailable,
    };
    Some(BootCoreObservation {
        generation,
        desired_generation: status.desired_generation,
        phase,
        tun_verified: false,
        scoped_off_offer: None,
    })
}

#[cfg(target_os = "linux")]
async fn read_owned_status() -> anyhow::Result<ServiceStatusSnapshot> {
    let credentials = super::owner_identity::current_owner_credentials()?;
    let response = tokio::time::timeout(
        std::time::Duration::from_millis(900),
        clash_verge_service_ipc::get_status(&credentials),
    )
    .await??;
    anyhow::ensure!(response.code == 0, "service owner status unavailable");
    response
        .data
        .ok_or_else(|| anyhow::anyhow!("service did not return owner status"))
}

#[cfg(target_os = "linux")]
async fn saved_scoped_off_session(
    status: &ServiceStatusSnapshot,
) -> anyhow::Result<(
    clash_verge_service_ipc::OwnerCredentials,
    clash_verge_service_ipc::OwnerSessionProof,
)> {
    anyhow::ensure!(
        status.scoped_offline_tun_offer.is_some(),
        "No qualified pending TUN offer; retry after the controller is ready"
    );
    let credentials = super::owner_identity::current_owner_credentials()?;
    let for_load = credentials.clone();
    let saved = tokio::task::spawn_blocking(move || clash_verge_service_ipc::load_linux_session_proof(&for_load))
        .await??
        .ok_or_else(|| anyhow::anyhow!("The retained service session could not be authenticated"))?;
    anyhow::ensure!(
        Some(saved.proof().generation) == status.active_generation,
        "The retained service session changed"
    );
    Ok((credentials, saved.proof().clone()))
}

#[cfg(any(target_os = "linux", test))]
fn require_clicked_offer(status: &ServiceStatusSnapshot, expected: &str) -> anyhow::Result<String> {
    let recovering = classify_boot(status).is_some_and(|state| state.phase == BootCorePhase::Recovering);
    anyhow::ensure!(
        recovering && status.scoped_offline_tun_offer.as_deref() == Some(expected),
        "The pending TUN offer changed; inspect the current service state and retry"
    );
    Ok(expected.to_owned())
}

#[cfg(target_os = "linux")]
pub(crate) async fn disable_qualified_pending_tun(expected_offer: &str) -> anyhow::Result<()> {
    use clash_verge_service_ipc::{ScopedOfflineTunOutcome, ScopedOfflineTunTarget};
    let status = read_owned_status().await?;
    let (credentials, session) = saved_scoped_off_session(&status).await?;
    let offer = require_clicked_offer(&status, expected_offer)?;
    let response =
        clash_verge_service_ipc::scoped_offline_tun_off(&credentials, &session, ScopedOfflineTunTarget { offer })
            .await?;
    anyhow::ensure!(
        response.code == 0,
        "Offline TUN OFF was not applied; retry after checking the current service state"
    );
    match response.data {
        Some(ScopedOfflineTunOutcome::Applied) => Ok(()),
        Some(ScopedOfflineTunOutcome::RetryWithReadyController) => {
            anyhow::bail!("The network returned before TUN could be turned off. Retry once the controller is ready.")
        }
        None => anyhow::bail!("The service did not confirm TUN OFF"),
    }
}

// This client has no write API at its call sites and cannot fall back to the
// app's mutable controller or to a TCP proxy.
#[cfg(target_os = "linux")]
fn read_only_core_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .unix_socket(crate::utils::dirs::ipc_path()?)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_millis(700))
        .build()?)
}

#[cfg(any(target_os = "linux", test))]
fn same_ready_core(before: &ServiceStatusSnapshot, after: &ServiceStatusSnapshot) -> bool {
    before.core_pid.is_some()
        && before.core_pid == after.core_pid
        && before.core_started_at == after.core_started_at
        && classify_boot(before)
            .zip(classify_boot(after))
            .is_some_and(|(before, after)| {
                before.same_lease(after)
                    && before.phase == BootCorePhase::RecoveredUnmanaged
                    && after.phase == BootCorePhase::RecoveredUnmanaged
            })
}

#[cfg(target_os = "linux")]
async fn verify_running_tun(client: &reqwest::Client, status: &ServiceStatusSnapshot) -> bool {
    #[derive(serde::Deserialize)]
    struct TunConfig {
        enable: bool,
    }

    #[derive(serde::Deserialize)]
    struct ConfigResponse {
        tun: Option<TunConfig>,
    }

    let result = async {
        let config = client
            .get("http://localhost/configs")
            .send()
            .await?
            .error_for_status()?
            .json::<ConfigResponse>()
            .await?;
        Ok::<_, reqwest::Error>(config.tun.is_some_and(|tun| tun.enable))
    }
    .await;
    // The fixed socket can be reused after recovery. Do not attach an answer
    // to an old service lease or child when a replacement crossed the GET.
    result.unwrap_or(false)
        && read_owned_status()
            .await
            .is_ok_and(|after| same_ready_core(status, &after))
}

/// Suppress legacy startup when the service owns the lease, or when a local
/// lifecycle operation superseded our observation. No proxy or start effect.
#[cfg(target_os = "linux")]
pub(crate) async fn observe_before_auto_start() -> bool {
    use super::runstate::{BootObservationAdmission, RUN_STATE};

    if !super::service::privileged_service_supported() {
        return false;
    }
    let Some(epoch) = RUN_STATE.boot_observation_epoch() else {
        return true;
    };
    let status = read_owned_status().await.ok();
    honor_authoritative_service_off(status.as_ref()).await != ScopedOffBoot::NotObserved
        || publish_boot_status(epoch, status.as_ref()) != BootObservationAdmission::Absent
}

#[cfg(target_os = "linux")]
pub(crate) async fn observe_at_desktop_boot() -> (bool, bool) {
    use super::runstate::{BootObservationAdmission, RUN_STATE};
    use std::time::Duration;

    if !super::service::privileged_service_supported() {
        return (false, false);
    }
    let Some(epoch) = RUN_STATE.boot_observation_epoch() else {
        return (true, false);
    };
    let initial = read_owned_status().await;
    let status = if initial.is_err()
        && tokio::time::timeout(
            Duration::from_secs(1),
            tokio::task::spawn_blocking(super::service::trusted_service_evidence),
        )
        .await
        .is_ok_and(|join| join.is_ok_and(|evidence| evidence.unwrap_or(false)))
    {
        // Upgrade boots may still run the previous daemon, which binds only
        // after the core's ten-second physical-route wait has expired.
        retry_initial_status(Duration::from_secs(12), Duration::from_millis(250), read_owned_status).await
    } else {
        initial.ok()
    };
    let scoped_off = honor_authoritative_service_off(status.as_ref()).await;
    if scoped_off != ScopedOffBoot::NotObserved {
        (true, scoped_off == ScopedOffBoot::LocalSavePending)
    } else {
        (
            publish_boot_status(epoch, status.as_ref()) != BootObservationAdmission::Absent,
            false,
        )
    }
}

#[cfg(target_os = "linux")]
async fn retry_initial_status<F>(
    limit: std::time::Duration,
    interval: std::time::Duration,
    mut read: impl FnMut() -> F,
) -> Option<ServiceStatusSnapshot>
where
    F: std::future::Future<Output = anyhow::Result<ServiceStatusSnapshot>>,
{
    tokio::time::timeout(limit, async {
        loop {
            if let Ok(status) = read().await {
                return status;
            }
            tokio::time::sleep(interval).await;
        }
    })
    .await
    .ok()
}

#[cfg(any(target_os = "linux", test))]
fn service_off_controls_boot(status: &ServiceStatusSnapshot) -> bool {
    status.is_active
        && status.active_generation.is_some()
        && !status.desired_core_should_be_running
        && status.scoped_offline_tun_disabled == Some(true)
}

#[cfg(target_os = "linux")]
#[derive(PartialEq, Eq)]
enum ScopedOffBoot {
    NotObserved,
    Suppress,
    LocalSavePending,
}

#[cfg(target_os = "linux")]
async fn honor_authoritative_service_off(status: Option<&ServiceStatusSnapshot>) -> ScopedOffBoot {
    let Some(status) = status.filter(|status| service_off_controls_boot(status)) else {
        return ScopedOffBoot::NotObserved;
    };
    let Ok(_config) = crate::config::Config::try_lock_config_write() else {
        return ScopedOffBoot::Suppress;
    };
    // Explicit newer intent wins; an unreadable status does not authorize
    // the automatic startup we are currently deciding whether to suppress.
    if !read_owned_status().await.is_ok_and(|fresh| {
        service_off_controls_boot(&fresh)
            && fresh.active_generation == status.active_generation
            && fresh.desired_generation == status.desired_generation
    }) {
        return ScopedOffBoot::Suppress;
    }
    if crate::config::Config::verge().await.latest_arc().enable_tun_mode == Some(true)
        && let Err(error) = crate::config::Config::disable_tun_and_persist().await
    {
        tracing::warn!(%error, "Service TUN is OFF; local preference sync still pending");
        return ScopedOffBoot::LocalSavePending;
    }
    ScopedOffBoot::Suppress
}

#[cfg(target_os = "linux")]
fn publish_boot_status(
    epoch: u64,
    status: Option<&ServiceStatusSnapshot>,
) -> super::runstate::BootObservationAdmission {
    use super::runstate::{BootObservationAdmission, RUN_STATE};

    let observed = status.and_then(classify_boot);
    let disposition = RUN_STATE.begin_boot_observation(epoch, observed);
    if disposition == BootObservationAdmission::Published
        && let Some(observed) = observed.filter(|sample| sample.phase != BootCorePhase::Unavailable)
    {
        crate::process::AsyncHandler::spawn(move || poll_boot_observation(epoch, observed));
    }
    disposition
}

#[cfg(target_os = "linux")]
pub(super) async fn observe_after_pending_start(epoch: u64) {
    use super::runstate::{BootObservationAdmission, RUN_STATE};
    use std::time::Duration;

    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if RUN_STATE.boot_observation_epoch() != Some(epoch) {
            return;
        }
        let status = read_owned_status().await.ok();
        if publish_boot_status(epoch, status.as_ref()) != BootObservationAdmission::Absent {
            return;
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn resume_boot_observation(epoch: u64) {
    use super::runstate::RUN_STATE;
    if let Some(observed) = RUN_STATE
        .boot_observation(epoch)
        .filter(|sample| sample.phase != BootCorePhase::Unavailable)
    {
        crate::process::AsyncHandler::spawn(move || poll_boot_observation(epoch, observed));
    }
}

#[cfg(target_os = "linux")]
async fn poll_boot_observation(epoch: u64, observed: BootCoreObservation) {
    use super::runstate::RUN_STATE;
    use std::time::Duration;

    let client = read_only_core_client().ok();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !RUN_STATE
            .boot_observation(epoch)
            .is_some_and(|current| current.same_lease(observed))
        {
            break;
        }
        let Ok(status) = read_owned_status().await else {
            // Keep the observation, but do not keep showing verified TUN on
            // the strength of a stale controller sample.
            RUN_STATE.clear_boot_tun_verification(epoch, observed);
            continue;
        };
        if service_off_controls_boot(&status)
            && status.active_generation == Some(observed.generation)
            && observed.desired_generation.checked_add(1) == Some(status.desired_generation)
        {
            RUN_STATE.retire_boot_observation_after_scoped_off(epoch, observed);
            break;
        }
        let mut sample = classify_boot(&status)
            .filter(|sample| sample.same_lease(observed))
            .unwrap_or(BootCoreObservation {
                phase: BootCorePhase::Unavailable,
                tun_verified: false,
                scoped_off_offer: None,
                ..observed
            });
        if sample.phase == BootCorePhase::RecoveredUnmanaged
            && let Some(client) = client.as_ref()
        {
            sample.tun_verified = verify_running_tun(client, &status).await;
        }
        sample.scoped_off_offer =
            if sample.phase == BootCorePhase::Recovering && saved_scoped_off_session(&status).await.is_ok() {
                status
                    .scoped_offline_tun_offer
                    .as_deref()
                    .and_then(|offer| offer.as_bytes().try_into().ok())
            } else {
                None
            };
        RUN_STATE.publish_boot_observation_update(epoch, sample);
        // Reattachment is about the existing owner/child, not whether that
        // child has TUN active. The dedicated proof and /version still gate it.
        let manager = super::manager::CoreManager::global();
        if sample.phase == BootCorePhase::RecoveredUnmanaged
            && let Some(client) = client.as_ref()
            && let Ok(Some((readiness, owner))) = manager
                .try_reattach_recovered_service(
                    epoch,
                    sample.generation,
                    sample.desired_generation,
                    status.core_pid,
                    client,
                )
                .await
        {
            if let Err(error) = manager.restore_proxy_for_recovered_service(readiness, owner).await {
                clash_verge_logging::logging!(
                    warn,
                    clash_verge_logging::Type::Core,
                    "could not restore the saved system proxy after adopting the recovered core: {error:#}"
                );
            }
            break;
        }
        if sample.phase == BootCorePhase::Unavailable {
            break;
        }
    }
}

#[cfg(test)]
#[test]
fn only_existing_owner_leases_suppress_automatic_start() -> anyhow::Result<()> {
    let mut status: ServiceStatusSnapshot = serde_json::from_value(serde_json::json!({
        "is_active": true, "active_generation": 7, "service_state": "RecoveringCore",
        "core_pid": null, "core_started_at": null, "last_core_exit_reason": null,
        "restart_count": 0, "last_recovery_at": null, "desired_core_should_be_running": true,
        "desired_generation": 4, "desired_updated_at": 0
    }))?;
    let waiting = Some(BootCoreObservation {
        generation: 7,
        desired_generation: 4,
        phase: BootCorePhase::Recovering,
        tun_verified: false,
        scoped_off_offer: None,
    });
    assert_eq!(classify_boot(&status), waiting);
    status.service_state = ServiceLifecycleState::Running;
    status.core_pid = Some(42);
    assert!(same_ready_core(&status, &status));
    let mut replaced = status.clone();
    replaced.core_pid = Some(43);
    assert!(!same_ready_core(&status, &replaced));
    assert_eq!(
        classify_boot(&status),
        Some(BootCoreObservation {
            generation: 7,
            desired_generation: 4,
            phase: BootCorePhase::RecoveredUnmanaged,
            tun_verified: false,
            scoped_off_offer: None,
        })
    );
    status.desired_generation = 5;
    assert!(
        !classify_boot(&status)
            .zip(waiting)
            .is_some_and(|(latest, waiting)| latest.same_lease(waiting))
    );
    status.is_active = false;
    assert_eq!(classify_boot(&status), None);
    status.is_active = true;
    status.desired_core_should_be_running = false;
    assert_eq!(classify_boot(&status), None);
    Ok(())
}

#[cfg(all(target_os = "linux", test))]
#[tokio::test]
async fn registered_service_socket_may_appear_after_the_first_probe() -> anyhow::Result<()> {
    use std::{cell::Cell, time::Duration};

    let attempts = Cell::new(0);
    let result = retry_initial_status(Duration::from_secs(1), Duration::from_millis(1), || {
        let attempt = attempts.get() + 1;
        attempts.set(attempt);
        std::future::ready(if attempt < 3 {
            Err(anyhow::anyhow!("service socket not created"))
        } else {
            serde_json::from_value(serde_json::json!({
                "is_active": true, "active_generation": 7, "service_state": "RecoveringCore",
                "core_pid": null, "last_core_exit_reason": null, "core_started_at": null,
                "restart_count": 0, "last_recovery_at": null,
                "desired_core_should_be_running": true, "desired_generation": 4, "desired_updated_at": 0
            }))
            .map_err(Into::into)
        })
    })
    .await;
    assert_eq!(attempts.get(), 3);
    assert_eq!(
        result.as_ref().and_then(classify_boot).map(|status| status.phase),
        Some(BootCorePhase::Recovering)
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn scoped_offline_hint_and_authority_never_follow_replacement_status() -> anyhow::Result<()> {
    let mut status: ServiceStatusSnapshot = serde_json::from_value(serde_json::json!({
        "is_active": true, "active_generation": 7, "service_state": "RecoveringCore",
        "core_pid": 123, "core_started_at": 1, "last_core_exit_reason": null,
        "restart_count": 0, "last_recovery_at": null, "desired_core_should_be_running": true,
        "desired_generation": 4, "desired_updated_at": 0
    }))?;
    let old_offer = "a".repeat(64);
    let new_offer = "b".repeat(64);
    assert!(
        require_clicked_offer(&status, &old_offer).is_err(),
        "legacy helper cannot be used"
    );
    status.scoped_offline_tun_offer = Some(new_offer.clone());
    assert!(
        require_clicked_offer(&status, &old_offer).is_err(),
        "stale click cannot adopt replacement"
    );
    assert_eq!(require_clicked_offer(&status, &new_offer)?, new_offer);
    status.service_state = ServiceLifecycleState::Running;
    assert!(
        require_clicked_offer(&status, &new_offer).is_err(),
        "ready controller path is explicit"
    );
    assert!(!service_off_controls_boot(&status));
    status.desired_core_should_be_running = false;
    assert!(
        !service_off_controls_boot(&status),
        "generic stop differs from typed OFF"
    );
    status.scoped_offline_tun_disabled = Some(true);
    assert!(
        service_off_controls_boot(&status),
        "typed durable service OFF overrides stale local ON"
    );
    status.is_active = false;
    assert!(!service_off_controls_boot(&status));
    Ok(())
}
