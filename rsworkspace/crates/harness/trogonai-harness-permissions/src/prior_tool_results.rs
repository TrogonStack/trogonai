//! Completed tool results from the current turn, selected for review.
//!
//! A reviewer may need to see what earlier calls in the same turn returned,
//! but only as untrusted evidence: permission feedback and the pending group
//! itself are excluded, and the window is bounded so one long turn cannot
//! crowd out the action under review.

use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::chat::Message;

mod constants;
pub use constants::{
    MAX_PRIOR_TOOL_RESULT_CONTENT_BYTES, MAX_PRIOR_TOOL_RESULT_ENTRIES, MAX_PRIOR_TOOL_RESULT_EVIDENCE_BYTES,
    MAX_PRIOR_TOOL_RESULT_FIELD_BYTES,
};

/// One completed tool result from before the pending assistant group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorToolResultEntry<'a> {
    /// Which call produced this result.
    pub tool_call_id: &'a str,
    /// The tool that ran.
    pub tool_name: &'a str,
    /// What the tool returned.
    pub content: &'a str,
}

/// The prior results selected for one review, and whether the window was cut.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PriorToolResults<'a> {
    /// Results in chronological order, oldest first.
    pub entries: Vec<PriorToolResultEntry<'a>>,
    /// Whether older results existed but did not fit the entry cap.
    pub older_entries_omitted: bool,
}

/// Returns completed tool results before the assistant group containing the
/// pending action.
///
/// Entry fields borrow from `current_turn_messages`; only the returned vector
/// is owned.
#[must_use]
pub fn select_prior_tool_results<'a>(
    current_turn_messages: &'a [Message],
    target_call_id: &ToolCallId,
) -> PriorToolResults<'a> {
    if target_call_id.as_str().is_empty() {
        return PriorToolResults::default();
    }

    let Some(boundary) = assistant_boundary(current_turn_messages, target_call_id) else {
        return PriorToolResults::default();
    };

    let mut selected = Vec::new();
    let mut older_entries_omitted = false;

    for message in current_turn_messages[..boundary].iter().rev() {
        let Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            ..
        } = message
        else {
            continue;
        };
        if selected.len() == MAX_PRIOR_TOOL_RESULT_ENTRIES {
            older_entries_omitted = true;
            break;
        }
        selected.push(PriorToolResultEntry {
            tool_call_id: tool_call_id.as_str(),
            tool_name: tool_name.as_str(),
            content: content.as_str(),
        });
    }

    selected.reverse();
    PriorToolResults {
        entries: selected,
        older_entries_omitted,
    }
}

/// Where in `messages` the assistant message that asked for `target_call_id`
/// is, the latest one when more than one did.
///
/// A reviewer is shown a call alongside this message, and only what came
/// before it counts as a prior result.
#[must_use]
pub fn assistant_boundary(messages: &[Message], target_call_id: &ToolCallId) -> Option<usize> {
    for (index, message) in messages.iter().enumerate().rev() {
        let Message::Assistant { tool_calls, .. } = message else {
            continue;
        };
        if tool_calls.iter().any(|call| call.id == *target_call_id) {
            return Some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests;
