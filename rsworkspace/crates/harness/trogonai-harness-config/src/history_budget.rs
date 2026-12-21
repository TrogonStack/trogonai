//! How many tokens of session history a model can afford to see.

use trogonai_harness_gateway::Capabilities;
use trogonai_harness_types::HistoryTurn;

mod constants;
pub use constants::{DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS, HISTORY_CONTEXT_BUDGET_WINDOW_DIVISOR};

/// How many tokens of session history this model can afford to be shown.
///
/// Output capacity is subtracted first. A model whose window is entirely
/// reserved for output still gets one token, because a budget of zero would
/// drop history silently rather than visibly.
#[must_use]
pub fn history_context_budget_tokens(capabilities: &Capabilities) -> usize {
    let Some(context_window) = capabilities.context_window() else {
        return DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS;
    };
    let context_tokens = context_window.get() as usize;
    let available_input_tokens = capabilities
        .max_output_tokens()
        .map_or(context_tokens, |max_output_tokens| {
            context_tokens.saturating_sub(max_output_tokens.get() as usize)
        });
    (available_input_tokens / HISTORY_CONTEXT_BUDGET_WINDOW_DIVISOR).max(1)
}

/// The highest compaction count recorded anywhere in a history.
#[must_use]
pub fn latest_compaction_count(history: &[HistoryTurn]) -> usize {
    history
        .iter()
        .filter_map(|turn| match turn {
            HistoryTurn::CompactedSummary(summary) => Some(summary.compaction_count),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
