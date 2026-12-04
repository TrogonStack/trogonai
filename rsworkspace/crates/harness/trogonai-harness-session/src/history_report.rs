//! One stored turn, said back to whoever asked to look at a session.

use crate::constants::HISTORY_REPORT_WRITE_CANNOT_FAIL as WRITE_CANNOT_FAIL;
use serde_json::{Map, Value};
use std::fmt::Write as _;
use trogonai_harness_types::chat::{ImageAttachment, ToolCall};
use trogonai_harness_types::execution::{ExecutionMemory, UserTurn};
use trogonai_harness_types::history::HistoryTurn;

/// One turn, as a person reads it.
pub fn write_history_turn_text(out: &mut String, turn: &HistoryTurn) {
    match turn {
        HistoryTurn::CompactedSummary(summary) => {
            writeln!(
                out,
                "[compacted] removed_turns={} compactions={}",
                summary.removed_turn_count, summary.compaction_count
            )
            .expect(WRITE_CANNOT_FAIL);
            write_text_block(out, &summary.summary);
        }
        HistoryTurn::Assistant(assistant) => {
            write_user_turn_text(out, &assistant.user);
            write_execution_text(out, &assistant.execution);
            out.push_str("[assistant]\n");
            write_text_block(out, &assistant.assistant);
        }
        HistoryTurn::Interrupted(interrupted) => {
            write_user_turn_text(out, &interrupted.user);
            write_execution_text(out, &interrupted.execution);
            if let Some(assistant) = interrupted.assistant.as_deref() {
                out.push_str("[assistant]\n");
                write_text_block(out, assistant);
            }
            out.push_str("[interrupted]\n");
            if let Some(tool_call) = interrupted.tool_call.as_ref() {
                writeln!(out, "tool_call_id: {}", tool_call.id.as_str()).expect(WRITE_CANNOT_FAIL);
                writeln!(out, "tool_name: {}", tool_call.name.as_str()).expect(WRITE_CANNOT_FAIL);
            } else {
                out.push_str("tool: (none)\n");
            }
            if !interrupted.completed_tool_names.is_empty() {
                out.push_str("completed_tools: ");
                for (index, name) in interrupted.completed_tool_names.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(name.as_str());
                }
                out.push('\n');
            }
        }
    }
}

/// What the turn did on the way, when it did anything.
fn write_execution_text(out: &mut String, execution: &ExecutionMemory) {
    if execution.is_empty() {
        return;
    }

    out.push_str("[execution]\n");
    for step in &execution.tool_steps {
        if let Some(assistant) = step.assistant.as_deref() {
            out.push_str("assistant:\n");
            write_text_block(out, assistant);
        }
        for call in &step.tool_calls {
            writeln!(out, "tool_call: {} {}", call.id.as_str(), call.name.as_str()).expect(WRITE_CANNOT_FAIL);
            out.push_str("arguments:\n");
            write_text_block(out, &call.arguments_json);
        }
        for result in &step.tool_results {
            writeln!(
                out,
                "tool_result: {} {} {}",
                result.call.as_str(),
                result.tool_name.as_str(),
                result.status.label()
            )
            .expect(WRITE_CANNOT_FAIL);
            out.push_str("output:\n");
            write_text_block(out, &result.output);
        }
    }
    for file in &execution.files {
        writeln!(
            out,
            "file: {} {} {}",
            file.action.label(),
            file.status.label(),
            file.path
        )
        .expect(WRITE_CANNOT_FAIL);
    }
}

/// What the user asked, and what they attached.
fn write_user_turn_text(out: &mut String, user: &UserTurn) {
    out.push_str("[user]\n");
    write_text_block(out, &user.text);
    if !user.images.is_empty() {
        writeln!(out, "[images] {}", user.images.len()).expect(WRITE_CANNOT_FAIL);
        for image in &user.images {
            writeln!(out, " - {} ({})", image.path, image.media_type).expect(WRITE_CANNOT_FAIL);
        }
    }
}

/// A block of somebody else's text, always ending the line it is on.
///
/// Text with nothing in it is written as `(empty)` rather than as nothing,
/// because a heading over a blank space reads as a report that broke off.
fn write_text_block(out: &mut String, text: &str) {
    if text.is_empty() {
        out.push_str("(empty)\n");
        return;
    }

    out.push_str(text);
    if !text.ends_with('\n') {
        out.push('\n');
    }
}

/// One turn, as a `--json` caller reads it.
#[must_use]
pub fn history_turn_report_json(turn: &HistoryTurn) -> Value {
    let mut entry = Map::new();
    match turn {
        HistoryTurn::CompactedSummary(summary) => {
            entry.insert("kind".to_owned(), "compacted_summary".into());
            entry.insert("summary".to_owned(), summary.summary.as_str().into());
            entry.insert("removed_turn_count".to_owned(), summary.removed_turn_count.into());
            entry.insert("compaction_count".to_owned(), summary.compaction_count.into());
        }
        HistoryTurn::Assistant(assistant) => {
            entry.insert("kind".to_owned(), "assistant".into());
            entry.insert("user".to_owned(), user_turn_report_json(&assistant.user));
            entry.insert("assistant".to_owned(), assistant.assistant.as_str().into());
            entry.insert(
                "execution".to_owned(),
                crate::session_json::execution_memory_json(&assistant.execution),
            );
        }
        HistoryTurn::Interrupted(interrupted) => {
            entry.insert("kind".to_owned(), "interrupted".into());
            entry.insert("user".to_owned(), user_turn_report_json(&interrupted.user));
            entry.insert(
                "assistant".to_owned(),
                interrupted.assistant.as_deref().map_or(Value::Null, Value::from),
            );
            entry.insert(
                "tool_call".to_owned(),
                interrupted
                    .tool_call
                    .as_ref()
                    .map_or(Value::Null, tool_call_report_json),
            );
            entry.insert(
                "completed_tool_names".to_owned(),
                interrupted
                    .completed_tool_names
                    .iter()
                    .map(|name| Value::from(name.as_str()))
                    .collect(),
            );
            insert_execution(&mut entry, &interrupted.execution);
        }
    }
    Value::Object(entry)
}

/// Adds the turn's execution memory, when the turn did anything.
fn insert_execution(entry: &mut Map<String, Value>, execution: &ExecutionMemory) {
    if execution.is_empty() {
        return;
    }
    entry.insert(
        "execution".to_owned(),
        crate::session_json::execution_memory_json(execution),
    );
}

/// The call that was in flight, as a reader of the report sees it.
///
/// Three fields rather than the record's four: a report of an interrupted turn
/// is about a call that did not finish, so there is no provider result to name.
fn tool_call_report_json(call: &ToolCall) -> Value {
    let mut json = Map::new();
    json.insert("id".to_owned(), call.id.as_str().into());
    json.insert("name".to_owned(), call.name.as_str().into());
    json.insert("arguments_json".to_owned(), call.arguments_json.as_str().into());
    Value::Object(json)
}

/// What the user asked, and what they attached.
fn user_turn_report_json(user: &UserTurn) -> Value {
    let mut json = Map::new();
    json.insert("text".to_owned(), user.text.as_str().into());
    json.insert("images".to_owned(), user.images.iter().map(image_report_json).collect());
    Value::Object(json)
}

/// One attached image, named by where it sits now.
fn image_report_json(image: &ImageAttachment) -> Value {
    let mut json = Map::new();
    json.insert("path".to_owned(), image.path.as_str().into());
    json.insert("media_type".to_owned(), image.media_type.as_str().into());
    Value::Object(json)
}

#[cfg(test)]
#[path = "history_report_tests.rs"]
mod tests;
