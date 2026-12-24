//! One line out to a local socket, one line back.
//!
//! [`trogonai_harness_host::LineSocket`] over
//! [`std::os::unix::net::UnixStream`]: connect, write the line, then read
//! until the peer's answering newline, its hangup, or the reply budget runs
//! out. The answer is read only so that it arrives before the next line is
//! sent; its contents are discarded.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use trogonai_harness_host::{LineSocket, LineSocketError};

use crate::unix_socket::{READ_POLL_INTERVAL, set_read_deadline, yield_once};

/// A line socket that reaches Unix-domain sockets on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeLineSocket;

impl NativeLineSocket {
    /// A line socket that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl LineSocket for NativeLineSocket {
    async fn exchange(&self, path: &Path, line: &str, reply_budget: Duration) -> Result<(), LineSocketError> {
        let deadline = Instant::now() + reply_budget;
        let mut stream = UnixStream::connect(path).map_err(|error| match error.kind() {
            io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound => {
                LineSocketError::NotConnected(path.display().to_string())
            }
            _ => failed(error),
        })?;
        // A peer that stops reading must not hold the caller past its budget.
        stream
            .set_write_timeout(Some(reply_budget.max(Duration::from_millis(1))))
            .map_err(failed)?;
        stream.write_all(line.as_bytes()).map_err(failed)?;
        if !line.ends_with('\n') {
            stream.write_all(b"\n").map_err(failed)?;
        }
        await_answer(&mut stream, deadline).await
    }
}

/// Reads until the answer's newline, the peer's hangup, or `deadline`.
///
/// Only a broken socket is a failure: silence and hangup both mean the line
/// was delivered, which is all the caller waits for. Each read is bounded by
/// [`READ_POLL_INTERVAL`] so a silent peer cannot hold the executor for the
/// whole budget.
async fn await_answer(stream: &mut UnixStream, deadline: Instant) -> Result<(), LineSocketError> {
    let mut buffer = [0_u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        set_read_deadline(stream, READ_POLL_INTERVAL.min(remaining)).map_err(failed)?;
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) if buffer[..count].contains(&b'\n') => return Ok(()),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                yield_once().await;
            }
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => return Ok(()),
            Err(error) => return Err(failed(error)),
        }
    }
}

fn failed(error: io::Error) -> LineSocketError {
    LineSocketError::Failed(error.to_string())
}

#[cfg(test)]
mod tests;
