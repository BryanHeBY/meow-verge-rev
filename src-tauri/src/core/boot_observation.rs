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
    publish_boot_status(epoch, read_owned_status().await.ok().as_ref()) != BootObservationAdmission::Absent
}

#[cfg(target_os = "linux")]
pub(crate) async fn observe_at_desktop_boot() -> bool {
    use super::runstate::{BootObservationAdmission, RUN_STATE};
    use std::time::Duration;

    if !super::service::privileged_service_supported() {
        return false;
    }
    let Some(epoch) = RUN_STATE.boot_observation_epoch() else {
        return true;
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
    publish_boot_status(epoch, status.as_ref()) != BootObservationAdmission::Absent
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

    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !RUN_STATE
            .boot_observation(epoch)
            .is_some_and(|current| current.same_lease(observed))
        {
            break;
        }
        let Ok(status) = read_owned_status().await else {
            // A temporary IPC failure is not proof that this lease is gone.
            continue;
        };
        let phase = classify_boot(&status)
            .filter(|sample| sample.same_lease(observed))
            .map_or(BootCorePhase::Unavailable, |sample| sample.phase);
        RUN_STATE.update_boot_observation(epoch, observed, phase);
        if phase == BootCorePhase::Unavailable {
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
    });
    assert_eq!(classify_boot(&status), waiting);
    status.service_state = ServiceLifecycleState::Running;
    status.core_pid = Some(42);
    assert_eq!(
        classify_boot(&status),
        Some(BootCoreObservation {
            generation: 7,
            desired_generation: 4,
            phase: BootCorePhase::RecoveredUnmanaged,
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
