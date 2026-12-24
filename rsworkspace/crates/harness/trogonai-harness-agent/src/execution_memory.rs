//! What a turn did, written down for the turns that follow it.
//!
//! Persisted history keeps tool arguments, results, and provider output verbatim.
//! Display surfaces mask secret-shaped spans through [`mask_text_for_display`];
//! that projection is not what the session file records. Identifiers that held
//! secrets are still replaced by a digest of themselves so a result can find
//! the call it answers without carrying the secret.

use std::borrow::Cow;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use trogonai_harness_contracts::failure::ToolPermissionDenialReason;
use trogonai_harness_host::Clock;
use trogonai_harness_text::mask_secrets;
use trogonai_harness_text::redact::DisplayUrl;
use trogonai_harness_types::chat::{IssuedCallId, Message, Provenance, ProviderReplay, ToolCall};
use trogonai_harness_types::execution::{ExecutionMemory, FileEvidence, FileEvidenceAction, ToolExecutionStep};
use trogonai_harness_types::id::ToolCallId;
use trogonai_harness_types::lifecycle_id::ToolLifecycleId;
use trogonai_harness_types::memory::{StoredOutput, ToolResultMemory};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::result::{CommittedFileKind, CommittedFilePresentation};
use trogonai_harness_types::time::UnixMillis;

/// What a permission-feedback message can be that a turn cannot record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExecutionMemoryError {
    /// Feedback that named no call arrived before any result did.
    ///
    /// Unnamed feedback belongs to the result before it, and there is no result
    /// before it. Attaching it to the next one instead would file what the
    /// person said about nothing against a call they had not seen.
    #[error("permission feedback arrived before any tool result it could belong to")]
    FeedbackWithoutResult,
}

use crate::constants::{CREDENTIAL_ARGUMENT_KEYS, REDACTED_VALUE, WEB_FETCH};

/// Display-only projection: masks secret-shaped spans and returns an owned copy.
///
/// Persisted history must use verbatim copies instead.
#[must_use]
pub fn mask_text_for_display(text: &str) -> String {
    mask_secrets(text).as_str().to_owned()
}

/// The form of a call id that can be written down.
///
/// An id with nothing to hide is itself. An id that held a credential cannot be
/// masked and kept, because two different ids that differ only inside the masked
/// span would mask to the same thing and a result would be filed against the
/// wrong call. It is replaced by a digest of the original instead, which is as
/// unique as the original was and says nothing about it.
#[must_use]
pub fn durable_call_id(id: &ToolCallId) -> ToolCallId {
    if !mask_secrets(id.as_str()).is_modified() {
        return id.clone();
    }
    let digest = Sha256::digest(id.as_str().as_bytes());
    let mut durable = String::from("redacted-");
    for byte in &digest[..12] {
        durable.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        durable.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    ToolCallId::new(durable).unwrap_or_else(|_| id.clone())
}

/// The call as persisted history keeps it: pseudonymized id, verbatim payload.
#[must_use]
pub fn persisted_tool_call(call: &ToolCall) -> ToolCall {
    ToolCall {
        id: durable_call_id(&call.id),
        name: call.name.clone(),
        arguments_json: call.arguments_json.clone(),
        provenance: match &call.provenance {
            Provenance::Local => Provenance::Local,
            Provenance::ProviderExecuted { result } => Provenance::ProviderExecuted { result: result.clone() },
        },
        provisional_id: call.provisional_id.as_ref().map(durable_call_id),
        issued_as: call.issued_as.as_ref().map(|issued| IssuedCallId {
            id: durable_call_id(&issued.id),
            source: issued.source.clone(),
        }),
        resolved_display_target: None,
    }
}

/// The calls in `calls` that `results` has an answer for, persisted verbatim.
///
/// A call with no result is a call the turn did not finish, and a later turn
/// that read it would see a request nobody carried out.
#[must_use]
pub fn completed_persisted_tool_calls(calls: &[ToolCall], results: &[PersistedToolResult]) -> Vec<ToolCall> {
    if calls.is_empty() || results.is_empty() {
        return Vec::new();
    }
    calls
        .iter()
        .filter(|call| {
            let durable = durable_call_id(&call.id);
            results.iter().any(|result| result.call == durable)
        })
        .map(persisted_tool_call)
        .collect()
}

/// The call `id` names, if these calls hold it.
#[must_use]
pub fn find_tool_call_by_id<'a>(calls: &'a [ToolCall], id: &ToolCallId) -> Option<&'a ToolCall> {
    calls.iter().find(|call| &call.id == id)
}

/// Whether a permission denial should be remembered as host review feedback.
#[must_use]
pub const fn review_feedback_for_denial(reason: ToolPermissionDenialReason) -> bool {
    matches!(
        reason,
        ToolPermissionDenialReason::ReviewCaution
            | ToolPermissionDenialReason::ReviewEvidenceIncomplete
            | ToolPermissionDenialReason::ReviewUnavailable
    )
}

/// Writes down one finished call verbatim.
#[must_use]
pub fn persisted_tool_result(
    clock: &dyn Clock,
    call: &ToolCallId,
    tool_name: trogonai_harness_types::ToolName,
    status: PersistedToolStatus,
    output: &str,
    memory: Option<&ToolResultMemory>,
) -> PersistedToolResult {
    persisted_tool_result_at(clock, call, tool_name, status, output, memory, None)
}

fn persisted_tool_result_at(
    clock: &dyn Clock,
    call: &ToolCallId,
    tool_name: trogonai_harness_types::ToolName,
    status: PersistedToolStatus,
    output: &str,
    memory: Option<&ToolResultMemory>,
    created_at: Option<UnixMillis>,
) -> PersistedToolResult {
    let remembered = match memory {
        Some(memory) => persisted_memory(memory),
        None => ToolResultMemory::inline(output.len(), output.len(), false),
    };
    let mut result = PersistedToolResult::new(durable_call_id(call), tool_name, status, output.to_owned());
    result.memory = remembered;
    result.created_at = created_at
        .filter(|stamp| stamp.as_millis() > 0)
        .or_else(|| UnixMillis::from_system_time(clock.now()));
    result
}

/// The same memory, with text fields copied verbatim for persistence.
fn persisted_memory(memory: &ToolResultMemory) -> ToolResultMemory {
    let mut remembered = ToolResultMemory::inline(
        memory.output_bytes(),
        memory.stored_output_bytes(),
        memory.was_truncated(),
    );
    if let Some(coverage) = memory.coverage() {
        remembered = remembered.covering(coverage);
    }
    if let StoredOutput::OutOfLine { handle, preview } = memory.output() {
        remembered = remembered.stored(handle.clone(), preview.clone());
    }
    remembered = remembered.carrying_output_fragments(memory.output_fragments().to_vec());
    if let Some(observations) = memory.observations() {
        remembered = remembered.observing(observations.clone());
    }
    if let Some(artifacts) = memory.artifacts() {
        if let Some(committed) = &artifacts.committed_file {
            remembered = remembered.committing(persisted_committed_file(committed));
        }
        if let Some(replay) = &artifacts.command_output_replay {
            remembered = remembered.replayable(replay.clone());
        }
        if let Some(process) = artifacts.command_process {
            remembered = remembered.ending(process);
        }
        if let Some(terminal) = artifacts.terminal_action {
            remembered = remembered.terminating(terminal);
        }
    }
    // Images are bytes the model was shown, not text a credential can hide in,
    // so masking has nothing to do here. A saved image is kept by its handle
    // alone: the copy in hand would be the same bytes written down twice.
    if let Some(handle) = memory.image_handle() {
        remembered = remembered.saving_images(handle);
    } else {
        remembered = remembered.carrying(memory.images().to_vec());
    }
    if memory.images_unavailable() {
        remembered = remembered.marking_images_unavailable_because(memory.image_unavailable_cause());
    }
    remembered
}

/// The same file change, copied verbatim for persistence.
fn persisted_committed_file(presentation: &CommittedFilePresentation) -> CommittedFilePresentation {
    CommittedFilePresentation {
        path: presentation.path.clone(),
        kind: presentation.kind,
        lines: presentation.lines.clone(),
        review_lines: presentation.review_lines.clone(),
        stat: presentation.stat,
        truncated: presentation.truncated,
        previous_content: presentation.previous_content.clone(),
        after_content: presentation.after_content.clone(),
        lifecycle_id: presentation
            .lifecycle_id
            .as_ref()
            .map(|id| ToolLifecycleId::new(id.turn, durable_call_id(&id.call))),
    }
}

/// What the builtin named `tool_name` does to the file its arguments name.
///
/// This is the fallback for a result that says nothing about a file itself: a
/// call that failed before it read or committed anything, or a search, which
/// reports neither. A call whose result does report a file is known by that,
/// whatever it is named.
#[must_use]
pub fn file_evidence_action(tool_name: &str) -> FileEvidenceAction {
    match tool_name {
        "read_file" => FileEvidenceAction::Read,
        "write_file" => FileEvidenceAction::Write,
        "edit_file" => FileEvidenceAction::Edit,
        "grep_files" | "glob_files" => FileEvidenceAction::Search,
        _ => FileEvidenceAction::Unknown,
    }
}

/// What a finished call's result says it did to a file, and which file.
///
/// A committed change is the file mutation the tool declared, carried out, and
/// its kind keeps which one it declared: a write commits the whole file, an
/// edit replaces part of it. A reported read names the file the call read.
/// Paths the call only touched say that something changed there but not how,
/// so they report no action.
#[must_use]
pub fn reported_file_evidence(memory: &ToolResultMemory) -> Option<(FileEvidenceAction, Cow<'_, str>)> {
    if let Some(committed) = memory.committed_file() {
        let action = match committed.kind {
            CommittedFileKind::Added => FileEvidenceAction::Write,
            CommittedFileKind::Edited => FileEvidenceAction::Edit,
        };
        return Some((action, Cow::Borrowed(committed.path.as_str())));
    }
    let read = memory.observations()?.read.as_ref()?;
    Some((FileEvidenceAction::Read, read.path.to_string_lossy()))
}

/// What a finished call proves about a file, if it names one.
///
/// The action is what the result reports, and only a result that reports
/// nothing falls back to the builtin the call is named after. The path is the
/// one the arguments name, as the builtins have always recorded it; a call
/// whose arguments name none is recorded under the path its result reports.
/// Arguments the runtime cannot parse leave no evidence. A search that omits
/// its root is rooted at `.`, matching what the search tool actually did.
#[must_use]
pub fn file_evidence_for_tool(
    call: &ToolCall,
    status: PersistedToolStatus,
    memory: Option<&ToolResultMemory>,
) -> Option<FileEvidence> {
    let reported = memory.and_then(reported_file_evidence);
    let action = reported
        .as_ref()
        .map_or_else(|| file_evidence_action(call.name.as_str()), |(action, _)| *action);
    if action == FileEvidenceAction::Unknown {
        return None;
    }
    let Ok(Value::Object(arguments)) = serde_json::from_str::<Value>(&call.arguments_json) else {
        return None;
    };

    let path = match action {
        FileEvidenceAction::Search => non_empty_string_field(&arguments, "path")
            .or_else(|| non_empty_string_field(&arguments, "directory"))
            .or_else(|| non_empty_string_field(&arguments, "query"))
            .unwrap_or("."),
        _ => match non_empty_string_field(&arguments, "path") {
            Some(path) => path,
            None => reported
                .as_ref()
                .map(|(_, path)| path.as_ref())
                .filter(|path| !path.is_empty())?,
        },
    };

    // A view of the whole file is only a view of the whole file while all of it
    // reached the model: a cap that withheld part of the result leaves the
    // model with less than it read. A result held outside the transcript does
    // not, since what is fetched back from the handle is the whole of it.
    let whole_file_seen = memory.is_some_and(|memory| {
        memory
            .coverage()
            .is_some_and(trogonai_harness_types::reads::ReadCoverage::covers_model_view)
            && !memory.was_truncated()
    });

    let mut evidence = FileEvidence::new(path.to_owned(), durable_call_id(&call.id), call.name.clone(), action);
    evidence.status = status;
    if status == PersistedToolStatus::Success && action == FileEvidenceAction::Read && whole_file_seen {
        evidence = evidence.showing_whole_file();
    }
    Some(evidence)
}

/// Marks every earlier read that a later successful change has invalidated.
///
/// A read is evidence of what a file held. A write after it makes that evidence
/// describe a file that no longer exists, and an overwrite authorized against
/// stale evidence deletes lines nobody has seen.
pub fn mark_stale_file_evidence(files: &mut [FileEvidence]) {
    for index in 0..files.len() {
        let file = &files[index];
        if file.status != PersistedToolStatus::Success || !is_mutation(file.action) {
            continue;
        }
        let overwritten = file.path.clone();
        for prior in &mut files[..index] {
            if prior.action != FileEvidenceAction::Read {
                continue;
            }
            if prior.path == overwritten {
                prior.stale = true;
            }
        }
    }
}

/// Whether this action leaves the file different from how it was read.
pub(crate) const fn is_mutation(action: FileEvidenceAction) -> bool {
    matches!(action, FileEvidenceAction::Write | FileEvidenceAction::Edit)
}

/// The non-empty string `name` holds, when it holds one.
fn non_empty_string_field<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    let value = object.get(name)?.as_str()?;
    (!value.is_empty()).then_some(value)
}

/// Reads a turn's messages into the record a later turn is checked against.
///
/// Only a round that finished something is kept: an assistant message that asked
/// for tools, the results that came back, and whatever the person said when
/// asked to allow them. A round where nothing came back is skipped entirely
/// rather than written down as a round with no results.
pub fn build_execution_memory(
    clock: &dyn Clock,
    messages: &[Message],
) -> Result<ExecutionMemory, ExecutionMemoryError> {
    let mut tool_steps = Vec::new();
    let mut files = Vec::new();

    let mut index = 0;
    while index < messages.len() {
        let Message::Assistant {
            content,
            tool_calls,
            provider_replay,
            standalone_response,
        } = &messages[index]
        else {
            index += 1;
            continue;
        };
        if tool_calls.is_empty() {
            // An answer that asked for nothing is still a round the provider has
            // parts for, and a route that replays those parts needs the round
            // they belong to. A plain answer with nothing to replay is not a
            // round: the transcript already holds every word of it.
            //
            if *standalone_response || provider_replay.is_some() {
                let said = content.as_deref().map(str::to_owned);
                let replay =
                    unchanged_provider_replay(provider_replay.as_ref(), content.as_deref(), said.as_deref(), &[], &[]);
                let mut step = ToolExecutionStep::new(Vec::new(), Vec::new());
                if let Some(said) = said {
                    step = step.said(said);
                }
                if let Some(replay) = replay {
                    step = step.replaying(replay);
                }
                tool_steps.push(step);
            }
            index += 1;
            continue;
        }

        let mut results: Vec<PersistedToolResult> = Vec::new();
        let mut source_call_ids: Vec<ToolCallId> = Vec::new();

        let mut cursor = index + 1;
        while matches!(
            messages.get(cursor),
            Some(Message::ContextNote { .. } | Message::ContextSnapshot { .. })
        ) {
            cursor += 1;
        }
        while let Some(Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            status,
            memory,
            created_at,
        }) = messages.get(cursor)
        {
            cursor += 1;
            let Some(call) = find_tool_call_by_id(tool_calls, tool_call_id) else {
                continue;
            };
            let status = PersistedToolStatus::from(*status);
            let mut result = persisted_tool_result_at(
                clock,
                tool_call_id,
                tool_name.clone(),
                status,
                content,
                memory.as_ref(),
                *created_at,
            );
            result.provider_native = matches!(&call.provenance, Provenance::ProviderExecuted { .. });
            results.push(result);
            source_call_ids.push(tool_call_id.clone());
            if let Some(evidence) = file_evidence_for_tool(call, status, memory.as_ref()) {
                files.push(evidence);
            }
        }

        while let Some(message) = messages.get(cursor) {
            match message {
                Message::User { .. } => cursor += 1,
                Message::PermissionFeedback { content, tool_call_id } => {
                    cursor += 1;
                    let target = match tool_call_id {
                        Some(tool_call_id) => match source_call_ids.iter().position(|id| id == tool_call_id) {
                            Some(position) => position,
                            None => continue,
                        },
                        None => results
                            .len()
                            .checked_sub(1)
                            .ok_or(ExecutionMemoryError::FeedbackWithoutResult)?,
                    };
                    results[target].permission_feedback.push(content.clone());
                }
                _ => break,
            }
        }

        if results.is_empty() {
            index = cursor;
            continue;
        }

        let said = content.as_deref().map(str::to_owned);
        let persisted_calls = completed_persisted_tool_calls(tool_calls, &results);
        let replay = unchanged_provider_replay(
            provider_replay.as_ref(),
            content.as_deref(),
            said.as_deref(),
            tool_calls,
            &persisted_calls,
        );
        let mut step = ToolExecutionStep::new(persisted_calls, results);
        if let Some(said) = said {
            step = step.said(said);
        }
        if let Some(replay) = replay {
            step = step.replaying(replay);
        }
        tool_steps.push(step);
        index = cursor;
    }

    mark_stale_file_evidence(&mut files);
    Ok(ExecutionMemory {
        tool_steps,
        files,
        ..ExecutionMemory::default()
    })
}

/// The replay, but only while what the runtime wrote down still says what it signed for.
///
/// Provider replay parts are the provider's own account of a round, and some
/// routes hand them back to it verbatim. A dropped call shortens the round, so
/// a replay bound to an incomplete round would ask the provider to continue
/// from something it never produced. When the written round differs at all, the runtime
/// keeps the round and drops the replay.
#[must_use]
pub fn unchanged_provider_replay(
    replay: Option<&ProviderReplay>,
    source_text: Option<&str>,
    stored_text: Option<&str>,
    source_calls: &[ToolCall],
    stored_calls: &[ToolCall],
) -> Option<ProviderReplay> {
    let replay = replay?;
    if source_text.unwrap_or_default() != stored_text.unwrap_or_default() || source_calls.len() != stored_calls.len() {
        return None;
    }
    let unchanged = source_calls.iter().zip(stored_calls).all(|(source, stored)| {
        source.id == stored.id
            && source.wire_id() == stored.wire_id()
            && source.name == stored.name
            && trogonai_harness_text::serialized_equal(&source.arguments_json, &stored.arguments_json)
    });
    unchanged.then(|| replay.clone())
}

/// Client-facing display projection of tool-call arguments (ACP replay).
///
/// Persisted history keeps arguments verbatim; only display surfaces mask.
#[must_use]
pub fn redacted_arguments_json(tool_name: &str, arguments_json: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(arguments_json) else {
        return mask_text_for_display(arguments_json);
    };
    let value = redacted_value(tool_name == WEB_FETCH, &value, false);
    serde_json::to_string(&value).unwrap_or_else(|_| mask_text_for_display(arguments_json))
}

/// The same JSON with every string masked and credential values withheld.
fn redacted_value(web_fetch: bool, value: &Value, redact: bool) -> Value {
    if redact {
        return Value::String(REDACTED_VALUE.to_owned());
    }
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    // A url is not a credential, but the credential a url can
                    // carry in its userinfo is one, and a shortened url still
                    // says where the call went.
                    if web_fetch
                        && key == "url"
                        && let Some(raw) = value.as_str()
                    {
                        let display = DisplayUrl::redacted(raw);
                        return (key.clone(), Value::String(mask_text_for_display(display.as_str())));
                    }
                    (key.clone(), redacted_value(web_fetch, value, is_credential_key(key)))
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redacted_value(web_fetch, item, false))
                .collect(),
        ),
        Value::String(text) => Value::String(mask_text_for_display(text)),
        other => other.clone(),
    }
}

/// Whether a key says its value is a credential regardless of what it looks like.
fn is_credential_key(key: &str) -> bool {
    CREDENTIAL_ARGUMENT_KEYS
        .iter()
        .any(|candidate| key.eq_ignore_ascii_case(candidate))
}

#[cfg(test)]
mod tests;
