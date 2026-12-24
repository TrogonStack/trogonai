//! How many of a turn's steps are left, as the model is told it.
//!
//! A turn with a step limit stops at the limit wherever it stands, and a model
//! that does not know the limit is there plans as if it had every step it
//! needs: a child deep in a change reaches its wrap-up with nothing finished.
//! The model is told the limit on the turn's first step and again at the
//! halfway mark, and in the last quarter it is reminded on every step, the way
//! [`crate::run_clock`] paces a run's time.
//!
//! Each note stays in the turn's history beside the step it arrived with, so
//! before the last quarter it is sent only when the turn enters a new phase.

use crate::run_clock::RunPhase;
use crate::runtime_config::{StepBudget, StepLimitPolicy, StepPacing};

impl StepBudget {
    /// What the model is told on step `step` of the turn, counting from zero,
    /// given the phase it was last told about in `told`, which then records
    /// this one. A turn without a limit, or one paced silently, is told
    /// nothing.
    pub fn step_guidance(&self, told: &mut Option<RunPhase>, step: usize) -> Option<String> {
        let limit = self.limit.count();
        if limit == 0 || self.pacing == StepPacing::Silent {
            return None;
        }
        let left = limit.saturating_sub(step);
        let phase = RunPhase::of(left as u128, limit as u128);
        let entered = RunPhase::tell(told, phase);
        // A wrapping-up turn spends its last step on the report, without tool
        // calls (its tools stay advertised so the cached prompt holds, but
        // `tool_choice` is none), unless that is its only step: the first step
        // may always call.
        let wraps_up = self.on_limit == StepLimitPolicy::WrapUp && limit > 1;
        if !entered && phase != RunPhase::WindingDown {
            return None;
        }
        let working = steps(if wraps_up { left.saturating_sub(1) } else { left });
        match (phase, entered) {
            (RunPhase::Ahead | RunPhase::Halfway, false) => None,
            (RunPhase::Ahead | RunPhase::Halfway, true) => Some(if wraps_up {
                format!(
                    "You have {working} for this task, counting this one; a step is one reply from you with its tool calls. After them one last step with no tools is your report, so pace the work to be finished and checked by then."
                )
            } else {
                format!(
                    "This turn has {working} left, counting this one; a step is one reply from you with its tool calls. It stops at the limit wherever the work stands, so pace the work to be finished and checked by then."
                )
            }),
            (RunPhase::WindingDown, entered) => {
                let (left_in, stops, check) = if wraps_up {
                    ("before your report", "", "check what you have")
                } else {
                    (
                        "in this turn",
                        " It stops at the limit even in the middle of a change.",
                        "check what you have and leave it working",
                    )
                };
                Some(if entered {
                    format!("Steps left {left_in}: {working}.{stops} Start no new changes; {check}.")
                } else {
                    format!("Steps left {left_in}: {working}. No new changes: {check}.")
                })
            }
        }
    }
}

fn steps(count: usize) -> String {
    match count {
        1 => "1 step".to_owned(),
        count => format!("{count} steps"),
    }
}

#[cfg(test)]
mod tests;
