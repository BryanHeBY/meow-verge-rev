use clash_verge_logging::{Type, logging};
use tokio::signal::unix::{SignalKind, signal};

use crate::{RUNTIME, SHUTDOWN_LATCH};

pub fn register<F, Fut>(f: F)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    if let Some(Some(rt)) = RUNTIME.get() {
        let receivers = {
            let _runtime = rt.enter();
            let sigterm = match signal(SignalKind::terminate()) {
                Ok(s) => s,
                Err(e) => {
                    logging!(error, Type::SystemSignal, "Failed to register SIGTERM: {}", e);
                    return;
                }
            };
            #[cfg(target_os = "linux")]
            let sigint = match signal(SignalKind::interrupt()) {
                Ok(s) => s,
                Err(e) => {
                    logging!(error, Type::SystemSignal, "Failed to register SIGINT: {}", e);
                    return;
                }
            };
            #[cfg(target_os = "linux")]
            let sighup = match signal(SignalKind::hangup()) {
                Ok(s) => s,
                Err(e) => {
                    logging!(error, Type::SystemSignal, "Failed to register SIGHUP: {}", e);
                    return;
                }
            };

            #[cfg(target_os = "linux")]
            let receivers = (sigterm, sigint, sighup);
            #[cfg(target_os = "macos")]
            let receivers = sigterm;
            receivers
        };
        rt.spawn(async move {
            #[cfg(target_os = "linux")]
            let (mut sigterm, mut sigint, mut sighup) = receivers;
            #[cfg(target_os = "macos")]
            let mut sigterm = receivers;
            loop {
                #[cfg(target_os = "linux")]
                let signal_name;
                #[cfg(target_os = "macos")]
                let signal_name = "SIGTERM";
                #[cfg(target_os = "macos")]
                if sigterm.recv().await.is_none() {
                    break;
                }
                #[cfg(target_os = "linux")]
                tokio::select! {
                    _ = sigterm.recv() => {
                        signal_name = "SIGTERM";
                    }
                    _ = sigint.recv() => {
                        signal_name = "SIGINT";
                    }
                    _ = sighup.recv() => {
                        signal_name = "SIGHUP";
                    }
                    else => {
                        break;
                    }
                }

                if !SHUTDOWN_LATCH.try_begin() {
                    logging!(
                        info,
                        Type::SystemSignal,
                        "Already shutting down, ignoring repeated signal: {}",
                        signal_name
                    );
                    continue;
                }
                logging!(info, Type::SystemSignal, "Caught signal {}", signal_name);

                f().await;
                SHUTDOWN_LATCH.finish();
            }
        });
    } else {
        logging!(
            error,
            Type::SystemSignal,
            "register shutdown signal failed, RUNTIME is not available"
        );
    }
}
