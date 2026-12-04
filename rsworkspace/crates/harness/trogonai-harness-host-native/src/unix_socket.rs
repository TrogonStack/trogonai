//! Pieces every Unix-socket seam in this crate shares.
//!
//! The sockets are blocking, so a read that waits is bounded in short slices
//! with a yield between them: that keeps any one poll from holding the
//! executor long enough to starve its timers or delay a cancellation.

use std::io;
use std::os::unix::net::UnixStream;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

mod constants;
pub(crate) use constants::READ_POLL_INTERVAL;

struct YieldOnce(bool);

impl std::future::Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// Gives the executor one turn before continuing.
pub(crate) async fn yield_once() {
    YieldOnce(false).await;
}

/// Bounds the next read on `stream` by `within`.
///
/// macOS refuses new socket options once the peer has hung up, yet the bytes
/// it sent before hanging up are still there to read and the read cannot
/// block, so that refusal is no reason to drop them.
pub(crate) fn set_read_deadline(stream: &UnixStream, within: Duration) -> io::Result<()> {
    match stream.set_read_timeout(Some(within)) {
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
        other => other,
    }
}
