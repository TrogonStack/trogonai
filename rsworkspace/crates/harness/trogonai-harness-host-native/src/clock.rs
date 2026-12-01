//! The machine's own clocks.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use trogonai_harness_host::{Clock, Timer};

mod constants;
use constants::SLEEP_SLICE;

/// Wall-clock time from the operating system, and monotonic time from a start
/// this clock remembers.
///
/// [`Clock::elapsed`] uses a monotonic clock so elapsed durations cannot move backward.
#[derive(Debug, Clone)]
pub struct SystemClock {
    started: Instant,
}

impl SystemClock {
    /// A clock whose monotonic zero is now.
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

/// A timer that sleeps in slices, yielding the executor between them.
///
/// Mirrors `io.sleep`, which is `std.Thread.sleep` behind an ambient `std.Io`.
/// Sleeping the whole duration in one call would be the direct translation, and
/// it is wrong for every caller that races a sleep against another future: the
/// raced operation is polled once, and if it is waiting on a thread of its own
/// it is never polled again, so the sleep always wins and the operation is
/// reported as having missed a deadline it actually met. Yielding between
/// slices is what lets that thread's answer be collected. This still occupies
/// the calling thread for a slice at a time, so a runtime with a native timer
/// should supply its own implementation.
#[derive(Debug, Clone, Copy, Default)]
pub struct BlockingTimer;

#[async_trait::async_trait]
impl Timer for BlockingTimer {
    async fn sleep(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        loop {
            YieldOnce(false).await;
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            std::thread::sleep(remaining.min(SLEEP_SLICE));
        }
    }
}

struct YieldOnce(bool);

impl Future for YieldOnce {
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

#[cfg(test)]
mod tests;
