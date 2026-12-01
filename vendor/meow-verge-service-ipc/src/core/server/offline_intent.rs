//! The offline OFF transaction is deliberately not routed until a concrete
//! packaged-kernel cleanup verifier can prove the scoped runtime is gone.
use crate::OwnerSessionProof;
use crate::core::{
    auth::AuthenticatedOwner,
    boot_restore,
    desired::{ActiveOwnerState, load_owner_desired_state, persist_boot_inhibit},
    manager::{
        CORE_MANAGER, core_status_snapshot,
        retained_stop::{ExpectedChild, LaunchIdentity},
    },
    runtime::{CoreRuntimeRecord, read_core_runtime_record},
    server::{OWNER_LIFECYCLE_LOCK, require_active_session},
};
use anyhow::{Context as _, Result, ensure};
use std::future::Future;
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
/// In the unregistered candidate, a typed cleanup check is mandatory so the
/// caller cannot interpret a successful process reap as an applied OFF.
#[expect(dead_code, reason = "not routed until exact kernel cleanup is proven")]
pub(super) async fn inhibit_offline_owned_service<F: Future<Output = Result<()>>>(
    owner: &AuthenticatedOwner,
    proof: &OwnerSessionProof,
    expected_generation: u64,
    deadline: Instant,
    verify_cleanup: impl FnOnce(CoreRuntimeRecord) -> F,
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
    manager
        .reap_retained_for_intent(expected, deadline)
        .await
        .map_err(|error| anyhow::anyhow!("offline child reap was not confirmed: {error:?}"))?;
    drop(manager);
    finish_after_cleanup(tokio::time::timeout_at(deadline, verify_cleanup(record)), async {
        let current = admit(owner, proof, expected_generation).await?;
        ensure!(current == active, "offline intent owner changed during cleanup");
        Ok(persist_boot_inhibit(&current, expected_generation).await?.generation)
    })
    .await
}

/// Cleanup failure or expiry must leave the durable write unattempted.
async fn finish_after_cleanup<T>(
    cleanup: impl Future<Output = std::result::Result<Result<()>, tokio::time::error::Elapsed>>,
    commit: impl Future<Output = Result<T>>,
) -> Result<T> {
    cleanup.await.context("offline cleanup deadline expired")??;
    commit.await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn cleanup_failure_never_commits_and_success_commits_once() -> Result<()> {
        let writes = Cell::new(0);
        let write = || async {
            writes.set(writes.get() + 1);
            Ok(8)
        };
        let refusal = async { Ok(Err(anyhow::anyhow!("scoped cleanup not proven"))) };
        assert!(finish_after_cleanup(refusal, write()).await.is_err());
        assert_eq!(writes.get(), 0);
        let expiry = tokio::time::timeout_at(Instant::now(), std::future::pending::<Result<()>>());
        assert!(finish_after_cleanup(expiry, write()).await.is_err());
        assert_eq!(writes.get(), 0);
        assert_eq!(finish_after_cleanup(async { Ok(Ok(())) }, write()).await?, 8);
        assert_eq!(writes.get(), 1);
        Ok(())
    }
}
