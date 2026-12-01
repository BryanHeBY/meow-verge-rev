//! Until IPC exists, the retained child belongs to the watchdog rather than
//! blocking the manager and owner's lifecycle locks.
use std::{future::Future, time::Instant};
use tokio::sync::oneshot;

pub(super) enum PendingIpc<T> {
    Ready(T),
    Stopped(Option<Instant>),
}

pub(super) async fn wait<T>(
    readiness: impl Future<Output = T>,
    shutdown: &mut oneshot::Receiver<Option<Instant>>,
) -> PendingIpc<T> {
    tokio::select! {
        // An explicit shutdown must win if IPC reaches the socket in the same poll.
        biased;
        result = shutdown => PendingIpc::Stopped(result.unwrap_or(None)),
        result = readiness => PendingIpc::Ready(result),
    }
}

#[cfg(test)]
mod tests {
    use super::{PendingIpc, wait};
    use std::future::{pending, ready};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn pending_ipc_can_stop_without_a_controller_socket() {
        let (stop, mut shutdown) = oneshot::channel();
        let deadline = std::time::Instant::now();
        stop.send(Some(deadline)).unwrap();
        assert!(matches!(
            wait(pending::<()>(), &mut shutdown).await,
            PendingIpc::Stopped(Some(received)) if received == deadline
        ));
    }

    #[tokio::test]
    async fn stop_wins_over_simultaneous_ipc_readiness() {
        let (stop, mut shutdown) = oneshot::channel();
        stop.send(None).unwrap();
        assert!(matches!(
            wait(ready(42), &mut shutdown).await,
            PendingIpc::Stopped(None)
        ));
    }

    #[tokio::test]
    async fn ipc_readiness_completes_without_consuming_runtime_shutdown() {
        let (stop, mut shutdown) = oneshot::channel();
        assert!(matches!(wait(ready(42), &mut shutdown).await, PendingIpc::Ready(42)));
        stop.send(None).unwrap();
        assert_eq!(shutdown.await.unwrap(), None);
    }
}
