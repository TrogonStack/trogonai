//! Planning compaction windows and measuring fixed request cost.

use trogonai_harness_contracts::provider::ProviderOptions;
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_gateway::replay_projection::project_empty_history_replay;
use trogonai_harness_session::context_history::{context_history_range, raw_history_turn_count};
use trogonai_harness_session::history_messages::{append_history_messages, is_current_compaction_checkpoint};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactionSourceOpening, ContextHistoryCut, HistoryTurn, RetainedCompactionWindow,
};
use trogonai_harness_types::provider::ProviderSelection;

use crate::prompt_context::{
    MeasurementError, ProviderRequestMeasurementInput, RequestCost, RetainedContext, SelectRecentContextOptions,
    measure_provider_request, recent_context_target, select_recent_context, usable_input_tokens,
};

/// Fixed provider inputs whose handoff slot can be measured without a turn.
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionContinuation {
    /// System messages a provider may cache.
    pub instructions: Vec<Message>,
    /// Conversation messages in provider order.
    pub messages: Vec<Message>,
    /// Index of the user slot that receives the handoff text.
    pub handoff_message_index: usize,
    /// Model the compaction call uses.
    pub model: String,
    /// Provider knobs carried on the request.
    pub provider_options: ProviderOptions,
    /// Output budget for the compaction call.
    pub max_output_tokens: Option<u32>,
}

impl CompactionContinuation {
    /// Measures the request cost when `handoff` replaces the checkpoint slot.
    ///
    /// # Errors
    ///
    /// Returns [`MeasurementError`] when the serialized body cannot be measured.
    pub fn measure(
        &self,
        handoff: &str,
        build_body: impl FnOnce(&[Message], &[Message]) -> Option<String>,
    ) -> Result<RequestCost, MeasurementError> {
        let mut messages = self.messages.clone();
        let Some(slot) = messages.get_mut(self.handoff_message_index) else {
            return Err(MeasurementError::Invalid);
        };
        assert!(matches!(slot, Message::User { .. }));
        *slot = Message::user(handoff.to_owned());
        let Some(body) = build_body(&self.instructions, &messages) else {
            return Err(MeasurementError::Invalid);
        };
        measure_provider_request(
            &body,
            ProviderRequestMeasurementInput {
                messages: &messages,
                verified_image_count: 0,
            },
        )
    }
}

/// Options for [`prepare_retained_compaction_window`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetainedWindowOptions {
    /// When set to zero, the retained window is empty.
    pub target: Option<usize>,
}

/// Builds the semantic source and retained suffix one compaction reads.
///
/// # Errors
///
/// Returns [`trogonai_harness_session::context_history::ContextHistoryError`] when the cut
/// does not fit the history.
pub fn prepare_retained_compaction_window(
    history: &[HistoryTurn],
    active: Option<AssistantHistoryTurn>,
    capabilities: &Capabilities,
    source_tokens: usize,
    selection: ProviderSelection,
    options: RetainedWindowOptions,
) -> Result<RetainedCompactionWindow, trogonai_harness_session::context_history::ContextHistoryError> {
    let mut combined = history.to_vec();
    if let Some(turn) = active.clone() {
        combined.push(HistoryTurn::Assistant(Box::new(turn)));
    }

    let selection_options = SelectRecentContextOptions {
        provider: Some(&selection),
        reject_oversized_tool_step: true,
    };
    let retained = if options.target == Some(0) {
        RetainedContext {
            cut: ContextHistoryCut {
                turns: raw_history_turn_count(&combined),
                ..ContextHistoryCut::default()
            },
            newest_exchange_tokens: 0,
            estimated_tokens: 0,
        }
    } else {
        select_recent_context(
            &combined,
            options
                .target
                .unwrap_or_else(|| recent_context_target(capabilities, source_tokens).min(16_000)),
            usable_input_tokens(capabilities),
            selection_options,
        )
    };

    let mut cut = retained.cut;
    if let Some(turn) = &active {
        let active_index = raw_history_turn_count(history);
        if cut.turns > active_index {
            cut = ContextHistoryCut {
                turns: active_index,
                tool_steps: turn.execution.tool_steps.len(),
                steering: turn.execution.steering.len(),
                external_observations: turn.execution.external_observations.len(),
            };
        }
    }

    let older = context_history_range(&combined, ContextHistoryCut::default(), Some(cut))?;
    let mut source = Vec::new();
    let mut source_opening = CompactionSourceOpening::Conversation;
    let mut index = history.len();
    while index > 0 && !older.is_empty() {
        index -= 1;
        if is_current_compaction_checkpoint(&history[index]) {
            append_history_messages(&mut source, &history[index..index + 1]);
            source_opening = CompactionSourceOpening::PriorHandoff;
            break;
        }
    }
    append_history_messages(&mut source, &older);

    let retained_history = context_history_range(history, cut, None)?;
    let mut retained_messages = Vec::new();
    append_history_messages(&mut retained_messages, &retained_history);
    project_empty_history_replay(&mut retained_messages, &selection)
        .map_err(|_| trogonai_harness_session::context_history::ContextHistoryError::InvalidContextHistoryStart)?;

    Ok(RetainedCompactionWindow {
        source,
        source_opening,
        retained_history,
        retained_messages,
        cut,
        newest_exchange_tokens: retained.newest_exchange_tokens,
        retained_tokens: retained.estimated_tokens,
    })
}

#[cfg(test)]
mod tests;
