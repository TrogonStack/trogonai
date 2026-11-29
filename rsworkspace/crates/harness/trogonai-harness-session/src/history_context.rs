//! What a replayed turn is said to have been, in the words the model reads.
//!
//! Every one of them says out loud that the facts may have gone stale. A file
//! a tool read may have been edited since, and the model has no way of telling
//! from the text alone. Saying so is what keeps a replayed session from being
//! read as a report about the present.

use crate::constants::COMPACT_CONTINUATION_PREAMBLE;
use crate::constants::COMPACT_DIRECT_RESUME_INSTRUCTION;
use crate::constants::COMPACT_RECENT_MESSAGES_NOTE;
use crate::constants::HISTORY_CONTEXT_WRITE_CANNOT_FAIL as WRITE_CANNOT_FAIL;
use std::fmt::Write as _;

use trogonai_harness_types::execution::FileEvidence;
use trogonai_harness_types::history::InterruptedHistoryTurn;
use trogonai_harness_types::id::ToolName;

use crate::turn::INTERRUPTED_BEFORE_COMPLETION_OUTPUT;

/// The message that stands in for the conversation a compaction folded away.
#[must_use]
pub fn format_compacted_continuation_message(summary: &str) -> String {
    format!(
        "{COMPACT_CONTINUATION_PREAMBLE}{summary}\n\n{COMPACT_RECENT_MESSAGES_NOTE}\n{COMPACT_DIRECT_RESUME_INSTRUCTION}"
    )
}

/// What the model is told about the files an earlier turn's tools touched.
///
/// One line per file, in the order the evidence was recorded, spelled as
/// `key=value` pairs so that a path containing spaces is still readable and a
/// field that does not apply is simply absent.
#[must_use]
pub fn format_execution_file_context(files: &[FileEvidence]) -> String {
    let mut out = String::from(
        "Session file evidence from previous tool execution. \
         Re-read stale paths before relying on exact contents:",
    );
    for file in files {
        write!(
            out,
            "\n- action={} status={} path={}",
            file.action.label(),
            file.status.label(),
            file.path
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(new_path) = &file.new_path {
            write!(out, " new_path={new_path}").expect(WRITE_CANNOT_FAIL);
        }
        if file.model_view_covers_full_file {
            out.push_str(" model_view=full");
        }
        if file.stale {
            out.push_str(" stale=true");
        }
        write!(out, " tool={}", file.tool_name).expect(WRITE_CANNOT_FAIL);
    }
    out
}

/// What the model is told about the calls that finished before a stop.
///
/// Names only, because the outputs are replayed separately and what this line
/// answers is how far the turn got.
#[must_use]
pub fn format_completed_tool_summary(names: &[ToolName]) -> String {
    let plural = if names.len() == 1 { "" } else { "s" };
    let mut out = format!(
        "Interrupted by user after completing {} tool call{plural}: ",
        names.len()
    );
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(name.as_str());
    }
    out.push('.');
    out
}

/// What the model is shown as its own words for a turn that stopped mid-call.
///
/// `None` when the turn stopped before the model had either said anything or
/// finished a call, because there is nothing it could truthfully be quoted as
/// having said.
#[must_use]
pub fn format_interrupted_assistant_tool_content(entry: &InterruptedHistoryTurn) -> Option<String> {
    let assistant = entry.assistant.as_deref().filter(|text| !text.is_empty());
    let completed = &entry.completed_tool_names;
    if completed.is_empty() {
        return assistant.map(ToOwned::to_owned);
    }

    let summary = format_completed_tool_summary(completed);
    let Some(assistant) = assistant else {
        return Some(summary);
    };
    Some(format!("{assistant}\n\n{summary}"))
}

/// The same, for a turn whose assistant message has to be closed off.
///
/// Always says something, because the message is being ended here and a turn
/// that stopped with nothing said still has to read as a turn that stopped.
#[must_use]
pub fn format_interrupted_assistant_closed_content(entry: &InterruptedHistoryTurn) -> String {
    if !entry.completed_tool_names.is_empty()
        && let Some(text) = format_interrupted_assistant_tool_content(entry)
    {
        return text;
    }
    match entry.assistant.as_deref().filter(|text| !text.is_empty()) {
        Some(assistant) => format_interrupted_partial_assistant_closed_content(assistant),
        None => INTERRUPTED_BEFORE_COMPLETION_OUTPUT.to_owned(),
    }
}

/// What the model had said, followed by the note that it never finished.
#[must_use]
pub fn format_interrupted_partial_assistant_closed_content(assistant: &str) -> String {
    format!("{assistant}\n\n{INTERRUPTED_BEFORE_COMPLETION_OUTPUT}")
}

#[cfg(test)]
#[path = "history_context_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "history_context_interrupted_tests.rs"]
mod interrupted_tests;
