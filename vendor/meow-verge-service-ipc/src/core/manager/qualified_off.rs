//! Qualified retained watchdog actions never use legacy signal-based reaping.
use super::{
    ChildGuard,
    retained_stop::{ExpectedChild, LaunchIdentity, ObservedChild, authorize_reap},
    startup_progress::tun_cancel_candidate::{
        ScopedTunOffReceipt, ScopedTunRouteWon, cancel_pending_tun, prove_route_won,
    },
};
use crate::core::process::process_identity;
use std::ops::ControlFlow;
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

#[derive(Debug)]
pub(in crate::core) enum Outcome {
    Off(ScopedTunOffReceipt),
    RouteWon(ScopedTunRouteWon),
    NotApplied,
}

pub(in crate::core) struct Request {
    pub(in crate::core) target: ExpectedChild,
    pub(in crate::core) deadline: Instant,
    pub(in crate::core) reply: oneshot::Sender<Outcome>,
    pub(in crate::core) admitted: oneshot::Sender<()>,
    pub(in crate::core) staged: oneshot::Receiver<StageDecision>,
}

#[derive(Debug)]
pub(in crate::core) enum StageDecision {
    Durable,
    WriteUncertain,
}

pub(super) enum Next {
    Exited,
    RouteWon,
    Uncertain,
    Resume,
    Retry,
}

pub(super) async fn select<T>(
    readiness: impl std::future::Future<Output = T>,
    requests: &mut mpsc::Receiver<Request>,
    launch: &LaunchIdentity,
    pid: Option<u32>,
) -> ControlFlow<Request, T> {
    super::retained_stop::await_readiness_or_scoped_stop(readiness, requests, |request| {
        let live = pid.and_then(|pid| process_identity(pid).ok().flatten().map(|identity| (pid, identity)));
        let seen = live
            .as_ref()
            .map_or(ObservedChild::Unknown, |(pid, process)| ObservedChild::Held {
                pid: *pid,
                process,
            });
        request.deadline > Instant::now()
            && !request.reply.is_closed()
            && matches!(authorize_reap(&request.target, launch, seen), Ok(None))
    })
    .await
}

pub(super) async fn act(pending: &mut ChildGuard, request: Request, launch: &LaunchIdentity) -> Next {
    // The route can advance while the owner fsyncs. The exact watcher
    // remains responsible for reconciliation; a reserved slot is not enough.
    let staged = if request.admitted.send(()).is_ok() {
        request.staged.await.ok()
    } else {
        None
    };
    let Some(staged) = staged else {
        let _ = request.reply.send(Outcome::NotApplied);
        return Next::Retry;
    };
    if matches!(staged, StageDecision::WriteUncertain) {
        drop(pending.scoped_tun_cancel.take());
        // No command was authorized. A real bootstrap proof can still
        // settle an ambiguous rename rather than pinning a healthy restart.
        if let (Some(child), Some(progress)) = (pending.child.as_ref(), pending.startup_progress.as_mut())
            && let Ok(proof) = prove_route_won(
                child,
                progress,
                &request.target,
                launch,
                Instant::now() + std::time::Duration::from_millis(250),
            )
            .await
        {
            let _ = request.reply.send(Outcome::RouteWon(proof));
            return Next::RouteWon;
        }
        let _ = request.reply.send(Outcome::NotApplied);
        return Next::Resume;
    }

    let settlement = Instant::now() + std::time::Duration::from_secs(2);
    if let (Some(child), Some(progress), Some(writer)) = (
        pending.child.as_mut(),
        pending.startup_progress.as_mut(),
        pending.scoped_tun_cancel.take(),
    ) {
        if let Ok(proof) = cancel_pending_tun(child, progress, writer, &request.target, launch, settlement).await {
            let _ = request.reply.send(Outcome::Off(proof));
            return Next::Exited;
        }
        if let Ok(proof) = prove_route_won(
            child,
            progress,
            &request.target,
            launch,
            settlement + std::time::Duration::from_millis(250),
        )
        .await
        {
            let _ = request.reply.send(Outcome::RouteWon(proof));
            return Next::RouteWon;
        }
    }
    let _ = request.reply.send(Outcome::NotApplied);
    Next::Uncertain
}

#[cfg(test)]
#[tokio::test]
async fn stale_mailbox_request_does_not_interrupt_simultaneous_readiness() -> anyhow::Result<()> {
    let pid = std::process::id();
    let process = process_identity(pid)?.expect("current test process");
    let launch = LaunchIdentity {
        owner_key: "fixture".into(),
        owner_generation: 3,
        desired_generation: 5,
    };
    let (sender, mut receiver) = mpsc::channel(1);
    let (reply, result) = oneshot::channel();
    let (admitted, _admission) = oneshot::channel();
    let (_stage, staged) = oneshot::channel();
    let mut stale_launch = launch.clone();
    stale_launch.desired_generation -= 1;
    sender
        .send(Request {
            target: ExpectedChild {
                launch: stale_launch,
                pid,
                process: process.clone(),
            },
            deadline: Instant::now() + std::time::Duration::from_secs(1),
            reply,
            admitted,
            staged,
        })
        .await
        .map_err(|_| anyhow::anyhow!("fixture mailbox closed"))?;
    assert!(matches!(
        select(std::future::ready(17), &mut receiver, &launch, Some(pid)).await,
        ControlFlow::Continue(17)
    ));
    assert!(result.await.is_err());
    let (reply, _result) = oneshot::channel();
    let (admitted, _admission) = oneshot::channel();
    let (_stage, staged) = oneshot::channel();
    sender
        .send(Request {
            target: ExpectedChild {
                launch: launch.clone(),
                pid,
                process,
            },
            deadline: Instant::now() + std::time::Duration::from_secs(1),
            reply,
            admitted,
            staged,
        })
        .await
        .map_err(|_| anyhow::anyhow!("fixture mailbox closed"))?;
    assert!(matches!(
        select(std::future::ready(17), &mut receiver, &launch, Some(pid)).await,
        ControlFlow::Break(_)
    ));
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn teardown_before_durable_stage_never_admits_or_signals() -> anyhow::Result<()> {
    let pid = std::process::id();
    let process = process_identity(pid)?.expect("current test process");
    let launch = LaunchIdentity {
        owner_key: "fixture".into(),
        owner_generation: 3,
        desired_generation: 5,
    };
    let target = ExpectedChild {
        launch: launch.clone(),
        pid,
        process,
    };
    let (sender, receiver) = mpsc::channel(1);
    let (reply, _result) = oneshot::channel();
    let (admitted, admission) = oneshot::channel();
    let (_durable, staged) = oneshot::channel();
    sender
        .send(Request {
            target: target.clone(),
            deadline: Instant::now(),
            reply,
            admitted,
            staged,
        })
        .await
        .map_err(|_| anyhow::anyhow!("fixture mailbox closed"))?;
    drop(receiver);
    assert!(admission.await.is_err(), "a queued request cannot authorize storage");

    let (reply, result) = oneshot::channel();
    let (admitted, admission) = oneshot::channel();
    let (durable, staged) = oneshot::channel();
    let mut guard = ChildGuard {
        child: None,
        readers: Vec::new(),
        startup_progress: None,
        scoped_tun_cancel: None,
    };
    let (next, ()) = tokio::join!(
        act(
            &mut guard,
            Request {
                target,
                deadline: Instant::now(),
                reply,
                admitted,
                staged
            },
            &launch
        ),
        async {
            admission.await.expect("fixture admitted");
            drop(durable);
        },
    );
    assert!(matches!(next, Next::Retry));
    assert!(matches!(result.await?, Outcome::NotApplied));
    Ok(())
}
