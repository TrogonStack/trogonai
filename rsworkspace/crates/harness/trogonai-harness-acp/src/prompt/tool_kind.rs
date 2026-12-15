//! Which icon a client draws beside a tool call.

use trogonai_harness_tooling::is_provider_search_alias;
use trogonai_harness_types::{ToolName, result::ToolOutcomeKind};

use crate::wire::{ToolCallKind, ToolCallStatus};

/// The tool name a client sees for a call, after provider-search aliasing.
///
/// Provider search aliases are drawn as `web_search` so every client sees the same icon and
/// title family.
#[must_use]
pub fn acp_tool_name(tool_name: &str) -> &str {
    if is_provider_search_alias(tool_name) {
        "web_search"
    } else {
        tool_name
    }
}

/// Whether a provider-executed search should receive a terminal tool-call update.
///
/// Deferred outcomes still owe a later completion through the ordinary transport path, so they
/// map to nothing here.
#[must_use]
pub fn provider_terminal_status(outcome: ToolOutcomeKind) -> Option<ToolCallStatus> {
    match outcome {
        ToolOutcomeKind::Completed => Some(ToolCallStatus::Completed),
        ToolOutcomeKind::Failed | ToolOutcomeKind::Denied | ToolOutcomeKind::Cancelled | ToolOutcomeKind::Unknown => {
            Some(ToolCallStatus::Failed)
        }
        ToolOutcomeKind::Deferred => None,
    }
}

/// The kind a client is told a call to `tool_name` is.
#[must_use]
pub fn map_tool_kind(tool_name: &ToolName) -> ToolCallKind {
    match tool_name.as_str() {
        "list_files" | "glob_files" | "read_file" | "file_info" | "web_fetch" => ToolCallKind::Read,
        "grep_files" | "semantic_search" | "web_search" => ToolCallKind::Search,
        "write_file" | "edit_file" | "create_folder" => ToolCallKind::Edit,
        "delete_file" => ToolCallKind::Delete,
        "rename_file" | "copy_file" => ToolCallKind::Move,
        name if trogonai_harness_types::command_tool::is_command_tool(name) => ToolCallKind::Execute,
        _ => ToolCallKind::Other,
    }
}

#[cfg(test)]
mod tests;
