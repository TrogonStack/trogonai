//! One history turn, written the way the durable record writes it.
//!
//! Three shapes are written the same way in both records, so they are written
//! once, in `session_json`: a tool call, a committed file change, and what a
//! call did to a file.

use crate::constants::RESULT_KEYS_V1;
use serde::Deserialize;
use serde_json::{Map, Value};
use trogonai_harness_contracts::is_captured_command_call;
use trogonai_harness_types::chat::{ArgumentIntegrity, ImageAttachment, IssuedCallId, ProviderReplay, ToolCall};
use trogonai_harness_types::completion::MAX_CONVERSATION_IDENTITY_BYTES;
use trogonai_harness_types::execution::{
    ExecutionMemory, FileEvidence, PersistedSteering, ToolExecutionStep, UserTurn,
};
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CancellationOrigin, CompactedSummaryHistoryTurn, HistoryTurn, InterruptedHistoryTurn,
    InterruptedTerminalReason, LegacyCompactedContext,
};
use trogonai_harness_types::id::{MessageId, ToolCallId, ToolName, WorkId};
use trogonai_harness_types::lifecycle_id::{ToolLifecycleId, TurnId};
use trogonai_harness_types::memory::{ImageUnavailableCause, ToolResultMemory};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::reads::ReadCoverage;
use trogonai_harness_types::result::{
    CancelledCommandPresentation, CommandOutputReplay, CommandOutputReplayDescriptor, CommandProcessOutcome,
    CommittedFileKind, CommittedFileLine, CommittedFilePresentation, DiffStat, TerminalActionPresentation,
    TerminalReturnPresentation,
};
use trogonai_harness_types::{
    ContentHash, OperationId, TokenCount, ToolImage, ToolResultObservations, TurnOperation, TurnSummary, TurnTokens,
    UnixMillis,
};

use crate::durable::{DurableBytes, exact_object, require_object};
use crate::session_json::{committed_file_json, file_evidence_json, tool_call_json};
use crate::stored_session::{
    SessionFormatError, optional_line_number, parse_file_action, parse_line_kind,
    parse_optional_committed_file_content, parse_tool_status, require_bool, require_i64, require_str, require_usize,
    say_the_arguments_were_malformed,
};
use crate::turn::project_snapshot_locator;

/// Which fields an execution memory's results were written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExecutionSchema(u64);

impl ExecutionSchema {
    /// The schema a stored number names.
    fn from_number(version: u64) -> Result<Self, SessionFormatError> {
        if (1..=16).contains(&version) {
            Ok(Self(version))
        } else {
            Err(SessionFormatError::Malformed)
        }
    }

    fn number(self) -> u64 {
        self.0
    }
}

/// One stored turn, as the durable record writes it.
#[must_use]
pub fn durable_turn_json(turn: &HistoryTurn) -> Value {
    let mut entry = Map::new();
    match turn {
        HistoryTurn::CompactedSummary(summary) => {
            entry.insert("kind".to_owned(), "compacted_summary".into());
            entry.insert("summary".to_owned(), durable_json(&summary.summary));
            entry.insert("removed_turn_count".to_owned(), summary.removed_turn_count.into());
            entry.insert("compaction_count".to_owned(), summary.compaction_count.into());
        }
        HistoryTurn::Assistant(assistant) => {
            entry.insert("kind".to_owned(), "assistant".into());
            entry.insert("user".to_owned(), durable_user_turn_json(&assistant.user));
            entry.insert("assistant".to_owned(), durable_json(&assistant.assistant));
            entry.insert(
                "provider_replay".to_owned(),
                provider_replay_json(assistant.provider_replay.as_ref()),
            );
            entry.insert("execution".to_owned(), durable_execution_json(&assistant.execution));
            insert_definition(&mut entry, assistant.definition);
        }
        HistoryTurn::Interrupted(interrupted) => {
            entry.insert("kind".to_owned(), "interrupted".into());
            entry.insert("user".to_owned(), durable_user_turn_json(&interrupted.user));
            entry.insert(
                "assistant".to_owned(),
                optional_durable_json(interrupted.assistant.as_deref()),
            );
            entry.insert(
                "tool_call".to_owned(),
                interrupted.tool_call.as_ref().map_or(Value::Null, tool_call_json),
            );
            entry.insert(
                "completed_tool_names".to_owned(),
                interrupted
                    .completed_tool_names
                    .iter()
                    .map(|name| durable_json(name.as_str()))
                    .collect(),
            );
            entry.insert(
                "terminal_reason".to_owned(),
                terminal_reason_label(interrupted.terminal_reason).into(),
            );
            if has_durable_execution_memory(&interrupted.execution) {
                entry.insert("execution".to_owned(), durable_execution_json(&interrupted.execution));
            }
            if let Some(presentation) = &interrupted.cancelled_command {
                entry.insert("cancelled_command".to_owned(), cancelled_command_json(presentation));
            }
            insert_definition(&mut entry, interrupted.definition);
        }
    }
    Value::Object(entry)
}

/// Names the definition a turn ran under, written only when it ran under one.
pub(crate) fn insert_definition(entry: &mut Map<String, Value>, definition: Option<ContentHash>) {
    if let Some(definition) = definition {
        entry.insert("definition".to_owned(), definition.to_string().into());
    }
}

/// The definition a stored turn or a turn's closing record names, if it names one.
///
/// Only the lowercase hex digest the writer produces is read back: anything else in the slot
/// is a record no runtime wrote.
pub(crate) fn parse_definition(entry: &Map<String, Value>) -> Result<Option<ContentHash>, SessionFormatError> {
    match entry.get("definition") {
        None => Ok(None),
        Some(Value::String(text)) => ContentHash::parse(text).map(Some).ok_or(SessionFormatError::Malformed),
        Some(_) => Err(SessionFormatError::Malformed),
    }
}

/// Reads one stored turn back.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the turn is not one of the
/// four kinds, is not exactly the object that kind is written as, or holds a
/// field that says something no turn could have been.
pub fn parse_durable_turn(value: &Value) -> Result<HistoryTurn, SessionFormatError> {
    match require_str(require_object(value)?, "kind")? {
        "compacted_summary" => parse_compacted_summary(value).map(HistoryTurn::CompactedSummary),
        "assistant" => parse_assistant(value).map(|turn| HistoryTurn::Assistant(Box::new(turn))),
        "background_command" => {
            parse_legacy_background_command(value).map(|turn| HistoryTurn::Assistant(Box::new(turn)))
        }
        "interrupted" => parse_interrupted(value).map(|turn| HistoryTurn::Interrupted(Box::new(turn))),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// A summary standing in for turns that were removed.
///
/// What is written is the summary and the two counts. The text older records
/// carried alongside it is still read, along with the flags saying whether that
/// text was all of it; a record that carries feedback without saying whether it
/// is complete says half of something, and is refused.
fn parse_compacted_summary(value: &Value) -> Result<CompactedSummaryHistoryTurn, SessionFormatError> {
    let source = require_object(value)?;
    let has_messages = source.contains_key("root_user_messages");
    let has_completeness = source.contains_key("root_user_messages_complete");
    let has_feedback = source.contains_key("permission_feedback");
    let has_feedback_completeness = source.contains_key("permission_feedback_complete");
    if has_feedback != has_feedback_completeness {
        return Err(SessionFormatError::Malformed);
    }

    let mut keys = vec!["kind", "summary", "removed_turn_count", "compaction_count"];
    if has_feedback_completeness {
        keys.extend([
            "root_user_messages",
            "root_user_messages_complete",
            "permission_feedback",
            "permission_feedback_complete",
        ]);
    } else if has_completeness {
        keys.extend(["root_user_messages", "root_user_messages_complete"]);
    } else if has_messages {
        keys.push("root_user_messages");
    }
    let entry = exact_object(value, &keys)?;

    let removed_turn_count = require_usize(entry, "removed_turn_count")?;
    Ok(CompactedSummaryHistoryTurn {
        summary: text_at(entry, "summary")?,
        removed_turn_count,
        compaction_count: require_usize(entry, "compaction_count")?,
        legacy: LegacyCompactedContext {
            root_user_messages: match entry.get("root_user_messages") {
                None => Vec::new(),
                Some(messages) => text_array(messages)?,
            },
            root_user_messages_complete: if has_completeness {
                require_bool(entry, "root_user_messages_complete")?
            } else {
                has_messages || removed_turn_count == 0
            },
            permission_feedback: match entry.get("permission_feedback") {
                None => Vec::new(),
                Some(feedback) => text_array(feedback)?,
            },
            permission_feedback_complete: if has_feedback_completeness {
                require_bool(entry, "permission_feedback_complete")?
            } else {
                removed_turn_count == 0
            },
        },
    })
}

/// A turn the model answered in full.
fn parse_assistant(value: &Value) -> Result<AssistantHistoryTurn, SessionFormatError> {
    let source = require_object(value)?;
    let mut keys = vec!["kind", "user", "assistant", "execution"];
    for optional in ["provider_replay", "definition"] {
        if source.contains_key(optional) {
            keys.push(optional);
        }
    }
    let entry = exact_object(value, &keys)?;
    Ok(AssistantHistoryTurn {
        definition: parse_definition(entry)?,
        user: parse_durable_user_turn(at(entry, "user")?)?,
        assistant: text_at(entry, "assistant")?,
        execution: parse_durable_execution(at(entry, "execution")?)?,
        provider_replay: if entry.contains_key("provider_replay") {
            parse_provider_replay(at(entry, "provider_replay")?)?
        } else {
            None
        },
    })
}

/// A turn an older runtime left a command running after.
///
/// The runtime no longer owns a command past the turn that started it, so a record saying it did reads
/// back as the turn the model answered, with what it said rewritten to name a process nothing
/// controls any more.
///
/// A turn where the model said nothing and did nothing was written without the
/// two fields that would say so, so the record has two shapes and the count of
/// keys is what says which one this is.
fn parse_legacy_background_command(value: &Value) -> Result<AssistantHistoryTurn, SessionFormatError> {
    let (entry, extended) = exact_variant_object(
        value,
        &["kind", "user", "log_path", "expect_url", "url", "background_record_id"],
        &[
            "kind",
            "user",
            "log_path",
            "expect_url",
            "url",
            "background_record_id",
            "assistant",
            "execution",
        ],
    )?;
    let user = parse_durable_user_turn(at(entry, "user")?)?;
    let spoken = if extended {
        optional_text_at(entry, "assistant")?
    } else {
        None
    };
    let execution = if extended {
        parse_durable_execution(at(entry, "execution")?)?
    } else {
        ExecutionMemory::default()
    };
    let log_path = text_at(entry, "log_path")?;
    let url = optional_text_at(entry, "url")?;
    require_bool(entry, "expect_url")?;
    require_optional_identifier(at(entry, "background_record_id")?)?;
    Ok(AssistantHistoryTurn {
        definition: None,
        user,
        assistant: legacy_background_assistant(spoken.as_deref(), &log_path, url.as_deref()),
        execution,
        provider_replay: None,
    })
}

/// What a turn that outlived its command says now that runtime does not own it.
///
/// Whatever the model had said stays, on its own line, because the notice is about the process
/// rather than about the answer.
pub(crate) fn legacy_background_assistant(spoken: Option<&str>, log_path: &str, url: Option<&str>) -> String {
    let mut text = String::new();
    if let Some(said) = spoken.filter(|said| !said.is_empty()) {
        text.push_str(said);
        if !said.ends_with('\n') {
            text.push('\n');
        }
    }
    text.push_str("[Historical command record: trogonai no longer owns or controls this process");
    if !log_path.is_empty() {
        text.push_str("; former log=");
        text.push_str(log_path);
    }
    if let Some(url) = url {
        text.push_str("; recorded url=");
        text.push_str(url);
    }
    text.push(']');
    text
}

/// A turn that stopped before the model was done.
///
/// What was left of a cancelled command may only be recorded beside the call
/// that was cancelled: a turn that failed, or that had nothing in flight, or
/// that was running something other than a command, has no partial output of a
/// command to have kept.
fn parse_interrupted(value: &Value) -> Result<InterruptedHistoryTurn, SessionFormatError> {
    let source = require_object(value)?;
    let mut keys = vec!["kind", "user", "assistant", "tool_call", "completed_tool_names"];
    if source.contains_key("execution") {
        keys.push("execution");
    }
    if source.contains_key("cancelled_command") {
        keys.push("cancelled_command");
    }
    if source.contains_key("terminal_reason") {
        keys.push("terminal_reason");
    }
    if source.contains_key("definition") {
        keys.push("definition");
    }
    let entry = exact_object(value, &keys)?;

    let tool_call = match at(entry, "tool_call")? {
        Value::Null => None,
        call => Some(parse_durable_tool_call(call)?),
    };
    let terminal_reason = match entry.get("terminal_reason") {
        None => InterruptedTerminalReason::Cancelled,
        Some(_) => match require_str(entry, "terminal_reason")? {
            "cancelled" => InterruptedTerminalReason::Cancelled,
            "failed" => InterruptedTerminalReason::Failed,
            _ => return Err(SessionFormatError::Malformed),
        },
    };
    let cancelled_command = match entry.get("cancelled_command") {
        None => None,
        Some(presentation) => Some(parse_cancelled_command(presentation)?),
    };
    if cancelled_command.is_some()
        && !tool_call.as_ref().is_some_and(|call| {
            terminal_reason == InterruptedTerminalReason::Cancelled
                && is_captured_command_call(call.name.as_str(), &call.arguments_json)
        })
    {
        return Err(SessionFormatError::Malformed);
    }

    Ok(InterruptedHistoryTurn {
        definition: parse_definition(entry)?,
        user: parse_durable_user_turn(at(entry, "user")?)?,
        assistant: optional_text_at(entry, "assistant")?,
        tool_call,
        completed_tool_names: text_array(at(entry, "completed_tool_names")?)?
            .into_iter()
            .map(|name| ToolName::new(name).map_err(|_| SessionFormatError::Malformed))
            .collect::<Result<Vec<_>, _>>()?,
        cancellation_origin: CancellationOrigin::Turn,
        execution: match entry.get("execution") {
            None => ExecutionMemory::default(),
            Some(execution) => parse_durable_execution(execution)?,
        },
        cancelled_command,
        terminal_reason,
    })
}

/// What the user asked, and what they attached.
///
/// The work identifier, the message id and the named prompts are the runtime's own bookkeeping
/// rather than part of the conversation, so a turn that has none is
/// written without the field, exactly as before they were kept.
#[must_use]
pub fn durable_user_turn_json(user: &UserTurn) -> Value {
    let mut json = Map::new();
    json.insert("text".to_owned(), durable_json(&user.text));
    json.insert("images".to_owned(), user.images.iter().map(image_json).collect());
    if let Some(work_id) = &user.work_id {
        json.insert("work_id".to_owned(), work_id.as_str().into());
    }
    if let Some(message_id) = &user.message_id {
        json.insert("message_id".to_owned(), message_id.as_str().into());
    }
    if !user.operations.is_empty() {
        json.insert("operations".to_owned(), turn_operations_json(&user.operations));
    }
    Value::Object(json)
}

/// The prompts a client named that a turn answers.
pub(crate) fn turn_operations_json(operations: &[TurnOperation]) -> Value {
    operations
        .iter()
        .map(|operation| {
            let mut json = Map::new();
            json.insert("id".to_owned(), operation.id.as_str().into());
            json.insert("fingerprint".to_owned(), operation.fingerprint.to_string().into());
            json.insert("answer".to_owned(), operation.answer.clone().unwrap_or(Value::Null));
            Value::Object(json)
        })
        .collect()
}

/// Reads back the prompts a client named that a turn answers, or none when
/// this is not a list of them as they are written.
pub(crate) fn parse_turn_operations(value: &Value) -> Option<Vec<TurnOperation>> {
    let operations = value.as_array().filter(|operations| !operations.is_empty())?;
    operations
        .iter()
        .map(|operation| {
            let entry = exact_object(operation, &["id", "fingerprint", "answer"]).ok()?;
            Some(TurnOperation {
                id: OperationId::new(entry["id"].as_str()?).ok()?,
                fingerprint: ContentHash::parse(entry["fingerprint"].as_str()?)?,
                answer: Some(entry["answer"].clone()).filter(|answer| !answer.is_null()),
            })
        })
        .collect()
}

/// Reads back what the user asked.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the turn is not the object it
/// is written as, or names work, a message or a prompt that could not be named.
pub fn parse_durable_user_turn(value: &Value) -> Result<UserTurn, SessionFormatError> {
    let source = require_object(value)?;
    // `text` and `images` always; each optional member only when written.
    let mut keys = vec!["text", "images"];
    for optional in ["work_id", "message_id", "operations"] {
        if source.contains_key(optional) {
            keys.push(optional);
        }
    }
    let entry = exact_object(value, &keys)?;
    Ok(UserTurn {
        text: text_at(entry, "text")?,
        images: at(entry, "images")?
            .as_array()
            .ok_or(SessionFormatError::Malformed)?
            .iter()
            .map(parse_image)
            .collect::<Result<Vec<_>, _>>()?,
        work_id: match entry.get("work_id") {
            None => None,
            Some(_) => Some(WorkId::new(require_str(entry, "work_id")?).map_err(|_| SessionFormatError::Malformed)?),
        },
        message_id: match entry.get("message_id") {
            None => None,
            Some(_) => {
                Some(MessageId::new(require_str(entry, "message_id")?).map_err(|_| SessionFormatError::Malformed)?)
            }
        },
        operations: match entry.get("operations") {
            None => Vec::new(),
            Some(operations) => parse_turn_operations(operations).ok_or(SessionFormatError::Malformed)?,
        },
    })
}

/// One attached image, named by where it sits inside the session.
fn image_json(image: &ImageAttachment) -> Value {
    let mut json = Map::new();
    json.insert("id".to_owned(), image.id.into());
    json.insert("path".to_owned(), durable_json(&image.path));
    json.insert("media_type".to_owned(), durable_json(&image.media_type));
    json.insert(
        "snapshot_path".to_owned(),
        image.snapshot_path.as_deref().map_or(Value::Null, |path| {
            project_snapshot_locator(std::path::Path::new(path)).into_owned().into()
        }),
    );
    json.insert(
        "snapshot_sha256".to_owned(),
        optional_durable_json(image.snapshot_sha256.as_deref()),
    );
    Value::Object(json)
}

/// One attached image, read back.
///
/// A snapshot is a path and the hash of what was at it, so a record holding one
/// without the other describes nothing and is refused. The two snapshot fields
/// are the only ones an older record is allowed to be missing.
fn parse_image(value: &Value) -> Result<ImageAttachment, SessionFormatError> {
    let entry = require_object(value)?;
    let (mut has_id, mut has_path, mut has_media_type) = (false, false, false);
    for key in entry.keys() {
        match key.as_str() {
            "id" => has_id = true,
            "path" => has_path = true,
            "media_type" => has_media_type = true,
            "snapshot_path" | "snapshot_sha256" => {}
            _ => return Err(SessionFormatError::Malformed),
        }
    }
    if !has_id || !has_path || !has_media_type {
        return Err(SessionFormatError::Malformed);
    }

    let snapshot_path = match entry.get("snapshot_path") {
        None => None,
        Some(path) => optional_text(path)?,
    };
    let snapshot_sha256 = match entry.get("snapshot_sha256") {
        None => None,
        Some(sha256) => optional_text(sha256)?,
    };
    if snapshot_path.is_none() != snapshot_sha256.is_none() {
        return Err(SessionFormatError::Malformed);
    }
    Ok(ImageAttachment {
        id: require_usize(entry, "id")?,
        path: text_at(entry, "path")?,
        media_type: text_at(entry, "media_type")?,
        snapshot_path,
        snapshot_sha256,
    })
}

/// What a turn did, in the order it did it.
#[must_use]
pub fn durable_execution_json(execution: &ExecutionMemory) -> Value {
    let mut memory = Map::new();
    let schema = crate::format_requirement::FormatRequirement::execution(execution).execution_schema();
    memory.insert("schema_version".to_owned(), schema.into());
    if !execution.external_observations.is_empty() {
        memory.insert(
            "external_observations".to_owned(),
            crate::plain_json::plain_value(&execution.external_observations),
        );
    }
    if !execution.context_notes.is_empty() || execution.initial_runtime_context.is_some() {
        memory.insert(
            "context_notes".to_owned(),
            crate::plain_json::plain_value(&execution.context_notes),
        );
        memory.insert(
            "initial_runtime_context".to_owned(),
            crate::plain_json::plain_value(&execution.initial_runtime_context),
        );
    }
    memory.insert(
        "tool_steps".to_owned(),
        execution
            .tool_steps
            .iter()
            .map(|step| tool_step_json(step, schema))
            .collect(),
    );
    memory.insert(
        "files".to_owned(),
        execution.files.iter().map(file_evidence_json).collect(),
    );
    memory.insert(
        "steering".to_owned(),
        execution.steering.iter().map(steering_json).collect::<Vec<_>>().into(),
    );
    memory.insert(
        "turn_summary".to_owned(),
        execution.turn_summary.map(turn_summary_json).unwrap_or(Value::Null),
    );
    Value::Object(memory)
}

/// Whether an execution memory carries anything worth writing beside a turn.
#[must_use]
pub fn has_durable_execution_memory(execution: &ExecutionMemory) -> bool {
    !execution.is_empty() || execution.turn_summary.is_some()
}

fn steering_json(steering: &PersistedSteering) -> Value {
    let mut entry = Map::new();
    entry.insert("text".to_owned(), durable_json(&steering.text));
    entry.insert(
        "assistant_prefix".to_owned(),
        optional_durable_json(steering.assistant_prefix.as_deref()),
    );
    entry.insert("after_tool_step_count".to_owned(), steering.after_tool_steps.into());
    Value::Object(entry)
}

fn turn_summary_json(summary: TurnSummary) -> Value {
    let mut entry = Map::new();
    entry.insert(
        "started_at_ms".to_owned(),
        summary.started_at.map(UnixMillis::as_millis).unwrap_or(0).into(),
    );
    entry.insert(
        "completed_at_ms".to_owned(),
        summary.completed_at.map(UnixMillis::as_millis).unwrap_or(0).into(),
    );
    entry.insert(
        "thinking_duration_ms".to_owned(),
        u64::try_from(summary.thinking.as_millis()).unwrap_or(u64::MAX).into(),
    );
    entry.insert(
        "turn_duration_ms".to_owned(),
        u64::try_from(summary.duration.as_millis()).unwrap_or(u64::MAX).into(),
    );
    let mut tokens = Map::new();
    tokens.insert("input_tokens".to_owned(), summary.tokens.input.value().into());
    tokens.insert("output_tokens".to_owned(), summary.tokens.output.value().into());
    tokens.insert("input_exact".to_owned(), summary.tokens.input.is_exact().into());
    tokens.insert("output_exact".to_owned(), summary.tokens.output.is_exact().into());
    entry.insert("token_progress".to_owned(), Value::Object(tokens));
    Value::Object(entry)
}

/// Reads back what a turn did.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the memory is not the object
/// it is written as, or claims a schema version no runtime ever wrote.
pub fn parse_durable_execution(value: &Value) -> Result<ExecutionMemory, SessionFormatError> {
    let source = value.as_object().ok_or(SessionFormatError::Malformed)?;
    let schema_number =
        u64::try_from(require_i64(source, "schema_version")?).map_err(|_| SessionFormatError::Malformed)?;
    let entry = match schema_number {
        1..=4 => exact_object(value, &["schema_version", "tool_steps", "files"])?,
        5 => exact_object(value, &["schema_version", "tool_steps", "files", "turn_summary"])?,
        6 => exact_object(
            value,
            &["schema_version", "tool_steps", "files", "steering", "turn_summary"],
        )?,
        15 | 16 => {
            let mut keys = vec!["schema_version", "tool_steps", "files", "steering", "turn_summary"];
            if schema_number == 15 || source.contains_key("external_observations") {
                keys.push("external_observations");
            }
            if source.contains_key("context_notes") || source.contains_key("initial_runtime_context") {
                keys.extend(["context_notes", "initial_runtime_context"]);
            }
            exact_object(value, &keys)?
        }
        14 if source.contains_key("context_notes") || source.contains_key("initial_runtime_context") => exact_object(
            value,
            &[
                "schema_version",
                "tool_steps",
                "files",
                "steering",
                "turn_summary",
                "context_notes",
                "initial_runtime_context",
            ],
        )?,
        7..=14 => exact_object(
            value,
            &["schema_version", "tool_steps", "files", "steering", "turn_summary"],
        )?,
        _ => return Err(SessionFormatError::Malformed),
    };
    let schema = ExecutionSchema::from_number(schema_number)?;
    let tool_steps = at(entry, "tool_steps")?
        .as_array()
        .ok_or(SessionFormatError::Malformed)?
        .iter()
        .map(|step| parse_tool_step(step, schema.number()))
        .collect::<Result<Vec<_>, _>>()?;
    let steering = if schema_number >= 6 {
        parse_persisted_steering(at(entry, "steering")?, schema_number, tool_steps.len())?
    } else {
        Vec::new()
    };
    let turn_summary = if schema_number >= 5 {
        parse_optional_turn_summary(at(entry, "turn_summary")?)?
    } else {
        None
    };
    let context_notes: Vec<trogonai_harness_types::context_note::PersistedContextNote> =
        match entry.get("context_notes") {
            Some(value) => serde_json::from_value(value.clone()).map_err(|_| SessionFormatError::Malformed)?,
            None => Vec::new(),
        };
    let mut prior_boundary = 0;
    for note in &context_notes {
        if note.after_tool_steps > tool_steps.len()
            || note.after_tool_steps < prior_boundary
            || (note.note.text.is_empty()
                && !matches!(
                    note.note.kind,
                    trogonai_harness_types::context_note::ContextNoteKind::RuntimeContext(_)
                ))
            || note.note.sources.iter().any(|stamp| stamp.source.is_empty())
        {
            return Err(SessionFormatError::Malformed);
        }
        prior_boundary = note.after_tool_steps;
    }
    let initial_runtime_context = match entry.get("initial_runtime_context") {
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| SessionFormatError::Malformed)?,
        None => None,
    };
    let external_observations: Vec<trogonai_harness_types::external_observation::PersistedExternalObservation> =
        match entry.get("external_observations") {
            Some(value) => serde_json::from_value(value.clone()).map_err(|_| SessionFormatError::Malformed)?,
            None => Vec::new(),
        };
    if schema_number == 15 && external_observations.is_empty() {
        return Err(SessionFormatError::Malformed);
    }
    trogonai_harness_types::external_observation::validate_external_observations(
        &external_observations,
        tool_steps.len(),
    )
    .map_err(|_| SessionFormatError::Malformed)?;
    Ok(ExecutionMemory {
        external_observations,
        context_notes,
        initial_runtime_context,
        tool_steps,
        files: at(entry, "files")?
            .as_array()
            .ok_or(SessionFormatError::Malformed)?
            .iter()
            .map(parse_file_evidence)
            .collect::<Result<Vec<_>, _>>()?,
        steering,
        turn_summary,
    })
}

fn parse_persisted_steering(
    value: &Value,
    schema_version: u64,
    tool_step_count: usize,
) -> Result<Vec<PersistedSteering>, SessionFormatError> {
    let entries = value.as_array().ok_or(SessionFormatError::Malformed)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let mut steering = Vec::with_capacity(entries.len());
    let mut prior_tool_step_count = 0usize;
    for (index, item) in entries.iter().enumerate() {
        let parsed = if schema_version == 6 {
            PersistedSteering::new(text_value(item)?, tool_step_count)
        } else {
            let object = exact_object(item, &["text", "assistant_prefix", "after_tool_step_count"])?;
            let after_tool_steps = require_usize(object, "after_tool_step_count")?;
            if after_tool_steps > tool_step_count || (index > 0 && after_tool_steps < prior_tool_step_count) {
                return Err(SessionFormatError::Malformed);
            }
            let text = text_at(object, "text")?;
            let assistant_prefix = optional_text_at(object, "assistant_prefix")?;
            let mut entry = PersistedSteering::new(text, after_tool_steps);
            if let Some(prefix) = assistant_prefix {
                entry = entry.interrupting(prefix);
            }
            entry
        };
        prior_tool_step_count = parsed.after_tool_steps;
        steering.push(parsed);
    }
    Ok(steering)
}

fn parse_optional_turn_summary(value: &Value) -> Result<Option<TurnSummary>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    let object = exact_object(
        value,
        &[
            "started_at_ms",
            "completed_at_ms",
            "thinking_duration_ms",
            "turn_duration_ms",
            "token_progress",
        ],
    )?;
    let token_progress = exact_object(
        at(object, "token_progress")?,
        &["input_tokens", "output_tokens", "input_exact", "output_exact"],
    )?;
    let started_at_ms = require_i64(object, "started_at_ms")?;
    let completed_at_ms = require_i64(object, "completed_at_ms")?;
    if started_at_ms < 0 || completed_at_ms < started_at_ms {
        return Err(SessionFormatError::Malformed);
    }
    let input_exact = require_bool(token_progress, "input_exact")?;
    let output_exact = require_bool(token_progress, "output_exact")?;
    let input = require_u64(token_progress, "input_tokens")?;
    let output = require_u64(token_progress, "output_tokens")?;
    Ok(Some(TurnSummary {
        started_at: (started_at_ms != 0).then(|| UnixMillis::new(started_at_ms)),
        completed_at: (completed_at_ms != 0).then(|| UnixMillis::new(completed_at_ms)),
        duration: std::time::Duration::from_millis(require_u64(object, "turn_duration_ms")?),
        thinking: std::time::Duration::from_millis(require_u64(object, "thinking_duration_ms")?),
        tokens: TurnTokens {
            input: if input_exact {
                TokenCount::Exact(input)
            } else {
                TokenCount::Estimated(input)
            },
            output: if output_exact {
                TokenCount::Exact(output)
            } else {
                TokenCount::Estimated(output)
            },
        },
    }))
}

fn text_value(value: &Value) -> Result<String, SessionFormatError> {
    value.as_str().map(str::to_owned).ok_or(SessionFormatError::Malformed)
}

fn require_u64(object: &Map<String, Value>, key: &str) -> Result<u64, SessionFormatError> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .ok_or(SessionFormatError::Malformed)
}

/// One round of calls and their answers.
#[expect(
    clippy::expect_used,
    reason = "the runtime marks review feedback only on failed or denied calls it ran itself, and the public encoders above have no error path to report a record the reader would refuse"
)]
fn tool_step_json(step: &ToolExecutionStep, schema: u64) -> Value {
    let mut round = Map::new();
    round.insert("assistant".to_owned(), optional_durable_json(step.assistant.as_deref()));
    round.insert(
        "provider_replay".to_owned(),
        provider_replay_json(step.provider_replay.as_ref()),
    );
    round.insert(
        "tool_calls".to_owned(),
        step.tool_calls.iter().map(tool_call_json).collect(),
    );
    round.insert(
        "tool_results".to_owned(),
        step.tool_results
            .iter()
            .map(|result| tool_result_json(result, schema).expect("invalid review feedback cannot be encoded"))
            .collect(),
    );
    Value::Object(round)
}

/// One round, read back.
///
/// A call whose stored arguments are not a document cannot be replayed and
/// cannot be re-sent. Those are emptied, and the answer beside them is rewritten
/// to say the arguments were malformed, which is what the model would have been
/// told at the time.
fn parse_tool_step(value: &Value, schema_number: u64) -> Result<ToolExecutionStep, SessionFormatError> {
    let entry = if schema_number >= 9 {
        exact_object(value, &["assistant", "tool_calls", "tool_results", "provider_replay"])?
    } else {
        exact_object(value, &["assistant", "tool_calls", "tool_results"])?
    };
    let mut malformed = Vec::new();
    let mut tool_calls = Vec::new();
    for (index, call) in at(entry, "tool_calls")?
        .as_array()
        .ok_or(SessionFormatError::Malformed)?
        .iter()
        .enumerate()
    {
        let (call, arguments_were_malformed) = parse_tool_call(call)?;
        if arguments_were_malformed {
            malformed.push(index);
        }
        tool_calls.push(call);
    }
    let mut tool_results = Vec::new();
    for result in at(entry, "tool_results")?
        .as_array()
        .ok_or(SessionFormatError::Malformed)?
    {
        tool_results.push(parse_tool_result(result, schema_number)?);
    }
    for index in malformed {
        say_the_arguments_were_malformed(&tool_calls, &mut tool_results, index)?;
    }
    Ok(ToolExecutionStep {
        assistant: optional_text_at(entry, "assistant")?,
        tool_calls,
        tool_results,
        provider_replay: if schema_number >= 9 {
            parse_provider_replay(at(entry, "provider_replay")?)?
        } else {
            None
        },
    })
}

/// Reads back one call the model asked for.
///
/// Arguments that are not one complete JSON document are emptied here, so a
/// caller never holds a call it could not act on. Which calls that happened to
/// is what the step re-reads to fix the answers beside them.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the call is not the object it
/// is written as, or names a tool or a call that could not be named.
pub fn parse_durable_tool_call(value: &Value) -> Result<ToolCall, SessionFormatError> {
    parse_tool_call(value).map(|(call, _)| call)
}

/// One call, and whether its stored arguments could be read.
fn parse_tool_call(value: &Value) -> Result<(ToolCall, bool), SessionFormatError> {
    let entry = require_object(value)?;
    let issued_as = issued_call_id(entry)?;
    let known: &[&str] = if entry.contains_key("issued_as") {
        &["id", "name", "arguments_json", "provider_result", "issued_as"]
    } else {
        &["id", "name", "arguments_json", "provider_result"]
    };
    exact_object(value, known)?;
    let stored_arguments = text_at(entry, "arguments_json")?;
    let malformed = ArgumentIntegrity::classify(&stored_arguments) == ArgumentIntegrity::MalformedJson;
    let arguments = if malformed { "{}".to_owned() } else { stored_arguments };
    let id = ToolCallId::new(text_at(entry, "id")?).map_err(|_| SessionFormatError::Malformed)?;
    let name = ToolName::new(text_at(entry, "name")?).map_err(|_| SessionFormatError::Malformed)?;
    let mut call = match optional_text_at(entry, "provider_result")? {
        None => ToolCall::local(id, name, arguments),
        Some(result) => ToolCall::provider_executed(id, name, arguments, result),
    };
    call.issued_as = issued_as;
    Ok((call, malformed))
}

/// The provider's id for a stored call the runtime renamed, absent when it kept the provider's.
pub(crate) fn issued_call_id(entry: &Map<String, Value>) -> Result<Option<IssuedCallId>, SessionFormatError> {
    let Some(value) = entry.get("issued_as") else {
        return Ok(None);
    };
    let issued = IssuedCallId::deserialize(value).map_err(|_| SessionFormatError::Malformed)?;
    if issued.id.as_str().len() > MAX_CONVERSATION_IDENTITY_BYTES
        || issued.source.model.as_str().len() > MAX_CONVERSATION_IDENTITY_BYTES
    {
        return Err(SessionFormatError::Malformed);
    }
    Ok(Some(issued))
}

/// One answer, and what its text no longer states.
fn tool_result_json(result: &PersistedToolResult, schema: u64) -> Result<Value, SessionFormatError> {
    if result.review_feedback
        && (!matches!(
            result.status,
            PersistedToolStatus::Failure | PersistedToolStatus::Denied
        ) || result.provider_native)
    {
        return Err(SessionFormatError::Malformed);
    }
    let memory = &result.memory;
    let mut json = Map::new();
    json.insert("tool_call_id".to_owned(), durable_json(result.call.as_str()));
    json.insert("tool_name".to_owned(), durable_json(result.tool_name.as_str()));
    json.insert("status".to_owned(), crate::plain_json::plain_value(&result.status));
    json.insert("output".to_owned(), durable_json(&result.output));
    json.insert(
        "output_handle".to_owned(),
        optional_durable_json(memory.output().handle()),
    );
    json.insert("preview".to_owned(), optional_durable_json(memory.output().preview()));
    json.insert("output_bytes".to_owned(), memory.output_bytes().into());
    json.insert("stored_output_bytes".to_owned(), memory.stored_output_bytes().into());
    json.insert("truncated".to_owned(), memory.was_truncated().into());
    json.insert(
        "output_fragments".to_owned(),
        crate::plain_json::plain_value(&memory.output_fragments()),
    );
    json.insert(
        "tool_image_handle".to_owned(),
        optional_durable_json(memory.image_handle()),
    );
    json.insert(
        "observations".to_owned(),
        crate::plain_json::plain_value(&memory.observations()),
    );
    if schema >= 16 {
        json.insert(
            "tool_images".to_owned(),
            crate::plain_json::plain_value(&memory.images()),
        );
        json.insert(
            "coverage".to_owned(),
            crate::plain_json::plain_value(&memory.coverage()),
        );
        json.insert("images_unavailable".to_owned(), memory.images_unavailable().into());
        json.insert(
            "image_unavailable_cause".to_owned(),
            crate::plain_json::plain_value(&memory.image_unavailable_cause()),
        );
    }
    json.insert("provider_native".to_owned(), result.provider_native.into());
    json.insert("review_feedback".to_owned(), result.review_feedback.into());
    json.insert(
        "created_at_ms".to_owned(),
        result.created_at.map_or(0, UnixMillis::as_millis).into(),
    );
    json.insert(
        "permission_feedback".to_owned(),
        result
            .permission_feedback
            .iter()
            .map(|feedback| durable_json(feedback.as_str()))
            .collect(),
    );
    json.insert(
        "committed_file_presentation".to_owned(),
        memory.committed_file().map_or(Value::Null, committed_file_json),
    );
    json.insert(
        "command_output_replay".to_owned(),
        memory
            .command_output_replay()
            .map_or(Value::Null, command_output_replay_json),
    );
    json.insert(
        "command_process_presentation".to_owned(),
        memory.command_process().map_or(Value::Null, process_json),
    );
    json.insert(
        "terminal_action_presentation".to_owned(),
        memory.terminal_action().map_or(Value::Null, terminal_action_json),
    );
    Ok(Value::Object(json))
}

/// Rejects review feedback that could not have come from a host review hold.
pub fn validate_review_feedback(result: &PersistedToolResult) -> Result<(), SessionFormatError> {
    if result.review_feedback
        && (!matches!(
            result.status,
            PersistedToolStatus::Failure | PersistedToolStatus::Denied
        ) || result.provider_native)
    {
        return Err(SessionFormatError::Malformed);
    }
    Ok(())
}

/// One answer, read back.
///
/// A result held outside the transcript is a handle and a preview of what is
/// behind it. One without the other leaves a caller with something it can fetch
/// and nothing it can show, or the reverse, so a record holding half of it is
/// refused.
fn parse_tool_result(value: &Value, schema_number: u64) -> Result<PersistedToolResult, SessionFormatError> {
    let mut v2 = RESULT_KEYS_V1.to_vec();
    v2.push("permission_feedback");
    let mut v2_extended = v2.clone();
    v2_extended.push("committed_file_presentation");
    let mut v3 = v2_extended.clone();
    v3.push("command_output_replay");
    v3.push("command_process_presentation");
    let mut v4 = v3.clone();
    v4.push("terminal_action_presentation");

    let (entry, extended) = match schema_number {
        1 => (exact_object(value, &RESULT_KEYS_V1)?, false),
        2 => exact_variant_object(value, &v2, &v2_extended)?,
        3 => (exact_object(value, &v3)?, true),
        4..=9 => (exact_object(value, &v4)?, true),
        10 => {
            let mut keys = v4.clone();
            keys.push("review_feedback");
            (exact_object(value, &keys)?, true)
        }
        11 => {
            let mut keys = v4.clone();
            keys.push("review_feedback");
            keys.push("output_fragments");
            (exact_object(value, &keys)?, true)
        }
        12 => {
            let mut keys = v4.clone();
            keys.push("review_feedback");
            keys.push("output_fragments");
            keys.push("tool_image_handle");
            (exact_object(value, &keys)?, true)
        }
        13..=16 => {
            let mut keys = v4.clone();
            keys.push("review_feedback");
            keys.push("output_fragments");
            keys.push("tool_image_handle");
            keys.push("observations");
            if schema_number >= 16 {
                keys.extend([
                    "tool_images",
                    "coverage",
                    "images_unavailable",
                    "image_unavailable_cause",
                ]);
            }
            (exact_object(value, &keys)?, true)
        }
        _ => return Err(SessionFormatError::Malformed),
    };

    let status = parse_tool_status(require_str(entry, "status")?)?;
    let provider_native = require_bool(entry, "provider_native")?;
    let review_feedback = if schema_number >= 10 {
        require_bool(entry, "review_feedback")?
    } else {
        false
    };
    if review_feedback
        && (!matches!(status, PersistedToolStatus::Failure | PersistedToolStatus::Denied) || provider_native)
    {
        return Err(SessionFormatError::Malformed);
    }

    let mut memory = ToolResultMemory::inline(
        require_usize(entry, "output_bytes")?,
        require_usize(entry, "stored_output_bytes")?,
        require_bool(entry, "truncated")?,
    );
    match (
        optional_text_at(entry, "output_handle")?,
        optional_text_at(entry, "preview")?,
    ) {
        (None, None) => {}
        (Some(handle), Some(preview)) => memory = memory.stored(handle, preview),
        _ => return Err(SessionFormatError::Malformed),
    }
    if extended
        && let Some(presentation) =
            parse_optional_committed_file(at(entry, "committed_file_presentation")?, schema_number >= 14)?
    {
        memory = memory.committing(presentation);
    }
    if schema_number >= 3 {
        if let Some(replay) = parse_optional_replay(at(entry, "command_output_replay")?)? {
            memory = memory.replayable(replay);
        }
        if let Some(outcome) = parse_optional_process(at(entry, "command_process_presentation")?)? {
            memory = memory.ending(outcome);
        }
    }
    if schema_number >= 4
        && let Some(presentation) = parse_optional_terminal_action(at(entry, "terminal_action_presentation")?)?
    {
        memory = memory.terminating(presentation);
    }
    if schema_number >= 11 {
        let fragments = serde_json::from_value(at(entry, "output_fragments")?.clone())
            .map_err(|_| SessionFormatError::Malformed)?;
        memory = memory.carrying_output_fragments(fragments);
    }
    if schema_number >= 12
        && let Some(handle) = optional_text_at(entry, "tool_image_handle")?
    {
        memory = memory.saving_images(handle);
    }
    if schema_number >= 13 {
        let observations: Option<ToolResultObservations> =
            serde_json::from_value(at(entry, "observations")?.clone()).map_err(|_| SessionFormatError::Malformed)?;
        if let Some(observations) = observations {
            if let Some(coverage) = observations.coverage.filter(|_| schema_number < 16) {
                memory = memory.covering(coverage);
            }
            memory = memory.observing(observations);
        }
    }
    if schema_number >= 16 {
        let images = at(entry, "tool_images")?
            .as_array()
            .ok_or(SessionFormatError::Malformed)?
            .iter()
            .map(|value| {
                let image = exact_object(value, &["data", "mime_type"])?;
                Ok(ToolImage {
                    data: require_str(image, "data")?.to_owned(),
                    mime_type: require_str(image, "mime_type")?.to_owned(),
                })
            })
            .collect::<Result<Vec<_>, SessionFormatError>>()?;
        let coverage: Option<ReadCoverage> =
            serde_json::from_value(at(entry, "coverage")?.clone()).map_err(|_| SessionFormatError::Malformed)?;
        let unavailable = require_bool(entry, "images_unavailable")?;
        let cause: Option<ImageUnavailableCause> =
            serde_json::from_value(at(entry, "image_unavailable_cause")?.clone())
                .map_err(|_| SessionFormatError::Malformed)?;
        if (unavailable && !images.is_empty()) || (!unavailable && cause.is_some()) {
            return Err(SessionFormatError::Malformed);
        }
        memory = memory.carrying(images);
        if let Some(coverage) = coverage {
            memory = memory.covering(coverage);
        }
        if unavailable {
            memory = memory.marking_images_unavailable_because(cause);
        }
    }

    let created_at_ms = require_i64(entry, "created_at_ms")?;
    Ok(PersistedToolResult {
        call: ToolCallId::new(text_at(entry, "tool_call_id")?).map_err(|_| SessionFormatError::Malformed)?,
        tool_name: ToolName::new(text_at(entry, "tool_name")?).map_err(|_| SessionFormatError::Malformed)?,
        status,
        output: text_at(entry, "output")?,
        memory,
        provider_native,
        review_feedback,
        created_at: (created_at_ms != 0).then(|| UnixMillis::new(created_at_ms)),
        permission_feedback: match schema_number {
            1 => Vec::new(),
            2..=16 => text_array(at(entry, "permission_feedback")?)?,
            _ => return Err(SessionFormatError::Malformed),
        },
    })
}

/// What one call did to one file, read back.
pub(crate) fn parse_file_evidence(value: &Value) -> Result<FileEvidence, SessionFormatError> {
    let entry = exact_object(
        value,
        &[
            "path",
            "new_path",
            "tool_call_id",
            "tool_name",
            "action",
            "status",
            "model_view_covers_full_file",
            "stale",
        ],
    )?;
    Ok(FileEvidence {
        path: text_at(entry, "path")?,
        new_path: optional_text_at(entry, "new_path")?,
        call: ToolCallId::new(text_at(entry, "tool_call_id")?).map_err(|_| SessionFormatError::Malformed)?,
        tool_name: ToolName::new(text_at(entry, "tool_name")?).map_err(|_| SessionFormatError::Malformed)?,
        action: parse_file_action(require_str(entry, "action")?)?,
        status: parse_tool_status(require_str(entry, "status")?)?,
        model_view_covers_full_file: require_bool(entry, "model_view_covers_full_file")?,
        stale: require_bool(entry, "stale")?,
    })
}

/// The change one call committed to one file, when it committed one.
fn parse_optional_committed_file(
    value: &Value,
    captured_reviews: bool,
) -> Result<Option<CommittedFilePresentation>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    let keys = [
        "path",
        "kind",
        "lines",
        "additions",
        "deletions",
        "truncated",
        "previous_content",
        "after_content",
        "lifecycle_id",
    ];
    let extended = [&keys[..], &["review_lines"]].concat();
    let entry = if captured_reviews {
        exact_variant_object(value, &keys, &extended)?.0
    } else {
        exact_object(value, &keys)?
    };
    let presentation = CommittedFilePresentation {
        path: text_at(entry, "path")?,
        kind: match require_str(entry, "kind")? {
            "added" => CommittedFileKind::Added,
            "edited" => CommittedFileKind::Edited,
            _ => return Err(SessionFormatError::Malformed),
        },
        lines: at(entry, "lines")?
            .as_array()
            .ok_or(SessionFormatError::Malformed)?
            .iter()
            .map(parse_committed_line)
            .collect::<Result<Vec<_>, _>>()?,
        stat: DiffStat {
            additions: require_usize(entry, "additions")?,
            deletions: require_usize(entry, "deletions")?,
        },
        truncated: require_bool(entry, "truncated")?,
        previous_content: parse_optional_committed_file_content(Some(at(entry, "previous_content")?))?,
        after_content: parse_optional_committed_file_content(Some(at(entry, "after_content")?))?,
        lifecycle_id: parse_optional_lifecycle_id(at(entry, "lifecycle_id")?)?,
        review_lines: match entry.get("review_lines") {
            None | Some(Value::Null) => None,
            Some(Value::Array(rows)) => Some(trogonai_harness_types::CommittedFileReview::Inline(
                rows.iter().map(parse_committed_line).collect::<Result<Vec<_>, _>>()?,
            )),
            Some(value) => Some(serde_json::from_value(value.clone()).map_err(|_| SessionFormatError::Malformed)?),
        },
    };
    if !presentation.full_view_source_is_valid() {
        return Err(SessionFormatError::Malformed);
    }
    Ok(Some(presentation))
}

/// One line of a committed change.
fn parse_committed_line(value: &Value) -> Result<CommittedFileLine, SessionFormatError> {
    let entry = exact_object(value, &["kind", "old_line", "new_line", "text"])?;
    Ok(CommittedFileLine::restored(
        parse_line_kind(require_str(entry, "kind")?)?,
        optional_line_number(entry.get("old_line"))?,
        optional_line_number(entry.get("new_line"))?,
        &text_at(entry, "text")?,
    ))
}

/// The call a committed change came from.
fn parse_optional_lifecycle_id(value: &Value) -> Result<Option<ToolLifecycleId>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    let entry = exact_object(value, &["turn_id", "call_id"])?;
    let turn = u64::try_from(require_i64(entry, "turn_id")?).map_err(|_| SessionFormatError::Malformed)?;
    Ok(Some(ToolLifecycleId::new(
        TurnId::new(turn),
        ToolCallId::new(text_at(entry, "call_id")?).map_err(|_| SessionFormatError::Malformed)?,
    )))
}

/// What was left of a command the user stopped.
fn cancelled_command_json(presentation: &CancelledCommandPresentation) -> Value {
    let mut json = Map::new();
    json.insert(
        "output_replay".to_owned(),
        presentation
            .output_replay
            .as_ref()
            .map_or(Value::Null, command_output_replay_json),
    );
    json.insert(
        "command_artifact_handle".to_owned(),
        optional_durable_json(presentation.command_artifact_handle.as_deref()),
    );
    Value::Object(json)
}

/// What was left of a stopped command, read back.
fn parse_cancelled_command(value: &Value) -> Result<CancelledCommandPresentation, SessionFormatError> {
    let entry = exact_object(value, &["output_replay", "command_artifact_handle"])?;
    Ok(CancelledCommandPresentation {
        output_replay: parse_optional_replay(at(entry, "output_replay")?)?,
        command_artifact_handle: optional_text_at(entry, "command_artifact_handle")?,
    })
}

/// Whether a command's output survives to be replayed.
fn command_output_replay_json(replay: &CommandOutputReplay) -> Value {
    let mut json = Map::new();
    match replay {
        CommandOutputReplay::Available(descriptor) => {
            json.insert("kind".to_owned(), "available".into());
            json.insert("handle".to_owned(), durable_json(&descriptor.handle));
            json.insert("framed_bytes".to_owned(), descriptor.framed_bytes.into());
        }
        CommandOutputReplay::Unavailable => {
            json.insert("kind".to_owned(), "unavailable".into());
        }
    }
    Value::Object(json)
}

/// Whether a command's output can still be replayed, read back.
fn parse_optional_replay(value: &Value) -> Result<Option<CommandOutputReplay>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    match require_str(require_object(value)?, "kind")? {
        "unavailable" => {
            exact_object(value, &["kind"])?;
            Ok(Some(CommandOutputReplay::Unavailable))
        }
        "available" => {
            let entry = exact_object(value, &["kind", "handle", "framed_bytes"])?;
            Ok(Some(CommandOutputReplay::Available(CommandOutputReplayDescriptor {
                handle: text_at(entry, "handle")?,
                framed_bytes: require_usize(entry, "framed_bytes")?,
            })))
        }
        _ => Err(SessionFormatError::Malformed),
    }
}

/// How a command's process ended.
fn process_json(outcome: CommandProcessOutcome) -> Value {
    let mut json = Map::new();
    match outcome {
        CommandProcessOutcome::Exited { code } => {
            json.insert("kind".to_owned(), "exit_code".into());
            json.insert("value".to_owned(), code.into());
        }
        CommandProcessOutcome::Signaled { signal } => {
            json.insert("kind".to_owned(), "signal".into());
            json.insert("value".to_owned(), signal.into());
        }
        CommandProcessOutcome::TimedOut => {
            json.insert("kind".to_owned(), "timed_out".into());
            json.insert("value".to_owned(), Value::Null);
        }
        CommandProcessOutcome::OutputCaptureFailed => {
            json.insert("kind".to_owned(), "output_capture_failed".into());
            json.insert("value".to_owned(), Value::Null);
        }
    }
    Value::Object(json)
}

/// How a command's process ended, read back.
fn parse_optional_process(value: &Value) -> Result<Option<CommandProcessOutcome>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    let entry = exact_object(value, &["kind", "value"])?;
    match require_str(entry, "kind")? {
        "exit_code" => Ok(Some(CommandProcessOutcome::Exited {
            code: require_i64(entry, "value")?,
        })),
        "signal" => Ok(Some(CommandProcessOutcome::Signaled {
            signal: u32::try_from(require_i64(entry, "value")?).map_err(|_| SessionFormatError::Malformed)?,
        })),
        "timed_out" => valueless(entry, CommandProcessOutcome::TimedOut),
        "output_capture_failed" => valueless(entry, CommandProcessOutcome::OutputCaptureFailed),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// An outcome whose kind says everything, so a `value` beside it is a record
/// written by something that meant a different outcome.
fn valueless(
    entry: &Map<String, Value>,
    outcome: CommandProcessOutcome,
) -> Result<Option<CommandProcessOutcome>, SessionFormatError> {
    if entry.get("value").is_some_and(Value::is_null) {
        Ok(Some(outcome))
    } else {
        Err(SessionFormatError::Malformed)
    }
}

/// The provider's own rendering of one assistant turn, on the way out.
fn provider_replay_json(replay: Option<&ProviderReplay>) -> Value {
    replay.map_or(Value::Null, |replay| crate::plain_json::plain_value(&replay))
}

/// The provider's own rendering of one assistant turn, read back.
///
/// A replay that names no model, names one too long for a conversation record, carries no
/// parts, or carries parts that are not text is refused rather than repaired.
fn parse_provider_replay(value: &Value) -> Result<Option<ProviderReplay>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    let replay: ProviderReplay = serde_json::from_value(value.clone()).map_err(|_| SessionFormatError::Malformed)?;
    if replay.source.model.as_str().len() > MAX_CONVERSATION_IDENTITY_BYTES
        || replay.parts_json.is_empty()
        || replay.parts_json.len() > ProviderReplay::MAX_BYTES
    {
        return Err(SessionFormatError::Malformed);
    }
    Ok(Some(replay))
}

/// How a terminal action ended, on the way out.
fn terminal_action_json(presentation: TerminalActionPresentation) -> Value {
    let mut json = Map::new();
    match presentation {
        TerminalActionPresentation::Returned(returned) => {
            json.insert("kind".to_owned(), "returned".into());
            json.insert("outcome".to_owned(), terminal_return_json(returned));
        }
        TerminalActionPresentation::Failed(failed) => {
            json.insert("kind".to_owned(), "failed".into());
            json.insert("code".to_owned(), crate::plain_json::plain_value(&failed));
        }
    }
    Value::Object(json)
}

/// How a terminal action that reached the terminal ended, on the way out.
fn terminal_return_json(outcome: TerminalReturnPresentation) -> Value {
    let mut json = Map::new();
    match outcome {
        TerminalReturnPresentation::Started => {
            json.insert("kind".to_owned(), "started".into());
            json.insert("value".to_owned(), Value::Null);
        }
        TerminalReturnPresentation::ConditionMet => {
            json.insert("kind".to_owned(), "condition_met".into());
            json.insert("value".to_owned(), Value::Null);
        }
        TerminalReturnPresentation::SafetyCeiling => {
            json.insert("kind".to_owned(), "safety_ceiling".into());
            json.insert("value".to_owned(), Value::Null);
        }
        TerminalReturnPresentation::Cancelled => {
            json.insert("kind".to_owned(), "cancelled".into());
            json.insert("value".to_owned(), Value::Null);
        }
        TerminalReturnPresentation::Exited { code } => {
            json.insert("kind".to_owned(), "exited".into());
            json.insert("value".to_owned(), code.into());
        }
        TerminalReturnPresentation::Signaled { signal } => {
            json.insert("kind".to_owned(), "signal".into());
            json.insert("value".to_owned(), signal.into());
        }
    }
    Value::Object(json)
}

/// How a terminal action ended, read back.
fn parse_optional_terminal_action(value: &Value) -> Result<Option<TerminalActionPresentation>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    let entry = require_object(value)?;
    match require_str(entry, "kind")? {
        "returned" => {
            let object = exact_object(value, &["kind", "outcome"])?;
            Ok(Some(TerminalActionPresentation::Returned(parse_terminal_return(at(
                object, "outcome",
            )?)?)))
        }
        "failed" => {
            let object = exact_object(value, &["kind", "code"])?;
            let code =
                serde_json::from_value(at(object, "code")?.clone()).map_err(|_| SessionFormatError::Malformed)?;
            Ok(Some(TerminalActionPresentation::Failed(code)))
        }
        _ => Err(SessionFormatError::Malformed),
    }
}

/// How a terminal action that reached the terminal ended, read back.
fn parse_terminal_return(value: &Value) -> Result<TerminalReturnPresentation, SessionFormatError> {
    let entry = exact_object(value, &["kind", "value"])?;
    match require_str(entry, "kind")? {
        "started" if entry.get("value").is_some_and(Value::is_null) => Ok(TerminalReturnPresentation::Started),
        "condition_met" if entry.get("value").is_some_and(Value::is_null) => {
            Ok(TerminalReturnPresentation::ConditionMet)
        }
        "safety_ceiling" if entry.get("value").is_some_and(Value::is_null) => {
            Ok(TerminalReturnPresentation::SafetyCeiling)
        }
        "cancelled" if entry.get("value").is_some_and(Value::is_null) => Ok(TerminalReturnPresentation::Cancelled),
        "exited" => Ok(TerminalReturnPresentation::Exited {
            code: i32::try_from(require_i64(entry, "value")?).map_err(|_| SessionFormatError::Malformed)?,
        }),
        "signal" => Ok(TerminalReturnPresentation::Signaled {
            signal: u32::try_from(require_i64(entry, "value")?).map_err(|_| SessionFormatError::Malformed)?,
        }),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// The record an older runtime filed a background turn under, checked and dropped.
///
/// The runtime files nothing for a command it no longer owns, so the identifier is read only to refuse a
/// record this did not write: one spelled any other way is one it cannot vouch for.
fn require_optional_identifier(value: &Value) -> Result<(), SessionFormatError> {
    if value.is_null() {
        return Ok(());
    }
    let raw = value.as_str().ok_or(SessionFormatError::Malformed)?;
    let spelled_as_written = raw.len() == 32
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !spelled_as_written {
        return Err(SessionFormatError::Malformed);
    }
    Ok(())
}

/// How a turn that ended early is spelled in the record.
fn terminal_reason_label(reason: InterruptedTerminalReason) -> &'static str {
    match reason {
        InterruptedTerminalReason::Cancelled => "cancelled",
        InterruptedTerminalReason::Failed => "failed",
    }
}

/// A stored byte field, on the way out.
fn durable_json(text: &str) -> Value {
    Value::String(text.to_owned())
}

/// A stored byte field that was allowed to be absent, on the way out.
fn optional_durable_json(text: Option<&str>) -> Value {
    text.map_or(Value::Null, durable_json)
}

/// The value under `key`, which has to be there.
fn at<'value>(entry: &'value Map<String, Value>, key: &str) -> Result<&'value Value, SessionFormatError> {
    entry.get(key).ok_or(SessionFormatError::Malformed)
}

/// Stored bytes as the text a turn can hold.
fn durable_text(value: &Value) -> Result<String, SessionFormatError> {
    String::from_utf8(DurableBytes::from_json(value)?.into_bytes()).map_err(|_| SessionFormatError::Malformed)
}

/// The stored bytes under `key`, which have to be there.
fn text_at(entry: &Map<String, Value>, key: &str) -> Result<String, SessionFormatError> {
    durable_text(at(entry, key)?)
}

/// Stored bytes that may be `null`.
fn optional_text(value: &Value) -> Result<Option<String>, SessionFormatError> {
    if value.is_null() {
        return Ok(None);
    }
    durable_text(value).map(Some)
}

/// The stored bytes under `key`, which have to be there and may be `null`.
fn optional_text_at(entry: &Map<String, Value>, key: &str) -> Result<Option<String>, SessionFormatError> {
    optional_text(at(entry, key)?)
}

/// A stored run of bytes.
fn text_array(value: &Value) -> Result<Vec<String>, SessionFormatError> {
    value
        .as_array()
        .ok_or(SessionFormatError::Malformed)?
        .iter()
        .map(durable_text)
        .collect()
}

/// The object behind a value written in one of two shapes.
///
/// Which shape it is has to follow from the record itself rather than from what
/// a reader hopes to find, so it is the count of keys that decides, and each
/// shape is then held to being exactly itself.
fn exact_variant_object<'value>(
    value: &'value Value,
    legacy: &[&str],
    extended: &[&str],
) -> Result<(&'value Map<String, Value>, bool), SessionFormatError> {
    let object = require_object(value)?;
    if object.len() == legacy.len() {
        return Ok((exact_object(value, legacy)?, false));
    }
    if object.len() == extended.len() {
        return Ok((exact_object(value, extended)?, true));
    }
    Err(SessionFormatError::Malformed)
}

#[cfg(test)]
#[path = "durable_turn_tests.rs"]
mod tests;
