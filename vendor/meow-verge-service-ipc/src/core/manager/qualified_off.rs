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
}

pub(super) enum Next {
    Exited,
    RouteWon,
    Uncertain,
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
    if let (Some(child), Some(progress), Some(writer)) = (
        pending.child.as_mut(),
        pending.startup_progress.as_mut(),
        pending.scoped_tun_cancel.take(),
    ) {
        if let Ok(proof) = cancel_pending_tun(child, progress, writer, &request.target, launch, request.deadline).await
        {
            let _ = request.reply.send(Outcome::Off(proof));
            return Next::Exited;
        }
        if let Ok(proof) = prove_route_won(child, progress, &request.target, launch, request.deadline).await {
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
        })
        .await
        .map_err(|_| anyhow::anyhow!("fixture mailbox closed"))?;
    assert!(matches!(
        select(std::future::ready(17), &mut receiver, &launch, Some(pid)).await,
        ControlFlow::Continue(17)
    ));
    assert!(result.await.is_err());
    let (reply, _result) = oneshot::channel();
    sender
        .send(Request {
            target: ExpectedChild {
                launch: launch.clone(),
                pid,
                process,
            },
            deadline: Instant::now() + std::time::Duration::from_secs(1),
            reply,
        })
        .await
        .map_err(|_| anyhow::anyhow!("fixture mailbox closed"))?;
    assert!(matches!(
        select(std::future::ready(17), &mut receiver, &launch, Some(pid)).await,
        ControlFlow::Break(_)
    ));
    Ok(())
}
