//! Keeping a turn from dispatching a call the provider already ran.
//!
//! A provider-executed call arrives with its result attached, and the turn
//! writes that result into the history. If the same call is then handed to the
//! dispatcher it runs a second time, which for anything with an effect is once
//! too many. The history is the record of what has already been answered, so it
//! is what the calls are filtered against.

use std::borrow::Cow;
use trogonai_harness_types::tokens::ToolUsage;
use trogonai_harness_types::{FinishReason, Message, Provenance, ToolCall, ToolCallId};

use crate::runtime_execution_memory::provider_executed_result_status;
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use trogonai_harness_tooling::is_provider_search_alias;
use trogonai_harness_types::persisted_result::PersistedToolStatus;

/// Whether the history already holds a result for a call.
#[must_use]
pub fn has_tool_result(messages: &[Message], call_id: &ToolCallId) -> bool {
    messages
        .iter()
        .any(|message| matches!(message, Message::ToolResult { tool_call_id, .. } if tool_call_id == call_id))
}

/// The calls still worth dispatching, and how many were dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredProviderCalls<'calls> {
    /// What is left to dispatch, borrowed when nothing was dropped.
    pub calls: Cow<'calls, [ToolCall]>,
    /// How many calls the history had already answered.
    pub removed: usize,
}

/// Drops provider-executed calls the history has already recorded a result for.
///
/// Only provider-executed calls are dropped. A local call with a result in the
/// history is the turn resuming across one, and the dispatcher is the thing that
/// decides what to do about that.
#[must_use]
pub fn filter_materialized_provider_calls<'calls>(
    messages: &[Message],
    calls: &'calls [ToolCall],
) -> FilteredProviderCalls<'calls> {
    let materialized = |call: &ToolCall| {
        matches!(call.provenance, Provenance::ProviderExecuted { .. }) && has_tool_result(messages, &call.id)
    };
    let removed = calls.iter().filter(|call| materialized(call)).count();
    if removed == 0 {
        return FilteredProviderCalls {
            calls: Cow::Borrowed(calls),
            removed: 0,
        };
    }
    FilteredProviderCalls {
        calls: Cow::Owned(calls.iter().filter(|call| !materialized(call)).cloned().collect()),
        removed,
    }
}

use crate::constants::BLANK;

/// What is left of an answer once calls the history already answered are gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemainingAnswer {
    /// The answer stands as it arrived.
    AsSent,
    /// Everything it asked for had already happened, and it said nothing else.
    ///
    /// There is no turn here to show anybody: a recovery attempt asked the model
    /// to redo work that was already done, and the model agreed. The turn asks
    /// again rather than presenting an empty answer as this prompt's reply.
    NothingNew,
    /// Everything it asked for had already happened, but it also said something.
    ///
    /// What it said is the answer, so the turn finishes on it rather than
    /// waiting for calls that are never coming.
    TextAlone,
}

impl FilteredProviderCalls<'_> {
    /// What is left of the answer these calls arrived in.
    #[must_use]
    pub fn leaves(&self, finish_reason: Option<FinishReason>, streamed_text: &str) -> RemainingAnswer {
        if self.removed == 0 || !self.calls.is_empty() || finish_reason != Some(FinishReason::ToolCalls) {
            return RemainingAnswer::AsSent;
        }
        if streamed_text.trim_matches(BLANK).is_empty() {
            RemainingAnswer::NothingNew
        } else {
            RemainingAnswer::TextAlone
        }
    }
}

/// The result a provider-executed call already carries, as a dispatch result.
///
/// The call was run before it reached the runtime, so there is nothing left to dispatch:
/// the turn only has to decide whether what came back counts as an answer, and
/// the provider says that in the result text or not at all.
///
/// A local call has no such result, and answering `None` is what sends it to
/// the dispatcher.
#[must_use]
pub fn provider_executed_result(call: &ToolCall) -> Option<ToolExecutionResult> {
    let Provenance::ProviderExecuted { result } = &call.provenance else {
        return None;
    };
    let status = match provider_executed_result_status(result) {
        PersistedToolStatus::Success => ToolExecutionStatus::Success,
        PersistedToolStatus::Failure | PersistedToolStatus::Denied => ToolExecutionStatus::Failure,
    };
    let inner_usage = is_provider_search_alias(call.name.as_str()).then_some(ToolUsage {
        input_tokens: 0,
        output_tokens: 0,
        web_search_requests: 1,
    });
    Some(ToolExecutionResult {
        status,
        inner_usage,
        ..ToolExecutionResult::success(result.clone())
    })
}

#[cfg(test)]
mod tests;
