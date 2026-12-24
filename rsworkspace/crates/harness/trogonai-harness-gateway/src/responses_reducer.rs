//! Reducing OpenAI Responses SSE events into one completion.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;
use trogonai_harness_contracts::provider::names_quota_exhaustion;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_text::{serialized_equal, values_equal};
use trogonai_harness_types::ModelFailureDiagnostic;
use trogonai_harness_types::completion::ProviderFailureCause;

use crate::stream_failure::{StreamFailureKind, named_failure_kind};
use trogonai_harness_types::{
    FinishReason, GenerationId, ProviderCompletion, ProviderReplay, ProviderUsage, ToolCall, ToolCallId, ToolName,
};

/// Bounds checked while one Responses SSE stream is reduced.
#[derive(Debug, Clone, Copy)]
pub struct StreamLimits {
    /// The largest total JSON payload one turn may carry when counted.
    pub aggregate_bytes: usize,
    /// Whether each event's JSON bytes count toward [`Self::aggregate_bytes`].
    pub count_json_bytes: bool,
    /// The most SSE events one turn may process.
    pub events: usize,
    /// The most tool calls one assistant message may carry.
    pub tool_calls: usize,
    /// The longest tool identity the wire accepts.
    pub tool_identity_bytes: usize,
    /// The largest arguments document one call may carry.
    pub tool_arguments_bytes: usize,
    /// The largest provider replay blob one message may carry.
    pub provider_state_bytes: usize,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            aggregate_bytes: 64 * 1024 * 1024,
            count_json_bytes: true,
            events: 100_000,
            tool_calls: 128,
            tool_identity_bytes: 1024,
            tool_arguments_bytes: 4 * 1024 * 1024,
            provider_state_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Callbacks one Responses stream may emit while events are reduced.
pub trait ResponsesStreamSink {
    /// Assistant text arrived.
    fn content_delta(&mut self, _chunk: &str) {}
    /// Reasoning summary text arrived.
    fn reasoning_delta(&mut self, _chunk: &str) {}
    /// Tool argument bytes arrived.
    fn tool_input_delta(&mut self, _chunk: &str) {}
    /// A tool call was announced.
    fn tool_started(&mut self, _id: &str, _name: &str, _label: Option<&str>, _arguments_json: Option<&str>) {}
}

/// Why one Responses SSE stream could not be reduced.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReducerError {
    /// Cancellation was observed before the stream finished.
    #[error("responses stream cancelled")]
    Cancelled,
    /// One SSE data payload was not JSON.
    #[error("responses SSE event is invalid")]
    InvalidEvent,
    /// The stream ended before a terminal event.
    #[error("responses stream ended before completion")]
    StreamIncomplete,
    /// One assembled SSE event exceeded the byte budget.
    #[error("responses SSE event is too large")]
    EventTooLarge,
    /// Ignored wire plus payload exceeded the stream budget.
    #[error("responses SSE stream is too large")]
    StreamTooLarge,
    /// A limit on events, replay, or aggregate bytes was exceeded.
    #[error("responses stream exceeded a resource limit")]
    ResourceLimitExceeded,
    /// Too many tool calls or an identity was too long.
    #[error("responses tool call limit exceeded")]
    ToolCallLimitExceeded,
    /// Tool arguments exceeded the configured limit.
    #[error("responses tool arguments are too large")]
    ToolArgumentsTooLarge,
    /// Two events disagreed about one tool call.
    #[error("responses tool call conflict")]
    ToolCallConflict,
    /// Two events disagreed about assistant text.
    #[error("responses text conflict")]
    TextConflict,
    /// Two events disagreed about reasoning replay.
    #[error("responses reasoning conflict")]
    ReasoningConflict,
    /// Two output items claimed the same index for different kinds.
    #[error("responses output item conflict")]
    OutputItemConflict,
}

/// Adds `additional` to `current` and rejects overflow past `maximum`.
///
/// # Errors
///
/// Returns [`ReducerError::ResourceLimitExceeded`] when the sum overflows or
/// exceeds `maximum`.
pub fn checked_accumulated_size(current: usize, additional: usize, maximum: usize) -> Result<usize, ReducerError> {
    let next = current
        .checked_add(additional)
        .ok_or(ReducerError::ResourceLimitExceeded)?;
    if next > maximum {
        return Err(ReducerError::ResourceLimitExceeded);
    }
    Ok(next)
}

type IdHash = [u8; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TextKey {
    output_index: i64,
    content_index: i64,
}

impl TextKey {
    fn precedes(self, other: Self) -> bool {
        self.output_index < other.output_index
            || (self.output_index == other.output_index && self.content_index < other.content_index)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextKind {
    Text,
    Refusal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextMode {
    Delta,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssistantMessagePhase {
    Commentary,
    FinalAnswer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputKind {
    FunctionCall,
    Reasoning,
    Message,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalStatus {
    Completed,
    Incomplete,
    Failed,
    Cancelled,
}

#[derive(Debug)]
struct TextPart {
    kind: TextKind,
    received_bytes: usize,
    digest: Sha256,
    finalized: bool,
}

impl TextPart {
    fn new(kind: TextKind) -> Self {
        Self {
            kind,
            received_bytes: 0,
            digest: Sha256::new(),
            finalized: false,
        }
    }
}

#[derive(Debug)]
struct MessageItem {
    output_index: i64,
    id_hash: Option<IdHash>,
    replay_id: Option<String>,
    phase: Option<AssistantMessagePhase>,
    offset: usize,
    length: usize,
}

impl MessageItem {
    fn replay_json(&self) -> String {
        let phase = self.phase.map(|value| match value {
            AssistantMessagePhase::Commentary => "commentary",
            AssistantMessagePhase::FinalAnswer => "final_answer",
        });
        #[expect(
            clippy::expect_used,
            reason = "a struct of counts and strings always serializes as JSON"
        )]
        let encoded = serde_json::to_string(&MessageReplay {
            kind: "message",
            id: self.replay_id.as_deref(),
            offset: self.offset,
            length: self.length,
            phase,
        })
        .expect("a message replay serializes");
        encoded
    }
}

/// The replay record of one assistant message: where its text sits and the phase it was in.
#[derive(Serialize)]
struct MessageReplay<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(rename = "type")]
    kind: &'static str,
    offset: usize,
    length: usize,
    phase: Option<&'static str>,
}

/// A reference to a tool already present in the assistant turn. Replay
/// cannot supply executable arguments, names or additional calls.
#[derive(Serialize)]
struct FunctionIdentity<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    call_id: &'a str,
    id: &'a str,
}

#[derive(Debug)]
struct ReasoningItem {
    output_index: i64,
    id_hash: Option<IdHash>,
    json: Option<String>,
}

#[derive(Debug)]
struct ToolAccumulator {
    output_index: i64,
    id: String,
    name: String,
    item_id: Option<String>,
    arguments: String,
    arguments_finalized: bool,
}

impl ToolAccumulator {
    fn reconcile_identity(
        &mut self,
        fields: &Map<String, Value>,
        item_id_key: &str,
        limits: StreamLimits,
    ) -> Result<(), ReducerError> {
        check_optional_identity(fields, "call_id", &self.id)?;
        check_optional_identity(fields, "name", &self.name)?;
        if let Some(value) = fields.get(item_id_key) {
            let Value::String(item_id) = value else {
                return Err(ReducerError::InvalidEvent);
            };
            if item_id.is_empty() {
                return Err(ReducerError::InvalidEvent);
            }
            if item_id.len() > limits.tool_identity_bytes {
                return Err(ReducerError::ToolCallLimitExceeded);
            }
            if let Some(prior) = &self.item_id {
                if prior != item_id {
                    return Err(ReducerError::ToolCallConflict);
                }
            } else {
                self.item_id = Some(item_id.clone());
            }
        }
        Ok(())
    }

    fn finalize_arguments(
        &mut self,
        arguments: &str,
        sink: &mut dyn ResponsesStreamSink,
        limits: StreamLimits,
    ) -> Result<(), ReducerError> {
        if arguments.len() > limits.tool_arguments_bytes {
            return Err(ReducerError::ToolArgumentsTooLarge);
        }
        if self.arguments_finalized {
            if !serialized_equal(&self.arguments, arguments) {
                return Err(ReducerError::ToolCallConflict);
            }
            return Ok(());
        }
        if let Some(suffix) = arguments.strip_prefix(self.arguments.as_str()) {
            append_tool_arguments(&mut self.arguments, suffix, limits.tool_arguments_bytes)?;
            if !suffix.is_empty() {
                sink.tool_input_delta(suffix);
            }
        } else {
            self.arguments.clear();
            self.arguments.push_str(arguments);
        }
        self.arguments_finalized = true;
        Ok(())
    }
}

/// Accumulates one Responses SSE stream into a completion.
#[derive(Debug, Default)]
pub struct Reducer {
    replay_item_ids: bool,
    content: String,
    /// Whether the capture limit cut text off, so no later text joins it.
    content_capped: bool,
    message_items: Vec<MessageItem>,
    reasoning_items: Vec<ReasoningItem>,
    reasoning_bytes: usize,
    tools: Vec<ToolAccumulator>,
    finish_reason: Option<FinishReason>,
    usage: ProviderUsage,
    generation_id: Option<String>,
    served_service_tier: Option<trogonai_harness_types::service_tier::ServedServiceTier>,
    provider_failure_detail: Option<String>,
    provider_failure_cause: Option<ProviderFailureCause>,
    terminal_seen: bool,
    text_parts: HashMap<TextKey, TextPart>,
    last_text_key: Option<TextKey>,
    text_bytes: usize,
    event_count: usize,
    aggregate_bytes: usize,
}

impl Reducer {
    /// Opens an empty reducer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_item_ids(replay_item_ids: bool) -> Self {
        Self {
            replay_item_ids,
            ..Self::default()
        }
    }

    /// The usage the stream has reported so far.
    #[must_use]
    pub(crate) const fn reported_usage(&self) -> ProviderUsage {
        self.usage
    }

    /// Reduces one decoded SSE data payload.
    ///
    /// Returns `Ok(true)` after a terminal Responses event so the framing reader
    /// can stop without consuming more.
    ///
    /// # Errors
    ///
    /// Returns [`ReducerError`] when the payload is malformed, limits are
    /// exceeded, or correlated events disagree.
    pub fn apply_json(
        &mut self,
        json_text: &str,
        sink: &mut dyn ResponsesStreamSink,
        cancel: &CancelToken,
        content_capture_limit: Option<usize>,
        limits: StreamLimits,
    ) -> Result<bool, ReducerError> {
        if cancel.is_cancelled() {
            return Err(ReducerError::Cancelled);
        }
        if self.terminal_seen {
            return Ok(true);
        }
        self.event_count = checked_accumulated_size(self.event_count, 1, limits.events)?;
        if limits.count_json_bytes {
            self.aggregate_bytes =
                checked_accumulated_size(self.aggregate_bytes, json_text.len(), limits.aggregate_bytes)?;
        }
        let Value::Object(root) = serde_json::from_str(json_text).map_err(|_| ReducerError::InvalidEvent)? else {
            return Ok(false);
        };
        let Some(event_type) = string_field(&root, "type") else {
            return Ok(false);
        };

        if event_type == "response.output_item.added" {
            let output_index = optional_index(&root, "output_index")?.unwrap_or(0);
            let Some(item) = root.get("item") else {
                return Ok(false);
            };
            let Value::Object(item) = item else {
                return Ok(false);
            };
            let Some(item_type) = string_field(item, "type") else {
                return Ok(false);
            };
            if item_type == "function_call" {
                self.check_output_kind(output_index, OutputKind::FunctionCall)?;
                let call_id = string_field(item, "call_id").ok_or(ReducerError::InvalidEvent)?;
                let name = string_field(item, "name").ok_or(ReducerError::InvalidEvent)?;
                if let Some(index) = find_tool(&self.tools, output_index) {
                    self.tools[index].reconcile_identity(item, "id", limits)?;
                } else {
                    let tool = append_tool(&mut self.tools, output_index, call_id, name, limits)?;
                    tool.reconcile_identity(item, "id", limits)?;
                    if let Some(value) = item.get("arguments") {
                        let Value::String(arguments) = value else {
                            return Err(ReducerError::InvalidEvent);
                        };
                        append_tool_arguments(&mut tool.arguments, arguments, limits.tool_arguments_bytes)?;
                    }
                    sink.tool_started(call_id, name, None, None);
                }
            } else if item_type == "reasoning" {
                self.reconcile_reasoning(output_index, item, ReasoningEvidence::Identity, limits)?;
            } else if item_type == "message" {
                let _ = self.reconcile_message(
                    output_index,
                    text_identity(item, "id")?,
                    assistant_message_phase(item)?,
                    limits,
                )?;
            } else {
                self.check_output_kind(output_index, OutputKind::Unknown)?;
            }
        } else if event_type == "response.output_text.delta" || event_type == "response.refusal.delta" {
            self.accept_text(
                TextUpdate {
                    key: text_key(&root)?,
                    kind: if event_type == "response.refusal.delta" {
                        TextKind::Refusal
                    } else {
                        TextKind::Text
                    },
                    item_id: text_identity(&root, "item_id")?,
                    text: string_field(&root, "delta").ok_or(ReducerError::InvalidEvent)?,
                    mode: TextMode::Delta,
                },
                sink,
                content_capture_limit,
                limits,
            )?;
        } else if event_type == "response.output_text.done" || event_type == "response.refusal.done" {
            let refusal = event_type == "response.refusal.done";
            self.accept_text(
                TextUpdate {
                    key: text_key(&root)?,
                    kind: if refusal { TextKind::Refusal } else { TextKind::Text },
                    item_id: text_identity(&root, "item_id")?,
                    text: string_field(&root, if refusal { "refusal" } else { "text" })
                        .ok_or(ReducerError::InvalidEvent)?,
                    mode: TextMode::Final,
                },
                sink,
                content_capture_limit,
                limits,
            )?;
        } else if event_type == "response.content_part.done" {
            let part = root.get("part").ok_or(ReducerError::InvalidEvent)?;
            let Value::Object(part) = part else {
                return Err(ReducerError::InvalidEvent);
            };
            self.finalize_text_part(
                text_key(&root)?,
                text_identity(&root, "item_id")?,
                part,
                sink,
                content_capture_limit,
                limits,
            )?;
        } else if event_type == "response.reasoning_summary_text.delta" || event_type == "response.reasoning_text.delta"
        {
            if let Some(index) = optional_index(&root, "output_index")? {
                self.check_output_kind(index, OutputKind::Reasoning)?;
            }
            if let Some(delta) = string_field(&root, "delta") {
                sink.reasoning_delta(delta);
            }
        } else if event_type == "response.reasoning_summary_part.done" {
            if let Some(index) = optional_index(&root, "output_index")? {
                self.check_output_kind(index, OutputKind::Reasoning)?;
            }
            sink.reasoning_delta("\n\n");
        } else if event_type == "response.function_call_arguments.delta" {
            let output_index = optional_index(&root, "output_index")?.unwrap_or(0);
            self.check_output_kind(output_index, OutputKind::FunctionCall)?;
            let delta = string_field(&root, "delta").unwrap_or("");
            let Some(index) = find_tool(&self.tools, output_index) else {
                return Ok(false);
            };
            self.tools[index].reconcile_identity(&root, "item_id", limits)?;
            if self.tools[index].arguments_finalized && !delta.is_empty() {
                return Err(ReducerError::ToolCallConflict);
            }
            append_tool_arguments(&mut self.tools[index].arguments, delta, limits.tool_arguments_bytes)?;
            sink.tool_input_delta(delta);
        } else if event_type == "response.function_call_arguments.done" {
            let output_index = optional_index(&root, "output_index")?.unwrap_or(0);
            self.check_output_kind(output_index, OutputKind::FunctionCall)?;
            let arguments = string_field(&root, "arguments").ok_or(ReducerError::InvalidEvent)?;
            let index = find_tool(&self.tools, output_index).ok_or(ReducerError::ToolCallConflict)?;
            self.tools[index].reconcile_identity(&root, "item_id", limits)?;
            self.tools[index].finalize_arguments(arguments, sink, limits)?;
        } else if event_type == "response.output_item.done" {
            let output_index = optional_index(&root, "output_index")?.unwrap_or(0);
            let Some(item) = root.get("item") else {
                return Ok(false);
            };
            let Value::Object(item) = item else {
                return Ok(false);
            };
            let Some(item_type) = string_field(item, "type") else {
                return Ok(false);
            };
            if item_type == "function_call" {
                self.reconcile_tool_item(output_index, item, sink, limits)?;
            } else if item_type == "reasoning" {
                self.reconcile_reasoning(output_index, item, ReasoningEvidence::Completed, limits)?;
            } else if item_type == "message" {
                self.finalize_text_message(output_index, item, sink, cancel, content_capture_limit, limits)?;
            } else {
                self.check_output_kind(output_index, OutputKind::Unknown)?;
            }
        } else if matches!(
            event_type,
            "response.completed" | "response.done" | "response.incomplete" | "response.failed"
        ) {
            let response = root.get("response").ok_or(ReducerError::InvalidEvent)?;
            let Value::Object(response) = response else {
                return Err(ReducerError::InvalidEvent);
            };
            let status = terminal_status(event_type, response)?;
            if status == TerminalStatus::Failed {
                let fields = failure_fields(response.get("error"))
                    .or_else(|| failure_fields(root.get("error")))
                    .cloned()
                    .unwrap_or_default();
                self.accept_failure(&fields);
            } else if let Some(output) = response.get("output")
                && !output.is_null()
            {
                let Value::Array(items) = output else {
                    return Err(ReducerError::InvalidEvent);
                };
                for (output_index, item) in items.iter().enumerate() {
                    if cancel.is_cancelled() {
                        return Err(ReducerError::Cancelled);
                    }
                    let Value::Object(item) = item else {
                        continue;
                    };
                    let Some(item_type) = string_field(item, "type") else {
                        continue;
                    };
                    let index = i64::try_from(output_index).map_err(|_| ReducerError::ResourceLimitExceeded)?;
                    if item_type == "function_call" {
                        self.reconcile_tool_item(index, item, sink, limits)?;
                    } else if item_type == "reasoning" {
                        self.reconcile_reasoning(index, item, ReasoningEvidence::Completed, limits)?;
                    } else if item_type == "message" {
                        self.finalize_text_message(index, item, sink, cancel, content_capture_limit, limits)?;
                    } else {
                        self.check_output_kind(index, OutputKind::Unknown)?;
                    }
                }
            }
            if cancel.is_cancelled() {
                return Err(ReducerError::Cancelled);
            }
            self.terminal_seen = true;
            self.finish_reason = Some(finish_reason(status, response, !self.tools.is_empty()));
            self.usage = parse_usage(response);
            self.served_service_tier = string_field(response, "service_tier")
                .and_then(trogonai_harness_types::service_tier::ServedServiceTier::parse);
            if let Some(id) = string_field(response, "id") {
                self.generation_id = Some(id.to_owned());
            }
            return Ok(true);
        } else if event_type == "error" {
            let fields = failure_fields(root.get("error")).unwrap_or(&root).clone();
            self.accept_failure(&fields);
            self.terminal_seen = true;
            self.finish_reason = Some(FinishReason::ProviderError);
            return Ok(true);
        }
        Ok(false)
    }

    /// Finishes one reduced stream into a completion.
    ///
    /// # Errors
    ///
    /// Returns [`ReducerError::StreamIncomplete`] when no terminal event arrived,
    /// or [`ReducerError::Cancelled`] when cancellation was observed.
    pub fn finish(self, cancel: &CancelToken, limits: StreamLimits) -> Result<ProviderCompletion, ReducerError> {
        if cancel.is_cancelled() {
            return Err(ReducerError::Cancelled);
        }
        if !self.terminal_seen {
            return Err(ReducerError::StreamIncomplete);
        }

        // A filter is the provider's answer: settle it the way every streamed
        // protocol settles a refusal, with nothing from it to run or send back.
        if self.finish_reason == Some(FinishReason::ContentFilter) {
            let content = (!self.content.is_empty()).then_some(self.content);
            let generation_id = self
                .generation_id
                .as_deref()
                .and_then(|id| GenerationId::parse(id).ok());
            return Ok(ProviderCompletion {
                served_service_tier: self.served_service_tier,
                ..crate::completion::declined_turn(content, generation_id, self.usage, "content_filter")
            });
        }

        let provider_state_json = build_provider_state(&self, cancel, limits)?;

        let content = if self.content.is_empty() {
            None
        } else {
            Some(self.content)
        };

        let tool_calls = self
            .tools
            .into_iter()
            .map(|tool| {
                let arguments = if tool.arguments_finalized || !tool.arguments.is_empty() {
                    tool.arguments
                } else {
                    "{}".to_owned()
                };
                Ok(ToolCall::local(
                    ToolCallId::new(&tool.id).map_err(|_| ReducerError::ToolCallLimitExceeded)?,
                    ToolName::new(&tool.name).map_err(|_| ReducerError::ToolCallLimitExceeded)?,
                    arguments,
                ))
            })
            .collect::<Result<Vec<_>, ReducerError>>()?;

        let generation_id = self
            .generation_id
            .as_deref()
            .and_then(|id| GenerationId::parse(id).ok());

        let finish_reason = self.finish_reason.or({
            if tool_calls.is_empty() {
                Some(FinishReason::Stop)
            } else {
                Some(FinishReason::ToolCalls)
            }
        });

        Ok(ProviderCompletion {
            served_service_tier: self.served_service_tier,
            content,
            tool_calls,
            generation_id,
            usage: self.usage,
            provider_failure_detail: self.provider_failure_detail,
            provider_failure_cause: self.provider_failure_cause,
            provider_state_json,
            finish_reason,
            ..ProviderCompletion::default()
        })
    }

    fn check_output_kind(&self, output_index: i64, kind: OutputKind) -> Result<(), ReducerError> {
        if kind != OutputKind::FunctionCall && find_tool(&self.tools, output_index).is_some() {
            return Err(ReducerError::OutputItemConflict);
        }
        if kind != OutputKind::Reasoning {
            for item in &self.reasoning_items {
                if item.output_index == output_index {
                    return Err(ReducerError::OutputItemConflict);
                }
            }
        }
        if kind != OutputKind::Message {
            for item in &self.message_items {
                if item.output_index == output_index {
                    return Err(ReducerError::OutputItemConflict);
                }
            }
        }
        Ok(())
    }

    fn reconcile_reasoning(
        &mut self,
        output_index: i64,
        fields: &Map<String, Value>,
        evidence: ReasoningEvidence,
        limits: StreamLimits,
    ) -> Result<(), ReducerError> {
        self.check_output_kind(output_index, OutputKind::Reasoning)?;
        let id_hash = text_identity(fields, "id")?.map(identity_hash);
        let found = insert_index(&self.reasoning_items, output_index, |item| item.output_index);
        if let Some(id) = id_hash {
            for prior in &self.reasoning_items {
                let Some(prior_id) = prior.id_hash else {
                    continue;
                };
                let same_id = prior_id == id;
                if prior.output_index == output_index && !same_id {
                    return Err(ReducerError::ReasoningConflict);
                }
                if prior.output_index != output_index && same_id {
                    return Err(ReducerError::ReasoningConflict);
                }
            }
        }
        let encrypted = fields.get("encrypted_content").unwrap_or(&Value::Null);
        let json = if evidence == ReasoningEvidence::Completed {
            if let Value::String(_) = encrypted {
                Some(serde_json::to_string(fields).map_err(|_| ReducerError::InvalidEvent)?)
            } else {
                None
            }
        } else {
            None
        };
        if found < self.reasoning_items.len() && self.reasoning_items[found].output_index == output_index {
            let prior = &mut self.reasoning_items[found];
            match (&prior.json, &json) {
                (_, None) => {}
                (None, Some(bytes)) => {
                    self.reasoning_bytes =
                        charged_reasoning_bytes(self.reasoning_bytes, bytes.len(), limits.provider_state_bytes)?;
                    prior.json = json;
                }
                (Some(existing), Some(bytes)) if serialized_equal(existing, bytes) => {}
                // Some Responses-compatible gateways encrypt reasoning afresh
                // each time they serialize the item, so the `output_item.done`
                // and `response.completed` copies carry different ciphertexts
                // for one identical item. That is the same reasoning, not a
                // disagreement. An id is required deliberately: without one,
                // nothing but position ties the two copies together.
                (Some(existing), Some(bytes)) if id_hash.is_some() && differs_only_in_ciphertext(existing, fields) => {
                    let without_prior = self.reasoning_bytes.saturating_sub(existing.len());
                    self.reasoning_bytes =
                        checked_accumulated_size(without_prior, bytes.len(), limits.provider_state_bytes)?;
                    // The later copy is the one the terminal response settled
                    // on, so it is the one replayed.
                    prior.json = json;
                }
                (Some(_), Some(_)) => return Err(ReducerError::ReasoningConflict),
            }
            if id_hash.is_some() {
                prior.id_hash = id_hash;
            }
            return Ok(());
        }
        let mut total = self.reasoning_bytes;
        if let Some(bytes) = &json {
            total = charged_reasoning_bytes(total, bytes.len(), limits.provider_state_bytes)?;
        }
        if self.reasoning_items.len() >= limits.events {
            return Err(ReducerError::ResourceLimitExceeded);
        }
        self.reasoning_items.insert(
            found,
            ReasoningItem {
                output_index,
                id_hash,
                json,
            },
        );
        self.reasoning_bytes = total;
        Ok(())
    }

    fn reconcile_message(
        &mut self,
        output_index: i64,
        item_id: Option<&str>,
        phase: Option<AssistantMessagePhase>,
        limits: StreamLimits,
    ) -> Result<&mut MessageItem, ReducerError> {
        self.check_output_kind(output_index, OutputKind::Message)?;
        let id_hash = item_id.map(identity_hash);
        let replay_id = item_id.filter(|_| self.replay_item_ids);
        if replay_id.is_some_and(|id| id.len() > limits.tool_identity_bytes) {
            return Err(ReducerError::ResourceLimitExceeded);
        }
        let insert_at = insert_index(&self.message_items, output_index, |item| item.output_index);
        if let Some(id) = id_hash {
            for prior in &self.message_items {
                let Some(prior_id) = prior.id_hash else {
                    continue;
                };
                let same_id = prior_id == id;
                if prior.output_index == output_index && !same_id {
                    return Err(ReducerError::TextConflict);
                }
                if prior.output_index != output_index && same_id {
                    return Err(ReducerError::TextConflict);
                }
            }
        }
        if insert_at < self.message_items.len() && self.message_items[insert_at].output_index == output_index {
            let prior = &mut self.message_items[insert_at];
            if let Some(value) = phase {
                if let Some(old) = prior.phase
                    && old != value
                {
                    return Err(ReducerError::TextConflict);
                }
                prior.phase = Some(value);
            }
            if id_hash.is_some() {
                prior.id_hash = id_hash;
                if prior.replay_id.is_none() {
                    prior.replay_id = replay_id.map(str::to_owned);
                }
            }
            return Ok(prior);
        }
        if self.message_items.len() >= limits.events {
            return Err(ReducerError::ResourceLimitExceeded);
        }
        self.message_items.insert(
            insert_at,
            MessageItem {
                output_index,
                id_hash,
                replay_id: replay_id.map(str::to_owned),
                phase,
                offset: 0,
                length: 0,
            },
        );
        Ok(&mut self.message_items[insert_at])
    }

    fn accept_failure(&mut self, fields: &Map<String, Value>) {
        let code = string_field(fields, "code").unwrap_or("provider_error");
        let message = string_field(fields, "message").unwrap_or("Provider response failed");
        let detail = ModelFailureDiagnostic::new(&format!(
            "{}: {}",
            ModelFailureDiagnostic::new(code).as_str(),
            ModelFailureDiagnostic::new(message).as_str()
        ));
        self.provider_failure_detail = Some(detail.as_str().to_owned());
        // An account out of credit ends the turn as the same refusal over HTTP
        // does. A provider that is busy or briefly down answers differently
        // when asked again, so a known busy or server-side code leaves the
        // cause unset and the runtime retries. Any code `named_failure_kind`
        // does not know is about this request, so the turn ends.
        self.provider_failure_cause = if names_quota_exhaustion(fields) {
            Some(ProviderFailureCause::QuotaExhausted)
        } else {
            match named_failure_kind(code) {
                Some(StreamFailureKind::RateLimited) => Some(ProviderFailureCause::RateLimited),
                Some(_) => None,
                None => Some(ProviderFailureCause::NonRetryable),
            }
        };
    }

    fn accept_text(
        &mut self,
        update: TextUpdate<'_>,
        sink: &mut dyn ResponsesStreamSink,
        capture_limit: Option<usize>,
        limits: StreamLimits,
    ) -> Result<(), ReducerError> {
        if self.text_parts.len() >= limits.events && !self.text_parts.contains_key(&update.key) {
            return Err(ReducerError::ResourceLimitExceeded);
        }
        let _ = self.reconcile_message(update.key.output_index, update.item_id, None, limits)?;
        let part = self
            .text_parts
            .entry(update.key)
            .or_insert_with(|| TextPart::new(update.kind));
        if part.kind != update.kind {
            return Err(ReducerError::TextConflict);
        }
        let suffix = match update.mode {
            TextMode::Final => part.final_suffix(update.text)?,
            TextMode::Delta => {
                if part.finalized && !update.text.is_empty() {
                    return Err(ReducerError::TextConflict);
                }
                update.text
            }
        };
        if !suffix.is_empty() {
            if let Some(last) = self.last_text_key
                && update.key.precedes(last)
            {
                return Err(ReducerError::TextConflict);
            }
            let boundary = self
                .last_text_key
                .is_some_and(|last| last.output_index != update.key.output_index);
            let with_boundary = checked_accumulated_size(
                self.text_bytes,
                if boundary {
                    ProviderReplay::MESSAGE_SEPARATOR.len()
                } else {
                    0
                },
                limits.aggregate_bytes,
            )?;
            let total = checked_accumulated_size(with_boundary, suffix.len(), limits.aggregate_bytes)?;
            if boundary {
                append_captured(
                    &mut self.content,
                    &mut self.content_capped,
                    ProviderReplay::MESSAGE_SEPARATOR,
                    capture_limit,
                );
            }
            let before = self.content.len();
            append_captured(&mut self.content, &mut self.content_capped, suffix, capture_limit);
            let captured = self.content.len() - before;
            if let Some(message) = self
                .message_items
                .iter_mut()
                .find(|item| item.output_index == update.key.output_index)
            {
                if message.length == 0 {
                    message.offset = before;
                }
                message.length += captured;
            }
            if let Some(part) = self.text_parts.get_mut(&update.key) {
                part.digest.update(suffix.as_bytes());
                part.received_bytes += suffix.len();
            }
            self.text_bytes = total;
            self.last_text_key = Some(update.key);
            if boundary {
                sink.content_delta(ProviderReplay::MESSAGE_SEPARATOR);
            }
        }
        if update.mode == TextMode::Final
            && let Some(part) = self.text_parts.get_mut(&update.key)
        {
            part.finalized = true;
        }
        if !suffix.is_empty() {
            sink.content_delta(suffix);
        }
        Ok(())
    }

    fn finalize_text_part(
        &mut self,
        key: TextKey,
        item_id: Option<&str>,
        fields: &Map<String, Value>,
        sink: &mut dyn ResponsesStreamSink,
        capture_limit: Option<usize>,
        limits: StreamLimits,
    ) -> Result<(), ReducerError> {
        let kind = string_field(fields, "type").ok_or(ReducerError::InvalidEvent)?;
        let refusal = kind == "refusal";
        if !refusal && kind != "output_text" {
            return Ok(());
        }
        self.accept_text(
            TextUpdate {
                key,
                kind: if refusal { TextKind::Refusal } else { TextKind::Text },
                item_id,
                text: string_field(fields, if refusal { "refusal" } else { "text" })
                    .ok_or(ReducerError::InvalidEvent)?,
                mode: TextMode::Final,
            },
            sink,
            capture_limit,
            limits,
        )
    }

    fn finalize_text_message(
        &mut self,
        output_index: i64,
        fields: &Map<String, Value>,
        sink: &mut dyn ResponsesStreamSink,
        cancel: &CancelToken,
        capture_limit: Option<usize>,
        limits: StreamLimits,
    ) -> Result<(), ReducerError> {
        let _ = self.reconcile_message(
            output_index,
            text_identity(fields, "id")?,
            assistant_message_phase(fields)?,
            limits,
        )?;
        let parts = fields.get("content").ok_or(ReducerError::InvalidEvent)?;
        let Value::Array(parts) = parts else {
            return Err(ReducerError::InvalidEvent);
        };
        let identity = text_identity(fields, "id")?;
        for (content_index, part) in parts.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(ReducerError::Cancelled);
            }
            let Value::Object(part) = part else {
                return Err(ReducerError::InvalidEvent);
            };
            let index = i64::try_from(content_index).map_err(|_| ReducerError::ResourceLimitExceeded)?;
            self.finalize_text_part(
                TextKey {
                    output_index,
                    content_index: index,
                },
                identity,
                part,
                sink,
                capture_limit,
                limits,
            )?;
        }
        Ok(())
    }

    fn reconcile_tool_item(
        &mut self,
        output_index: i64,
        fields: &Map<String, Value>,
        sink: &mut dyn ResponsesStreamSink,
        limits: StreamLimits,
    ) -> Result<(), ReducerError> {
        self.check_output_kind(output_index, OutputKind::FunctionCall)?;
        let index = find_tool(&self.tools, output_index).ok_or(ReducerError::ToolCallConflict)?;
        self.tools[index].reconcile_identity(fields, "id", limits)?;
        if let Some(value) = fields.get("arguments") {
            let Value::String(arguments) = value else {
                return Err(ReducerError::InvalidEvent);
            };
            self.tools[index].finalize_arguments(arguments, sink, limits)?;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct TextUpdate<'a> {
    key: TextKey,
    kind: TextKind,
    item_id: Option<&'a str>,
    text: &'a str,
    mode: TextMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasoningEvidence {
    Identity,
    Completed,
}

/// `total` after one more replayed reasoning item of `len` bytes: the item
/// plus the `[` or `,` that frames it in the replay array.
fn charged_reasoning_bytes(total: usize, len: usize, maximum: usize) -> Result<usize, ReducerError> {
    let overhead = if total == 0 { 2 } else { 1 };
    let size = checked_accumulated_size(len, overhead, maximum)?;
    checked_accumulated_size(total, size, maximum)
}

/// Whether the saved reasoning item `existing` and the incoming `next` are one
/// item whose `encrypted_content` was encrypted twice: both carry a
/// ciphertext, and with it set aside every other field, the id included, says
/// the same thing.
fn differs_only_in_ciphertext(existing: &str, next: &Map<String, Value>) -> bool {
    let Ok(Value::Object(mut existing)) = serde_json::from_str::<Value>(existing) else {
        return false;
    };
    let (Some(Value::String(_)), Some(Value::String(_))) =
        (existing.remove("encrypted_content"), next.get("encrypted_content"))
    else {
        return false;
    };
    existing.len() + 1 == next.len()
        && existing
            .iter()
            .all(|(key, value)| next.get(key).is_some_and(|other| values_equal(value, other)))
}

fn build_provider_state(
    reducer: &Reducer,
    cancel: &CancelToken,
    limits: StreamLimits,
) -> Result<Option<String>, ReducerError> {
    let mut out = String::new();
    let mut reasoning_index = 0usize;
    for message in &reducer.message_items {
        if cancel.is_cancelled() {
            return Err(ReducerError::Cancelled);
        }
        while reasoning_index < reducer.reasoning_items.len()
            && reducer.reasoning_items[reasoning_index].output_index <= message.output_index
        {
            if let Some(json) = &reducer.reasoning_items[reasoning_index].json {
                append_replay_item(&mut out, json, limits.provider_state_bytes)?;
            }
            reasoning_index += 1;
        }
        if message.length == 0 {
            continue;
        }
        if reducer.message_items.len() == 1 && message.phase.is_none() && message.replay_id.is_none() {
            continue;
        }
        append_replay_item(&mut out, &message.replay_json(), limits.provider_state_bytes)?;
    }
    for item in &reducer.reasoning_items[reasoning_index..] {
        if cancel.is_cancelled() {
            return Err(ReducerError::Cancelled);
        }
        if let Some(json) = &item.json {
            append_replay_item(&mut out, json, limits.provider_state_bytes)?;
        }
    }
    if reducer.replay_item_ids {
        for tool in &reducer.tools {
            if cancel.is_cancelled() {
                return Err(ReducerError::Cancelled);
            }
            if let Some(id) = &tool.item_id {
                let identity = FunctionIdentity {
                    kind: "function_call_id",
                    call_id: &tool.id,
                    id,
                };
                let json = serde_json::to_string(&identity).map_err(|_| ReducerError::InvalidEvent)?;
                append_replay_item(&mut out, &json, limits.provider_state_bytes)?;
            }
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    out.push(']');
    Ok(Some(out))
}

fn append_replay_item(out: &mut String, json: &str, maximum: usize) -> Result<(), ReducerError> {
    let item_size = checked_accumulated_size(json.len(), 2, maximum)?;
    let _ = checked_accumulated_size(out.len(), item_size, maximum)?;
    if out.is_empty() {
        out.push('[');
    } else {
        out.push(',');
    }
    out.push_str(json);
    Ok(())
}

fn append_tool<'a>(
    tools: &'a mut Vec<ToolAccumulator>,
    output_index: i64,
    call_id: &str,
    name: &str,
    limits: StreamLimits,
) -> Result<&'a mut ToolAccumulator, ReducerError> {
    if tools.len() >= limits.tool_calls
        || call_id.is_empty()
        || call_id.len() > limits.tool_identity_bytes
        || name.is_empty()
        || name.len() > limits.tool_identity_bytes
    {
        return Err(ReducerError::ToolCallLimitExceeded);
    }
    let index = tools.len();
    tools.push(ToolAccumulator {
        output_index,
        id: call_id.to_owned(),
        name: name.to_owned(),
        item_id: None,
        arguments: String::new(),
        arguments_finalized: false,
    });
    Ok(&mut tools[index])
}

fn append_tool_arguments(arguments: &mut String, delta: &str, maximum: usize) -> Result<(), ReducerError> {
    checked_accumulated_size(arguments.len(), delta.len(), maximum).map_err(|_| ReducerError::ToolArgumentsTooLarge)?;
    arguments.push_str(delta);
    Ok(())
}

/// Keeps as much of `delta` as the capture limit leaves room for, cut between
/// characters. Once a cut drops text, nothing after it is kept, so the capture
/// stays a prefix of what the provider sent.
fn append_captured(content: &mut String, capped: &mut bool, delta: &str, limit: Option<usize>) {
    if *capped {
        return;
    }
    let remaining = limit.map_or(delta.len(), |maximum| {
        maximum.saturating_sub(content.len().min(maximum))
    });
    let kept = trogonai_harness_text::prefix_by_bytes(delta, remaining);
    *capped = kept.len() < delta.len();
    content.push_str(kept);
}

fn find_tool(tools: &[ToolAccumulator], output_index: i64) -> Option<usize> {
    tools.iter().position(|tool| tool.output_index == output_index)
}

fn insert_index<T>(items: &[T], output_index: i64, index_of: impl Fn(&T) -> i64) -> usize {
    let mut low = 0usize;
    let mut high = items.len();
    while low < high {
        let middle = low + (high - low) / 2;
        if index_of(&items[middle]) < output_index {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
}

fn check_optional_identity(fields: &Map<String, Value>, key: &str, expected: &str) -> Result<(), ReducerError> {
    if let Some(value) = fields.get(key) {
        let Value::String(actual) = value else {
            return Err(ReducerError::InvalidEvent);
        };
        if actual != expected {
            return Err(ReducerError::ToolCallConflict);
        }
    }
    Ok(())
}

fn optional_index(fields: &Map<String, Value>, name: &str) -> Result<Option<i64>, ReducerError> {
    let Some(value) = fields.get(name) else {
        return Ok(None);
    };
    let Some(index) = value.as_i64() else {
        return Err(ReducerError::InvalidEvent);
    };
    if index < 0 {
        return Err(ReducerError::InvalidEvent);
    }
    Ok(Some(index))
}

fn text_key(fields: &Map<String, Value>) -> Result<TextKey, ReducerError> {
    Ok(TextKey {
        output_index: optional_index(fields, "output_index")?.unwrap_or(0),
        content_index: optional_index(fields, "content_index")?.unwrap_or(0),
    })
}

fn identity_hash(text: &str) -> IdHash {
    Sha256::digest(text.as_bytes()).into()
}

fn text_identity<'a>(fields: &'a Map<String, Value>, name: &str) -> Result<Option<&'a str>, ReducerError> {
    let Some(value) = fields.get(name) else {
        return Ok(None);
    };
    let Value::String(text) = value else {
        return Err(ReducerError::InvalidEvent);
    };
    if text.is_empty() {
        return Err(ReducerError::InvalidEvent);
    }
    Ok(Some(text))
}

fn assistant_message_phase(fields: &Map<String, Value>) -> Result<Option<AssistantMessagePhase>, ReducerError> {
    let Some(raw) = fields.get("phase") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Value::String(phase) = raw else {
        return Err(ReducerError::InvalidEvent);
    };
    Ok(match phase.as_str() {
        "commentary" => Some(AssistantMessagePhase::Commentary),
        "final_answer" => Some(AssistantMessagePhase::FinalAnswer),
        _ => None,
    })
}

/// The object that names a failure, when the provider sent one that does.
///
/// A failure with neither a code nor a message says nothing, so the next place
/// a gateway may have put it is still looked at.
fn failure_fields(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value
        .and_then(Value::as_object)
        .filter(|fields| string_field(fields, "code").is_some() || string_field(fields, "message").is_some())
}

fn string_field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn unsigned_field(object: &Map<String, Value>, key: &str) -> Option<u64> {
    object.get(key).and_then(Value::as_u64)
}

fn nested_unsigned_field(value: Option<&Value>, key: &str) -> Option<u64> {
    value
        .and_then(Value::as_object)
        .and_then(|object| unsigned_field(object, key))
}

fn terminal_status(event_type: &str, response: &Map<String, Value>) -> Result<TerminalStatus, ReducerError> {
    let expected = match event_type {
        "response.completed" => Some(TerminalStatus::Completed),
        "response.incomplete" => Some(TerminalStatus::Incomplete),
        "response.failed" => Some(TerminalStatus::Failed),
        _ => None,
    };
    if let Some(value) = response.get("status") {
        let Value::String(status) = value else {
            return Err(ReducerError::InvalidEvent);
        };
        let parsed = match status.as_str() {
            "completed" => TerminalStatus::Completed,
            "incomplete" => TerminalStatus::Incomplete,
            "failed" => TerminalStatus::Failed,
            "cancelled" => TerminalStatus::Cancelled,
            _ => return Err(ReducerError::InvalidEvent),
        };
        if let Some(kind) = expected
            && parsed != kind
        {
            return Err(ReducerError::InvalidEvent);
        }
        return Ok(parsed);
    }
    if let Some(kind) = expected {
        return Ok(kind);
    }
    if response.get("error").is_some_and(|value| !value.is_null()) {
        return Ok(TerminalStatus::Failed);
    }
    if response.get("incomplete_details").is_some_and(|value| !value.is_null()) {
        return Ok(TerminalStatus::Incomplete);
    }
    Ok(TerminalStatus::Completed)
}

fn finish_reason(status: TerminalStatus, response: &Map<String, Value>, has_tools: bool) -> FinishReason {
    if status == TerminalStatus::Completed {
        return if has_tools {
            FinishReason::ToolCalls
        } else {
            FinishReason::Stop
        };
    }
    if status == TerminalStatus::Incomplete {
        if let Some(details) = response.get("incomplete_details").and_then(Value::as_object)
            && let Some(reason) = string_field(details, "reason")
        {
            return match reason {
                "max_output_tokens" => FinishReason::Length,
                "content_filter" => FinishReason::ContentFilter,
                _ => FinishReason::ProviderError,
            };
        }
        return FinishReason::ProviderError;
    }
    FinishReason::ProviderError
}

fn parse_usage(response: &Map<String, Value>) -> ProviderUsage {
    let Some(usage) = response.get("usage").and_then(Value::as_object) else {
        return ProviderUsage::default();
    };
    ProviderUsage {
        input_tokens: unsigned_field(usage, "input_tokens"),
        output_tokens: unsigned_field(usage, "output_tokens"),
        cache_read_tokens: nested_unsigned_field(usage.get("input_tokens_details"), "cached_tokens"),
        cache_write_tokens: nested_unsigned_field(usage.get("input_tokens_details"), "cache_write_tokens"),
        reasoning_tokens: nested_unsigned_field(usage.get("output_tokens_details"), "reasoning_tokens"),
        charged_micros: None,
    }
}

impl TextPart {
    fn final_suffix<'a>(&self, text: &'a str) -> Result<&'a str, ReducerError> {
        if text.len() < self.received_bytes || (self.finalized && text.len() != self.received_bytes) {
            return Err(ReducerError::TextConflict);
        }
        let mut actual = Sha256::new();
        actual.update(&text.as_bytes()[..self.received_bytes]);
        let actual = actual.finalize();
        let expected = self.digest.clone().finalize();
        if actual.as_slice() != expected.as_slice() {
            return Err(ReducerError::TextConflict);
        }
        Ok(&text[self.received_bytes..])
    }
}

#[cfg(test)]
mod tests;
