//! The proof carried by a scoped watchdog stop, distinct from global shutdown.
//! A process being absent from /proc is not a receipt that we reaped it.
use crate::core::process::ProcessIdentity;
use tokio::{sync::oneshot, time::Instant};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LaunchIdentity {
    pub(super) owner_key: String,
    pub(super) owner_generation: u64,
    pub(super) desired_generation: u64,
}

#[derive(Debug)]
pub(super) struct ExpectedChild {
    pub(super) launch: LaunchIdentity,
    pub(super) pid: u32,
    pub(super) process: ProcessIdentity,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ScopedReap {
    Reaped,
    AlreadyReaped,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReapError {
    StaleLaunch,
    StaleChild,
    Unknown,
    TerminationFailed,
    TimedOut,
}

pub(super) enum ObservedChild<'a> {
    Held { pid: u32, process: &'a ProcessIdentity },
    Reaped { pid: u32, process: &'a ProcessIdentity },
    Unknown,
}

/// Check immediately on the watchdog that owns the ChildGuard. The observation
/// for Reaped must come from that guard's recorded wait, never a path or PID
/// absence. A successful held match does not itself issue a reap receipt.
pub(super) fn authorize_reap(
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
pub(super) async fn wait_for_reap(
    receipt: oneshot::Receiver<Result<ScopedReap, ReapError>>,
    deadline: Instant,
) -> Result<ScopedReap, ReapError> {
    tokio::time::timeout_at(deadline, receipt)
        .await
        .map_err(|_| ReapError::TimedOut)?
        .map_err(|_| ReapError::Unknown)?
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
