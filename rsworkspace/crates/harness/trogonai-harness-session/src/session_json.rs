//! Writing one session record out as the JSON a later runtime will read back.
//!
//! What is deliberately not written is as much of the format as what is. A user
//! turn's work identifier says which manager owns the turn, which is the runtime's own
//! bookkeeping and not part of the conversation, so it does not appear. An
//! image's absolute path is where the image sat on the machine that captured
//! it, so what is written is where it sits inside the session.

use crate::constants::EXECUTION_SCHEMA_VERSION;
use crate::constants::SESSION_SCHEMA_VERSION;
use serde_json::{Map, Value};
use trogonai_harness_types::chat::{ImageAttachment, Provenance, ToolCall};
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::execution::{
    ExecutionMemory, FileEvidence, PersistedSteering, ToolExecutionStep, UserTurn,
};
use trogonai_harness_types::history::{HistoryTurn, InterruptedTerminalReason};
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::persisted_result::PersistedToolResult;
use trogonai_harness_types::result::{CommittedFileContent, CommittedFilePresentation};
use trogonai_harness_types::time::UnixMillis;

use crate::layout::WorkspaceRoot;
use crate::turn::project_snapshot_locator;

/// What a session has spent, as the record reports it.
///
/// Zero across the board is written as nothing at all, because a session that
/// has spent nothing and a session written before these counts existed are the
/// same session to a reader.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionTokenUsage {
    /// Tokens sent.
    pub input: u64,
    /// Tokens returned.
    pub output: u64,
    /// Searches the provider ran and billed.
    pub web_search_requests: u64,
}

/// Renders one session record.
#[must_use]
pub fn render_session_json(
    active_id: &SessionId,
    created_at: UnixMillis,
    updated_at: UnixMillis,
    language: &ConversationLanguage,
    workspace_root: Option<&WorkspaceRoot>,
    history: &[HistoryTurn],
    token_usage: SessionTokenUsage,
) -> String {
    let mut record = Map::new();
    record.insert("schema_version".to_owned(), SESSION_SCHEMA_VERSION.into());
    record.insert("id".to_owned(), active_id.as_str().into());
    record.insert("created_at_ms".to_owned(), created_at.as_millis().into());
    record.insert("updated_at_ms".to_owned(), updated_at.as_millis().into());
    record.insert(
        "workspace_root".to_owned(),
        workspace_root.map_or("", WorkspaceRoot::as_str).into(),
    );
    record.insert("conversation_language".to_owned(), language.as_str().into());
    if token_usage.input > 0 || token_usage.output > 0 {
        record.insert("total_input_tokens".to_owned(), token_usage.input.into());
        record.insert("total_output_tokens".to_owned(), token_usage.output.into());
    }
    if token_usage.web_search_requests > 0 {
        record.insert(
            "total_web_search_requests".to_owned(),
            token_usage.web_search_requests.into(),
        );
    }
    record.insert("history_len".to_owned(), history.len().into());
    record.insert("history".to_owned(), history.iter().map(history_turn_json).collect());
    Value::Object(record).to_string()
}

/// One stored turn.
fn history_turn_json(turn: &HistoryTurn) -> Value {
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
            entry.insert("user".to_owned(), user_turn_json(&assistant.user));
            entry.insert("assistant".to_owned(), assistant.assistant.as_str().into());
            insert_execution(&mut entry, &assistant.execution);
        }
        HistoryTurn::Interrupted(interrupted) => {
            entry.insert("kind".to_owned(), "interrupted".into());
            entry.insert("user".to_owned(), user_turn_json(&interrupted.user));
            entry.insert("assistant".to_owned(), optional_text(interrupted.assistant.as_deref()));
            entry.insert(
                "tool_call".to_owned(),
                interrupted.tool_call.as_ref().map_or(Value::Null, tool_call_json),
            );
            entry.insert(
                "completed_tool_names".to_owned(),
                interrupted
                    .completed_tool_names
                    .iter()
                    .map(|name| Value::from(name.as_str()))
                    .collect(),
            );
            entry.insert(
                "terminal_reason".to_owned(),
                terminal_reason_label(interrupted.terminal_reason).into(),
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
    entry.insert("execution".to_owned(), execution_memory_json(execution));
}

/// What a turn did, in the order it did it.
#[must_use]
pub fn execution_memory_json(execution: &ExecutionMemory) -> Value {
    let mut memory = Map::new();
    memory.insert("schema_version".to_owned(), EXECUTION_SCHEMA_VERSION.into());
    memory.insert(
        "tool_steps".to_owned(),
        execution.tool_steps.iter().map(tool_step_json).collect(),
    );
    memory.insert(
        "files".to_owned(),
        execution.files.iter().map(file_evidence_json).collect(),
    );
    memory.insert(
        "steering".to_owned(),
        execution.steering.iter().map(steering_json).collect(),
    );
    Value::Object(memory)
}

/// One piece of guidance, with the round it followed.
fn steering_json(steering: &PersistedSteering) -> Value {
    let mut item = Map::new();
    item.insert("text".to_owned(), steering.text.as_str().into());
    item.insert(
        "assistant_prefix".to_owned(),
        optional_text(steering.assistant_prefix.as_deref()),
    );
    item.insert("after_tool_step_count".to_owned(), steering.after_tool_steps.into());
    Value::Object(item)
}

/// One round of calls and their answers.
fn tool_step_json(step: &ToolExecutionStep) -> Value {
    let mut round = Map::new();
    round.insert("assistant".to_owned(), optional_text(step.assistant.as_deref()));
    round.insert(
        "tool_calls".to_owned(),
        step.tool_calls.iter().map(tool_call_json).collect(),
    );
    round.insert(
        "tool_results".to_owned(),
        step.tool_results.iter().map(tool_result_json).collect(),
    );
    Value::Object(round)
}

/// One call the model asked for.
pub(crate) fn tool_call_json(call: &ToolCall) -> Value {
    let provider_result = match &call.provenance {
        Provenance::Local => None,
        Provenance::ProviderExecuted { result } => Some(result.as_str()),
    };
    let mut json = Map::new();
    json.insert("id".to_owned(), call.id.as_str().into());
    json.insert("name".to_owned(), call.name.as_str().into());
    json.insert("arguments_json".to_owned(), call.arguments_json.as_str().into());
    json.insert("provider_result".to_owned(), optional_text(provider_result));
    Value::Object(json)
}

/// One answer, and what its text no longer states.
fn tool_result_json(result: &PersistedToolResult) -> Value {
    let memory = &result.memory;
    let mut json = Map::new();
    json.insert("tool_call_id".to_owned(), result.call.as_str().into());
    json.insert("tool_name".to_owned(), result.tool_name.as_str().into());
    json.insert(
        "status".to_owned(),
        serde_json::to_value(result.status).expect("a status is a name"),
    );
    json.insert("output".to_owned(), result.output.as_str().into());
    if let Some(handle) = memory.output().handle() {
        json.insert("output_handle".to_owned(), handle.into());
    }
    if let Some(preview) = memory.output().preview() {
        json.insert("preview".to_owned(), preview.into());
    }
    json.insert("output_bytes".to_owned(), memory.output_bytes().into());
    json.insert("stored_output_bytes".to_owned(), memory.stored_output_bytes().into());
    json.insert("truncated".to_owned(), memory.was_truncated().into());
    json.insert(
        "output_fragments".to_owned(),
        serde_json::to_value(memory.output_fragments()).expect("typed tool output fragments serialize"),
    );
    json.insert("provider_native".to_owned(), result.provider_native.into());
    json.insert(
        "created_at_ms".to_owned(),
        result.created_at.map_or(0, UnixMillis::as_millis).into(),
    );
    json.insert(
        "permission_feedback".to_owned(),
        result
            .permission_feedback
            .iter()
            .map(|feedback| Value::from(feedback.as_str()))
            .collect(),
    );
    if let Some(presentation) = memory.committed_file() {
        json.insert(
            "committed_file_presentation".to_owned(),
            committed_file_json(presentation),
        );
    }
    Value::Object(json)
}

/// The change one call committed to one file.
pub(crate) fn committed_file_json(presentation: &CommittedFilePresentation) -> Value {
    let mut json = Map::new();
    json.insert("path".to_owned(), presentation.path.as_str().into());
    json.insert(
        "kind".to_owned(),
        serde_json::to_value(presentation.kind).expect("a kind is a name"),
    );
    json.insert(
        "lines".to_owned(),
        presentation
            .lines
            .iter()
            .map(|line| {
                let mut row = Map::new();
                row.insert(
                    "kind".to_owned(),
                    serde_json::to_value(line.kind()).expect("a kind is a name"),
                );
                row.insert("old_line".to_owned(), optional_count(line.old_line()));
                row.insert("new_line".to_owned(), optional_count(line.new_line()));
                row.insert("text".to_owned(), line.text().into());
                Value::Object(row)
            })
            .collect(),
    );
    json.insert("additions".to_owned(), presentation.stat.additions.into());
    json.insert("deletions".to_owned(), presentation.stat.deletions.into());
    json.insert("truncated".to_owned(), presentation.truncated.into());
    json.insert(
        "previous_content".to_owned(),
        committed_file_content_json(presentation.previous_content.as_ref()),
    );
    json.insert(
        "after_content".to_owned(),
        committed_file_content_json(presentation.after_content.as_ref()),
    );
    json.insert(
        "lifecycle_id".to_owned(),
        presentation.lifecycle_id.as_ref().map_or(Value::Null, |id| {
            let mut lifecycle = Map::new();
            lifecycle.insert("turn_id".to_owned(), id.turn.get().into());
            lifecycle.insert("call_id".to_owned(), id.call.as_str().into());
            Value::Object(lifecycle)
        }),
    );
    if let Some(rows) = &presentation.review_lines {
        json.insert(
            "review_lines".to_owned(),
            serde_json::to_value(rows).expect("review rows are text"),
        );
    }
    Value::Object(json)
}

/// What one call did to one file.
pub(crate) fn file_evidence_json(file: &FileEvidence) -> Value {
    let mut json = Map::new();
    json.insert("path".to_owned(), file.path.as_str().into());
    json.insert("new_path".to_owned(), optional_text(file.new_path.as_deref()));
    json.insert("tool_call_id".to_owned(), file.call.as_str().into());
    json.insert("tool_name".to_owned(), file.tool_name.as_str().into());
    json.insert(
        "action".to_owned(),
        serde_json::to_value(file.action).expect("an action is a name"),
    );
    json.insert(
        "status".to_owned(),
        serde_json::to_value(file.status).expect("a status is a name"),
    );
    json.insert(
        "model_view_covers_full_file".to_owned(),
        file.model_view_covers_full_file.into(),
    );
    json.insert("stale".to_owned(), file.stale.into());
    Value::Object(json)
}

/// What the user asked, and what they attached.
///
/// The work identifier the turn may carry is not part of the conversation, so
/// it is not part of the record a reader of the conversation gets.
fn user_turn_json(user: &UserTurn) -> Value {
    let mut json = Map::new();
    json.insert("text".to_owned(), user.text.as_str().into());
    json.insert("images".to_owned(), user.images.iter().map(image_json).collect());
    Value::Object(json)
}

/// One attached image, named by where it sits inside the session.
fn image_json(image: &ImageAttachment) -> Value {
    let mut json = Map::new();
    json.insert("path".to_owned(), image.path.as_str().into());
    json.insert("media_type".to_owned(), image.media_type.as_str().into());
    json.insert(
        "snapshot_path".to_owned(),
        image.snapshot_path.as_deref().map_or(Value::Null, |path| {
            project_snapshot_locator(std::path::Path::new(path)).into_owned().into()
        }),
    );
    json.insert(
        "snapshot_sha256".to_owned(),
        optional_text(image.snapshot_sha256.as_deref()),
    );
    Value::Object(json)
}

/// How a turn that ended early is spelled in the record.
fn terminal_reason_label(reason: InterruptedTerminalReason) -> &'static str {
    match reason {
        InterruptedTerminalReason::Cancelled => "cancelled",
        InterruptedTerminalReason::Failed => "failed",
    }
}

fn optional_text(value: Option<&str>) -> Value {
    value.map_or(Value::Null, Value::from)
}

/// A whole-file snapshot, inline as a plain string or spilled as an object
/// carrying the artifact's handle, length, digest and bounded preview.
///
/// An absent snapshot writes `null`; the inline form writes exactly what an
/// The runtime before this type existed would have written, so a record carrying only
/// small snapshots is unchanged.
pub(crate) fn committed_file_content_json(content: Option<&CommittedFileContent>) -> Value {
    match content {
        None => Value::Null,
        Some(CommittedFileContent::Inline(text)) => Value::from(text.as_str()),
        Some(CommittedFileContent::Spilled {
            handle,
            length,
            digest,
            preview,
        }) => {
            let mut object = Map::new();
            object.insert("handle".to_owned(), Value::from(handle.as_str()));
            object.insert("length".to_owned(), Value::from(*length));
            object.insert("digest".to_owned(), Value::from(digest.to_string()));
            object.insert("preview".to_owned(), Value::from(preview.as_str()));
            Value::Object(object)
        }
    }
}

/// A line number, or an explicit `null`.
fn optional_count(value: Option<u32>) -> Value {
    value.map_or(Value::Null, Value::from)
}

#[cfg(test)]
#[path = "session_json_tests.rs"]
mod tests;
