//! How much of a run's time is left, as the model is told it.
//!
//! A run bounded by a time limit is cut off wherever it stands when the limit
//! passes, and a model that does not know the limit is there plans as if it had
//! all the time it needs: a long build can be mid-refactor, with nothing
//! working, when the run stops. The model is told the limit when the run
//! starts and again at the halfway mark. In the last quarter it is told on
//! every step to stop starting changes, run its checks, and leave what it has
//! working: told once, a model deep in a fix reads past the note and is still
//! editing when the limit cuts it off.
//!
//! Each note stays in the turn's history beside the step it arrived with, so
//! before the last quarter it is sent only when the run enters a new phase.

use std::time::Duration;

use trogonai_harness_types::ToolName;

use crate::constants::{RUN_TIME_WIND_DOWN_SHARE, WIND_DOWN_WITHHELD_TOOLS};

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

impl RunPhase {
    /// Whether a step moved the run from `before` into the wind-down, as
    /// opposed to reminding a run already in it.
    #[must_use]
    pub fn entered_wind_down(before: Option<Self>, after: Option<Self>) -> bool {
        before != Some(Self::WindingDown) && after == Some(Self::WindingDown)
    }
}

/// Whether `name` is one of the tools a run's wind-down takes away.
#[must_use]
pub fn withheld_in_wind_down(name: &ToolName) -> bool {
    WIND_DOWN_WITHHELD_TOOLS.contains(&name.as_str())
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

    /// What the model is told on a step when the clock reads `now`, given the
    /// phase it was last told about in `told`, which then records this one.
    ///
    /// Each phase is announced once. Every later step of the wind-down gets a
    /// short reminder, because each one stays in history and a run can spend
    /// a hundred steps there.
    pub fn step_guidance(self, told: &mut Option<RunPhase>, now: Duration) -> Option<String> {
        let phase = self.phase(now);
        let entered = *told != Some(phase);
        *told = Some(phase);
        match (entered, phase) {
            (true, _) => Some(self.guidance(now)),
            (false, RunPhase::WindingDown) => Some(format!(
                "Time left in this run: {}. File edits are off: run the full test suite and leave it passing.",
                minutes(self.ends.saturating_sub(now))
            )),
            (false, RunPhase::Ahead | RunPhase::Halfway) => None,
        }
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
                "Time left in this run: {remaining}. It stops at the limit even in the middle of a change. The file-editing tools are now off, so start no new changes. Run the project's full test suite with the shell, not a quick check; if your latest change made it worse, put that file back with the shell. Leave the work passing and give your final answer."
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
