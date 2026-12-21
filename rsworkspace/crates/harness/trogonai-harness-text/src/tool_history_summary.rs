//! Summaries projected into history when legacy tool calls cannot be replayed.

use crate::boundary::prefix_by_bytes;

mod constants;
use constants::SUMMARY_PREFIX_BYTES;

/// Formats a terminal tool summary from its action and result content.
#[must_use]
pub fn legacy_terminal_tool_summary(action: &str, content: Option<&str>) -> String {
    let bounded = prefix_by_bytes(content.unwrap_or(""), SUMMARY_PREFIX_BYTES);
    if bounded.is_empty() {
        format!("[Prior terminal {action} action completed.]")
    } else {
        format!("[Prior terminal {action} action completed. Stored result follows.]\n{bounded}")
    }
}

/// Formats a subagent tool summary for conversation history.
#[must_use]
pub fn subagent_history_summary(action: &str, content: Option<&str>) -> String {
    let bounded = prefix_by_bytes(content.unwrap_or(""), SUMMARY_PREFIX_BYTES);
    if bounded.is_empty() {
        format!("[Prior subagent {action} action completed.]")
    } else {
        format!("[Prior subagent {action} action completed. Stored result follows.]\n{bounded}")
    }
}

#[cfg(test)]
mod tests;
