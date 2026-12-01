//! Linux-only progress from the verified child on a private inherited pipe.
//! This does not grant readiness: the caller still secures the real controller.
const MAX_TRACKED_PROGRESS: usize = b"waiting\nwaiting-tun\nbootstrapping\n".len();
use std::{
    io,
    os::fd::AsRawFd as _,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _},
    net::unix::pipe,
    process::Command,
    time::Instant,
};

/// Startup and shutdown consume the same anonymous pipe. Capture reads
/// synchronously with polling so cancellation cannot lose already-read bytes.
pub(super) struct TrackedProgress {
    reader: pipe::Receiver,
    prefix: Vec<u8>,
    overflow: bool,
    scoped_offer: Arc<AtomicBool>,
}

impl TrackedProgress {
    pub(super) fn new(reader: pipe::Receiver) -> Self {
        Self {
            reader,
            prefix: Vec::with_capacity(MAX_TRACKED_PROGRESS),
            overflow: false,
            scoped_offer: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A watcher admission with no durable stage must resume the same pipe.
    pub(super) fn replay(&mut self) -> impl AsyncRead + Unpin + '_ {
        std::io::Cursor::new(self.prefix.clone()).chain(self)
    }

    pub(super) fn scoped_offer_witness(&self) -> Arc<AtomicBool> {
        self.scoped_offer.clone()
    }

    pub(super) async fn prove_stopped_before_resources(
        &mut self,
        exit: std::process::ExitStatus,
        deadline: Instant,
    ) -> bool {
        if !exit.success() {
            return false;
        }
        // A read cap also avoids accepting an endless or inherited writer.
        tokio::time::timeout_at(deadline, async {
            loop {
                if self.overflow || !b"waiting\n".starts_with(&self.prefix) {
                    return false;
                }
                match self.read_u8().await {
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return self.prefix == b"waiting\n",
                    Err(_) => return false,
                }
            }
        })
        .await
        .unwrap_or(false)
    }
}

impl AsyncRead for TrackedProgress {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        dst: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let before = dst.filled().len();
        match std::pin::Pin::new(&mut self.reader).poll_read(cx, dst) {
            std::task::Poll::Ready(Ok(())) => {
                let read = &dst.filled()[before..];
                if self.prefix.len().saturating_add(read.len()) <= MAX_TRACKED_PROGRESS {
                    self.prefix.extend_from_slice(read);
                } else {
                    self.overflow = true;
                }
                self.scoped_offer.store(
                    !read.is_empty() && !self.overflow && self.prefix == b"waiting\nwaiting-tun\n",
                    Ordering::Release,
                );
                std::task::Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

pub(super) fn attach(command: &mut Command) -> io::Result<(pipe::Sender, pipe::Receiver)> {
    let (writer, reader) = pipe::pipe()?;
    let fd = writer.as_raw_fd();
    if fd < 3 {
        return Err(io::Error::other("startup progress pipe overlaps standard I/O"));
    }
    command.arg("--startup-progress-fd").arg(fd.to_string());
    // Both ends start CLOEXEC. Only the writer crosses the exec, and only
    // in this fork (never change the supervisor's descriptor). The core
    // marks it CLOEXEC again immediately on adoption.
    unsafe {
        command.pre_exec(move || {
            if platform_lib::fcntl(fd, platform_lib::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((writer, reader))
}

// Prototype for core 194ef34. Not registered by the production watchdog:
// an older core must never receive this descriptor or command.
#[allow(dead_code, reason = "scoped transport is not yet connected to the packaged watchdog")]
pub(in crate::core) mod tun_cancel_candidate {
    use super::*;
    use crate::core::manager::retained_stop::{ExpectedChild, LaunchIdentity, ObservedChild, authorize_reap};
    use crate::core::process::process_identity;
    use tokio::io::AsyncWriteExt as _;

    // Construction is private to the watchdog transport after a positive
    // bounded transcript, EOF, and wait on the same owned child.
    #[derive(Debug)]
    pub(in crate::core) struct ScopedTunOffReceipt(ExpectedChild);

    impl ScopedTunOffReceipt {
        pub(in crate::core) fn target(&self) -> &ExpectedChild {
            &self.0
        }
    }

    /// Only an exact bootstrap transcript may release the restart fence
    /// after an OFF attempt fails to obtain a cancellation receipt.
    #[derive(Debug)]
    pub(in crate::core) struct ScopedTunRouteWon(ExpectedChild);

    impl ScopedTunRouteWon {
        pub(in crate::core) fn target(&self) -> &ExpectedChild {
            &self.0
        }
    }

    pub(in crate::core::manager) async fn prove_route_won(
        child: &tokio::process::Child,
        progress: &mut TrackedProgress,
        expected: &ExpectedChild,
        launch: &LaunchIdentity,
        deadline: Instant,
    ) -> io::Result<ScopedTunRouteWon> {
        tokio::time::timeout_at(deadline, async {
            const ROUTE_TRANSCRIPTS: [&[u8]; 2] =
                [b"waiting\nbootstrapping\n", b"waiting\nwaiting-tun\nbootstrapping\n"];
            loop {
                if progress.overflow || !ROUTE_TRANSCRIPTS.iter().any(|wire| wire.starts_with(&progress.prefix)) {
                    return Err(io::Error::other("unexpected route-won transcript"));
                }
                if ROUTE_TRANSCRIPTS.contains(&progress.prefix.as_slice()) {
                    break;
                }
                progress.read_u8().await?;
            }
            if !matches!(progress.read_u8().await, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof) {
                return Err(io::Error::other("route-won proof must end at EOF"));
            }
            verify_owned_child(child, expected, launch)?;
            Ok(ScopedTunRouteWon(expected.clone()))
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "route-won proof did not finish"))?
    }

    fn verify_owned_child(
        child: &tokio::process::Child,
        expected: &ExpectedChild,
        launch: &LaunchIdentity,
    ) -> io::Result<()> {
        let pid = child.id().ok_or_else(|| io::Error::other("owned child has exited"))?;
        let identity = process_identity(pid)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("cannot witness owned child"))?;
        authorize_reap(
            expected,
            launch,
            ObservedChild::Held {
                pid,
                process: &identity,
            },
        )
        .map_err(|_| io::Error::other("pending TUN target no longer identifies the owned child"))?;
        Ok(())
    }

    pub(in crate::core::manager) fn attach(command: &mut Command) -> io::Result<(pipe::Receiver, pipe::Sender)> {
        let (writer, reader) = pipe::pipe()?;
        let fd = reader.as_raw_fd();
        if fd < 3 {
            return Err(io::Error::other("startup cancel pipe overlaps standard I/O"));
        }
        command.arg("--startup-cancel-fd").arg(fd.to_string());
        // SAFETY: only the owned read endpoint crosses exec; do not modify
        // the parent descriptor's flags or inherit the command writer.
        unsafe {
            command.pre_exec(move || {
                if platform_lib::fcntl(fd, platform_lib::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok((reader, writer))
    }

    async fn complete_prefix(progress: &mut TrackedProgress, expected: &[u8]) -> io::Result<()> {
        loop {
            if progress.overflow || !expected.starts_with(&progress.prefix) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected scoped TUN startup transcript",
                ));
            }
            if progress.prefix == expected {
                return Ok(());
            }
            progress.read_u8().await?;
        }
    }

    /// This transfer can never signal or kill a process. If bootstrapping
    /// raced the offer, the core closes its command reader and no receipt
    /// is granted even if a pipe write reached its buffer.
    pub(in crate::core::manager) async fn cancel_pending_tun(
        child: &mut tokio::process::Child,
        progress: &mut TrackedProgress,
        mut writer: pipe::Sender,
        expected: &ExpectedChild,
        launch: &LaunchIdentity,
        deadline: Instant,
    ) -> io::Result<ScopedTunOffReceipt> {
        tokio::time::timeout_at(deadline, async {
            // Readiness may already have consumed a partial offer.
            complete_prefix(progress, b"waiting\nwaiting-tun\n").await?;
            verify_owned_child(child, expected, launch)?;
            writer.write_all(b"cancel-tun\n").await?;
            drop(writer);
            complete_prefix(progress, b"waiting\nwaiting-tun\ncancelled-tun\n").await?;
            if !matches!(progress.read_u8().await, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof) {
                return Err(io::Error::other("pending TUN proof must end at EOF"));
            }
            if !child.wait().await?.success() {
                return Err(io::Error::other("owned child did not exit gracefully"));
            }
            Ok(ScopedTunOffReceipt(expected.clone()))
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "scoped TUN cancellation was not confirmed"))?
    }
}

async fn expect_frame(reader: &mut (impl AsyncRead + Unpin), expected: &[u8]) -> io::Result<()> {
    let mut frame = [0; 16];
    for n in 0..frame.len() {
        frame[n] = reader.read_u8().await?;
        if frame[n] == b'\n' {
            return if &frame[..=n] == expected {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected startup progress frame",
                ))
            };
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "startup progress frame exceeds 16 bytes",
    ))
}

#[cfg(test)]
pub(super) async fn bootstrap_deadline(reader: impl AsyncRead + Unpin, budget: Duration) -> io::Result<Instant> {
    bootstrap_deadline_for_launch(reader, budget, false).await
}

/// Taking the optional frame is not an admission grant. Only an attested
/// launch that owns a dedicated cancel pipe can allow this wire extension.
pub(super) async fn bootstrap_deadline_for_launch(
    mut reader: impl AsyncRead + Unpin,
    budget: Duration,
    allow_scoped_offer: bool,
) -> io::Result<Instant> {
    tokio::time::timeout(budget, expect_frame(&mut reader, b"waiting\n"))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "core did not report initial startup progress"))??;
    // Only the explicitly typed waiting phase has no cutoff; caller monitors
    // the child's exit and the owner's shutdown concurrently.
    match reader.read_u8().await? {
        b'b' => expect_frame(&mut reader, b"ootstrapping\n").await?,
        b'w' if allow_scoped_offer => {
            expect_frame(&mut reader, b"aiting-tun\n").await?;
            expect_frame(&mut reader, b"bootstrapping\n").await?;
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected startup progress frame",
            ));
        }
    }
    let deadline = Instant::now() + budget;
    tokio::time::timeout_at(deadline, async {
        match reader.read_u8().await {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "startup progress pipe has trailing bytes",
            )),
        }
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "startup progress pipe did not close"))??;
    Ok(deadline)
}

/// With packaged Meow 488124b, startup cannot construct TUN/listeners or
/// touch host DNS/routing before a complete bootstrapping frame is written.
/// Prove the negative only after the exact child exits successfully and its
/// original private progress stream has been read from its first byte to EOF.
/// Neither a progress snapshot nor an absent PID/socket substitutes for this.
#[cfg(test)]
async fn prove_pre_resource_stop(
    mut transcript: impl AsyncRead + Unpin,
    exact_child_exit: std::process::ExitStatus,
    deadline: Instant,
) -> io::Result<()> {
    const WAITING: &[u8] = b"waiting\n";
    if !exact_child_exit.success() {
        return Err(io::Error::other("exact child did not exit successfully"));
    }
    tokio::time::timeout_at(deadline, async {
        expect_frame(&mut transcript, WAITING).await?;
        match transcript.read_u8().await {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "startup may have crossed the resource boundary",
            )),
        }
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "startup transcript EOF not proven"))?
}

#[cfg(test)]
pub(in crate::core) mod tests {
    use super::{Duration, Instant, bootstrap_deadline};
    use std::io::ErrorKind;
    use tokio::io::{AsyncWriteExt as _, duplex};

    #[test]
    fn supervised_progress_fixture_child() {
        use std::{io::Write as _, os::fd::FromRawFd as _};
        let Ok(mode) = std::env::var("MVR_TEST_STARTUP_PROGRESS_CHILD") else {
            return;
        };
        if mode == "descendant" {
            // Bounded even after its direct supervisor exits.
            std::thread::sleep(Duration::from_millis(600));
            return;
        }
        let fd: i32 = std::env::var("MVR_TEST_STARTUP_PROGRESS_FD").unwrap().parse().unwrap();
        // The parent fixture reserved and transferred this exact FD.
        let mut pipe_writer = unsafe { std::fs::File::from_raw_fd(fd) };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut termination = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            if mode == "inherited" {
                let mut descendant = tokio::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "core::manager::startup_progress::tests::supervised_progress_fixture_child",
                    ])
                    .env("MVR_TEST_STARTUP_PROGRESS_CHILD", "descendant")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap();
                tokio::spawn(async move {
                    let _ = descendant.wait().await;
                });
            }
            pipe_writer.write_all(b"waiting\n").unwrap();
            termination.recv().await.unwrap();
            if mode == "race" {
                pipe_writer.write_all(b"bootstrapping\n").unwrap();
            }
        });
    }

    #[test]
    fn scoped_tun_protocol_fixture_child() {
        use std::{io::Write as _, os::fd::FromRawFd as _};
        let Ok(mode) = std::env::var("MVR_TEST_SCOPED_TUN_CHILD") else {
            return;
        };
        let mut args = std::env::args().skip_while(|arg| arg != "--").skip(1);
        let mut read = |name| {
            assert_eq!(args.next().as_deref(), Some(name));
            args.next().unwrap().parse::<i32>().unwrap()
        };
        let progress = read("--startup-progress-fd");
        let cancel = read("--startup-cancel-fd");
        let mut output = unsafe { std::fs::File::from_raw_fd(progress) };
        let input = unsafe { std::os::fd::OwnedFd::from_raw_fd(cancel) };
        output.write_all(b"waiting\n").unwrap();
        if mode == "legacy" || mode == "early-held" || mode == "early-uncertain" {
            output.write_all(b"bootstrapping\n").unwrap();
        } else {
            output.write_all(b"waiting-tun\n").unwrap();
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            use tokio::io::AsyncReadExt as _;
            let mut input = tokio::net::unix::pipe::Receiver::from_owned_fd(input).unwrap();
            let mut command = Vec::new();
            input.read_to_end(&mut command).await.unwrap();
            match mode.as_str() {
                "clean" => {
                    assert_eq!(command, b"cancel-tun\n");
                    output.write_all(b"cancelled-tun\n").unwrap();
                }
                "late" => {
                    assert_eq!(command, b"cancel-tun\n");
                    output.write_all(b"bootstrapping\n").unwrap();
                }
                "late-held" => {
                    assert_eq!(command, b"cancel-tun\n");
                    output.write_all(b"bootstrapping\n").unwrap();
                    drop(output);
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
                "early-held" | "early-uncertain" => {
                    assert!(command.is_empty(), "no offer cannot receive a command");
                    drop(output);
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
                "stale" | "legacy" => assert!(command.is_empty()),
                _ => panic!("unexpected scoped TUN child fixture"),
            }
        });
    }

    pub(in crate::core) async fn acquire_receipt_with_fixture<F, Fut>(
        launch: super::super::retained_stop::LaunchIdentity,
        native_command: Option<tokio::process::Command>,
        before_command: F,
    ) -> anyhow::Result<super::tun_cancel_candidate::ScopedTunOffReceipt>
    where
        F: FnOnce(super::super::retained_stop::ExpectedChild) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {
        use super::super::retained_stop::ExpectedChild;
        use crate::core::process::process_identity;
        let exercise_retry = native_command.is_none();
        let mut command = match native_command {
            Some(command) => command,
            None => {
                let mut fixture = tokio::process::Command::new(std::env::current_exe()?);
                fixture
                    .args([
                        "--exact",
                        "core::manager::startup_progress::tests::scoped_tun_protocol_fixture_child",
                        "--",
                    ])
                    .env("MVR_TEST_SCOPED_TUN_CHILD", "clean");
                fixture
            }
        };
        command.kill_on_drop(true).stdout(std::process::Stdio::null());
        let (progress_writer, progress_reader) = super::attach(&mut command)?;
        let (cancel_reader, cancel_writer) = super::tun_cancel_candidate::attach(&mut command)?;
        let child = command.spawn()?;
        drop((progress_writer, cancel_reader));
        let pid = child.id().ok_or_else(|| anyhow::anyhow!("missing fixture PID"))?;
        let expected = ExpectedChild {
            pid,
            process: process_identity(pid)?.ok_or_else(|| anyhow::anyhow!("fixture process not found"))?,
            launch,
        };
        use super::super::{
            ChildGuard,
            qualified_off::{self, Next, Outcome, Request},
        };
        let mut guard = ChildGuard {
            child: Some(child),
            readers: Vec::new(),
            startup_progress: Some(super::TrackedProgress::new(progress_reader)),
            scoped_tun_cancel: Some(cancel_writer),
        };
        if exercise_retry {
            let progress = guard.startup_progress.as_mut().expect("fixture progress");
            super::expect_frame(progress, b"waiting\n").await?;
            super::expect_frame(progress, b"waiting-tun\n").await?;
            let (admitted, admission) = tokio::sync::oneshot::channel();
            let (durable, staged) = tokio::sync::oneshot::channel();
            let (reply, result) = tokio::sync::oneshot::channel();
            let (next, ()) = tokio::join!(
                qualified_off::act(
                    &mut guard,
                    Request {
                        target: expected.clone(),
                        deadline: Instant::now() + Duration::from_secs(2),
                        reply,
                        admitted,
                        staged,
                    },
                    &expected.launch
                ),
                async {
                    admission.await.expect("fixture admission");
                    drop(durable);
                },
            );
            assert!(matches!(next, Next::Retry));
            assert!(matches!(result.await?, Outcome::NotApplied));
            assert_eq!(guard.child.as_ref().and_then(|child| child.id()), Some(pid));
            assert!(guard.scoped_tun_cancel.is_some());
        }
        before_command(expected.clone()).await?;
        let (admitted, admission) = tokio::sync::oneshot::channel();
        let (durable, staged) = tokio::sync::oneshot::channel();
        let (reply, result) = tokio::sync::oneshot::channel();
        let (next, ()) = tokio::join!(
            qualified_off::act(
                &mut guard,
                Request {
                    target: expected.clone(),
                    deadline: Instant::now() + Duration::from_secs(2),
                    reply,
                    admitted,
                    staged,
                },
                &expected.launch
            ),
            async {
                admission.await.expect("fixture admission");
                durable
                    .send(qualified_off::StageDecision::Durable)
                    .expect("fixture durable decision");
            },
        );
        assert!(matches!(next, Next::Exited));
        let Outcome::Off(receipt) = result.await? else {
            anyhow::bail!("same held child did not grant scoped OFF");
        };
        Ok(receipt)
    }

    pub(in crate::core) async fn acquire_route_won_with_fixture<F, Fut>(
        launch: super::super::retained_stop::LaunchIdentity,
        mode: &str,
        before_command: F,
    ) -> anyhow::Result<super::tun_cancel_candidate::ScopedTunRouteWon>
    where
        F: FnOnce(super::super::retained_stop::ExpectedChild) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {
        use super::super::retained_stop::ExpectedChild;
        use crate::core::process::process_identity;
        let mut command = tokio::process::Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                "core::manager::startup_progress::tests::scoped_tun_protocol_fixture_child",
                "--",
            ])
            .env("MVR_TEST_SCOPED_TUN_CHILD", mode)
            .kill_on_drop(true)
            .stdout(std::process::Stdio::null());
        let (progress_writer, progress_reader) = super::attach(&mut command)?;
        let (cancel_reader, cancel_writer) = super::tun_cancel_candidate::attach(&mut command)?;
        let child = command.spawn()?;
        drop((progress_writer, cancel_reader));
        let pid = child.id().ok_or_else(|| anyhow::anyhow!("missing fixture PID"))?;
        let expected = ExpectedChild {
            pid,
            process: process_identity(pid)?.ok_or_else(|| anyhow::anyhow!("fixture process not found"))?,
            launch,
        };
        use super::super::{
            ChildGuard,
            qualified_off::{self, Next, Outcome, Request, StageDecision},
        };
        let mut guard = ChildGuard {
            child: Some(child),
            readers: Vec::new(),
            startup_progress: Some(super::TrackedProgress::new(progress_reader)),
            scoped_tun_cancel: Some(cancel_writer),
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let (reply, result) = tokio::sync::oneshot::channel();
        let (admitted, admission) = tokio::sync::oneshot::channel();
        let (durable, staged) = tokio::sync::oneshot::channel();
        let request = Request {
            target: expected.clone(),
            deadline,
            reply,
            admitted,
            staged,
        };
        let (decision, staged_result) =
            tokio::join!(qualified_off::act(&mut guard, request, &expected.launch), async {
                admission.await.expect("watchdog admitted fixture");
                // Let the competing route pass while the durable decision
                // has not been released. A reserved slot alone is not proof.
                tokio::time::sleep(Duration::from_millis(20)).await;
                before_command(expected.clone()).await?;
                let decision = if mode == "early-uncertain" {
                    StageDecision::WriteUncertain
                } else {
                    StageDecision::Durable
                };
                durable.send(decision).expect("watchdog waits for durable stage");
                Ok::<_, anyhow::Error>(())
            },);
        staged_result?;
        assert!(matches!(decision, Next::RouteWon));
        let Outcome::RouteWon(proof) = result.await? else {
            anyhow::bail!("route-won watchdog cannot grant OFF");
        };
        let child = guard
            .child
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("route-won lost child ownership"))?;
        anyhow::ensure!(child.try_wait()?.is_none(), "route-won fixture did not preserve child");
        child.kill().await?; // Test harness teardown only.
        Ok(proof)
    }

    #[tokio::test]
    async fn scoped_tun_command_requires_offer_identity_and_complete_receipt() -> anyhow::Result<()> {
        use super::super::retained_stop::{ExpectedChild, LaunchIdentity};
        use crate::core::process::process_identity;
        use tokio::io::AsyncReadExt as _;
        use tokio::process::Command;
        for (mode, consumed, success) in [
            ("clean", 0, true),
            ("clean", 8, true),
            ("clean", 11, true),
            ("clean", 20, true),
            ("late", 8, false),
            ("legacy", 0, false),
            ("stale", 11, false),
        ] {
            let launch = || LaunchIdentity {
                owner_key: "fixture".into(),
                owner_generation: 1,
                desired_generation: 2,
            };
            let mut command = Command::new(std::env::current_exe()?);
            command
                .args([
                    "--exact",
                    "core::manager::startup_progress::tests::scoped_tun_protocol_fixture_child",
                    "--",
                ])
                .env("MVR_TEST_SCOPED_TUN_CHILD", mode)
                .kill_on_drop(true)
                .stdout(std::process::Stdio::null());
            let (progress_writer, progress_reader) = super::attach(&mut command)?;
            let (cancel_reader, cancel_writer) = super::tun_cancel_candidate::attach(&mut command)?;
            let mut child = command.spawn()?;
            drop((progress_writer, cancel_reader));
            let pid = child.id().unwrap();
            let mut process = process_identity(pid)?.unwrap();
            if mode == "stale" {
                process.started_at += 1;
            }
            let target = ExpectedChild {
                pid,
                process,
                launch: launch(),
            };
            let mut progress = super::TrackedProgress::new(progress_reader);
            let mut prior = vec![0; consumed];
            tokio::time::timeout(Duration::from_secs(2), progress.read_exact(&mut prior)).await??;
            let result = super::tun_cancel_candidate::cancel_pending_tun(
                &mut child,
                &mut progress,
                cancel_writer,
                &target,
                &launch(),
                Instant::now() + Duration::from_secs(2),
            )
            .await;
            assert_eq!(result.is_ok(), success, "{mode}: {result:?}");
            let exit = tokio::time::timeout(Duration::from_secs(2), child.wait()).await??;
            assert!(exit.success(), "{mode} child should not be signalled");
        }
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_supervised_child_keeps_its_original_pipe_and_exit() -> anyhow::Result<()> {
        use std::os::fd::AsRawFd as _;
        use tokio::{net::unix::pipe, process::Command};
        for (mode, expected) in [("clean", true), ("race", false), ("inherited", false)] {
            let (writer, reader) = pipe::pipe()?;
            let fd = writer.as_raw_fd();
            let mut command = Command::new(std::env::current_exe()?);
            command
                .args([
                    "--exact",
                    "core::manager::startup_progress::tests::supervised_progress_fixture_child",
                ])
                .env("MVR_TEST_STARTUP_PROGRESS_CHILD", mode)
                .env("MVR_TEST_STARTUP_PROGRESS_FD", fd.to_string())
                .kill_on_drop(true)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            // SAFETY: clear CLOEXEC only in this fixture fork, on the one writer.
            unsafe {
                command.pre_exec(move || {
                    if platform_lib::fcntl(fd, platform_lib::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                })
            };
            let mut child = command.spawn()?;
            drop(writer);
            let mut trace = super::TrackedProgress::new(reader);
            tokio::time::timeout(Duration::from_secs(2), super::expect_frame(&mut trace, b"waiting\n")).await??;
            // The readiness phase already consumed the first line. A route
            // can now arrive just before the held child processes SIGTERM.
            let exit = super::super::stop_child(&mut child, Duration::from_secs(2)).await?;
            assert!(
                exit.success(),
                "fixture mode {mode} did not exit through its TERM handler"
            );
            let deadline = Instant::now() + Duration::from_millis(100);
            assert_eq!(
                trace.prove_stopped_before_resources(exit, deadline).await,
                expected,
                "{mode}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn stopped_waiting_needs_complete_exact_progress_and_a_successful_wait() {
        use std::os::unix::process::ExitStatusExt as _;
        use std::process::ExitStatus;

        for (transcript, wait_status, succeeds) in [
            (b"waiting\n".as_slice(), 0, true),
            (b"waiting\n".as_slice(), 15, false),
            (b"waiting\n".as_slice(), 9, false),
            (b"waiting\n".as_slice(), 1 << 8, false),
            (b"waiting\nbootstrapping\n".as_slice(), 0, false),
            (b"waiting\nbootstr".as_slice(), 0, false),
            (b"waiting".as_slice(), 0, false),
            (b"".as_slice(), 0, false),
        ] {
            let deadline = Instant::now() + Duration::from_secs(1);
            assert_eq!(
                super::prove_pre_resource_stop(transcript, ExitStatus::from_raw(wait_status), deadline)
                    .await
                    .is_ok(),
                succeeds,
            );
        }

        let (mut writer, reader) = duplex(32);
        writer.write_all(b"waiting\n").await.unwrap();
        assert_eq!(
            super::prove_pre_resource_stop(reader, ExitStatus::from_raw(0), Instant::now())
                .await
                .unwrap_err()
                .kind(),
            ErrorKind::TimedOut,
        );
    }

    #[tokio::test]
    async fn start_progress_requires_ordered_bounded_frames_and_distinguishes_eof() {
        for (input, expected) in [
            (b"bootstrapping\n".as_slice(), ErrorKind::InvalidData),
            (b"waiting\n", ErrorKind::UnexpectedEof),
            (b"waiting\nwaiting\n", ErrorKind::InvalidData),
            (b"waiting\nbootstrapping\nx", ErrorKind::InvalidData),
            (b"0123456789abcdef", ErrorKind::InvalidData),
        ] {
            assert_eq!(
                bootstrap_deadline(input, Duration::from_secs(1))
                    .await
                    .unwrap_err()
                    .kind(),
                expected
            );
        }
        let deadline = bootstrap_deadline(b"waiting\nbootstrapping\n".as_slice(), Duration::from_secs(1))
            .await
            .unwrap();
        assert!(deadline > Instant::now());
    }

    #[tokio::test]
    async fn waiting_outlasts_handshake_budget_but_initial_silence_does_not() {
        let budget = Duration::from_millis(20);
        let (_silence, silent_reader) = duplex(32);
        assert_eq!(
            bootstrap_deadline(silent_reader, budget).await.unwrap_err().kind(),
            ErrorKind::TimedOut
        );

        let (mut writer, reader) = duplex(32);
        writer.write_all(b"waiting\n").await.unwrap();
        let mut waiting = Box::pin(bootstrap_deadline(reader, budget));
        assert!(tokio::time::timeout(budget * 2, &mut waiting).await.is_err());
        writer.write_all(b"bootstrapping\n").await.unwrap();
        drop(writer);
        assert!(waiting.await.unwrap() > Instant::now());
    }
}
