//! Compaction transaction shapes shared outside the agent runtime.

use crate::history::RetainedCompactionWindow;

/// A compaction transaction the caller owns after a successful run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCompactionTransactionResult {
    /// The bounded handoff block compaction produced.
    pub handoff: String,
    /// Token budget the plan accepted for that handoff.
    pub accepted_tokens: usize,
}

impl RetainedCompactionWindow {
    /// Halves a retention target when manual compaction still cannot fit.
    ///
    /// Measuring the fixed continuation cost and building the manual compaction plan stay in
    /// `trogonai-harness-agent`; this is the pure tail that decides whether to refine the
    /// target and by how much once the caller knows the plan outcome.
    #[must_use]
    pub fn refine_budget(&self, target: &mut usize, plan_accepts_handoff: bool) -> bool {
        if *target == 0 {
            return false;
        }
        if plan_accepts_handoff {
            return false;
        }
        *target = if self.retained_tokens <= self.newest_exchange_tokens {
            0
        } else {
            *target / 2
        };
        true
    }
}

#[cfg(test)]
mod tests;
