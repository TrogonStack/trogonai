//! What a client is told while a web tool is still running.

use crate::wire::{ToolCallStatus, Update};

/// A running call, with `label` as what it has to show so far.
#[must_use]
pub(super) fn in_progress<'a>(tool_call_id: &'a str, label: &'a str) -> Update<'a> {
    Update::ToolCallChanged {
        tool_call_id,
        status: ToolCallStatus::InProgress,
        content_text: Some(label),
        command_result_json: None,
    }
}

#[cfg(test)]
mod tests;
