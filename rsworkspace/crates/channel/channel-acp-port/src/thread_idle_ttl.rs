#[cfg(test)]
mod tests;

use std::num::NonZeroU64;
use std::time::Duration;

use crate::constants::DEFAULT_THREAD_IDLE_HOURS;

/// How long a thread's conversation may go quiet before the bridge forgets
/// it: releases its agent session and drops its binding and record, so a later
/// message there starts afresh. Threads accumulate one conversation per
/// exchange ever started, and nothing else would ever let them go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadIdleTtl(NonZeroU64);

impl ThreadIdleTtl {
    pub fn as_secs(self) -> u64 {
        self.0.get().saturating_mul(60 * 60)
    }

    /// The moment (Unix seconds) before which a thread last active counts as
    /// idle, seen from `now`.
    pub fn idle_since(self, now: i64) -> i64 {
        now.saturating_sub(i64::try_from(self.as_secs()).unwrap_or(i64::MAX))
    }

    /// How often to look for idle threads: a small fraction of the TTL, so a
    /// thread is forgotten soon after it passes it, but no more than hourly
    /// and no less than a minute apart.
    pub fn sweep_every(self) -> Duration {
        Duration::from_secs(self.as_secs() / 24).clamp(Duration::from_secs(60), Duration::from_secs(60 * 60))
    }
}

impl Default for ThreadIdleTtl {
    fn default() -> Self {
        Self(DEFAULT_THREAD_IDLE_HOURS)
    }
}

impl std::str::FromStr for ThreadIdleTtl {
    type Err = std::num::ParseIntError;

    /// A whole number of hours.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        raw.parse().map(Self)
    }
}
