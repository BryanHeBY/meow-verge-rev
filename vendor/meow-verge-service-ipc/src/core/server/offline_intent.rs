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

fn scoped_offer_token(active: &ActiveOwnerState, target: &ExpectedChild) -> Result<String> {
    use sha2::{Digest, Sha256};
    let identity = serde_json::to_vec(&(
        "mvr-linux-scoped-offline-tun-offer-v10",
        &active.session_token_hash,
        &target.launch.owner_key,
        target.launch.owner_generation,
        target.launch.desired_generation,
        target.pid,
        target.process.started_at,
        target.process.executable_inode,
    ))?;
    Ok(Sha256::digest(identity).iter().map(|b| format!("{b:02x}")).collect())
}

pub(in crate::core) async fn collect_scoped_offer(
    active: &ActiveOwnerState,
    desired_generation: u64,
    pending_pid: Option<u32>,
) -> Result<(String, ExpectedChild)> {
    let record = read_core_runtime_record().await?.context("no retained owned child")?;
    ensure!(
        Some(record.pid) == pending_pid && record.identity.executable_inode.is_some(),
        "retained child no longer matches"
    );
    let identity = crate::core::process::process_identity(record.pid)?.context("retained process exited")?;
    ensure!(
        identity.matches_recorded(&record.identity),
        "retained process identity changed"
    );
    let target = ExpectedChild {
        launch: LaunchIdentity {
            owner_key: active.owner_key.clone(),
            owner_generation: active.generation,
            desired_generation,
        },
        pid: record.pid,
        process: record.identity,
    };
    Ok((scoped_offer_token(active, &target)?, target))
}

/// Uses the separate immutable watchdog channel; legacy stop is never a fallback.
pub(super) async fn request_qualified_off(
    owner: &AuthenticatedOwner,
    session: &OwnerSessionProof,
    submitted_offer: &str,
    deadline: Instant,
) -> Result<crate::ScopedOfflineTunOutcome> {
    use crate::core::desired::{ScopedPersistenceFault, complete_scoped_tun_off, stage_scoped_tun_off};
    use crate::core::manager::qualified_off::{Outcome, Request, StageDecision};
    let _lifecycle = tokio::time::timeout_at(deadline, OWNER_LIFECYCLE_LOCK.lock()).await?;
    let desired_generation = load_owner_desired_state(&owner.key).await?.generation;
    let active = admit(owner, session, desired_generation).await?;
    let snapshot = core_status_snapshot();
    ensure!(
        snapshot.retained_boot_core && snapshot.pending_boot_ipc,
        "the retained child is no longer pending; retry through the ready controller"
    );
    let (token, target) = collect_scoped_offer(&active, desired_generation, snapshot.core_pid).await?;
    ensure!(token == submitted_offer, "the offline TUN offer is stale");
    let manager = tokio::time::timeout_at(deadline, CORE_MANAGER.lock()).await?;
    ensure!(
        manager.has_qualified_off_offer(),
        "the retained offer expired; retry through the ready controller"
    );
    let mailbox = manager
        .qualified_off_sender()
        .context("the retained package is not qualified")?;
    drop(manager);
    let (reply, outcome) = tokio::sync::oneshot::channel();
    let (admitted, admission) = tokio::sync::oneshot::channel();
    let (durable, staged) = tokio::sync::oneshot::channel();
    tokio::time::timeout_at(
        deadline,
        mailbox.send(Request {
            target: target.clone(),
            deadline,
            reply,
            admitted,
            staged,
        }),
    )
    .await?
    .map_err(|_| anyhow::anyhow!("qualified watcher ended before admission"))?;
    // Only the owned watcher may admit. After that handshake it retains
    // responsibility while persistence runs, even if IPC becomes ready.
    tokio::time::timeout_at(deadline, admission).await??;
    if let Err(error) = stage_scoped_tun_off(&active, &target, ScopedPersistenceFault::None).await {
        if durable.send(StageDecision::WriteUncertain).is_ok()
            && let Ok(Outcome::RouteWon(proof)) = outcome.await
            && reconcile_authenticated_route_won(owner, session, &active, &proof, ScopedPersistenceFault::None)
                .await
                .is_ok()
        {
            return Ok(crate::ScopedOfflineTunOutcome::RetryWithReadyController);
        }
        return Err(error);
    }
    durable
        .send(StageDecision::Durable)
        .map_err(|_| anyhow::anyhow!("qualified watcher ended after durable staging"))?;
    // The service-owned operation settles even if the desktop request
    // timed out during disk I/O. The watchdog has its own bounded receipt window.
    match outcome.await? {
        Outcome::Off(receipt) => {
            let current = require_active_session(owner, session)
                .await
                .map_err(|_| anyhow::anyhow!("offline TUN owner session cannot be authenticated"))?;
            ensure!(current == active, "offline TUN owner changed before OFF commit");
            complete_scoped_tun_off(&current, &receipt, ScopedPersistenceFault::None).await?;
            Ok(crate::ScopedOfflineTunOutcome::Applied)
        }
        Outcome::RouteWon(proof) => {
            reconcile_authenticated_route_won(owner, session, &active, &proof, ScopedPersistenceFault::None).await?;
            Ok(crate::ScopedOfflineTunOutcome::RetryWithReadyController)
        }
        Outcome::NotApplied => anyhow::bail!("scoped TUN OFF was not applied; explicit recovery required"),
    }
}

/// Caller holds the lifecycle lock through the exact-owned watchdog action.
/// A successful reconciliation preserves the prior desired state; it is not OFF.
#[allow(dead_code, reason = "typed endpoint is not yet published by the qualified watcher")]
pub(in crate::core) async fn reconcile_authenticated_route_won(
    owner: &AuthenticatedOwner,
    session: &OwnerSessionProof,
    admitted: &ActiveOwnerState,
    proof: &crate::core::manager::startup_progress::tun_cancel_candidate::ScopedTunRouteWon,
    fault: crate::core::desired::ScopedPersistenceFault,
) -> Result<()> {
    let current = require_active_session(owner, session)
        .await
        .map_err(|_| anyhow::anyhow!("offline TUN owner session cannot be authenticated"))?;
    ensure!(
        &current == admitted,
        "offline TUN owner changed before route reconciliation"
    );
    ensure!(
        current.identity == owner.identity && std::path::Path::new(&current.app_data_root) == owner.app_data_root,
        "offline TUN owner identity no longer matches"
    );
    crate::core::desired::reconcile_scoped_route_won(&current, proof, fault).await
}

/// Must be called as a service-owned task, not the cancellable request future.
/// A blocked or crossed resource boundary is not an applied OFF.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "not routed until exact packaged flow is qualified")
)]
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

// The boot worker must be allowed to release OWNER_LIFECYCLE_LOCK after
// seeing cancellation. Register OFF independently, then let its transaction
// take that lock only for exact-child reaping and the desired-state CAS.
async fn run_tracked_offline_intent(
    epoch: u64,
    operation: impl std::future::Future<Output = kode_bridge::Result<kode_bridge::ipc_http_server::HttpResponse>>
    + Send
    + 'static,
) -> kode_bridge::Result<kode_bridge::ipc_http_server::HttpResponse> {
    use super::{OWNER_OPERATIONS, service_unavailable};
    static IN_FLIGHT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut operations = OWNER_OPERATIONS.lock();
        if !operations.accepting || operations.epoch != epoch {
            return service_unavailable("Service listener changed before offline admission");
        }
        let Ok(permit) = IN_FLIGHT.try_acquire() else {
            return service_unavailable("An offline operation is already in progress");
        };
        while let Some(result) = operations.tasks.try_join_next() {
            if let Err(error) = result {
                tracing::warn!("Owner operation failed: {error}");
            }
        }
        operations.tasks.spawn(async move {
            let _permit = permit;
            let _ = tx.send(operation.await);
        });
    }
    rx.await
        .map_err(|error| kode_bridge::KodeBridgeError::custom(error.to_string()))?
}

pub(super) async fn handle_qualified_off(
    ctx: kode_bridge::RequestContext,
) -> kode_bridge::Result<kode_bridge::ipc_http_server::HttpResponse> {
    use super::{authenticate_request, bad_request, ok_json, service_error, service_unavailable};
    use crate::{AuthenticatedSessionRequest, ProtocolVersion, SERVICE_PROTOCOL_HEADER};
    let version = ctx
        .headers
        .get(SERVICE_PROTOCOL_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(ProtocolVersion::parse_header);
    if !version.is_some_and(|v| {
        v.epoch == ProtocolVersion::current().epoch && v.revision >= crate::MIN_SERVICE_REVISION_FOR_SCOPED_OFFLINE_TUN
    }) {
        return service_error(crate::core::auth::ServiceError::protocol_mismatch());
    }
    let (request, owner) =
        match authenticate_request::<AuthenticatedSessionRequest<crate::ScopedOfflineTunTarget>>(&ctx) {
            std::ops::ControlFlow::Continue(authenticated) => authenticated,
            std::ops::ControlFlow::Break(response) => return response,
        };
    if !request.payload.validate() {
        return bad_request("offline TUN OFF requires a scoped pending-child offer");
    }
    let epoch = super::OWNER_OPERATIONS.lock().epoch;
    run_tracked_offline_intent(epoch, async move {
        let target = request.payload;
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        match request_qualified_off(&owner, &request.session, &target.offer, deadline).await {
            Ok(outcome) => ok_json(outcome),
            Err(_) => service_unavailable("Offline TUN OFF was not applied; retry after checking service state"),
        }
    })
    .await
}

// Hold the revision-10 envelope in test scope until a core advertises a
// cancellable TUN-only wait, rather than a generic pre-bootstrap wait.
#[cfg(test)]
mod wire {
    pub(super) const REVISION: u16 = 10;

    #[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct Target {
        pub(super) expected_generation: u64,
        pub(super) core_pid: u32,
        pub(super) process_start_ticks: u64,
    }

    impl Target {
        pub(super) fn validate(self) -> bool {
            self.expected_generation != 0 && self.core_pid != 0 && self.process_start_ticks != 0
        }

        pub(super) fn matches(self, generation: u64, pid: u32, start_ticks: u64) -> bool {
            self.validate()
                && (self.expected_generation, self.core_pid, self.process_start_ticks) == (generation, pid, start_ticks)
        }
    }

    #[test]
    fn offline_tun_target_is_exact_and_does_not_parse_extra_scope() -> anyhow::Result<()> {
        let target: Target =
            serde_json::from_str(r#"{"expected_generation":4,"core_pid":53,"process_start_ticks":100}"#)?;
        assert!(target.matches(4, 53, 100));
        for (generation, pid, ticks) in [(5, 53, 100), (4, 54, 100), (4, 53, 101)] {
            assert!(!target.matches(generation, pid, ticks));
        }
        for body in [
            r#"{"expected_generation":4,"core_pid":53}"#,
            r#"{"expected_generation":4,"core_pid":53,"process_start_ticks":100,"other":true}"#,
        ] {
            assert!(serde_json::from_str::<Target>(body).is_err());
        }
        for (expected_generation, core_pid, process_start_ticks) in [(0, 53, 100), (4, 0, 100), (4, 53, 0)] {
            assert!(
                !Target {
                    expected_generation,
                    core_pid,
                    process_start_ticks
                }
                .validate()
            );
        }
        Ok(())
    }
}

/// Test-only adapter: validates a negotiated envelope through the real
/// service authentication path. No production router registers this command.
#[cfg(test)]
async fn exercise_authenticated_offline_request(
    ctx: kode_bridge::RequestContext,
) -> kode_bridge::Result<kode_bridge::ipc_http_server::HttpResponse> {
    use super::{authenticate_request, bad_request, ok_json, service_error, service_unavailable};
    use crate::{AuthenticatedSessionRequest, ProtocolVersion, SERVICE_PROTOCOL_HEADER};

    let epoch = super::OWNER_OPERATIONS.lock().epoch;
    let protocol = ctx
        .headers
        .get(SERVICE_PROTOCOL_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(ProtocolVersion::parse_header);
    if !protocol
        .is_some_and(|version| version.epoch == ProtocolVersion::current().epoch && version.revision == wire::REVISION)
    {
        return service_error(crate::core::auth::ServiceError::protocol_mismatch());
    }
    let (request, owner) = match authenticate_request::<AuthenticatedSessionRequest<wire::Target>>(&ctx) {
        std::ops::ControlFlow::Continue(authenticated) => authenticated,
        std::ops::ControlFlow::Break(response) => return response,
    };
    if !request.payload.validate() {
        return bad_request("offline intent requires an exact nonzero generation and process identity");
    }
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    run_tracked_offline_intent(epoch, async move {
        if require_active_session(&owner, &request.session).await.is_err() {
            return service_unavailable("No exact pending child can be proven");
        }
        let record = match read_core_runtime_record().await {
            Ok(Some(record)) => record,
            _ => return service_unavailable("No exact pending child can be proven"),
        };
        let Ok(desired) = load_owner_desired_state(&owner.key).await else {
            return service_unavailable("No exact pending child can be proven");
        };
        if !request
            .payload
            .matches(desired.generation, record.pid, record.identity.started_at)
        {
            return service_unavailable("No exact pending child can be proven");
        }
        match inhibit_offline_owned_service(&owner, &request.session, request.payload.expected_generation, deadline)
            .await
        {
            Ok(generation) => ok_json(generation),
            Err(_) => service_unavailable("The scoped offline intent was not applied"),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::desired::{
        DesiredState, clear_active_owner, commit_active_owner_session, load_active_owner, persist_owner_core_started,
    };

    #[test]
    fn opaque_offer_is_bound_to_owner_session_and_exact_process_generation() -> Result<()> {
        let active = ActiveOwnerState {
            owner_key: "fixture".into(),
            identity: crate::OwnerIdentity::Unix { uid: 99, gid: 99 },
            app_data_root: "/fixture".into(),
            generation: 10,
            session_token_hash: "a".repeat(64),
            start_request_hash: None,
            start_proxy_outcome: None,
        };
        let target = ExpectedChild {
            launch: LaunchIdentity {
                owner_key: "fixture".into(),
                owner_generation: 10,
                desired_generation: 42,
            },
            pid: 22,
            process: crate::core::process::ProcessIdentity {
                executable: "/fixture/core".into(),
                started_at: 934,
                executable_inode: Some((3, 9)),
            },
        };
        let original = scoped_offer_token(&active, &target)?;
        assert!(
            crate::ScopedOfflineTunTarget {
                offer: original.clone()
            }
            .validate()
        );
        let mut other = active.clone();
        other.session_token_hash = "b".repeat(64);
        assert_ne!(original, scoped_offer_token(&other, &target)?);
        for changed in [
            ExpectedChild {
                pid: 23,
                ..target.clone()
            },
            ExpectedChild {
                process: crate::core::process::ProcessIdentity {
                    started_at: 935,
                    ..target.process.clone()
                },
                ..target.clone()
            },
            ExpectedChild {
                launch: LaunchIdentity {
                    desired_generation: 43,
                    ..target.launch.clone()
                },
                ..target.clone()
            },
            ExpectedChild {
                process: crate::core::process::ProcessIdentity {
                    executable_inode: Some((3, 10)),
                    ..target.process.clone()
                },
                ..target.clone()
            },
        ] {
            assert_ne!(original, scoped_offer_token(&active, &changed)?);
        }
        assert!(
            serde_json::from_value::<crate::ScopedOfflineTunTarget>(
                serde_json::json!({"offer": original, "process_start_ticks": 934})
            )
            .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn local_offline_adapter_rejects_old_protocol_bad_peer_and_invalid_generation() -> Result<()> {
        use crate::{OwnerCredentials, OwnerIdentity};
        use kode_bridge::{ClientInfo, RequestContext};
        assert!(
            super::super::create_ipc_router()?
                .find_handler_and_params(&http::Method::POST, "/test/offline-intent")
                .is_none()
        );
        {
            let mut operations = super::super::OWNER_OPERATIONS.lock();
            operations.epoch += 1;
            operations.accepting = true;
        }
        let (server_half, _client_half) = tokio::net::UnixStream::pair()?;
        let peer = server_half.peer_cred()?;
        let credential = OwnerCredentials {
            identity: OwnerIdentity::Unix {
                uid: peer.uid(),
                gid: peer.gid(),
            },
            app_data_dir: std::env::temp_dir().to_string_lossy().into_owned(),
            token: None,
        };
        for (protocol, uid, generation, status) in [
            ("2.9", peer.uid(), 0, http::StatusCode::UNPROCESSABLE_ENTITY),
            ("2.10", peer.uid().wrapping_add(1), 0, http::StatusCode::UNAUTHORIZED),
            ("2.10", peer.uid(), 0, http::StatusCode::BAD_REQUEST),
            ("2.10", peer.uid(), 1, http::StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let mut headers = http::HeaderMap::new();
            headers.insert(crate::SERVICE_PROTOCOL_HEADER, protocol.parse()?);
            let peer_credentials = kode_bridge::PeerCredentials {
                uid: Some(uid),
                gid: Some(peer.gid()),
            };
            let context = RequestContext {
                method: http::Method::POST,
                uri: "/test/offline-intent".parse()?,
                path_params: Default::default(),
                headers,
                body: serde_json::to_vec(&serde_json::json!({
                    "credentials": credential,
                    "session": { "generation": 1, "token": "ac".repeat(32) },
                    "payload": { "expected_generation": generation, "core_pid": 53, "process_start_ticks": 100 }
                }))?
                .into(),
                client_info: ClientInfo {
                    connection_id: 1,
                    connected_at: std::time::Instant::now(),
                    peer_credentials,
                },
                timestamp: std::time::Instant::now(),
            };
            let result = exercise_authenticated_offline_request(context).await?;
            assert_eq!(result.status, status);
        }
        super::super::drain_owner_operations().await;
        Ok(())
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn offline_preflight_runs_before_lifecycle_and_is_drained() -> Result<()> {
        use super::super::{OWNER_OPERATIONS, drain_owner_operations, ok_json};
        let epoch = {
            let mut operations = OWNER_OPERATIONS.lock();
            operations.epoch += 1;
            operations.accepting = true;
            operations.epoch
        };
        let old_listener = run_tracked_offline_intent(epoch - 1, async {
            panic!("stale listener admitted offline mutation");
        })
        .await?;
        assert_eq!(old_listener.status, http::StatusCode::SERVICE_UNAVAILABLE);

        let guard = OWNER_LIFECYCLE_LOCK.lock().await;
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (done, completed) = tokio::sync::oneshot::channel();
        let caller = tokio::spawn(run_tracked_offline_intent(epoch, async move {
            let _ = entered.send(());
            let _guard = OWNER_LIFECYCLE_LOCK.lock().await;
            let _ = done.send(());
            ok_json(1_u64)
        }));
        tokio::time::timeout(std::time::Duration::from_secs(2), waiting).await??;
        let repeat = run_tracked_offline_intent(epoch, async {
            panic!("concurrent offline operation was admitted");
        })
        .await?;
        assert_eq!(repeat.status, http::StatusCode::SERVICE_UNAVAILABLE);
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        let draining = tokio::spawn(drain_owner_operations());
        tokio::task::yield_now().await;
        assert!(!draining.is_finished());
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(2), draining).await??;
        completed.await?;
        let closed = run_tracked_offline_intent(epoch, async {
            panic!("closed listener admitted offline mutation");
        })
        .await?;
        assert_eq!(closed.status, http::StatusCode::SERVICE_UNAVAILABLE);
        Ok(())
    }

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

        let new_owner_token = "36".repeat(32);
        let next_owner = commit_active_owner_session(&owner, &new_owner_token).await?;
        assert_ne!(active.generation, next_owner.generation);
        assert!(
            commit_confirmed_inhibit(
                &owner,
                &proof,
                &active,
                newest.generation,
                ScopedReap::PreResourceStopped,
                deadline,
            )
            .await
            .is_err()
        );
        assert_eq!(unchanged, std::fs::read(&state_path)?);
        let active = next_owner;
        let proof = OwnerSessionProof {
            generation: active.generation,
            token: new_owner_token,
        };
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
