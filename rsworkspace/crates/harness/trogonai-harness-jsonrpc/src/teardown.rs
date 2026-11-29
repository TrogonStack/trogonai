//! Taking a child down in the order that loses the least.
//!
//! Closing its input comes first, because a server that ends when its input
//! ends is stopped by that and by nothing else. Then it gets a window to finish
//! what it was saying; then, if it is still talking, it is terminated; and it is
//! always reaped, so nothing is left behind as a zombie.

use std::time::Duration;

use trogonai_harness_host::AttachedProcess;

use crate::connection::Seams;
use crate::deadline::Deadline;
use crate::frame::{FrameReader, Framing};

mod constants;
use constants::DRAIN_POLL;

/// How patiently a child is taken down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shutdown {
    /// Let it finish what it was saying, for at most this long.
    Graceful(Duration),
    /// Terminate it at once if it is still talking.
    Forced,
    /// Process exit: wait at most this long, without reading, then terminate.
    Immediate(Duration),
}

/// Closes the child's input, gives it the window `mode` allows, terminates it
/// if its output has not ended, and reaps it.
pub async fn close_child<F: Framing>(
    process: &mut dyn AttachedProcess,
    frames: &mut FrameReader<F>,
    seams: Seams<'_>,
    mode: Shutdown,
) {
    process.close_input().await;

    match mode {
        Shutdown::Graceful(grace) if !frames.ended() => {
            let deadline = Deadline::after(seams.clock, grace);
            let drain = Box::pin(frames.drain());
            let window = Box::pin(wait_until(seams, deadline));
            let _ = futures_util::future::select(drain, window).await;
        }
        Shutdown::Immediate(window) if !frames.ended() => {
            wait_until(seams, Deadline::after(seams.clock, window)).await;
        }
        Shutdown::Graceful(_) | Shutdown::Immediate(_) | Shutdown::Forced => {}
    }
    if !frames.ended() {
        process.terminate().await;
    }
    process.reap().await;
}

/// Waits until `deadline`, looking at the clock between short sleeps.
async fn wait_until(seams: Seams<'_>, deadline: Deadline) {
    while !deadline.expired(seams.clock) {
        seams.timer.sleep(DRAIN_POLL).await;
    }
}

#[cfg(test)]
mod tests;
