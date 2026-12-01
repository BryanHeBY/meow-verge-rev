//! Linux-only progress from the verified child on a private inherited pipe.
//! This does not grant readiness: the caller still secures the real controller.
use std::{io, os::fd::AsRawFd as _, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt as _},
    net::unix::pipe,
    process::Command,
    time::Instant,
};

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

#[cfg(test)]
mod tests {
    use super::{Duration, Instant, bootstrap_deadline};
    use std::io::ErrorKind;
    use tokio::io::{AsyncWriteExt as _, duplex};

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
