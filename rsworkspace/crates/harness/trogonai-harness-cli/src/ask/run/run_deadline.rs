//! Bounds one headless `trogonai-agent ask` run by `--max-duration`.
//!
//! The deadline does not stop the run itself: it cancels the run's token, the
//! same one a caught signal cancels, so every await already parked on that
//! token wakes and the run unwinds through its ordinary cancellation path. The
//! flag it leaves is what tells that ending apart from a person's interrupt.

mod constants;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use constants::POLL_INTERVAL;
use trogonai_harness_agent::run_clock::RunClock;
use trogonai_harness_host::cancel::CancelToken;

/// How long a run was given, and when that time began.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TimeLimit {
    limit: Duration,
    started: Instant,
}

impl TimeLimit {
    /// The same limit on the host clock the turn reads, which says `now`.
    pub(crate) fn on_host_clock(self, now: Duration) -> RunClock {
        RunClock::new(now.saturating_sub(self.started.elapsed()), self.limit)
    }
}

/// An armed deadline for one run; dropping it disarms it.
pub(crate) struct RunDeadline {
    time: TimeLimit,
    expired: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RunDeadline {
    /// Cancels `cancel` once `limit` has passed, unless disarmed first.
    ///
    /// A watcher thread that cannot be started leaves the run unbounded rather
    /// than refusing it, and says so through [`Self::armed`].
    pub(crate) fn arm(limit: Duration, cancel: CancelToken) -> Self {
        let expired = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let (marks, watching) = (Arc::clone(&expired), Arc::clone(&stopped));
        let started = Instant::now();
        let thread = std::thread::Builder::new()
            .name("trogonai-ask-deadline".to_owned())
            .spawn(move || {
                while !watching.load(Ordering::Acquire) {
                    if started.elapsed() >= limit {
                        // The mark goes first, so whoever wakes on the cancel
                        // already sees why.
                        marks.store(true, Ordering::Release);
                        cancel.cancel();
                        return;
                    }
                    std::thread::sleep(POLL_INTERVAL.min(limit));
                }
            })
            .ok();
        Self {
            time: TimeLimit { limit, started },
            expired,
            stopped,
            thread,
        }
    }

    /// The limit this deadline holds the run to, when it is holding it to one.
    pub(crate) fn time_limit(&self) -> Option<TimeLimit> {
        self.armed().then_some(self.time)
    }

    /// Whether a watcher is running for this deadline.
    pub(crate) fn armed(&self) -> bool {
        self.thread.is_some()
    }

    /// Stops watching, and reports whether the deadline had already passed.
    pub(crate) fn disarm(&mut self) -> bool {
        self.stopped.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.expired.load(Ordering::Acquire)
    }
}

impl Drop for RunDeadline {
    fn drop(&mut self) {
        let _ = self.disarm();
    }
}

#[cfg(test)]
mod tests;
