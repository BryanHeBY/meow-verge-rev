//! The offline OFF transaction is not routed. Only the exact retained
//! child's positive pre-resource stop receipt can authorize a durable OFF.
use crate::OwnerSessionProof;
use crate::core::{
    auth::AuthenticatedOwner,
    boot_restore,
    desired::{ActiveOwnerState, load_owner_desired_state, persist_boot_inhibit},
    manager::{
        CORE_MANAGER, core_status_snapshot,
        retained_stop::{ExpectedChild, LaunchIdentity, ScopedReap},
    },
    runtime::read_core_runtime_record,
    server::{OWNER_LIFECYCLE_LOCK, require_active_session},
};
use anyhow::{Context as _, Result, ensure};
use tokio::time::Instant;

async fn admit(
    owner: &AuthenticatedOwner,
    proof: &OwnerSessionProof,
    expected_generation: u64,
) -> Result<ActiveOwnerState> {
    let active = require_active_session(owner, proof)
        .await
        .map_err(|_| anyhow::anyhow!("offline intent no longer owns the service session"))?;
    ensure!(
        active.identity == owner.identity && std::path::Path::new(&active.app_data_root) == owner.app_data_root,
        "offline intent owner root no longer matches"
    );
    let desired = load_owner_desired_state(&owner.key).await?;
    ensure!(
        desired.generation == expected_generation
            && desired.core_should_be_running
            && desired.persistence_error.is_none(),
        "offline intent no longer matches the durable desired generation"
    );
    Ok(active)
}

/// Must be called as a service-owned task, not the cancellable request future.
/// A blocked or crossed resource boundary is not an applied OFF.
#[expect(dead_code, reason = "not routed until exact packaged flow is qualified")]
pub(super) async fn inhibit_offline_owned_service(
    owner: &AuthenticatedOwner,
    proof: &OwnerSessionProof,
    expected_generation: u64,
    deadline: Instant,
) -> Result<u64> {
    let initial = admit(owner, proof, expected_generation).await?;
    if let Some(ticket) = boot_restore::cancel_launch_for_intent(&initial, expected_generation) {
        // A worker queued on the owner lock must be allowed to see cancellation.
        boot_restore::await_cancelled_launch(ticket, deadline).await?;
    }
    let _lifecycle = tokio::time::timeout_at(deadline, OWNER_LIFECYCLE_LOCK.lock()).await?;
    let active = admit(owner, proof, expected_generation).await?;
    ensure!(
        initial == active,
        "offline intent owner changed during launch settlement"
    );
    let snapshot = core_status_snapshot();
    let record = read_core_runtime_record()
        .await?
        .context("offline child has no runtime record")?;
    ensure!(
        snapshot.retained_boot_core && snapshot.pending_boot_ipc && snapshot.core_pid == Some(record.pid),
        "offline child changed or became ready; retry through the live service path"
    );
    let manager = tokio::time::timeout_at(deadline, CORE_MANAGER.lock()).await?;
    let expected = ExpectedChild {
        launch: LaunchIdentity {
            owner_key: active.owner_key.clone(),
            owner_generation: active.generation,
            desired_generation: expected_generation,
        },
        pid: record.pid,
        process: record.identity.clone(),
    };
    let receipt = manager
        .reap_retained_for_intent(expected, deadline)
        .await
        .map_err(|error| anyhow::anyhow!("offline child reap was not confirmed: {error:?}"))?;
    drop(manager);
    commit_confirmed_inhibit(owner, proof, &active, expected_generation, receipt, deadline).await
}

/// Run while still holding the lifecycle permit. The scoped watchdog is the
/// sole producer of the positive receipt, and storage performs its own CAS.
async fn commit_confirmed_inhibit(
    owner: &AuthenticatedOwner,
    proof: &OwnerSessionProof,
    active: &ActiveOwnerState,
    expected_generation: u64,
    receipt: ScopedReap,
    deadline: Instant,
) -> Result<u64> {
    ensure!(
        receipt == ScopedReap::PreResourceStopped,
        "scoped core resources are not proven absent"
    );
    let current = admit(owner, proof, expected_generation).await?;
    ensure!(&current == active, "offline intent owner changed during cleanup");
    ensure!(
        Instant::now() < deadline,
        "offline intent acknowledgement deadline expired"
    );
    // Do not timeout an in-flight atomic write: it may have crossed rename
    // while the parent-directory sync is still needed for a truthful receipt.
    Ok(persist_boot_inhibit(&current, expected_generation).await?.generation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::desired::{
        DesiredState, clear_active_owner, commit_active_owner_session, load_active_owner, persist_owner_core_started,
    };

    #[tokio::test]
    #[serial_test::serial]
    async fn only_the_exact_confirmed_stop_commits_durable_off() -> Result<()> {
        let _lifecycle = OWNER_LIFECYCLE_LOCK.lock().await;
        let owner = AuthenticatedOwner {
            key: "93241".into(),
            identity: crate::OwnerIdentity::Unix { uid: 93_241, gid: 20 },
            app_data_root: std::env::temp_dir(),
        };
        let token = "7a".repeat(32);
        let active = commit_active_owner_session(&owner, &token).await?;
        let proof = OwnerSessionProof {
            generation: active.generation,
            token,
        };
        let initial = persist_owner_core_started(&owner, &crate::ClashConfig::default()).await?;
        let newest = persist_owner_core_started(&owner, &crate::ClashConfig::default()).await?;
        let deadline = Instant::now() + std::time::Duration::from_secs(3);
        let state_path = crate::service_paths()?.for_owner_key(&owner.key).desired_state_path();
        let unchanged = std::fs::read(&state_path)?;

        assert!(
            commit_confirmed_inhibit(
                &owner,
                &proof,
                &active,
                initial.generation,
                ScopedReap::PreResourceStopped,
                deadline
            )
            .await
            .is_err()
        );
        for insufficient in [ScopedReap::Reaped, ScopedReap::AlreadyReaped] {
            assert!(
                commit_confirmed_inhibit(&owner, &proof, &active, newest.generation, insufficient, deadline)
                    .await
                    .is_err()
            );
        }
        assert!(
            commit_confirmed_inhibit(
                &owner,
                &proof,
                &active,
                newest.generation,
                ScopedReap::PreResourceStopped,
                Instant::now()
            )
            .await
            .is_err()
        );
        assert_eq!(unchanged, std::fs::read(&state_path)?);
        assert_eq!(
            load_owner_desired_state(&owner.key).await?.generation,
            newest.generation
        );

        let written = commit_confirmed_inhibit(
            &owner,
            &proof,
            &active,
            newest.generation,
            ScopedReap::PreResourceStopped,
            deadline,
        )
        .await?;
        let durable: DesiredState = serde_json::from_slice(&std::fs::read(&state_path)?)?;
        assert_eq!(written, newest.generation + 1);
        assert_eq!(durable.generation, written);
        assert!(!durable.core_should_be_running);
        assert_eq!(load_active_owner().await?, Some(active));
        clear_active_owner().await?;
        Ok(())
    }
}
