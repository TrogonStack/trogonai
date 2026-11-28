//! Summaries projected into history when legacy tool calls cannot be replayed.

use crate::boundary::prefix_by_bytes;

const SUMMARY_PREFIX_BYTES: usize = 4096;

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
mod tests {
    use super::*;

    #[test]
    fn an_empty_result_gets_the_short_terminal_summary() {
        assert_eq!(
            legacy_terminal_tool_summary("exec", None),
            "[Prior terminal exec action completed.]"
        );
    }

    #[test]
    fn terminal_summary_includes_a_bounded_prefix_of_the_stored_result() {
        let body = "x".repeat(5000);
        let summary = legacy_terminal_tool_summary("write", Some(&body));
        assert!(summary.starts_with("[Prior terminal write action completed. Stored result follows.]\n"));
        assert_eq!(
            summary.len(),
            "[Prior terminal write action completed. Stored result follows.]\n".len() + SUMMARY_PREFIX_BYTES
        );
    }

    #[test]
    fn subagent_summary_uses_the_subagent_wording() {
        assert_eq!(
            subagent_history_summary("run", Some("done")),
            "[Prior subagent run action completed. Stored result follows.]\n\
             done"
        );
    }
}
