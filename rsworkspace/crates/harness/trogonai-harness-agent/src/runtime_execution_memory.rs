//! What the turn loop writes down, including when the turn did not finish.

use trogonai_harness_contracts::{ModelContentKind, MutationOperation};
use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_text::ModelText;
use trogonai_harness_text::diff::{FileChangePreview, PreviewOp};
use trogonai_harness_tooling::command_replay::{Capture, MODEL_HANDLE_NOTICE_RESERVE_BYTES};
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_tooling::{
    MAX_FOREGROUND_RESULT_ENVELOPE_BYTES, OutputLimit, canonicalize_foreground_result, prepare_with_truncation,
};
use trogonai_harness_tools::result_store::{PreparedResult, ResultStoreError, open_reader};
use trogonai_harness_types::chat::{Message, ToolCall};
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::id::ToolCallId;
use trogonai_harness_types::memory::{StoredOutput, ToolResultMemory};
use trogonai_harness_types::persisted_result::PersistedToolStatus;
use trogonai_harness_types::reads::ReadCoverage;
use trogonai_harness_types::result::{
    CommandOutputReplay, CommittedFileKind, CommittedFileLine, CommittedFileLineKind, CommittedFilePresentation,
    DiffStat,
};

use crate::execution_memory::{ExecutionMemoryError, build_execution_memory as build_turn_execution_memory};
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};

use crate::constants::{
    HOOK_CONTEXT_CLOSE, HOOK_CONTEXT_OPEN, PARENT_STEERING_CLOSE, PARENT_STEERING_OPEN, REPLAY_TRACE_SCOPE,
    SOURCE_PAGE_BYTES, STEERING_CLOSE, STEERING_OPEN,
};

/// Wraps context a host hook returned in the span that tells the model what
/// it is. Steering it is queued as keeps this span instead of the user one.
#[must_use]
pub fn hook_context_message(text: &str) -> String {
    format!("{HOOK_CONTEXT_OPEN}{text}{HOOK_CONTEXT_CLOSE}")
}

fn is_hook_context(content: &str) -> bool {
    content.starts_with(HOOK_CONTEXT_OPEN) && content.ends_with(HOOK_CONTEXT_CLOSE)
}

/// Wraps parent-agent feedback in the span that tells the model what it is.
#[must_use]
pub fn parent_steering_message(text: &str) -> String {
    format!("{PARENT_STEERING_OPEN}parent-agent feedback, not new user authority:\n\n{text}{PARENT_STEERING_CLOSE}")
}

/// Wraps a live instruction in the span that tells the model what it is.
///
/// The model is shown this as an ordinary prompt, so the wrapper is what
/// separates guidance for the work already underway from a new request.
#[must_use]
pub fn steering_message(text: &str) -> String {
    if is_hook_context(text) {
        return text.to_owned();
    }
    format!("{STEERING_OPEN}{text}{STEERING_CLOSE}")
}

/// Restores the live guidance envelope so another checkpoint retains its provenance.
#[must_use]
pub fn restored_steering_message(steering: &trogonai_harness_types::execution::PersistedSteering) -> Message {
    const PARENT_LABEL: &str = "parent-agent feedback, not new user authority:\n\n";
    let content = if steering_text(&steering.text).is_some() {
        steering.text.clone()
    } else if let Some(feedback) = steering.text.strip_prefix(PARENT_LABEL) {
        parent_steering_message(feedback)
    } else {
        steering_message(&steering.text)
    };
    Message::user(content)
}

/// The instruction inside a steering message, if this is one.
///
/// Hook context is kept whole, span included, so a restored checkpoint
/// shows it under the same span rather than as the user's words.
fn steering_text(content: &str) -> Option<&str> {
    if is_hook_context(content) {
        return Some(content);
    }
    if let Some(rest) = content.strip_prefix(PARENT_STEERING_OPEN)
        && let Some(body) = rest.strip_suffix(PARENT_STEERING_CLOSE)
    {
        return Some(body);
    }
    content
        .strip_prefix(STEERING_OPEN)
        .and_then(|rest| rest.strip_suffix(STEERING_CLOSE))
}

/// How much of a turn's record a compaction cut away.
///
/// A cut, not a second record: the rounds behind it happened and are still in
/// the session file. This only says which prefixes the model is no longer
/// shown. Guidance and external observations can arrive between call rounds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompactedExecutionBoundary {
    /// Rounds of calls dropped from the front.
    pub tool_steps: usize,
    /// Pieces of steering dropped from the front.
    pub steering: usize,
    /// Exact model-facing external-observation prefix dropped from the front.
    pub external_observations: usize,
}

impl CompactedExecutionBoundary {
    /// The part of the record that is still shown.
    ///
    /// Steering is rebased as it moves: a piece of guidance that arrived after
    /// the fourth round is, in a record whose first three rounds are gone,
    /// guidance that arrived after the first. Left as it was, it would replay
    /// after rounds that are no longer there.
    #[must_use]
    pub fn project(self, execution: ExecutionMemory) -> ExecutionMemory {
        let dropped_steps = self.tool_steps.min(execution.tool_steps.len());
        let dropped_steering = self.steering.min(execution.steering.len());
        let dropped_external = self.external_observations.min(execution.external_observations.len());
        let mut projected = execution;
        projected.tool_steps.drain(..dropped_steps);
        projected.steering.drain(..dropped_steering);
        projected.external_observations.drain(..dropped_external);
        for entry in &mut projected.external_observations {
            entry.after_tool_steps = entry.after_tool_steps.saturating_sub(dropped_steps);
        }
        for note in &mut projected.context_notes {
            note.after_tool_steps = note.after_tool_steps.saturating_sub(dropped_steps);
        }
        for item in &mut projected.steering {
            item.after_tool_steps = item.after_tool_steps.saturating_sub(dropped_steps);
        }
        projected
    }
}

/// What a cut cannot be made at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the cut does not match a causal execution prefix")]
pub struct InvalidContextHistoryStartError;

/// Reads a turn's messages into the record the next turn is checked against.
///
/// The rounds of calls come from [`crate::execution_memory`]; what this adds is
/// the steering, which only the wire messages show. Guidance is kept with the
/// round it arrived after, because guidance given before the third round and
/// guidance given after it are different instructions.
pub fn build_execution_memory(
    clock: &dyn Clock,
    within_turn_suffix: &[Message],
) -> Result<ExecutionMemory, ExecutionMemoryError> {
    let mut execution = build_turn_execution_memory(clock, within_turn_suffix)?;

    let mut tool_steps = 0;
    let mut assistant_prefix: Option<&str> = None;
    for (index, message) in within_turn_suffix.iter().enumerate() {
        if starts_persisted_tool_step(within_turn_suffix, index) {
            tool_steps += 1;
            assistant_prefix = None;
        } else if let Message::Assistant { content, .. } = message {
            assistant_prefix = content.as_deref();
        }
        if let Message::ExternalObservation { observation } = message {
            execution.external_observations.push(
                trogonai_harness_types::external_observation::PersistedExternalObservation {
                    observation: observation.clone(),
                    after_tool_steps: tool_steps,
                },
            );
            continue;
        }
        if let Message::ContextSnapshot { snapshot } = message {
            execution.initial_runtime_context = Some(snapshot.clone());
            continue;
        }
        if let Message::ContextNote { note } = message {
            execution
                .context_notes
                .push(trogonai_harness_types::context_note::PersistedContextNote {
                    note: note.clone(),
                    after_tool_steps: tool_steps,
                });
            continue;
        }
        let Message::User { content, .. } = message else {
            continue;
        };
        let Some(text) = steering_text(content) else {
            assistant_prefix = None;
            continue;
        };
        let mut steering = trogonai_harness_types::execution::PersistedSteering::new(text, tool_steps);
        if let Some(prefix) = assistant_prefix {
            steering = steering.interrupting(prefix.to_owned());
        }
        execution.steering.push(steering);
        assistant_prefix = None;
    }

    Ok(execution)
}

/// Whether the message at `assistant_index` opens a round the record keeps.
///
/// An answer that asked for tools opens one only once something came back for
/// one of the calls it asked for; an answer that asked for nothing opens one
/// when it answered on its own or has provider parts to replay. Anything else is
/// a message the record does not count, which is what keeps the counts here and
/// the rounds in the record the same number.
fn starts_persisted_tool_step(messages: &[Message], assistant_index: usize) -> bool {
    let Message::Assistant {
        tool_calls,
        provider_replay,
        standalone_response,
        ..
    } = &messages[assistant_index]
    else {
        return false;
    };
    if tool_calls.is_empty() {
        return provider_replay.is_some() || *standalone_response;
    }
    messages[assistant_index + 1..]
        .iter()
        .take_while(|message| {
            matches!(
                message,
                Message::ToolResult { .. }
                    | Message::ContextNote { .. }
                    | Message::ContextSnapshot { .. }
                    | Message::ExternalObservation { .. }
            )
        })
        .any(|message| match message {
            Message::ToolResult { tool_call_id, .. } => tool_calls.iter().any(|call| &call.id == tool_call_id),
            _ => false,
        })
}

/// Where in the wire messages the record a cut describes begins.
///
/// The retained results are not rebuilt: what they said and what storing them
/// cost are already written down, and rebuilding them from the transcript would
/// re-decide both. This finds the same boundary in the messages instead, at a
/// complete exchange, so the model is never shown a call with no result.
pub fn retained_message_offset(
    messages: &[Message],
    cut: CompactedExecutionBoundary,
) -> Result<usize, InvalidContextHistoryStartError> {
    if cut.tool_steps == 0 && cut.steering == 0 && cut.external_observations == 0 {
        return Ok(0);
    }
    let mut tool_steps = 0;
    let mut steering = 0;
    let mut external = 0;
    let mut prefix_start = 0;
    for (index, message) in messages.iter().enumerate() {
        if starts_persisted_tool_step(messages, index) {
            if tool_steps == cut.tool_steps && steering == cut.steering && external == cut.external_observations {
                return Ok(prefix_start);
            }
            tool_steps += 1;
            // A continuation prompt is still worth following; the answer that
            // completed the round is not, because the round is behind the cut.
            if matches!(message, Message::Assistant { tool_calls, .. } if tool_calls.is_empty()) {
                prefix_start = index + 1;
            }
        } else if matches!(message, Message::User { content, .. } if steering_text(content).is_some()) {
            if tool_steps == cut.tool_steps && steering == cut.steering && external == cut.external_observations {
                return Ok(prefix_start);
            }
            steering += 1;
            prefix_start = index + 1;
        } else if matches!(message, Message::ExternalObservation { .. }) {
            if tool_steps == cut.tool_steps && steering == cut.steering && external == cut.external_observations {
                return Ok(prefix_start);
            }
            external += 1;
            prefix_start = index + 1;
        }
        if matches!(message, Message::ToolResult { .. }) {
            prefix_start = index + 1;
        }
    }
    if tool_steps != cut.tool_steps || steering != cut.steering || external != cut.external_observations {
        return Err(InvalidContextHistoryStartError);
    }
    Ok(messages.len())
}

/// Whether a call the runtime ran itself succeeded, going by its own text.
///
/// A tool that reports its failure in its output rather than in its status is
/// still a tool that failed, and a record that says otherwise would let a later
/// turn build on something that never happened.
#[must_use]
pub fn local_result_status(succeeded: bool, output: &str) -> PersistedToolStatus {
    if succeeded {
        provider_executed_result_status(output)
    } else {
        PersistedToolStatus::Failure
    }
}

/// Whether a call the provider ran succeeded, going by what it sent back.
///
/// There is no status beside it to consult: the provider reports the outcome in
/// the result or not at all.
#[must_use]
pub fn provider_executed_result_status(output: &str) -> PersistedToolStatus {
    if trogonai_harness_contracts::is_failure(output) {
        PersistedToolStatus::Failure
    } else {
        PersistedToolStatus::Success
    }
}

/// What an interrupted turn leaves behind.
///
/// Only the calls that came back are kept, and the call that was still running
/// when the interruption arrived is dropped even if a result for it exists,
/// because whatever it was doing was cut short. A round left with no completed
/// call contributes nothing, which is what keeps a half-finished turn from
/// being replayed as a finished one.
pub fn build_interrupted_execution_memory(
    clock: &dyn Clock,
    turn: &[Message],
    active: Option<&ToolCallId>,
) -> Result<ExecutionMemory, ExecutionMemoryError> {
    let mut kept: Vec<Message> = Vec::new();

    let mut index = 0;
    while index < turn.len() {
        let Message::Assistant {
            content, tool_calls, ..
        } = &turn[index]
        else {
            if matches!(
                &turn[index],
                Message::User { .. }
                    | Message::ContextNote { .. }
                    | Message::ContextSnapshot { .. }
                    | Message::ExternalObservation { .. }
            ) {
                kept.push(turn[index].clone());
            }
            index += 1;
            continue;
        };
        if tool_calls.is_empty() {
            kept.push(Message::assistant(content.clone(), Vec::new()));
            index += 1;
            continue;
        }

        let mut results_end = index + 1;
        while matches!(
            turn.get(results_end),
            Some(
                Message::ToolResult { .. }
                    | Message::ContextNote { .. }
                    | Message::ContextSnapshot { .. }
                    | Message::ExternalObservation { .. }
            )
        ) {
            results_end += 1;
        }
        let results = &turn[index + 1..results_end];

        let mut tail_end = results_end;
        while matches!(
            turn.get(tail_end),
            Some(Message::User { .. } | Message::PermissionFeedback { .. })
        ) {
            tail_end += 1;
        }
        let tail = &turn[results_end..tail_end];

        let completed: Vec<ToolCall> = tool_calls
            .iter()
            .filter(|call| active != Some(&call.id))
            .filter(|call| has_result_for(results, &call.id))
            .cloned()
            .collect();

        if !completed.is_empty() {
            kept.push(Message::assistant(content.clone(), completed.clone()));
            kept.extend(
                results
                    .iter()
                    .filter(|result| match result {
                        Message::ToolResult { tool_call_id, .. } => {
                            completed.iter().any(|call| &call.id == tool_call_id)
                        }
                        _ => false,
                    })
                    .cloned(),
            );
        }
        kept.extend(
            results
                .iter()
                .filter(|message| {
                    matches!(
                        message,
                        Message::ContextNote { .. }
                            | Message::ContextSnapshot { .. }
                            | Message::ExternalObservation { .. }
                    )
                })
                .cloned(),
        );
        kept.extend(
            tail.iter()
                .filter(|entry| match entry {
                    Message::User { .. }
                    | Message::ContextNote { .. }
                    | Message::ContextSnapshot { .. }
                    | Message::ExternalObservation { .. } => true,
                    Message::PermissionFeedback { tool_call_id, .. } => {
                        !completed.is_empty()
                            && tool_call_id
                                .as_ref()
                                .is_none_or(|tool_call_id| completed.iter().any(|call| &call.id == tool_call_id))
                    }
                    _ => false,
                })
                .cloned(),
        );
        index = tail_end;
    }

    build_execution_memory(clock, &kept)
}

/// What the call reported about itself, folded into what storing its result
/// turned out to cost.
///
/// The two halves are written by different people. A tool says what its own
/// result means: whether a command's output can be replayed, how the process
/// ended, and how much of a file the model was shown. Storing the result then
/// decides what the model actually ends up holding, which can be less. Only the
/// second half knows whether the text was capped or moved out of the
/// transcript, so the claim that the model saw a whole file is re-decided here
/// rather than taken on trust: an overwrite authorized against a view that was
/// quietly shortened would delete lines nobody read.
///
/// Nothing reads the difference yet, and the check the boolean guards gives the same answer
/// either way.
#[must_use]
pub fn merge_tool_result_memory(prepared: ToolResultMemory, source: Option<&ToolResultMemory>) -> ToolResultMemory {
    let Some(source) = source else {
        return prepared;
    };

    let mut merged = prepared;
    if let Some(replay) = source.command_output_replay() {
        merged = merged.replayable(replay.clone());
    }
    if let Some(outcome) = source.command_process() {
        merged = merged.ending(outcome);
    }
    if let Some(terminal) = source.terminal_action() {
        merged = merged.terminating(terminal);
    }
    merged = merged.carrying(source.images().to_vec());
    merged = merged.carrying_output_fragments(source.output_fragments().to_vec());
    if let Some(observations) = source.observations() {
        merged = merged.observing(observations.clone());
    }
    if let Some(handle) = source.image_handle() {
        merged = merged.saving_images(handle);
    }

    let Some(coverage) = source.coverage() else {
        return merged;
    };
    let whole = holds_the_whole_result(source) && holds_the_whole_result(&merged);
    let narrowed = narrowed_to_what_was_kept(coverage, whole);
    merged = merged.covering(narrowed);
    if let Some(mut observations) = merged.observations().cloned() {
        observations.coverage = Some(narrowed);
        merged = merged.observing(observations);
    }
    merged
}

/// Merges a prepared result with every model-facing fact the execution produced.
#[must_use]
pub fn merge_execution_result_memory(prepared: ToolResultMemory, execution: &ToolExecutionResult) -> ToolResultMemory {
    let prepared = execution
        .tool_result_memory
        .as_ref()
        .filter(|source| source.output().handle().is_some())
        .cloned()
        .unwrap_or(prepared);
    let merged = merge_tool_result_memory(prepared, execution.tool_result_memory.as_ref());
    let merged = if execution.images.is_empty() {
        merged
    } else {
        merged.carrying(execution.images.clone())
    };
    if execution.output_fragments.is_empty() {
        merged
    } else {
        merged.carrying_output_fragments(execution.output_fragments.clone())
    }
}

/// Whether this memory holds the result as the tool produced it.
fn holds_the_whole_result(memory: &ToolResultMemory) -> bool {
    !memory.was_truncated() && matches!(memory.output(), StoredOutput::Inline)
}

/// The same coverage, less the claim that the model saw the whole file when
/// what reached the model was not the whole result.
fn narrowed_to_what_was_kept(coverage: ReadCoverage, whole_result_kept: bool) -> ReadCoverage {
    if whole_result_kept || coverage != ReadCoverage::FileShown {
        coverage
    } else {
        ReadCoverage::FileHashed
    }
}

/// Whether this call is one whose output is captured for replay.
///
/// `run_command` always is. `terminal` only is when it is being asked to run
/// something, because its other actions address a session that is already
/// running and have no output of their own to capture. Arguments that do not
/// parse are not a captured call: this decides whether to keep a capture, and
/// keeping one for a call the runtime cannot read is how a capture outlives the thing it
/// was capturing.
#[must_use]
pub fn is_captured_command_call(call: &ToolCall) -> bool {
    match call.name.as_str() {
        "run_command" => true,
        "terminal" => {
            let arguments: serde_json::Value = match serde_json::from_str(&call.arguments_json) {
                Ok(arguments) => arguments,
                Err(_) => return false,
            };
            arguments.get("action").and_then(serde_json::Value::as_str) == Some("exec")
        }
        _ => false,
    }
}

/// Files a result too large to keep where `read_tool_result` can read it back.
///
/// The text filed is the tool's complete text when the transcript cut it, and
/// otherwise the result itself once it is over the out-of-line threshold. A
/// command's output is already kept by its own replay and a complete skill
/// stays inline, so neither is filed. Nothing changes unless a session writer
/// accepts the bytes: a handle is shown only for what was actually written.
pub async fn retain_durable_tool_text(
    capability: Option<&mut SessionChildCapability>,
    call: &ToolCall,
    execution: &mut ToolExecutionResult,
    limit: OutputLimit,
) {
    retain_tool_text_with_display(capability, call, execution, limit, false).await;
}

/// Persists the same sanitized bytes under either display policy. A tool set
/// without a result reader can keep the whole bounded result in the request.
pub async fn retain_tool_text_with_display(
    capability: Option<&mut SessionChildCapability>,
    call: &ToolCall,
    execution: &mut ToolExecutionResult,
    limit: OutputLimit,
    inline: bool,
) {
    let durable = execution.durable_text.take();
    let Some(capability) = capability else {
        return;
    };
    if execution.model_content_kind == ModelContentKind::CompleteSkill
        || execution
            .tool_result_memory
            .as_ref()
            .is_some_and(|memory| memory.command_output_replay().is_some())
    {
        return;
    }
    let text = match &durable {
        Some(text) => text.as_str(),
        None if execution.model_output.len() > trogonai_harness_types::DurableToolText::OUT_OF_LINE_ABOVE_BYTES => {
            execution.model_output.as_str()
        }
        None => return,
    };
    let full = ModelText::sanitized(text).into_string();
    let prepared = if inline && full.len() <= limit.max_bytes {
        trogonai_harness_tools::result_store::externally_backed_inline_result(
            call.id.as_str(),
            call.name.as_str(),
            text.len(),
            &full,
        )
    } else {
        let prepared = prepare_tool_model_output(true, limit, call, &full);
        if durable.is_none() && prepared.handle().is_none() {
            return;
        }
        prepared
    };
    if trogonai_harness_tools::result_store::store_large_result(capability, call.id.as_str(), call.name.as_str(), &full)
        .await
        .is_err()
    {
        return;
    }
    let memory = merge_tool_result_memory(prepared.memory().clone(), execution.tool_result_memory.as_ref());
    execution.model_output = prepared.model_output().to_owned();
    execution.tool_result_memory = Some(memory);
}

/// Prepares a tool's raw output for the transcript.
///
/// A result small enough to keep is sanitized, masked and capped, and that text
/// is what the model is shown. A result too large to keep is masked and then
/// filed, and the model is shown a handle it can go back for. The masking is not
/// the same pass in the two cases and cannot be shared: the inline path caps
/// what it masks, and a result about to be filed must be masked in full, because
/// the bytes that go to disk are the bytes a later turn reads back.
///
/// `store_available` is whether there is anywhere to file a large result. With
/// nowhere to file one, a large result is capped and kept, because a truncated
/// result the model can read beats a handle nothing can resolve.
/// What a result-preparation pass needs from the session.
#[derive(Debug, Clone, Copy)]
pub struct ToolOutputConfig {
    /// Whether a large result may be filed out of line.
    pub store_available: bool,
    /// How much of a result the model may read inline.
    pub limit: OutputLimit,
    /// Whether command replay is required and reserves handle space.
    pub required_command_replay: bool,
}

/// Prepares a tool's raw output for the transcript.
#[must_use]
pub fn prepare_tool_model_output(
    store_available: bool,
    limit: OutputLimit,
    call: &ToolCall,
    raw_output: &str,
) -> PreparedResult {
    prepare_captured_tool_model_output(
        ToolOutputConfig {
            store_available,
            limit,
            required_command_replay: false,
        },
        call,
        raw_output,
    )
}

/// Prepares a captured tool result, optionally filing it out of line.
#[must_use]
pub fn prepare_captured_tool_model_output(
    config: ToolOutputConfig,
    call: &ToolCall,
    raw_output: &str,
) -> PreparedResult {
    if call.name.as_str() == "read_tool_result" {
        let prepared = prepare_with_truncation(&call.name, raw_output, config.limit);
        let stored_len = prepared.text.len();
        return PreparedResult::Inline {
            model_output: prepared.text,
            memory: ToolResultMemory::inline(raw_output.len(), stored_len, prepared.truncated),
        };
    }

    if !config.required_command_replay && config.store_available {
        let sanitized = ModelText::sanitized(raw_output).into_string();
        return trogonai_harness_tools::result_store::prepare(
            true,
            call.id.as_str(),
            call.name.as_str(),
            raw_output.len(),
            &sanitized,
            config.limit.max_bytes,
        );
    }

    let budget = if config.required_command_replay {
        config.limit.max_bytes.saturating_sub(MODEL_HANDLE_NOTICE_RESERVE_BYTES)
    } else {
        config.limit.max_bytes
    };
    let prepared = prepare_with_truncation(&call.name, raw_output, OutputLimit { max_bytes: budget });
    let stored_len = prepared.text.len();
    PreparedResult::Inline {
        model_output: prepared.text,
        memory: ToolResultMemory::inline(raw_output.len(), stored_len, prepared.truncated),
    }
}

/// Why a complete-skill result could not be prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ToolExecutionOutputError {
    /// A skill result cannot carry a command capture.
    #[error("a complete skill result cannot carry a command capture")]
    InvalidSkillContentResult,
    /// A skill body exceeded the configured result limit.
    #[error("skill content exceeded the configured result limit")]
    SkillContentLimitExceeded,
}

/// Prepares one tool execution result for the transcript.
///
/// A complete skill keeps its full redacted body inline rather than filing it, and rejects a
/// capture that would contradict that shape.
pub fn prepare_tool_execution_output(
    config: ToolOutputConfig,
    tool_call: &ToolCall,
    execution: &ToolExecutionResult,
    capture: Option<&Capture>,
) -> Result<PreparedResult, ToolExecutionOutputError> {
    if execution.model_content_kind != ModelContentKind::CompleteSkill
        || execution.status != ToolExecutionStatus::Success
    {
        return Ok(prepare_captured_tool_model_output(
            config,
            tool_call,
            &execution.model_output,
        ));
    }
    if capture.is_some() {
        return Err(ToolExecutionOutputError::InvalidSkillContentResult);
    }
    let full = ModelText::sanitized(&execution.model_output).into_string();
    if full.len() > config.limit.max_bytes {
        return Err(ToolExecutionOutputError::SkillContentLimitExceeded);
    }
    let _ = prepare_captured_tool_model_output(config, tool_call, &full);
    Ok(PreparedResult::Inline {
        model_output: full.clone(),
        memory: ToolResultMemory::inline(execution.model_output.len(), full.len(), false),
    })
}

/// Why the text a command's ordinary result was built from could not be read.
#[derive(Debug, thiserror::Error)]
enum SourceUnreadableError {
    /// The store refused.
    #[error("{0}")]
    Store(#[from] ResultStoreError),
    /// The stored result ended before the length it reported.
    #[error("the stored result ended before the length it reported")]
    ShortRead,
}

/// Decides what becomes of a command capture once the result is prepared.
///
/// The capture exists so that a person who pressed Ctrl-O can see the command's
/// output again. It is worth keeping only when the ordinary result does not
/// already hold the same output, which is a comparison and not a guess: keeping
/// a redundant copy costs a session file per command, and discarding one that
/// was not redundant loses output nothing else recorded.
///
/// So an exact round trip deletes the capture, and every case where the two
/// cannot be shown to agree keeps it. That includes every way the comparison can
/// fail to happen at all: an unreadable capture, an unreadable result, a result
/// too large to compare, an envelope that does not parse. Returns what result
/// memory should record about the capture, which is nothing when it was deleted.
pub async fn finalize_command_replay(
    tracer: &Tracer,
    call: &ToolCall,
    prepared: &PreparedResult,
    capability: Option<&mut SessionChildCapability>,
    capture: &mut Capture,
) -> Option<CommandOutputReplay> {
    if !is_captured_command_call(call) {
        capture.abort().await;
        return None;
    }
    if !capture.has_output() {
        capture.discard().await;
        return None;
    }

    let comparison_limit = capture.comparison_limit();
    let captured = match capture.canonicalize_for_comparison().await {
        Ok(Some(captured)) => captured,
        Ok(None) => return capture.retain().await,
        Err(error) => {
            trace_log!(
                tracer,
                REPLAY_TRACE_SCOPE,
                "command replay comparison unavailable call_id_bytes={} err={}",
                call.id.as_str().len(),
                error
            );
            return capture.retain().await;
        }
    };

    let source = match selected_command_source(prepared, capability, comparison_limit).await {
        Ok(Some(source)) => source,
        Ok(None) => return capture.retain().await,
        Err(error) => {
            trace_log!(
                tracer,
                REPLAY_TRACE_SCOPE,
                "command replay source comparison failed call_id_bytes={} err={}",
                call.id.as_str().len(),
                error
            );
            return capture.retain().await;
        }
    };

    let Some(ordinary) = canonicalize_foreground_result(&source) else {
        return capture.retain().await;
    };
    if captured == ordinary {
        capture.discard().await;
        return None;
    }
    capture.retain().await
}

/// The text the ordinary result would replay, when it is short enough to compare.
///
/// `None` means there is nothing to compare against rather than that the
/// comparison failed, and both answers keep the capture. The two are still
/// separate because only one of them is worth a trace line.
async fn selected_command_source(
    prepared: &PreparedResult,
    capability: Option<&mut SessionChildCapability>,
    comparison_limit: usize,
) -> Result<Option<String>, SourceUnreadableError> {
    let Some(source_limit) = comparison_limit.checked_add(MAX_FOREGROUND_RESULT_ENVELOPE_BYTES) else {
        return Ok(None);
    };

    let Some(handle) = prepared.handle() else {
        let model_output = prepared.model_output();
        if model_output.len() > source_limit {
            return Ok(None);
        }
        let source = model_output.to_owned();
        return Ok((source.len() <= source_limit).then_some(source));
    };

    let Some(capability) = capability else {
        return Ok(None);
    };
    let reader = open_reader(capability, handle).await?;
    if reader.size() != prepared.memory().stored_output_bytes() || reader.size() > source_limit {
        return Ok(None);
    }

    let mut source = Vec::with_capacity(reader.size());
    while source.len() < reader.size() {
        let page_len = (reader.size() - source.len()).min(SOURCE_PAGE_BYTES);
        let page = reader.read_page(source.len(), page_len).await?;
        if page.len() != page_len {
            return Err(SourceUnreadableError::ShortRead);
        }
        source.extend_from_slice(&page);
    }
    Ok(String::from_utf8(source).ok())
}

/// What a committed file change looks like once the session owns it.
///
/// The handoff borrows from the mutation that produced it and the presentation
/// outlives that. Keeping review rows instead of complete file snapshots
/// prevents a small edit from multiplying large file contents across saved
/// history, checkpoints, and resumed turns.
#[must_use]
pub fn capture_committed_file_presentation(handoff: &CommittedFileHandoff) -> CommittedFilePresentation {
    let presentation = CommittedFilePresentation::new(
        handoff.preview.path().as_str(),
        match handoff.tracker.operation {
            MutationOperation::Write => CommittedFileKind::Added,
            MutationOperation::Edit => CommittedFileKind::Edited,
        },
        committed_lines(&handoff.preview),
        DiffStat {
            additions: handoff.preview.summary().additions,
            deletions: handoff.preview.summary().deletions,
        },
    );
    let presentation = if handoff.preview.summary().truncated {
        presentation.abridged()
    } else {
        presentation
    };
    let Some(full_view) = handoff.full_view() else {
        return presentation;
    };
    let Ok(rows) = trogonai_harness_text::capture_review_lines(
        handoff.tracker.previous_content.as_deref().map(str::as_bytes),
        full_view.after_content.as_bytes(),
        4 * 1024 * 1024,
    ) else {
        return presentation;
    };
    CommittedFilePresentation {
        review_lines: Some(trogonai_harness_types::CommittedFileReview::Inline(rows)),
        ..presentation.from_call(full_view.lifecycle_id.clone())
    }
}

/// The preview's rows as the session records them.
fn committed_lines(preview: &FileChangePreview<String>) -> Vec<CommittedFileLine> {
    preview
        .lines()
        .iter()
        .map(|line| {
            CommittedFileLine::restored(
                committed_line_kind(line.op()),
                line.old_line(),
                line.new_line(),
                line.content().clone(),
            )
        })
        .collect()
}

/// The recorded kind a preview row plays.
const fn committed_line_kind(op: PreviewOp) -> CommittedFileLineKind {
    match op {
        PreviewOp::Context => CommittedFileLineKind::Context,
        PreviewOp::Addition => CommittedFileLineKind::Addition,
        PreviewOp::Deletion => CommittedFileLineKind::Deletion,
        PreviewOp::Elision => CommittedFileLineKind::Elision,
        PreviewOp::Notice => CommittedFileLineKind::Notice,
    }
}

/// Whether any of these results answers `call_id`.
fn has_result_for(results: &[Message], call_id: &ToolCallId) -> bool {
    results
        .iter()
        .any(|result| matches!(result, Message::ToolResult { tool_call_id, .. } if tool_call_id == call_id))
}

#[cfg(test)]
mod tests;
