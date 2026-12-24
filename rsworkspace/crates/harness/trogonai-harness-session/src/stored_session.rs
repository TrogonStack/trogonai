//! Reading back a session record an earlier runtime wrote.
//!
//! The one thing that is repaired is a tool call whose stored arguments are not
//! JSON. Those cannot be replayed and cannot be re-sent, so the call is given
//! empty arguments and the answer beside it is rewritten to say the arguments
//! were malformed, which is what the model would have been told at the time.

use serde_json::{Map, Value};
use trogonai_harness_contracts::ExecutionFailure;
use trogonai_harness_types::chat::{ImageAttachment, ToolCall};
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::execution::{
    ExecutionMemory, FileEvidence, FileEvidenceAction, PersistedSteering, ToolExecutionStep, UserTurn,
};
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CancellationOrigin, CompactedSummaryHistoryTurn, HistoryTurn, InterruptedHistoryTurn,
    InterruptedTerminalReason, LegacyCompactedContext,
};
use trogonai_harness_types::id::{SessionId, ToolCallId, ToolName};
use trogonai_harness_types::lifecycle_id::{ToolLifecycleId, TurnId};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::result::{
    CommittedFileContent, CommittedFileKind, CommittedFileLine, CommittedFileLineKind, CommittedFilePresentation,
    DiffStat,
};
use trogonai_harness_types::time::UnixMillis;

use crate::layout::WorkspaceRoot;
use crate::session_json::SessionTokenUsage;

/// Why a stored session could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionFormatError {
    /// The bytes are not a session record this runtime recognises.
    #[error("the file is not a session record trogonai can read")]
    Malformed,
    /// The record says it was written under a schema this runtime does not read.
    #[error("the file is schema version {version}, which this trogonai does not read")]
    UnsupportedSchema {
        /// The version the record claims.
        version: i64,
    },
}

/// The schema versions this runtime reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaVersion {
    /// The first, which stored no permission feedback beside a result.
    V1,
    /// The second, which does.
    V2,
}

impl SchemaVersion {
    /// How a record that carries the snapshot's shape spells this version.
    #[must_use]
    pub const fn storage_format(self) -> &'static str {
        match self {
            Self::V1 => "legacy_snapshot_v1",
            Self::V2 => "legacy_snapshot_v2",
        }
    }

    /// The number a record that carries the snapshot's shape spells it as.
    #[must_use]
    pub const fn number(self) -> u8 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }

    /// The version `raw` spells, when it spells one.
    #[must_use]
    pub fn from_storage_format(raw: &str) -> Option<Self> {
        match raw {
            "legacy_snapshot_v1" => Some(Self::V1),
            "legacy_snapshot_v2" => Some(Self::V2),
            _ => None,
        }
    }

    /// The version this number names.
    fn from_number(version: i64) -> Result<Self, SessionFormatError> {
        match version {
            1 => Ok(Self::V1),
            2 => Ok(Self::V2),
            version => Err(SessionFormatError::UnsupportedSchema { version }),
        }
    }
}

/// A session as a file holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSession {
    /// What the session is called.
    pub id: SessionId,
    /// The project it belongs to, when it names one the runtime can find again.
    pub workspace_root: Option<WorkspaceRoot>,
    /// When it was started.
    pub created_at: UnixMillis,
    /// When it was last written.
    pub updated_at: UnixMillis,
    /// The language it is being held in.
    pub conversation_language: ConversationLanguage,
    /// Every turn, oldest first.
    pub history: Vec<HistoryTurn>,
    /// What it has spent.
    pub token_usage: SessionTokenUsage,
}

/// Reads one stored session.
///
/// # Errors
///
/// Returns [`SessionFormatError`] when the text is not a record this runtime reads.
pub fn parse_stored_session(json_text: &str) -> Result<StoredSession, SessionFormatError> {
    let root = serde_json::from_str::<Value>(json_text).map_err(|_| SessionFormatError::Malformed)?;
    let root = object(&root)?;
    SchemaVersion::from_number(require_i64(root, "schema_version")?)?;

    let history_value = root.get("history").ok_or(SessionFormatError::Malformed)?;
    let entries = history_value.as_array().ok_or(SessionFormatError::Malformed)?;
    let history = entries.iter().map(parse_history_turn).collect::<Result<Vec<_>, _>>()?;
    if require_usize(root, "history_len")? != history.len() {
        return Err(SessionFormatError::Malformed);
    }

    Ok(StoredSession {
        id: SessionId::new(require_str(root, "id")?).map_err(|_| SessionFormatError::Malformed)?,
        workspace_root: optional_string(root.get("workspace_root"))?
            .as_deref()
            .and_then(WorkspaceRoot::new),
        created_at: UnixMillis::new(require_i64(root, "created_at_ms")?),
        updated_at: UnixMillis::new(require_i64(root, "updated_at_ms")?),
        conversation_language: ConversationLanguage::new(require_str(root, "conversation_language")?)
            .map_err(|_| SessionFormatError::Malformed)?,
        history,
        token_usage: SessionTokenUsage {
            input: unsigned_or_zero(root.get("total_input_tokens")),
            output: unsigned_or_zero(root.get("total_output_tokens")),
            web_search_requests: unsigned_or_zero(root.get("total_web_search_requests")),
        },
    })
}

/// Reads the schema version a record claims and nothing else.
///
/// # Errors
///
/// Returns [`SessionFormatError`] when the text is not an object with a version
/// this runtime reads.
pub fn parse_schema_version(json_text: &str) -> Result<SchemaVersion, SessionFormatError> {
    let root = serde_json::from_str::<Value>(json_text).map_err(|_| SessionFormatError::Malformed)?;
    SchemaVersion::from_number(require_i64(object(&root)?, "schema_version")?)
}

/// Reads only which project a record belongs to.
///
/// The schema version is not consulted, because asking where a session lives is
/// how the runtime decides whether to offer it at all, and a record it cannot open is
/// still a record that belongs somewhere.
///
/// # Errors
///
/// Returns [`SessionFormatError`] when the text is not a JSON object.
pub fn parse_workspace_root(json_text: &str) -> Result<Option<WorkspaceRoot>, SessionFormatError> {
    let root = serde_json::from_str::<Value>(json_text).map_err(|_| SessionFormatError::Malformed)?;
    Ok(optional_string(object(&root)?.get("workspace_root"))?
        .as_deref()
        .and_then(WorkspaceRoot::new))
}

/// One stored turn.
fn parse_history_turn(value: &Value) -> Result<HistoryTurn, SessionFormatError> {
    let entry = object(value)?;
    match require_str(entry, "kind")? {
        "compacted_summary" => parse_compacted_summary(entry).map(HistoryTurn::CompactedSummary),
        "assistant" => Ok(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
            definition: None,
            user: parse_user_turn(entry.get("user").ok_or(SessionFormatError::Malformed)?)?,
            assistant: require_str(entry, "assistant")?.to_owned(),
            execution: parse_execution(entry.get("execution"))?,
            provider_replay: None,
        }))),
        "background_command" => parse_legacy_background_command(entry),
        "interrupted" => Ok(HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
            definition: None,
            user: parse_user_turn(entry.get("user").ok_or(SessionFormatError::Malformed)?)?,
            assistant: optional_string(entry.get("assistant"))?,
            tool_call: parse_optional_tool_call(entry.get("tool_call"))?,
            completed_tool_names: optional_string_array(entry.get("completed_tool_names"))?
                .into_iter()
                .map(|name| ToolName::new(name).map_err(|_| SessionFormatError::Malformed))
                .collect::<Result<Vec<_>, _>>()?,
            execution: parse_execution(entry.get("execution"))?,
            cancelled_command: None,
            terminal_reason: parse_terminal_reason(entry.get("terminal_reason"))?,
            cancellation_origin: CancellationOrigin::Turn,
        }))),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// A summary standing in for turns that were removed.
///
/// The two completeness flags say whether what the summary carries is all there
/// was. Older records do not carry them, and the answer for those is whatever
/// their presence would have implied: a record that kept the text has all of
/// it, and a record that removed no turns had none to keep.
fn parse_compacted_summary(entry: &Map<String, Value>) -> Result<CompactedSummaryHistoryTurn, SessionFormatError> {
    let stored_messages = entry.get("root_user_messages");
    let removed_turn_count = require_usize(entry, "removed_turn_count")?;
    Ok(CompactedSummaryHistoryTurn {
        summary: require_str(entry, "summary")?.to_owned(),
        removed_turn_count,
        compaction_count: require_usize(entry, "compaction_count")?,
        legacy: LegacyCompactedContext {
            root_user_messages: match stored_messages {
                None => Vec::new(),
                Some(messages) => strict_string_array(messages)?,
            },
            root_user_messages_complete: match entry.get("root_user_messages_complete") {
                Some(_) => require_bool(entry, "root_user_messages_complete")?,
                None => stored_messages.is_some() || removed_turn_count == 0,
            },
            permission_feedback: optional_string_array(entry.get("permission_feedback"))?,
            permission_feedback_complete: match entry.get("permission_feedback_complete") {
                Some(_) => require_bool(entry, "permission_feedback_complete")?,
                None => removed_turn_count == 0,
            },
        },
    })
}

/// What the user asked, and what they attached.
fn parse_user_turn(value: &Value) -> Result<UserTurn, SessionFormatError> {
    let entry = object(value)?;
    Ok(UserTurn {
        text: require_str(entry, "text")?.to_owned(),
        images: parse_images(entry.get("images"))?,
        work_id: None,
        message_id: None,
        operations: Vec::new(),
    })
}

/// The images a turn carried.
///
/// A snapshot is a path and the hash of what was at it. One without the other
/// describes nothing, so a record holding half of it is refused.
fn parse_images(value: Option<&Value>) -> Result<Vec<ImageAttachment>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let entries = value.as_array().ok_or(SessionFormatError::Malformed)?;
    entries
        .iter()
        .map(|entry| {
            let entry = object(entry)?;
            let snapshot_path = optional_string(entry.get("snapshot_path"))?;
            let snapshot_sha256 = optional_string(entry.get("snapshot_sha256"))?;
            if snapshot_path.is_none() != snapshot_sha256.is_none() {
                return Err(SessionFormatError::Malformed);
            }
            Ok(ImageAttachment {
                id: match entry.get("id") {
                    Some(_) => require_usize(entry, "id")?,
                    None => 0,
                },
                path: require_str(entry, "path")?.to_owned(),
                media_type: require_str(entry, "media_type")?.to_owned(),
                snapshot_path,
                snapshot_sha256,
            })
        })
        .collect()
}

/// How a turn that ended early is recorded, defaulting to the way most do.
fn parse_terminal_reason(value: Option<&Value>) -> Result<InterruptedTerminalReason, SessionFormatError> {
    let Some(value) = value else {
        return Ok(InterruptedTerminalReason::Cancelled);
    };
    match value.as_str().ok_or(SessionFormatError::Malformed)? {
        "cancelled" => Ok(InterruptedTerminalReason::Cancelled),
        "failed" => Ok(InterruptedTerminalReason::Failed),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// A turn an older runtime left a command running after.
///
/// The runtime no longer owns a command past the turn that started it, so the record reads back as the
/// turn the model answered, with what it said rewritten to name a process nothing controls any
/// more.
fn parse_legacy_background_command(entry: &serde_json::Map<String, Value>) -> Result<HistoryTurn, SessionFormatError> {
    let user = parse_user_turn(entry.get("user").ok_or(SessionFormatError::Malformed)?)?;
    let spoken = optional_string(entry.get("assistant"))?;
    let execution = parse_execution(entry.get("execution"))?;
    let log_path = require_str(entry, "log_path")?.to_owned();
    let url = optional_string(entry.get("url"))?;
    require_bool(entry, "expect_url")?;
    require_optional_background_record_id(entry.get("background_record_id"))?;
    Ok(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user,
        assistant: crate::durable_turn::legacy_background_assistant(spoken.as_deref(), &log_path, url.as_deref()),
        execution,
        provider_replay: None,
    })))
}

/// The record an older runtime filed a background turn under, checked and dropped.
///
/// The runtime files nothing for a command it no longer owns, so the identifier is read only to refuse a
/// record written in a shape this cannot vouch for.
fn require_optional_background_record_id(value: Option<&Value>) -> Result<(), SessionFormatError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    let raw = value.as_str().ok_or(SessionFormatError::Malformed)?;
    if raw.len() != 32
        || !raw
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(SessionFormatError::Malformed);
    }
    Ok(())
}

/// What a turn did, when the record says it did anything.
fn parse_execution(value: Option<&Value>) -> Result<ExecutionMemory, SessionFormatError> {
    let Some(value) = value else {
        return Ok(ExecutionMemory::default());
    };
    if value.is_null() {
        return Ok(ExecutionMemory::default());
    }
    let entry = object(value)?;
    let schema_version = match entry.get("schema_version") {
        None => 1,
        Some(_) => {
            let version = require_i64(entry, "schema_version")?;
            if !(1..=3).contains(&version) {
                return Err(SessionFormatError::Malformed);
            }
            version
        }
    };
    let tool_steps = parse_tool_steps(entry.get("tool_steps"), schema_version)?;
    let steering = parse_optional_steering(entry.get("steering"), schema_version, tool_steps.len())?;
    Ok(ExecutionMemory {
        tool_steps,
        files: parse_file_evidence(entry.get("files"))?,
        steering,
        ..ExecutionMemory::default()
    })
}

/// Guidance the user gave between rounds, with the round it followed.
///
/// Schema 1 and 2 wrote bare strings and pinned every piece to the end of the turn; schema 3
/// writes objects that name the round and any half-spoken assistant text the guidance
/// interrupted.
fn parse_optional_steering(
    value: Option<&Value>,
    schema_version: i64,
    tool_step_count: usize,
) -> Result<Vec<PersistedSteering>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value.as_array().ok_or(SessionFormatError::Malformed)?;
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    let mut steering = Vec::with_capacity(entries.len());
    let mut prior_tool_step_count = 0usize;
    for (index, item) in entries.iter().enumerate() {
        let parsed = if schema_version <= 2 {
            let text = item.as_str().ok_or(SessionFormatError::Malformed)?;
            PersistedSteering::new(text, tool_step_count)
        } else {
            let object = object(item)?;
            let after_tool_steps = require_usize(object, "after_tool_step_count")?;
            if after_tool_steps > tool_step_count || (index > 0 && after_tool_steps < prior_tool_step_count) {
                return Err(SessionFormatError::Malformed);
            }
            let text = require_str(object, "text")?.to_owned();
            let assistant_prefix = optional_string(object.get("assistant_prefix"))?;
            let mut steering = PersistedSteering::new(text, after_tool_steps);
            if let Some(prefix) = assistant_prefix {
                steering = steering.interrupting(prefix);
            }
            steering
        };
        prior_tool_step_count = parsed.after_tool_steps;
        steering.push(parsed);
    }
    Ok(steering)
}

/// The rounds of calls a turn made.
fn parse_tool_steps(value: Option<&Value>, schema_version: i64) -> Result<Vec<ToolExecutionStep>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let entries = value.as_array().ok_or(SessionFormatError::Malformed)?;
    entries
        .iter()
        .map(|entry| {
            let entry = object(entry)?;
            let assistant = optional_string(entry.get("assistant"))?;
            let mut malformed = Vec::new();
            let mut tool_calls = Vec::new();
            for (index, call) in array_or_empty(entry.get("tool_calls"))?.iter().enumerate() {
                let (call, arguments_were_malformed) = parse_tool_call(call)?;
                if arguments_were_malformed {
                    malformed.push(index);
                }
                tool_calls.push(call);
            }
            let mut tool_results = Vec::new();
            for result in array_or_empty(entry.get("tool_results"))? {
                tool_results.push(parse_tool_result(result, schema_version)?);
            }
            for index in malformed {
                say_the_arguments_were_malformed(&tool_calls, &mut tool_results, index)?;
            }
            Ok(ToolExecutionStep {
                assistant,
                tool_calls,
                tool_results,
                ..ToolExecutionStep::default()
            })
        })
        .collect()
}

/// Rewrites the answer beside a call whose arguments could not be read.
///
/// The call is only repairable if exactly one answer belongs to it and that
/// answer came from the tool the call named. Anything else means the record no
/// longer says which answer went with which call, and guessing would attribute
/// one tool's output to another.
pub(crate) fn say_the_arguments_were_malformed(
    calls: &[ToolCall],
    results: &mut [PersistedToolResult],
    index: usize,
) -> Result<(), SessionFormatError> {
    let call = &calls[index];
    if calls.iter().filter(|other| other.id == call.id).count() != 1 {
        return Err(SessionFormatError::Malformed);
    }
    let mut matching = results.iter_mut().filter(|result| result.call == call.id);
    let result = matching.next().ok_or(SessionFormatError::Malformed)?;
    if matching.next().is_some() || result.tool_name != call.name {
        return Err(SessionFormatError::Malformed);
    }

    let output = ExecutionFailure::malformed_arguments(call.name.clone()).to_json();
    let bytes = output.len();
    let mut memory = ToolResultMemory::inline(bytes, bytes, false);
    if let Some(committed) = result.memory.committed_file() {
        memory = memory.committing(committed.clone());
    }
    result.status = PersistedToolStatus::Failure;
    result.output = output;
    result.memory = memory;
    result.provider_native = false;
    Ok(())
}

/// The call that was in flight when a turn was interrupted.
///
/// Nothing answered it, so there is no answer to rewrite: arguments that cannot
/// be read are simply emptied.
fn parse_optional_tool_call(value: Option<&Value>) -> Result<Option<ToolCall>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    parse_tool_call(value).map(|(call, _)| Some(call))
}

/// One call, and whether its stored arguments could be read.
fn parse_tool_call(value: &Value) -> Result<(ToolCall, bool), SessionFormatError> {
    let entry = object(value)?;
    let stored_arguments = require_str(entry, "arguments_json")?;
    let malformed = !trogonai_harness_types::json::is_strict_document(stored_arguments);
    let arguments = if malformed { "{}" } else { stored_arguments }.to_owned();
    let id = ToolCallId::new(require_str(entry, "id")?).map_err(|_| SessionFormatError::Malformed)?;
    let name = ToolName::new(require_str(entry, "name")?).map_err(|_| SessionFormatError::Malformed)?;
    let mut call = match optional_string(entry.get("provider_result"))? {
        None => ToolCall::local(id, name, arguments),
        Some(result) => ToolCall::provider_executed(id, name, arguments, result),
    };
    call.issued_as = crate::durable_turn::issued_call_id(entry)?;
    Ok((call, malformed))
}

/// One answer, and what its text no longer states.
fn parse_tool_result(value: &Value, schema_version: i64) -> Result<PersistedToolResult, SessionFormatError> {
    let entry = object(value)?;
    let output = require_str(entry, "output")?.to_owned();
    let mut memory = ToolResultMemory::inline(
        require_usize(entry, "output_bytes")?,
        require_usize(entry, "stored_output_bytes")?,
        require_bool(entry, "truncated")?,
    );
    match (
        optional_string(entry.get("output_handle"))?,
        optional_string(entry.get("preview"))?,
    ) {
        (None, None) => {}
        (Some(handle), Some(preview)) => memory = memory.stored(handle, preview),
        _ => return Err(SessionFormatError::Malformed),
    }
    if let Some(presentation) = entry.get("committed_file_presentation") {
        memory = memory.committing(parse_committed_file(presentation)?);
    }
    if let Some(fragments) = entry.get("output_fragments") {
        memory = memory.carrying_output_fragments(
            serde_json::from_value(fragments.clone()).map_err(|_| SessionFormatError::Malformed)?,
        );
    }

    let created_at_ms = require_i64(entry, "created_at_ms")?;
    Ok(PersistedToolResult {
        call: ToolCallId::new(require_str(entry, "tool_call_id")?).map_err(|_| SessionFormatError::Malformed)?,
        tool_name: ToolName::new(require_str(entry, "tool_name")?).map_err(|_| SessionFormatError::Malformed)?,
        status: parse_tool_status(require_str(entry, "status")?)?,
        output,
        memory,
        provider_native: require_bool(entry, "provider_native")?,
        review_feedback: false,
        created_at: (created_at_ms != 0).then(|| UnixMillis::new(created_at_ms)),
        permission_feedback: if schema_version <= 1 {
            Vec::new()
        } else {
            strict_string_array(entry.get("permission_feedback").ok_or(SessionFormatError::Malformed)?)?
        },
    })
}

/// The change one call committed to one file.
pub(crate) fn parse_committed_file(value: &Value) -> Result<CommittedFilePresentation, SessionFormatError> {
    let entry = object(value)?;
    let lines = entry
        .get("lines")
        .and_then(Value::as_array)
        .ok_or(SessionFormatError::Malformed)?
        .iter()
        .map(|line| {
            let line = object(line)?;
            Ok(CommittedFileLine::restored(
                parse_line_kind(require_str(line, "kind")?)?,
                optional_line_number(line.get("old_line"))?,
                optional_line_number(line.get("new_line"))?,
                require_str(line, "text")?,
            ))
        })
        .collect::<Result<Vec<_>, SessionFormatError>>()?;

    let presentation = CommittedFilePresentation {
        path: require_str(entry, "path")?.to_owned(),
        kind: match require_str(entry, "kind")? {
            "added" => CommittedFileKind::Added,
            "edited" => CommittedFileKind::Edited,
            _ => return Err(SessionFormatError::Malformed),
        },
        lines,
        stat: DiffStat {
            additions: require_usize(entry, "additions")?,
            deletions: require_usize(entry, "deletions")?,
        },
        truncated: require_bool(entry, "truncated")?,
        previous_content: parse_optional_committed_file_content(entry.get("previous_content"))?,
        after_content: parse_optional_committed_file_content(entry.get("after_content"))?,
        lifecycle_id: parse_lifecycle_id(entry.get("lifecycle_id"))?,
        review_lines: match entry.get("review_lines") {
            None | Some(Value::Null) => None,
            Some(value) => Some(serde_json::from_value(value.clone()).map_err(|_| SessionFormatError::Malformed)?),
        },
    };
    if !presentation.full_view_source_is_valid() {
        return Err(SessionFormatError::Malformed);
    }
    Ok(presentation)
}

/// The call a committed change came from.
fn parse_lifecycle_id(value: Option<&Value>) -> Result<Option<ToolLifecycleId>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let entry = object(value)?;
    let turn = u64::try_from(require_i64(entry, "turn_id")?).map_err(|_| SessionFormatError::Malformed)?;
    Ok(Some(ToolLifecycleId::new(
        TurnId::new(turn),
        ToolCallId::new(require_str(entry, "call_id")?).map_err(|_| SessionFormatError::Malformed)?,
    )))
}

/// What one line of a committed change is.
pub(crate) fn parse_line_kind(value: &str) -> Result<CommittedFileLineKind, SessionFormatError> {
    match value {
        "context" => Ok(CommittedFileLineKind::Context),
        "addition" => Ok(CommittedFileLineKind::Addition),
        "deletion" => Ok(CommittedFileLineKind::Deletion),
        "elision" => Ok(CommittedFileLineKind::Elision),
        "notice" => Ok(CommittedFileLineKind::Notice),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// Whether a stored call worked.
pub(crate) fn parse_tool_status(value: &str) -> Result<PersistedToolStatus, SessionFormatError> {
    match value {
        "success" => Ok(PersistedToolStatus::Success),
        "failure" => Ok(PersistedToolStatus::Failure),
        "denied" => Ok(PersistedToolStatus::Denied),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// What the calls in a turn did to the files they named.
fn parse_file_evidence(value: Option<&Value>) -> Result<Vec<FileEvidence>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or(SessionFormatError::Malformed)?
        .iter()
        .map(|entry| {
            let entry = object(entry)?;
            Ok(FileEvidence {
                path: require_str(entry, "path")?.to_owned(),
                new_path: optional_string(entry.get("new_path"))?,
                call: ToolCallId::new(require_str(entry, "tool_call_id")?)
                    .map_err(|_| SessionFormatError::Malformed)?,
                tool_name: ToolName::new(require_str(entry, "tool_name")?)
                    .map_err(|_| SessionFormatError::Malformed)?,
                action: parse_file_action(require_str(entry, "action")?)?,
                status: parse_tool_status(require_str(entry, "status")?)?,
                model_view_covers_full_file: require_bool(entry, "model_view_covers_full_file")?,
                stale: require_bool(entry, "stale")?,
            })
        })
        .collect()
}

/// What one call did to one file.
pub(crate) fn parse_file_action(value: &str) -> Result<FileEvidenceAction, SessionFormatError> {
    match value {
        "read" => Ok(FileEvidenceAction::Read),
        "write" => Ok(FileEvidenceAction::Write),
        "edit" => Ok(FileEvidenceAction::Edit),
        "delete" => Ok(FileEvidenceAction::Delete),
        "rename" => Ok(FileEvidenceAction::Rename),
        "copy" => Ok(FileEvidenceAction::Copy),
        "search" => Ok(FileEvidenceAction::Search),
        "list" => Ok(FileEvidenceAction::List),
        "unknown" => Ok(FileEvidenceAction::Unknown),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// The object a value has to be.
fn object(value: &Value) -> Result<&Map<String, Value>, SessionFormatError> {
    value.as_object().ok_or(SessionFormatError::Malformed)
}

/// The array under `value`, or nothing when it is absent.
fn array_or_empty(value: Option<&Value>) -> Result<&[Value], SessionFormatError> {
    let Some(value) = value else {
        return Ok(&[]);
    };
    value.as_array().map(Vec::as_slice).ok_or(SessionFormatError::Malformed)
}

/// The text under `key`, which has to be there.
pub(crate) fn require_str<'a>(entry: &'a Map<String, Value>, key: &str) -> Result<&'a str, SessionFormatError> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SessionFormatError::Malformed)
}

/// The flag under `key`, which has to be there.
pub(crate) fn require_bool(entry: &Map<String, Value>, key: &str) -> Result<bool, SessionFormatError> {
    entry
        .get(key)
        .and_then(Value::as_bool)
        .ok_or(SessionFormatError::Malformed)
}

/// The whole number under `key`, which has to be there and has to fit.
pub(crate) fn require_i64(entry: &Map<String, Value>, key: &str) -> Result<i64, SessionFormatError> {
    entry
        .get(key)
        .and_then(Value::as_i64)
        .ok_or(SessionFormatError::Malformed)
}

/// The count under `key`, which cannot be negative.
pub(crate) fn require_usize(entry: &Map<String, Value>, key: &str) -> Result<usize, SessionFormatError> {
    usize::try_from(require_i64(entry, key)?).map_err(|_| SessionFormatError::Malformed)
}

/// A line number, which has to be present and may be `null`.
pub(crate) fn optional_line_number(value: Option<&Value>) -> Result<Option<u32>, SessionFormatError> {
    let value = value.ok_or(SessionFormatError::Malformed)?;
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .map(Some)
        .ok_or(SessionFormatError::Malformed)
}

/// Text that may be absent or `null`, and may be nothing else.
fn optional_string(value: Option<&Value>) -> Result<Option<String>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.clone())),
        _ => Err(SessionFormatError::Malformed),
    }
}

/// A whole-file snapshot that is either absent, a plain string written before
/// this type existed, or an object naming a spilled artifact.
///
/// An object missing one of its four fields, or whose digest is not a content
/// hash, is malformed: a record naming an artifact without enough to verify it
/// is worse than one that never named it.
pub(crate) fn parse_optional_committed_file_content(
    value: Option<&Value>,
) -> Result<Option<CommittedFileContent>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(CommittedFileContent::inline(text.clone()))),
        Value::Object(entry) => {
            let handle = entry
                .get("handle")
                .and_then(Value::as_str)
                .ok_or(SessionFormatError::Malformed)?;
            let length = entry
                .get("length")
                .and_then(Value::as_u64)
                .and_then(|length| usize::try_from(length).ok())
                .ok_or(SessionFormatError::Malformed)?;
            let digest = entry
                .get("digest")
                .and_then(Value::as_str)
                .and_then(trogonai_harness_types::ContentHash::parse)
                .ok_or(SessionFormatError::Malformed)?;
            let preview = entry
                .get("preview")
                .and_then(Value::as_str)
                .ok_or(SessionFormatError::Malformed)?;
            Ok(Some(CommittedFileContent::spilled(handle, length, digest, preview)))
        }
        _ => Err(SessionFormatError::Malformed),
    }
}

/// A count that is taken as zero when the record does not state one plainly.
fn unsigned_or_zero(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

/// A list of text that may be absent or `null`.
fn optional_string_array(value: Option<&Value>) -> Result<Vec<String>, SessionFormatError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    strict_string_array(value)
}

/// A list of text, which has to be a list and has to hold only text.
fn strict_string_array(value: &Value) -> Result<Vec<String>, SessionFormatError> {
    value
        .as_array()
        .ok_or(SessionFormatError::Malformed)?
        .iter()
        .map(|entry| entry.as_str().map(str::to_owned).ok_or(SessionFormatError::Malformed))
        .collect()
}

/// The head of a stored session, read without its history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSummary {
    /// What the session is called.
    pub id: SessionId,
    /// The project it belongs to, when it names one the runtime can find again.
    pub workspace_root: Option<WorkspaceRoot>,
    /// When it was started.
    pub created_at: UnixMillis,
    /// When it was last written.
    pub updated_at: UnixMillis,
    /// The language it is being held in.
    pub conversation_language: ConversationLanguage,
    /// How many turns it holds.
    pub history_len: usize,
    /// The schema it was written under.
    pub schema_version: SchemaVersion,
}

/// Reads what a listing needs from a record and stops before its history.
///
/// Listing the sessions means opening every record to say one line about each,
/// and a record's history is very nearly all of its bytes. Everything the line
/// needs is written above the history, so the read ends the moment it has all
/// of it and the history is never looked at.
///
/// # Errors
///
/// Returns [`SessionFormatError`] when the text is not a record this runtime reads,
/// or when its head is missing something the line needs.
pub fn parse_session_summary(json_text: &str) -> Result<StoredSummary, SessionFormatError> {
    let mut read = SummaryRead::default();
    let mut deserializer = serde_json::Deserializer::from_str(json_text);
    let outcome = serde::Deserializer::deserialize_map(&mut deserializer, SummaryVisitor { read: &mut read });
    if !read.stopped_at_history {
        outcome.map_err(|_| SessionFormatError::Malformed)?;
        deserializer.end().map_err(|_| SessionFormatError::Malformed)?;
    }
    read.summary.unwrap_or(Err(SessionFormatError::Malformed))
}

/// What one read of a record's head came to.
///
/// The summary is carried out here rather than returned, because a read that
/// stops at the history leaves the rest of the document unparsed and the
/// deserializer reports that as an error it is right to report and wrong to
/// listen to.
#[derive(Default)]
struct SummaryRead {
    /// The summary, once the head has been read.
    summary: Option<Result<StoredSummary, SessionFormatError>>,
    /// Whether the read ended at the history rather than at the closing brace.
    stopped_at_history: bool,
}

/// Reads the head of a record and stops at the history.
struct SummaryVisitor<'a> {
    /// Where the read leaves what it found.
    read: &'a mut SummaryRead,
}

/// What has been read of a record's head so far.
#[derive(Default)]
struct SummaryHead {
    /// The schema the record claims.
    schema_version: Option<i64>,
    /// What the session is called.
    id: Option<String>,
    /// The project it named, which may have been null.
    workspace_root: Option<String>,
    /// Whether the project was named at all, however it was named.
    workspace_root_seen: bool,
    /// When it was started.
    created_at_ms: Option<i64>,
    /// When it was last written.
    updated_at_ms: Option<i64>,
    /// The language it is being held in.
    conversation_language: Option<String>,
    /// How many turns it holds.
    history_len: Option<u64>,
}

impl SummaryHead {
    /// Whether everything a listing needs has been read.
    const fn complete(&self) -> bool {
        self.schema_version.is_some()
            && self.id.is_some()
            && self.created_at_ms.is_some()
            && self.updated_at_ms.is_some()
            && self.conversation_language.is_some()
            && self.history_len.is_some()
    }

    /// The summary this head names.
    fn finish(self) -> Result<StoredSummary, SessionFormatError> {
        let (
            Some(schema_version),
            Some(id),
            Some(created_at_ms),
            Some(updated_at_ms),
            Some(conversation_language),
            Some(history_len),
        ) = (
            self.schema_version,
            self.id,
            self.created_at_ms,
            self.updated_at_ms,
            self.conversation_language,
            self.history_len,
        )
        else {
            return Err(SessionFormatError::Malformed);
        };
        Ok(StoredSummary {
            id: SessionId::new(&id).map_err(|_| SessionFormatError::Malformed)?,
            workspace_root: self.workspace_root.as_deref().and_then(WorkspaceRoot::new),
            created_at: UnixMillis::new(created_at_ms),
            updated_at: UnixMillis::new(updated_at_ms),
            conversation_language: ConversationLanguage::new(&conversation_language)
                .map_err(|_| SessionFormatError::Malformed)?,
            history_len: usize::try_from(history_len).map_err(|_| SessionFormatError::Malformed)?,
            schema_version: SchemaVersion::from_number(schema_version)?,
        })
    }
}

impl<'de> serde::de::Visitor<'de> for SummaryVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a session record")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut head = SummaryHead::default();
        while let Some(key) = map.next_key::<String>()? {
            if key == "history" {
                if head.complete() {
                    self.read.stopped_at_history = true;
                    self.read.summary = Some(head.finish());
                    return Ok(());
                }
                map.next_value::<serde::de::IgnoredAny>()?;
                continue;
            }
            let twice = match key.as_str() {
                "schema_version" => head.schema_version.replace(map.next_value()?).is_some(),
                "id" => head.id.replace(map.next_value()?).is_some(),
                "workspace_root" => {
                    let seen = head.workspace_root_seen;
                    head.workspace_root_seen = true;
                    head.workspace_root = map.next_value()?;
                    seen
                }
                "created_at_ms" => head.created_at_ms.replace(map.next_value()?).is_some(),
                "updated_at_ms" => head.updated_at_ms.replace(map.next_value()?).is_some(),
                "conversation_language" => head.conversation_language.replace(map.next_value()?).is_some(),
                "history_len" => head.history_len.replace(map.next_value()?).is_some(),
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                    false
                }
            };
            if twice {
                self.read.summary = Some(Err(SessionFormatError::Malformed));
                return Ok(());
            }
        }
        self.read.summary = Some(head.finish());
        Ok(())
    }
}

#[cfg(test)]
#[path = "stored_session_tests.rs"]
mod tests;
