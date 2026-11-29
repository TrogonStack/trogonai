//! Runtime-only context window totals for ACP usage notifications.

use crate::session::ledger::Ledger;
use crate::session::usage::Availability;
use trogonai_harness_types::ProviderUsage;

/// What the latest provider-reported context usage looked like.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LiveContextSnapshot {
    /// Tokens counted toward the context window.
    pub used: u64,
    /// Total cost when billing is complete and finite.
    pub complete_cost: Option<f64>,
}

/// The latest provider-reported context usage for one session.
#[derive(Debug, Default)]
pub struct LiveContextState {
    latest_sequence: u64,
    latest_used: Option<u64>,
}

impl LiveContextState {
    /// Records context usage from a generation at `sequence`.
    pub fn observe(&mut self, sequence: u64, usage: ProviderUsage) {
        let used = match (usage.input_tokens, usage.output_tokens) {
            (Some(input), Some(output)) => input.checked_add(output),
            _ => None,
        };
        if sequence < self.latest_sequence {
            return;
        }
        self.latest_sequence = sequence;
        self.latest_used = used;
    }

    /// The latest snapshot, when a provider has reported context usage.
    #[must_use]
    pub fn snapshot(&self, ledger: &mut Ledger) -> Option<LiveContextSnapshot> {
        let used = self.latest_used?;
        let complete_cost = (ledger.billing() == Availability::Complete)
            .then(|| ledger.snapshot().cost.amount())
            .filter(|cost| cost.is_finite());
        Some(LiveContextSnapshot { used, complete_cost })
    }
}

#[cfg(test)]
mod tests;
