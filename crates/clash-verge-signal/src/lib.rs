//! Bridge Unix process signals into the app's quit flow.
//!
//! macOS handles desktop termination separately, but a raw SIGTERM does not
//! send an AppKit quit event. Linux also registers SIGINT and SIGHUP.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

use clash_verge_logging::{Type, logging};

mod unix;

pub(crate) static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
pub(crate) static SHUTDOWN_LATCH: ShutdownLatch = ShutdownLatch::new();

/// Serializes signal-triggered cleanups: a signal arriving while a quit
/// attempt is still in flight is dropped instead of overlapping it.
pub(crate) struct ShutdownLatch {
    is_cleaning_up: AtomicBool,
}

impl ShutdownLatch {
    const fn new() -> Self {
        Self {
            is_cleaning_up: AtomicBool::new(false),
        }
    }

    fn try_begin(&self) -> bool {
        self.is_cleaning_up
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn finish(&self) {
        self.is_cleaning_up.store(false, Ordering::Release);
    }
}

/// Spawns the signal loop on a dedicated runtime so it survives the
/// teardown of any app-owned runtime. The handler runs once per accepted
/// signal; the quit flow it invokes owns the exit-or-cancel decision.
pub fn register<F, Fut>(f: F)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    RUNTIME.get_or_init(|| match tokio::runtime::Runtime::new() {
        Ok(rt) => Some(rt),
        Err(e) => {
            logging!(
                info,
                Type::SystemSignal,
                "register shutdown signal failed, create tokio runtime error: {}",
                e
            );
            None
        }
    });

    unix::register(f);
}

#[cfg(test)]
mod tests {
    use super::ShutdownLatch;

    // Run in a subprocess: the production registration changes SIGTERM
    // handling for the process and must not change the test runner itself.
    #[test]
    fn sigterm_reaches_quit_callback() {
        use std::{
            io::{BufRead as _, BufReader, Write as _},
            process::{Command, Stdio},
            sync::mpsc,
            thread,
            time::{Duration, Instant},
        };

        const CHILD: &str = "MEOW_TEST_SIGTERM_BRIDGE_CHILD";
        const DEADLINE: Duration = Duration::from_secs(5);

        if std::env::var_os(CHILD).is_some() {
            super::register(|| async { std::process::exit(0) });
            println!("signal-bridge-ready");
            std::io::stdout().flush().expect("flush readiness marker");
            thread::sleep(DEADLINE.saturating_mul(3));
            std::process::exit(1);
        }

        let mut child = Command::new(std::env::current_exe().expect("test runner path"))
            .args(["--exact", "tests::sigterm_reaches_quit_callback", "--nocapture"])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .spawn()
            .expect("start isolated signal receiver");
        let stdout = child.stdout.take().expect("receiver output pipe");
        let (ready, observed) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.contains("signal-bridge-ready") {
                    let _ = ready.send(());
                    break;
                }
            }
        });

        let result = (|| {
            observed.recv_timeout(DEADLINE).ok()?;
            let sent = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status()
                .ok()?;
            if !sent.success() {
                return None;
            }
            let deadline = Instant::now() + DEADLINE;
            while Instant::now() < deadline {
                if let Some(status) = child.try_wait().ok()? {
                    return Some(status);
                }
                thread::sleep(Duration::from_millis(20));
            }
            None
        })();
        if result.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(
            result.is_some_and(|status| status.success()),
            "quit callback did not finish: {result:?}"
        );
    }

    #[test]
    fn finished_attempt_releases_latch_for_the_next_signal() {
        let latch = ShutdownLatch::new();

        assert!(latch.try_begin());
        assert!(!latch.try_begin());

        latch.finish();

        assert!(latch.try_begin());
    }
}
