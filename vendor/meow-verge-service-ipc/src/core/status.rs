use crate::core::auth::AuthenticatedOwner;
use crate::core::desired::{ensure_owner_read_fence, load_active_owner, load_owner_desired_state};
use crate::core::manager::core_status_snapshot;
use crate::core::state::{core_lifecycle_state, service_lifecycle_state};
use crate::core::structure::{ServiceLifecycleState, ServiceStatusSnapshot};
use anyhow::Result;

pub async fn service_status_snapshot(owner: &AuthenticatedOwner) -> Result<ServiceStatusSnapshot> {
    let active_owner = load_active_owner().await?;
    let reported_service_state = service_lifecycle_state();
    let reported_core_state = core_lifecycle_state();
    let desired = load_owner_desired_state(&owner.key).await.unwrap_or_default();
    let active_generation = active_owner
        .as_ref()
        .filter(|active| active.owner_key == owner.key)
        .map(|active| active.generation);
    let is_active = active_generation.is_some();
    let core = if is_active { Some(core_status_snapshot()) } else { None };

    let core_pid = core.as_ref().and_then(|core| core.core_pid);
    let service_state = effective_service_state(
        reported_service_state,
        reported_core_state,
        is_active,
        desired.core_should_be_running,
        core_pid,
    );
    #[cfg(target_os = "linux")]
    let scoped_offline_tun_offer = match (&active_owner, &core) {
        (Some(active), Some(snapshot))
            if desired.boot_rearm_allowed()
                && desired.persistence_error.is_none()
                && snapshot.retained_boot_core
                && snapshot.pending_boot_ipc =>
        {
            let has_offer = crate::core::manager::CORE_MANAGER
                .try_lock()
                .is_ok_and(|manager| manager.has_qualified_off_offer());
            if has_offer {
                crate::core::server::offline_intent::collect_scoped_offer(active, desired.generation, snapshot.core_pid)
                    .await
                    .ok()
                    .map(|(token, _)| token)
            } else {
                None
            }
        }
        _ => None,
    };
    #[cfg(not(target_os = "linux"))]
    let scoped_offline_tun_offer = None;
    #[cfg(target_os = "linux")]
    let scoped_offline_tun_disabled = active_owner
        .as_ref()
        .is_some_and(|active| is_active && desired.scoped_tun_off_is_authoritative(active))
        .then_some(true);
    #[cfg(not(target_os = "linux"))]
    let scoped_offline_tun_disabled = None;
    ensure_owner_read_fence(active_owner.as_ref()).await?;

    Ok(ServiceStatusSnapshot {
        is_active,
        active_generation,
        service_state,
        core_pid,
        core_started_at: core.as_ref().and_then(|core| core.core_started_at),
        last_core_exit_reason: core.as_ref().and_then(|core| core.last_core_exit_reason.clone()),
        restart_count: core.as_ref().map_or(0, |core| core.restart_count),
        last_recovery_at: core.as_ref().and_then(|core| core.last_recovery_at),
        desired_core_should_be_running: desired.core_should_be_running,
        desired_generation: desired.generation,
        desired_updated_at: desired.updated_at,
        desired_persistence_error: desired.persistence_error,
        scoped_offline_tun_offer,
        scoped_offline_tun_disabled,
    })
}

/// Give a caller who already owns the exact proof a point-in-time receipt of
/// the preserved Linux boot child, without ever mutating desired state.
#[cfg(target_os = "linux")]
pub(super) async fn recovered_session_evidence(
    owner: &AuthenticatedOwner,
    active: &crate::core::desired::ActiveOwnerState,
) -> Result<crate::RecoveredSessionEvidence> {
    use crate::core::{manager::CORE_MANAGER, process::process_identity, runtime::read_core_runtime_record};
    use anyhow::{Context as _, ensure};

    ensure!(
        active.identity == owner.identity && std::path::Path::new(&active.app_data_root) == owner.app_data_root,
        "recovered session application data root does not match the authenticated owner"
    );

    let before = core_status_snapshot();
    ensure!(
        eligible_retained_core(
            before.retained_boot_core,
            before.pending_boot_ipc,
            core_lifecycle_state()
        ),
        "retained boot core is not ready"
    );
    let status = service_status_snapshot(owner).await?;
    ensure!(
        status.active_generation == Some(active.generation)
            && status.desired_core_should_be_running
            && status.service_state == ServiceLifecycleState::Running
            && status.core_pid == before.core_pid
            && status.core_started_at == before.core_started_at,
        "recovered owner or running core changed"
    );
    let pid = before.core_pid.context("retained boot core has no process")?;
    let (managed_pid, config) = CORE_MANAGER
        .lock()
        .await
        .running_core_config()
        .context("recovered core is not managed")?;
    let record = read_core_runtime_record()
        .await?
        .context("recovered core runtime record absent")?;
    ensure!(
        managed_pid == pid
            && record.pid == pid
            && record.identity.executable_inode.is_some()
            && record.ipc_path == config.core_config.core_ipc_path,
        "runtime record does not identify the retained child"
    );
    // This SHA came from verified packaged boot and the manager held that
    // executable inode across spawn. Check the same running inode here.
    let core_sha256 = config
        .core_config
        .expected_core_sha256
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .context("retained child has no verified digest")?;
    ensure!(
        private_controller_belongs_to_child(&record.ipc_path, pid).await
            && process_identity(pid)?.is_some_and(|identity| identity.matches_recorded(&record.identity)),
        "retained process or its private controller is no longer available"
    );
    ensure_owner_read_fence(Some(active)).await?;
    let desired_after = load_owner_desired_state(&owner.key).await?;
    let after = core_status_snapshot();
    ensure!(
        after.core_pid == before.core_pid
            && after.core_started_at == before.core_started_at
            && eligible_retained_core(after.retained_boot_core, after.pending_boot_ipc, core_lifecycle_state())
            && desired_after.core_should_be_running
            && desired_after.generation == status.desired_generation
            && process_identity(pid)?.is_some_and(|identity| identity.matches_recorded(&record.identity)),
        "recovered owner or running core changed during proof"
    );
    Ok(crate::RecoveredSessionEvidence {
        active_generation: active.generation,
        desired_generation: status.desired_generation,
        core_pid: pid,
        process_start_ticks: record.identity.started_at,
        core_sha256,
    })
}

#[cfg(target_os = "linux")]
async fn private_controller_belongs_to_child(path: &str, pid: u32) -> bool {
    // Path controls alone are insufficient: the owner can write the socket
    // directory. Verify the identity of the connection, not just its name.
    use std::time::Duration;
    tokio::time::timeout(Duration::from_millis(300), tokio::net::UnixStream::connect(path))
        .await
        .ok()
        .and_then(std::io::Result::ok)
        .and_then(|stream| stream.peer_cred().ok())
        .and_then(|cred| cred.pid())
        .and_then(|peer_pid| u32::try_from(peer_pid).ok())
        == Some(pid)
}

#[cfg(any(target_os = "linux", test))]
fn eligible_retained_core(retained: bool, pending: bool, state: ServiceLifecycleState) -> bool {
    retained && !pending && state == ServiceLifecycleState::Running
}

fn effective_service_state(
    reported: ServiceLifecycleState,
    core_reported: ServiceLifecycleState,
    is_active: bool,
    desired_running: bool,
    core_pid: Option<u32>,
) -> ServiceLifecycleState {
    if matches!(
        core_reported,
        ServiceLifecycleState::Fatal | ServiceLifecycleState::RecoveringCore | ServiceLifecycleState::Starting
    ) && is_active
        && desired_running
    {
        core_reported
    } else if reported != ServiceLifecycleState::Fatal && is_active && desired_running && core_pid.is_none() {
        ServiceLifecycleState::RecoveringCore
    } else {
        reported
    }
}

#[cfg(test)]
mod tests {
    use super::{effective_service_state, service_status_snapshot};
    use crate::core::auth::AuthenticatedOwner;
    use crate::core::desired::{clear_active_owner, commit_active_owner_session};
    use crate::{OwnerIdentity, ServiceLifecycleState};
    use serial_test::serial;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn private_socket_requires_the_actual_peer_pid() -> anyhow::Result<()> {
        let path = std::env::temp_dir().join(format!("mvr-test-recovered-peer-{}.sock", std::process::id()));
        let listener = tokio::net::UnixListener::bind(&path)?;
        let path_str = path.to_str().expect("fixture path");
        let matched = super::private_controller_belongs_to_child(path_str, std::process::id()).await;
        let mismatched = super::private_controller_belongs_to_child(path_str, u32::MAX).await;
        drop(listener);
        std::fs::remove_file(path)?;
        assert!(matched);
        assert!(!mismatched);
        Ok(())
    }

    #[test]
    fn retained_evidence_excludes_pending_failed_and_ordinary_children() {
        use super::eligible_retained_core;
        assert!(eligible_retained_core(true, false, ServiceLifecycleState::Running));
        assert!(!eligible_retained_core(true, true, ServiceLifecycleState::Running));
        assert!(!eligible_retained_core(false, false, ServiceLifecycleState::Running));
        for phase in [ServiceLifecycleState::RecoveringCore, ServiceLifecycleState::Fatal] {
            assert!(!eligible_retained_core(true, false, phase));
        }
    }

    #[test]
    fn core_recovery_takes_precedence_over_ipc_running_state() {
        assert_eq!(
            effective_service_state(
                ServiceLifecycleState::Running,
                ServiceLifecycleState::Running,
                true,
                true,
                None,
            ),
            ServiceLifecycleState::RecoveringCore
        );
        assert_eq!(
            effective_service_state(
                ServiceLifecycleState::Fatal,
                ServiceLifecycleState::Running,
                true,
                true,
                None,
            ),
            ServiceLifecycleState::Fatal
        );
        assert_eq!(
            effective_service_state(
                ServiceLifecycleState::Running,
                ServiceLifecycleState::Fatal,
                true,
                true,
                None,
            ),
            ServiceLifecycleState::Fatal
        );
    }

    fn owner(uid: u32) -> AuthenticatedOwner {
        AuthenticatedOwner {
            key: uid.to_string(),
            identity: OwnerIdentity::Unix { uid, gid: 20 },
            app_data_root: std::env::temp_dir(),
        }
    }

    #[tokio::test]
    #[serial]
    async fn inactive_owner_status_hides_active_core_details() -> anyhow::Result<()> {
        let active = owner(91_001);
        let inactive = owner(91_002);
        let active_session = commit_active_owner_session(&active, &"66".repeat(32)).await?;

        let status = service_status_snapshot(&inactive).await?;

        assert!(!status.is_active);
        assert_eq!(status.active_generation, None);
        assert_eq!(status.core_pid, None);
        assert_eq!(status.core_started_at, None);
        assert_eq!(status.last_core_exit_reason, None);
        assert_eq!(status.restart_count, 0);
        assert_eq!(status.last_recovery_at, None);
        assert_eq!(
            service_status_snapshot(&active).await?.active_generation,
            Some(active_session.generation)
        );
        clear_active_owner().await?;
        Ok(())
    }
}
