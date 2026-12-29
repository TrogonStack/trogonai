//! The one retry a turn spends on a request too long for the model's window.

use trogonai_harness_contracts::ProviderError;
use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_session::compaction::estimate_history_turn_tokens;
use trogonai_harness_session::history_messages::{HistoryBudget, append_history_messages_budgeted_with_steering};
use trogonai_harness_types::Message;
use trogonai_harness_types::history::HistoryTurn;

use crate::network_record::failure_kind_from_provider_error;
use crate::provider_stream_failure::{ContextOverflowRecoveryState, should_recover_context_overflow};
use crate::runtime_config::HistoryStrategy;

/// Where a turn stands with its one overflow retry.
#[derive(Debug)]
pub struct ContextOverflowRetry {
    state: ContextOverflowRecoveryState,
    history: Option<Vec<Message>>,
    kept: Option<Message>,
    strategy: HistoryStrategy,
}

/// What the turn is answering and how it stands when the provider refused.
#[derive(Debug, Clone, Copy)]
pub struct OverflowFacts<'a> {
    /// The conversation the turn opened on.
    pub history: &'a [HistoryTurn],
    /// What the model can hold.
    pub capabilities: &'a Capabilities,
    /// Whether asking again cannot repeat anything the person already saw.
    pub replay_safe: bool,
    /// Whether the person stopped the turn.
    pub cancelled: bool,
}

impl ContextOverflowRetry {
    /// A retry that keeps `kept`, a note the turn relies on finding in the
    /// history it opened on, when a shed drops the earlier turn that carried it.
    #[must_use]
    pub fn keeping(kept: Option<Message>) -> Self {
        Self {
            state: ContextOverflowRecoveryState::Ready,
            history: None,
            kept,
            strategy: HistoryStrategy::default(),
        }
    }

    /// The same retry, shedding as `strategy` says: a strategy that keeps the
    /// whole conversation never sheds, so its one retry is never spent.
    #[must_use]
    pub fn under(self, strategy: HistoryStrategy) -> Self {
        Self { strategy, ..self }
    }

    pub(crate) fn trimmed_opening(&self, history: &[HistoryTurn], capabilities: &Capabilities) -> bool {
        let budget = self.strategy.opening_budget(capabilities);
        budget.max_tokens().is_some() && CarriedHistory::within(history, budget).turns < history.len()
    }

    /// The history the next request carries.
    #[must_use]
    pub fn durable_history<'a>(&'a self, opened: &'a [Message]) -> &'a [Message] {
        self.history.as_deref().unwrap_or(opened)
    }

    /// Whether this overflow can still be recovered by compacting once.
    #[must_use]
    pub fn may_compact(&self, error: &ProviderError, facts: OverflowFacts<'_>) -> bool {
        if self.state != ContextOverflowRecoveryState::Ready || !self.strategy.recovers_overflow_by_compact() {
            return false;
        }
        let kind = failure_kind_from_provider_error(error);
        let detail = provider_error_detail(error);
        should_recover_context_overflow(kind, detail, true, facts.replay_safe, true, facts.cancelled)
    }

    /// Spend the one overflow recovery on a compacted history.
    pub fn compacted(&mut self) {
        self.state = ContextOverflowRecoveryState::Used;
    }

    /// Whether the overflow is recovered by asking once more on less history.
    pub fn shed_for(&mut self, error: &ProviderError, facts: OverflowFacts<'_>) -> bool {
        if self.state != ContextOverflowRecoveryState::Ready || !self.strategy.sheds() {
            return false;
        }
        let kind = failure_kind_from_provider_error(error);
        let detail = provider_error_detail(error);
        should_recover_context_overflow(kind, detail, true, facts.replay_safe, true, facts.cancelled)
            && self.shed_for_budget(facts.history, facts.capabilities)
    }

    /// Whether the conversation can be shed to fit `capabilities` before a
    /// request carrying it is ever sent.
    ///
    /// This is the same shed [`Self::shed_for`] spends reacting to a refusal,
    /// spent instead on what a measured request already says: a turn that
    /// would be refused does not need to ask first to find that out.
    pub fn shed_for_budget(&mut self, history: &[HistoryTurn], capabilities: &Capabilities) -> bool {
        if self.state != ContextOverflowRecoveryState::Ready || !self.strategy.sheds() {
            return false;
        }
        let Some(shed) = shed_older_history(history, self.strategy.opening_budget(capabilities)) else {
            return false;
        };
        self.state = ContextOverflowRecoveryState::Used;
        self.history = Some(self.keep(shed));
        true
    }

    /// The shed history, with the kept note back when it lost it. The request no
    /// longer matches a cached prefix once shed, so appending costs nothing more.
    fn keep(&self, mut shed: Vec<Message>) -> Vec<Message> {
        if let Some(kept) = &self.kept
            && !shed.contains(kept)
        {
            shed.push(kept.clone());
        }
        shed
    }
}

fn provider_error_detail(error: &ProviderError) -> Option<&str> {
    match error {
        ProviderError::BadRequest(detail) => Some(detail),
        ProviderError::Upstream { message, .. } => Some(message),
        _ => None,
    }
}

/// Older history dropped from what the turn opened on, `ceiling`, down to half
/// of what it carried; `None` when that drops nothing.
fn shed_older_history(history: &[HistoryTurn], ceiling: HistoryBudget) -> Option<Vec<Message>> {
    let carried = CarriedHistory::within(history, ceiling);
    if carried.turns < 2 {
        return None;
    }
    let halved = HistoryBudget::of_tokens((carried.tokens / 2).max(1));
    if CarriedHistory::within(history, halved).turns >= carried.turns {
        return None;
    }
    let messages = project_history(history, halved);
    // The session leaves headroom after a trim. A backwards cost estimate can
    // count an older turn that the opening request already dropped.
    if carried.turns < history.len() {
        let opened = project_history(history, ceiling);
        let (Message::System { .. }, retained) = messages.split_first()? else {
            return None;
        };
        if messages.len() >= opened.len() || !opened.ends_with(retained) {
            return None;
        }
    }
    Some(messages)
}

fn project_history(history: &[HistoryTurn], budget: HistoryBudget) -> Vec<Message> {
    let mut messages = Vec::new();
    append_history_messages_budgeted_with_steering(
        &mut messages,
        history,
        budget,
        crate::runtime_execution_memory::restored_steering_message,
    );
    messages
}

struct CarriedHistory {
    turns: usize,
    tokens: usize,
}

impl CarriedHistory {
    fn within(history: &[HistoryTurn], budget: HistoryBudget) -> Self {
        let mut carried = Self { turns: 0, tokens: 0 };
        for turn in history.iter().rev() {
            let cost = estimate_history_turn_tokens(turn);
            let tokens = carried.tokens.saturating_add(cost);
            if carried.turns > 0 && budget.max_tokens().is_some_and(|max| tokens > max) {
                break;
            }
            carried.turns += 1;
            carried.tokens = tokens;
        }
        carried
    }
}

#[cfg(test)]
mod tests;
