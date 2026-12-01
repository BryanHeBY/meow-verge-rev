//! The proof carried by a scoped watchdog stop, distinct from global shutdown.
//! A process being absent from /proc is not a receipt that we reaped it.
use crate::core::process::ProcessIdentity;
use tokio::{sync::oneshot, time::Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::core) struct LaunchIdentity {
    pub(in crate::core) owner_key: String,
    pub(in crate::core) owner_generation: u64,
    pub(in crate::core) desired_generation: u64,
}

#[derive(Debug, Clone)]
pub(in crate::core) struct ExpectedChild {
    pub(in crate::core) launch: LaunchIdentity,
    pub(in crate::core) pid: u32,
    pub(in crate::core) process: ProcessIdentity,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::core) enum ScopedReap {
    Reaped,
    PreResourceStopped,
    AlreadyReaped,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::core) enum ReapError {
    StaleLaunch,
    StaleChild,
    Unknown,
    TerminationFailed,
    TimedOut,
}

pub(in crate::core) enum ObservedChild<'a> {
    Held {
        pid: u32,
        process: &'a ProcessIdentity,
    },
    #[cfg_attr(not(test), expect(dead_code, reason = "no durable prior reap receipt is used yet"))]
    Reaped {
        pid: u32,
        process: &'a ProcessIdentity,
    },
    Unknown,
}

pub(in crate::core) struct Request {
    pub(in crate::core) expected: ExpectedChild,
    pub(in crate::core) kill_by: Instant,
    pub(in crate::core) reply: Option<oneshot::Sender<Result<ScopedReap, ReapError>>>,
}

impl Request {
    pub(in crate::core) fn finish(&mut self, result: Result<ScopedReap, ReapError>) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(result);
        }
    }
}

/// Check immediately on the watchdog that owns the ChildGuard. The observation
/// for Reaped must come from that guard's recorded wait, never a path or PID
/// absence. A successful held match does not itself issue a reap receipt.
pub(in crate::core) fn authorize_reap(
    expected: &ExpectedChild,
    launch: &LaunchIdentity,
    observed: ObservedChild<'_>,
) -> Result<Option<ScopedReap>, ReapError> {
    if expected.launch != *launch {
        return Err(ReapError::StaleLaunch);
    }
    let (pid, process, already_reaped) = match observed {
        ObservedChild::Held { pid, process } => (pid, process, false),
        ObservedChild::Reaped { pid, process } => (pid, process, true),
        ObservedChild::Unknown => return Err(ReapError::Unknown),
    };
    if pid != expected.pid
        || expected.process.executable_inode.is_none()
        || !process.matches_recorded(&expected.process)
    {
        return Err(ReapError::StaleChild);
    }
    Ok(already_reaped.then_some(ScopedReap::AlreadyReaped))
}

/// Bound the caller's wait without cancelling the watchdog's actual reaping.
pub(in crate::core) async fn wait_for_reap(
    receipt: oneshot::Receiver<Result<ScopedReap, ReapError>>,
    deadline: Instant,
) -> Result<ScopedReap, ReapError> {
    tokio::time::timeout_at(deadline, receipt)
        .await
        .map_err(|_| ReapError::TimedOut)?
        .map_err(|_| ReapError::Unknown)?
}

/// Keep the original readiness future pinned while considering incoming
/// commands. A rejected request may not discard the startup progress reader.
/// Acceptance is based on the latest observation in the watchdog, not a
/// manager-side snapshot.
pub(in crate::core) async fn await_readiness_or_scoped_stop<T, C>(
    readiness: impl std::future::Future<Output = T>,
    requests: &mut tokio::sync::mpsc::Receiver<C>,
    mut accepts: impl FnMut(&mut C) -> bool,
) -> std::ops::ControlFlow<C, T> {
    tokio::pin!(readiness);
    loop {
        tokio::select! {
            biased;
            request = requests.recv() => match request {
                Some(mut request) => {
                    if accepts(&mut request) {
                        return std::ops::ControlFlow::Break(request);
                    }
                }
                None => return std::ops::ControlFlow::Continue(readiness.await),
            },
            result = &mut readiness => return std::ops::ControlFlow::Continue(result),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected() -> ExpectedChild {
        ExpectedChild {
            launch: LaunchIdentity {
                owner_key: "fixture".into(),
                owner_generation: 4,
                desired_generation: 7,
            },
            pid: 53,
            process: ProcessIdentity {
                executable: "/fixture/meow".into(),
                started_at: 100,
                executable_inode: Some((8, 12)),
            },
        }
    }

    #[test]
    fn only_the_exact_held_or_previously_reaped_child_qualifies() {
        let expected = expected();
        let actual = &expected.process;
        let launch = &expected.launch;
        assert_eq!(
            authorize_reap(
                &expected,
                launch,
                ObservedChild::Held {
                    pid: 53,
                    process: actual
                }
            ),
            Ok(None)
        );
        assert_eq!(
            authorize_reap(
                &expected,
                launch,
                ObservedChild::Reaped {
                    pid: 53,
                    process: actual
                }
            ),
            Ok(Some(ScopedReap::AlreadyReaped))
        );
        assert_eq!(
            authorize_reap(&expected, launch, ObservedChild::Unknown),
            Err(ReapError::Unknown)
        );
        let recycled = ProcessIdentity {
            started_at: 101,
            ..actual.clone()
        };
        assert_eq!(
            authorize_reap(
                &expected,
                launch,
                ObservedChild::Held {
                    pid: 53,
                    process: &recycled
                }
            ),
            Err(ReapError::StaleChild)
        );
        assert_eq!(
            authorize_reap(
                &expected,
                launch,
                ObservedChild::Held {
                    pid: 54,
                    process: actual
                }
            ),
            Err(ReapError::StaleChild)
        );
        let replaced = LaunchIdentity {
            owner_key: "fixture".into(),
            owner_generation: 4,
            desired_generation: 8,
        };
        assert_eq!(
            authorize_reap(
                &expected,
                &replaced,
                ObservedChild::Held {
                    pid: 53,
                    process: actual
                }
            ),
            Err(ReapError::StaleLaunch)
        );
    }

    #[tokio::test]
    async fn stale_stop_preserves_a_progress_pipe_already_consumed_by_readiness() {
        let (control, mut requests) = tokio::sync::mpsc::channel(1);
        let (progress, progress_read) = oneshot::channel();
        let (observed_waiting, observed_waiting_read) = oneshot::channel();
        let (ready, ready_read) = oneshot::channel();
        let (reject, reject_read) = oneshot::channel();
        let mut reject = Some(reject);
        let ready_task = async move {
            assert_eq!(progress_read.await.unwrap(), "waiting");
            observed_waiting.send(()).unwrap();
            ready_read.await.unwrap()
        };
        let task = tokio::spawn(async move {
            await_readiness_or_scoped_stop(ready_task, &mut requests, |request| {
                if *request == 7 {
                    return true;
                }
                reject.take().unwrap().send(()).unwrap();
                false
            })
            .await
        });
        progress.send("waiting").unwrap();
        observed_waiting_read.await.unwrap();
        control.send(6).await.unwrap();
        reject_read.await.unwrap();
        ready.send("ready").unwrap();
        assert_eq!(task.await.unwrap(), std::ops::ControlFlow::Continue("ready"));
    }

    #[tokio::test]
    async fn exact_scoped_stop_wins_simultaneous_readiness() {
        let (control, mut requests) = tokio::sync::mpsc::channel(1);
        control.send(7).await.unwrap();
        let result = await_readiness_or_scoped_stop(std::future::ready("ready"), &mut requests, |id| *id == 7).await;
        assert_eq!(result, std::ops::ControlFlow::Break(7));
    }

    #[tokio::test]
    async fn receipts_preserve_failure_closure_and_timeout() {
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        let (send, receive) = oneshot::channel();
        send.send(Ok(ScopedReap::Reaped)).unwrap();
        assert_eq!(wait_for_reap(receive, deadline).await, Ok(ScopedReap::Reaped));
        let (send, receive) = oneshot::channel();
        send.send(Err(ReapError::TerminationFailed)).unwrap();
        assert_eq!(
            wait_for_reap(receive, deadline).await,
            Err(ReapError::TerminationFailed)
        );
        let (send, receive) = oneshot::channel();
        drop(send);
        assert_eq!(wait_for_reap(receive, deadline).await, Err(ReapError::Unknown));
        let (_send, receive) = oneshot::channel();
        assert_eq!(wait_for_reap(receive, Instant::now()).await, Err(ReapError::TimedOut));
    }
}
