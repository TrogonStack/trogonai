use std::time::Duration;

use crate::constants::{LIVE_READ_INTERVAL, LIVE_READ_MAX_BACKOFF};

/// When the next live registration read is due, and which outcomes are worth logging.
///
/// Reads run every [`LIVE_READ_INTERVAL`] while they succeed. Each consecutive failure doubles the delay, up to
/// [`LIVE_READ_MAX_BACKOFF`], so a bucket that is missing at startup is not asked for every second. A failure is worth
/// logging only when its kind differs from the previous failure's, and a success only when it ends a run of failures.
#[derive(Debug, Default)]
pub struct LiveReadBackoff {
    failures: u32,
    reason: Option<&'static str>,
}

impl LiveReadBackoff {
    pub fn new() -> Self {
        Self::default()
    }

    /// How long to wait before the next read.
    pub fn delay(&self) -> Duration {
        let factor = 1_u32 << self.failures.min(16);
        LIVE_READ_INTERVAL.saturating_mul(factor).min(LIVE_READ_MAX_BACKOFF)
    }

    /// Records a failed read of kind `reason`; returns whether it is a new kind of failure.
    pub fn failed(&mut self, reason: &'static str) -> bool {
        self.failures = self.failures.saturating_add(1);
        self.reason.replace(reason) != Some(reason)
    }

    /// Records a successful read; returns whether it ends a run of failures.
    pub fn succeeded(&mut self) -> bool {
        self.failures = 0;
        self.reason.take().is_some()
    }
}

#[cfg(test)]
mod tests;
