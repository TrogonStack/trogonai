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
//!
//! A subagent works inside its parent's run, so it shares that run's single
//! deadline instead of getting a fresh limit, less a margin: the parent needs
//! its own last quarter to merge and check what its children report. A child
//! that is told nothing works until the run is cut off, and its parent is left
//! with nothing to merge.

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
    delegated: bool,
}

/// How far through a limit a run is, as far as what it is told changes: its
/// time here, a turn's steps in [`crate::step_pace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    /// More than half the limit is left.
    Ahead,
    /// Half or less is left, but more than the wind-down share.
    Halfway,
    /// Only the wind-down share is left.
    WindingDown,
}

impl RunPhase {
    /// Where a run allowed `limit` stands with `left` of it still to use, in
    /// any one unit.
    #[must_use]
    pub(crate) fn of(left: u128, limit: u128) -> Self {
        if left.saturating_mul(u128::from(RUN_TIME_WIND_DOWN_SHARE)) <= limit {
            Self::WindingDown
        } else if left.saturating_mul(2) <= limit {
            Self::Halfway
        } else {
            Self::Ahead
        }
    }

    /// Records `phase` as the one the model was told about in `told`, and says
    /// whether it is new to the model.
    pub(crate) fn tell(told: &mut Option<Self>, phase: Self) -> bool {
        let entered = *told != Some(phase);
        *told = Some(phase);
        entered
    }

    /// Whether a step moved the run from `before` into the wind-down, as
    /// opposed to reminding a run already in it.
    #[must_use]
    pub fn entered_wind_down(before: Option<Self>, after: Option<Self>) -> bool {
        before != Some(Self::WindingDown) && after == Some(Self::WindingDown)
    }
}

impl RunClock {
    /// A run allowed `limit` from `started`, both on [`trogonai_harness_host::Clock::elapsed`].
    #[must_use]
    pub const fn new(started: Duration, limit: Duration) -> Self {
        Self {
            ends: started.saturating_add(limit),
            limit,
            delegated: false,
        }
    }

    /// The clock a subagent started under this one runs to: due when this
    /// run enters its wind-down, so this run keeps that share to use what the
    /// subagent reports.
    #[must_use]
    pub fn for_subagent(self) -> Self {
        let margin = self.limit / RUN_TIME_WIND_DOWN_SHARE;
        Self {
            ends: self.ends.saturating_sub(margin),
            limit: self.limit.saturating_sub(margin),
            delegated: true,
        }
    }

    /// Whether this is a subagent's clock and its report is due at `now`.
    #[must_use]
    pub fn report_due(self, now: Duration) -> bool {
        self.delegated && now >= self.ends
    }

    /// Where the run stands when the clock reads `now`.
    #[must_use]
    pub fn phase(self, now: Duration) -> RunPhase {
        RunPhase::of(self.ends.saturating_sub(now).as_nanos(), self.limit.as_nanos())
    }

    /// What the model is told on a step when the clock reads `now`, given the
    /// phase it was last told about in `told`, which then records this one.
    ///
    /// Each phase is announced once. Every later step of the wind-down gets a
    /// short reminder, because each one stays in history and a run can spend
    /// a hundred steps there.
    pub fn step_guidance(self, told: &mut Option<RunPhase>, now: Duration) -> Option<String> {
        let phase = self.phase(now);
        let entered = RunPhase::tell(told, phase);
        match (entered, phase) {
            (true, _) => Some(self.guidance(now)),
            (false, RunPhase::WindingDown) => {
                let left = minutes(self.ends.saturating_sub(now));
                Some(if self.delegated {
                    format!("Your report is due in {left}. No new changes: check what you have and report it.")
                } else {
                    format!(
                        "Time left in this run: {left}. No new changes: run the full test suite and leave it passing."
                    )
                })
            }
            (false, RunPhase::Ahead | RunPhase::Halfway) => None,
        }
    }

    /// What the model is told about its time when the clock reads `now`.
    #[must_use]
    pub fn guidance(self, now: Duration) -> String {
        let remaining = minutes(self.ends.saturating_sub(now));
        match (self.delegated, self.phase(now)) {
            (true, RunPhase::Ahead | RunPhase::Halfway) => format!(
                "The agent that delegated this task needs your report in {remaining}, so it has time to use your work before its run stops. Pace the work so what you report is finished and checked by then."
            ),
            (true, RunPhase::WindingDown) => format!(
                "Your report is due in {remaining}. Start no new changes. Check what you have by running it, then report what is done and checked, what is not, and stop."
            ),
            (false, RunPhase::Ahead | RunPhase::Halfway) => format!(
                "This run stops at its time limit in {remaining}, wherever the work stands then, and nobody can extend it. Pace the work so it is finished, tested and working before then."
            ),
            (false, RunPhase::WindingDown) => format!(
                "Time left in this run: {remaining}. It stops at the limit even in the middle of a change. Do not start new changes or refactors now. Run the project's full test suite, not a quick check; if your latest change made it worse, undo that change. Leave the work passing and give your final answer."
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
