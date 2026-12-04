//! How much of a run's time is left, as the model is told it.
//!
//! A run bounded by a time limit is cut off wherever it stands when the limit
//! passes, and a model that does not know the limit is there plans as if it had
//! all the time it needs: a long build can be mid-refactor, with nothing
//! working, when the run stops. The model is told the limit when the run
//! starts, again at the halfway mark, and once more near the end, when it is
//! told to stop starting changes and leave what it has working.
//!
//! Each note stays in the turn's history beside the step it arrived with, so
//! it is sent only when the run enters a new phase rather than on every step.

use std::time::Duration;

use crate::constants::RUN_TIME_WIND_DOWN_SHARE;

/// A run that stops at a fixed time on the host's monotonic clock.
///
/// Read through [`trogonai_harness_host::Clock::elapsed`] rather than
/// `std::time::Instant`, which panics on the component target, where the host
/// owns every clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunClock {
    ends: Duration,
    limit: Duration,
}

/// How far through its time a run is, as far as what it is told changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    /// More than half the time is left.
    Ahead,
    /// Half or less is left, but more than the wind-down share.
    Halfway,
    /// Only the wind-down share is left.
    WindingDown,
}

impl RunClock {
    /// A run allowed `limit` from `started`, both on [`trogonai_harness_host::Clock::elapsed`].
    #[must_use]
    pub const fn new(started: Duration, limit: Duration) -> Self {
        Self {
            ends: started.saturating_add(limit),
            limit,
        }
    }

    /// Where the run stands when the clock reads `now`.
    #[must_use]
    pub fn phase(self, now: Duration) -> RunPhase {
        let left = self.ends.saturating_sub(now);
        if left.saturating_mul(RUN_TIME_WIND_DOWN_SHARE) <= self.limit {
            RunPhase::WindingDown
        } else if left.saturating_mul(2) <= self.limit {
            RunPhase::Halfway
        } else {
            RunPhase::Ahead
        }
    }

    /// What the model is told when the clock reads `now`, if the run has
    /// entered a phase since `told`, which then records it.
    pub fn guidance_on_change(self, told: &mut Option<RunPhase>, now: Duration) -> Option<String> {
        let phase = self.phase(now);
        if *told == Some(phase) {
            return None;
        }
        *told = Some(phase);
        Some(self.guidance(now))
    }

    /// What the model is told about its time when the clock reads `now`.
    #[must_use]
    pub fn guidance(self, now: Duration) -> String {
        let remaining = minutes(self.ends.saturating_sub(now));
        match self.phase(now) {
            RunPhase::Ahead | RunPhase::Halfway => format!(
                "This run stops at its time limit in {remaining}, wherever the work stands then, and nobody can extend it. Pace the work so it is finished, tested and working before then."
            ),
            RunPhase::WindingDown => format!(
                "Time left in this run: {remaining}. It stops at the limit even in the middle of a change. Do not start new changes or refactors now: make sure what you have runs and passes its checks, leave it in that state, and give your final answer."
            ),
        }
    }
}

/// `left` in whole minutes, rounded up, the way a person would say it.
fn minutes(left: Duration) -> String {
    match left.as_secs().div_ceil(60) {
        0 => "less than a minute".to_owned(),
        1 => "about a minute".to_owned(),
        count => format!("about {count} minutes"),
    }
}

#[cfg(test)]
mod tests;
