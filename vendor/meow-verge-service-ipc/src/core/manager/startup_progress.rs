//! Linux-only progress from the verified child on a private inherited pipe.
//! This does not grant readiness: the caller still secures the real controller.
use std::{io, os::fd::AsRawFd as _, time::Duration};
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
}

impl TrackedProgress {
    pub(super) fn new(reader: pipe::Receiver) -> Self {
        Self {
            reader,
            prefix: Vec::with_capacity(24),
            overflow: false,
        }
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
                if self.prefix.len().saturating_add(read.len()) <= 24 {
                    self.prefix.extend_from_slice(read);
                } else {
                    self.overflow = true;
                }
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

pub(super) async fn bootstrap_deadline(mut reader: impl AsyncRead + Unpin, budget: Duration) -> io::Result<Instant> {
    tokio::time::timeout(budget, expect_frame(&mut reader, b"waiting\n"))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "core did not report initial startup progress"))??;
    // Only the explicitly typed waiting phase has no cutoff; caller monitors
    // the child's exit and the owner's shutdown concurrently.
    expect_frame(&mut reader, b"bootstrapping\n").await?;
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
mod tests {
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
