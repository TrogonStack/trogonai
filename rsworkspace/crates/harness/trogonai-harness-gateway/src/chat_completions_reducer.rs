//! Reducing OpenAI Chat Completions SSE events into one completion.

use serde_json::{Map, Value};
use thiserror::Error;
use trogonai_harness_contracts::provider::{RequestData, StreamEvent, ToolChoice};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::{
    FinishReason, GenerationId, HttpStatus, ProviderCompletion, ProviderUsage, ToolCall, ToolCallId, ToolName,
};

use crate::responses_stream::{StreamFailureKind, failure_kind};
use crate::sse::{SseError, SseReader, SseSource};

mod constants;
pub(crate) use constants::MAX_ERROR_DETAIL_BYTES;
use constants::{ASSOCIATION_FIELD, MAX_JSON_DEPTH, MAX_NAME_BYTES, MAX_SELECTED_TOOLS, REASONING_FIELDS};

/// Bounds checked while one Chat Completions SSE stream is reduced.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The largest one SSE data payload may carry.
    pub event_bytes: usize,
    /// The largest total JSON payload one turn may carry.
    pub total_wire_bytes: usize,
    /// The most SSE events one turn may process.
    pub events: usize,
    /// The most tool calls one assistant message may carry.
    pub tool_calls: usize,
    /// The longest tool identity the wire accepts.
    pub identity_bytes: usize,
    /// The largest arguments document one call may carry.
    pub arguments_bytes: usize,
    /// The largest assistant text one turn may carry.
    pub content_bytes: usize,
    /// The largest provider replay blob one turn may carry.
    pub reasoning_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            event_bytes: 1024 * 1024,
            total_wire_bytes: 32 * 1024 * 1024,
            events: 100_000,
            tool_calls: 128,
            identity_bytes: 256,
            arguments_bytes: 1024 * 1024,
            content_bytes: 8 * 1024 * 1024,
            reasoning_bytes: ProviderReplay::MAX_BYTES,
        }
    }
}

/// Presentation slices emitted while one event is reduced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Deltas {
    /// Assistant text that arrived in this event.
    pub content: Option<String>,
    /// Reasoning text that arrived in this event, indexed like [`REASONING_FIELDS`].
    pub reasoning: [Option<String>; 2],
}

/// Callbacks one Chat Completions stream may emit while events are reduced.
pub trait ChatCompletionsStreamSink {
    /// Reasoning text arrived.
    fn reasoning_delta(&mut self, _chunk: &str) {}
    /// Assistant text arrived.
    fn content_delta(&mut self, _chunk: &str) {}
}

/// Why one Chat Completions SSE stream could not be reduced.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReducerError {
    #[error("chat completions stream cancelled")]
    Cancelled,
    #[error("invalid chat completions chunk")]
    InvalidChunk,
    #[error("conflicting chat completions identity")]
    ConflictingIdentity,
    #[error("invalid chat completions finish reason")]
    InvalidFinishReason,
    #[error("inconsistent chat completions finish reason")]
    InconsistentFinishReason,
    #[error("chat completions stream ended before completion")]
    IncompleteStream,
    #[error("chat completions stream is closed")]
    StreamClosed,
    /// The provider reported a failure inside a stream whose HTTP status was
    /// already 200. Classified so a throttle is retried like a 429 head would
    /// be, rather than ending the turn as a malformed response.
    ///
    /// One the runtime cannot classify still ends the turn, but keeps the
    /// provider's own words so the person can tell why it stopped.
    #[error("chat completions provider error: {detail}")]
    ProviderError {
        /// The provider's own words, bounded.
        detail: String,
    },
    #[error("{detail}")]
    Provider {
        /// How the failure is classified.
        kind: StreamFailureKind,
        /// The provider's own words, bounded.
        detail: String,
    },
    #[error("chat completions refused")]
    Refused,
    #[error("chat completions SSE event is too large")]
    EventTooLarge,
    #[error("chat completions SSE stream is too large")]
    StreamTooLarge,
    #[error("too many chat completions events")]
    TooManyEvents,
    #[error("too many chat completions tools")]
    TooManyTools,
    #[error("chat completions identity is too large")]
    IdentityTooLarge,
    #[error("chat completions arguments are too large")]
    ArgumentsTooLarge,
    #[error("chat completions content is too large")]
    ContentTooLarge,
    #[error("chat completions replay is too large")]
    ReplayTooLarge,
    #[error("chat completions JSON is too deep")]
    JsonTooDeep,
    #[error("required chat completions tool missing")]
    RequiredToolMissing,
    #[error("unexpected chat completions tool call")]
    UnexpectedToolCall,
    #[error("invalid chat completions tool call id")]
    InvalidToolCallId,
    #[error("invalid chat completions tool name")]
    InvalidToolName,
    #[error("invalid chat completions tool arguments")]
    InvalidToolArguments,
    #[error("SSE read failed")]
    ReadFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ReasoningPresence {
    #[default]
    Absent,
    NullValue,
    Value,
}

#[derive(Debug, Default)]
struct ReasoningPart {
    presence: ReasoningPresence,
    bytes: Vec<u8>,
}

#[derive(Debug, Default)]
struct ToolAccumulator {
    id: Option<String>,
    name: Vec<u8>,
    arguments: Vec<u8>,
    announced: bool,
    emitted_arguments: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Receiving,
    Finished,
    Done,
    Closed,
}

#[derive(Debug, Default, Clone, Copy)]
struct UsageFinalFields {
    input: bool,
    output: bool,
    cache_read: bool,
    reasoning: bool,
    total: bool,
}

/// Single-owner, request-local state machine for one Chat Completions stream.
#[derive(Debug)]
pub struct Reducer {
    limits: Limits,
    choice: ToolChoice,
    names: Vec<String>,
    tools: Vec<ToolAccumulator>,
    content: Vec<u8>,
    generation_id: Option<String>,
    response_model: Option<String>,
    usage: ProviderUsage,
    usage_total: Option<u64>,
    usage_final_fields: UsageFinalFields,
    reasoning: [ReasoningPart; 2],
    reasoning_details: ReasoningPart,
    reasoning_bytes: usize,
    refusal_seen: bool,
    finish_reason: Option<FinishReason>,
    phase: Phase,
    event_count: usize,
    json_bytes: usize,
}

impl Reducer {
    /// Opens a reducer for `request` with the given limits.
    ///
    /// # Errors
    ///
    /// Returns [`ReducerError`] when tool selection for the request fails.
    pub fn new(request: &RequestData, limits: Limits) -> Result<Self, ReducerError> {
        let functions = select_function_names(request)?;
        Ok(Self {
            limits,
            choice: request.tool_choice.clone(),
            names: functions,
            ..Self::default_fields(limits)
        })
    }

    fn default_fields(limits: Limits) -> Self {
        Self {
            limits,
            choice: ToolChoice::Auto,
            names: Vec::new(),
            tools: Vec::new(),
            content: Vec::new(),
            generation_id: None,
            response_model: None,
            usage: ProviderUsage::default(),
            usage_total: None,
            usage_final_fields: UsageFinalFields::default(),
            reasoning: [ReasoningPart::default(), ReasoningPart::default()],
            reasoning_details: ReasoningPart::default(),
            reasoning_bytes: 0,
            refusal_seen: false,
            finish_reason: None,
            phase: Phase::Receiving,
            event_count: 0,
            json_bytes: 0,
        }
    }

    /// Accepts one already-framed data event.
    ///
    /// # Errors
    ///
    /// Returns [`ReducerError`] when the payload is malformed or limits are exceeded.
    pub fn accept(&mut self, data: &str, cancelled: bool) -> Result<Deltas, ReducerError> {
        match self.accept_inner(data, cancelled) {
            Ok(deltas) => Ok(deltas),
            Err(error) => {
                self.phase = Phase::Closed;
                Err(error)
            }
        }
    }

    fn accept_inner(&mut self, data: &str, cancelled: bool) -> Result<Deltas, ReducerError> {
        if cancelled {
            return Err(ReducerError::Cancelled);
        }
        if matches!(self.phase, Phase::Closed | Phase::Done) {
            return Err(ReducerError::StreamClosed);
        }
        if data.len() > self.limits.event_bytes {
            return Err(ReducerError::EventTooLarge);
        }
        if data.len() > self.limits.total_wire_bytes.saturating_sub(self.json_bytes) {
            return Err(ReducerError::StreamTooLarge);
        }
        self.json_bytes += data.len();
        if self.event_count == self.limits.events {
            return Err(ReducerError::TooManyEvents);
        }
        self.event_count += 1;
        if data == "[DONE]" {
            if self.phase != Phase::Finished {
                return Err(ReducerError::IncompleteStream);
            }
            self.phase = Phase::Done;
            return Ok(Deltas::default());
        }
        check_json_depth(data)?;
        let root: Map<String, Value> = serde_json::from_str(data).map_err(|_| ReducerError::InvalidChunk)?;
        if let Some(error) = non_null(&root, "error") {
            return Err(stream_failure(&error));
        }
        merge_identity_field(
            &mut self.generation_id,
            non_null(&root, "id"),
            self.limits.identity_bytes,
        )?;
        merge_identity_field(
            &mut self.response_model,
            non_null(&root, "model"),
            crate::trace::MAX_MODEL_BYTES,
        )?;
        let choices_value = root.get("choices").ok_or(ReducerError::InvalidChunk)?;
        let Value::Array(choices) = choices_value else {
            return Err(ReducerError::InvalidChunk);
        };
        if choices.len() > 1 {
            return Err(ReducerError::InvalidChunk);
        }
        if choices.is_empty() {
            if self.phase != Phase::Finished {
                return Err(ReducerError::InvalidChunk);
            }
            self.accept_usage(non_null(&root, "usage").ok_or(ReducerError::InvalidChunk)?, true)?;
            return Ok(Deltas::default());
        }
        let Value::Object(choice) = &choices[0] else {
            return Err(ReducerError::InvalidChunk);
        };
        if index_value(choice.get("index").ok_or(ReducerError::InvalidChunk)?)? != 0 {
            return Err(ReducerError::InvalidChunk);
        }
        let Value::Object(delta) = choice.get("delta").ok_or(ReducerError::InvalidChunk)? else {
            return Err(ReducerError::InvalidChunk);
        };
        if self.phase == Phase::Finished && non_null(choice, "finish_reason").is_none() {
            return self.accept_late_content(&root, delta);
        }
        if self.phase == Phase::Finished {
            let reason = string(non_null(choice, "finish_reason").ok_or(ReducerError::InconsistentFinishReason)?)?;
            // Compare parsed values: `FinishReason::label` is the internal
            // kebab-case name (`tool-calls`), not the wire name (`tool_calls`).
            if parse_finish_reason(&reason).ok() != self.finish_reason {
                return Err(ReducerError::InconsistentFinishReason);
            }
            for (key, value) in delta {
                if key == "role" {
                    let Value::String(role) = value else {
                        return Err(ReducerError::InconsistentFinishReason);
                    };
                    if role != "assistant" {
                        return Err(ReducerError::InconsistentFinishReason);
                    }
                } else if key == "content" {
                    if !value.is_null() && !matches!(value, Value::String(text) if text.is_empty()) {
                        return Err(ReducerError::InconsistentFinishReason);
                    }
                } else {
                    return Err(ReducerError::InconsistentFinishReason);
                }
            }
            self.accept_usage(
                non_null(&root, "usage").ok_or(ReducerError::InconsistentFinishReason)?,
                true,
            )?;
            return Ok(Deltas::default());
        }
        if let Some(role) = non_null(delta, "role")
            && string(role)? != "assistant"
        {
            return Err(ReducerError::InvalidChunk);
        }
        for key in ["function_call", "audio"] {
            if non_null(delta, key).is_some() {
                return Err(ReducerError::InvalidChunk);
            }
        }
        let reasoning_delta = self.accept_reasoning(delta)?;
        let content_start = self.content.len();
        if let Some(value) = non_null(delta, "content") {
            let text = string(value)?;
            append_bounded(
                &mut self.content,
                text.as_bytes(),
                self.limits.content_bytes,
                ReducerError::ContentTooLarge,
            )?;
        }
        if let Some(value) = non_null(delta, "refusal") {
            let refusal = string(value)?;
            self.refusal_seen |= !refusal.is_empty();
        }
        if let Some(value) = non_null(delta, "tool_calls") {
            self.accept_tools(value)?;
        }
        if let Some(usage) = non_null(&root, "usage") {
            self.accept_usage(usage, non_null(choice, "finish_reason").is_some())?;
        }
        if let Some(value) = non_null(choice, "finish_reason") {
            let reason = string(value)?;
            self.finish_reason = Some(parse_finish_reason(&reason)?);
            self.phase = Phase::Finished;
        }
        Ok(Deltas {
            content: (self.content.len() > content_start).then(|| {
                std::str::from_utf8(&self.content[content_start..])
                    .expect("utf-8")
                    .to_owned()
            }),
            reasoning: reasoning_delta,
        })
    }

    /// Text a server streams after the finish chunk, without a finish reason of
    /// its own. NVIDIA-served models send the words that led up to a tool call
    /// this way. The text still belongs to the turn; anything else after the
    /// finish is refused.
    fn accept_late_content(
        &mut self,
        root: &Map<String, Value>,
        delta: &Map<String, Value>,
    ) -> Result<Deltas, ReducerError> {
        let content_start = self.content.len();
        for (key, value) in delta {
            match (key.as_str(), value) {
                (_, Value::Null) => {}
                ("role", Value::String(role)) if role == "assistant" => {}
                ("content", Value::String(text)) => append_bounded(
                    &mut self.content,
                    text.as_bytes(),
                    self.limits.content_bytes,
                    ReducerError::ContentTooLarge,
                )?,
                _ => return Err(ReducerError::InconsistentFinishReason),
            }
        }
        if let Some(usage) = non_null(root, "usage") {
            self.accept_usage(usage, true)?;
        }
        Ok(Deltas {
            content: (self.content.len() > content_start).then(|| {
                std::str::from_utf8(&self.content[content_start..])
                    .expect("utf-8")
                    .to_owned()
            }),
            reasoning: [None, None],
        })
    }

    fn accept_reasoning(&mut self, fields: &Map<String, Value>) -> Result<[Option<String>; 2], ReducerError> {
        let mut deltas = [None, None];
        for (index, key) in REASONING_FIELDS.iter().enumerate() {
            let Some(value) = fields.get(*key) else {
                continue;
            };
            if value.is_null() {
                if self.reasoning[index].presence == ReasoningPresence::Absent {
                    self.reasoning[index].presence = ReasoningPresence::NullValue;
                }
                continue;
            }
            let text = string(value.clone())?;
            let encoded = serde_json::to_string(value).map_err(|_| ReducerError::InvalidChunk)?;
            self.count_reasoning(encoded.len())?;
            self.reasoning[index].bytes.extend_from_slice(text.as_bytes());
            self.reasoning[index].presence = ReasoningPresence::Value;
            if !text.is_empty() {
                deltas[index] = Some(text);
            }
        }
        if let Some(value) = fields.get("reasoning_details") {
            if value.is_null() {
                if self.reasoning_details.presence == ReasoningPresence::Absent {
                    self.reasoning_details.presence = ReasoningPresence::NullValue;
                }
            } else {
                let Value::Array(items) = value else {
                    return Err(ReducerError::InvalidChunk);
                };
                self.reasoning_details.presence = ReasoningPresence::Value;
                for item in items {
                    if !item.is_object() {
                        return Err(ReducerError::InvalidChunk);
                    }
                    let encoded = serde_json::to_string(item).map_err(|_| ReducerError::InvalidChunk)?;
                    self.count_reasoning(encoded.len() + 1)?;
                    if !self.reasoning_details.bytes.is_empty() {
                        self.reasoning_details.bytes.push(b',');
                    }
                    self.reasoning_details.bytes.extend_from_slice(encoded.as_bytes());
                }
            }
        }
        Ok(deltas)
    }

    fn count_reasoning(&mut self, bytes: usize) -> Result<(), ReducerError> {
        let limit = self.limits.reasoning_bytes.min(ProviderReplay::MAX_BYTES);
        if bytes > limit.saturating_sub(self.reasoning_bytes) {
            return Err(ReducerError::ReplayTooLarge);
        }
        self.reasoning_bytes += bytes;
        Ok(())
    }

    fn reasoning_state(&self) -> Result<Option<String>, ReducerError> {
        if self.reasoning[0].presence == ReasoningPresence::Absent
            && self.reasoning[1].presence == ReasoningPresence::Absent
            && self.reasoning_details.presence == ReasoningPresence::Absent
        {
            return Ok(None);
        }
        let mut out = String::from("{");
        for (key, part) in REASONING_FIELDS.iter().zip(&self.reasoning) {
            if part.presence == ReasoningPresence::Absent {
                continue;
            }
            out.push('"');
            out.push_str(key);
            out.push_str("\":");
            match part.presence {
                ReasoningPresence::Value => {
                    let text = std::str::from_utf8(&part.bytes).expect("utf-8");
                    out.push_str(&serde_json::to_string(text).expect("string"));
                }
                ReasoningPresence::NullValue => out.push_str("null"),
                ReasoningPresence::Absent => {}
            }
            out.push(',');
        }
        let details = &self.reasoning_details;
        if details.presence != ReasoningPresence::Absent {
            out.push_str("\"reasoning_details\":");
            match details.presence {
                ReasoningPresence::NullValue => out.push_str("null"),
                ReasoningPresence::Value => {
                    out.push('[');
                    out.push_str(std::str::from_utf8(&details.bytes).expect("utf-8"));
                    out.push(']');
                }
                ReasoningPresence::Absent => {}
            }
            out.push(',');
        }
        out.push_str(&format!("\"{ASSOCIATION_FIELD}\":["));
        for (index, tool) in self.tools.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            let id = tool.id.as_deref().ok_or(ReducerError::InvalidToolCallId)?;
            out.push_str(&serde_json::to_string(id).expect("id"));
        }
        out.push_str("]}");
        let limit = self.limits.reasoning_bytes.min(ProviderReplay::MAX_BYTES);
        if out.len() > limit {
            return Err(ReducerError::ReplayTooLarge);
        }
        Ok(Some(out))
    }

    fn accept_tools(&mut self, value: Value) -> Result<(), ReducerError> {
        let Value::Array(items) = value else {
            return Err(ReducerError::InvalidChunk);
        };
        if items.len() > self.limits.tool_calls {
            return Err(ReducerError::TooManyTools);
        }
        if !items.is_empty() && self.choice == ToolChoice::None {
            return Err(ReducerError::UnexpectedToolCall);
        }
        for (delta_index, item) in items.iter().enumerate() {
            let Value::Object(delta) = item else {
                return Err(ReducerError::InvalidChunk);
            };
            let index = index_value(delta.get("index").ok_or(ReducerError::InvalidChunk)?)?;
            if index >= self.limits.tool_calls {
                return Err(ReducerError::TooManyTools);
            }
            for prior in &items[..delta_index] {
                let Value::Object(prior_delta) = prior else {
                    return Err(ReducerError::InvalidChunk);
                };
                if index_value(prior_delta.get("index").ok_or(ReducerError::InvalidChunk)?)? == index {
                    return Err(ReducerError::ConflictingIdentity);
                }
            }
            while self.tools.len() <= index {
                self.tools.push(ToolAccumulator::default());
            }
            if let Some(kind) = non_null(delta, "type")
                && string(kind.clone())? != "function"
            {
                return Err(ReducerError::InvalidChunk);
            }
            let identity_bytes = self.limits.identity_bytes;
            let id_value = non_null(delta, "id");
            merge_identity_field(&mut self.tools[index].id, id_value, identity_bytes)?;
            if let Some(id) = self.tools[index].id.as_deref() {
                for (other_index, other) in self.tools.iter().enumerate() {
                    if other_index != index && other.id.as_deref() == Some(id) {
                        return Err(ReducerError::ConflictingIdentity);
                    }
                }
            }
            let tool = &mut self.tools[index];
            if let Some(function_value) = non_null(delta, "function") {
                let Value::Object(function) = function_value else {
                    return Err(ReducerError::InvalidChunk);
                };
                if let Some(name_value) = non_null(&function, "name") {
                    let fragment = string(name_value)?;
                    append_bounded(
                        &mut tool.name,
                        fragment.as_bytes(),
                        MAX_NAME_BYTES.min(self.limits.identity_bytes),
                        ReducerError::IdentityTooLarge,
                    )?;
                }
                if let Some(arguments) = non_null(&function, "arguments") {
                    append_bounded(
                        &mut tool.arguments,
                        string(arguments)?.as_bytes(),
                        self.limits.arguments_bytes,
                        ReducerError::ArgumentsTooLarge,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn accept_usage(&mut self, value: Value, final_event: bool) -> Result<(), ReducerError> {
        if value.is_null() {
            return Ok(());
        }
        let Value::Object(fields) = value else {
            return Err(ReducerError::InvalidChunk);
        };
        let incoming = ProviderUsage {
            input_tokens: token_count(&fields, "prompt_tokens")?,
            output_tokens: token_count(&fields, "completion_tokens")?,
            cache_read_tokens: fields
                .get("prompt_tokens_details")
                .and_then(Value::as_object)
                .and_then(|details| details.get("cached_tokens"))
                .and_then(Value::as_u64),
            reasoning_tokens: fields
                .get("completion_tokens_details")
                .and_then(Value::as_object)
                .and_then(|details| details.get("reasoning_tokens"))
                .and_then(Value::as_u64),
            ..ProviderUsage::default()
        };
        let incoming_total = token_count(&fields, "total_tokens")?;
        let usage = ProviderUsage {
            input_tokens: incoming.input_tokens.or(self.usage.input_tokens),
            output_tokens: incoming.output_tokens.or(self.usage.output_tokens),
            cache_read_tokens: incoming.cache_read_tokens.or(self.usage.cache_read_tokens),
            reasoning_tokens: incoming.reasoning_tokens.or(self.usage.reasoning_tokens),
            charged_micros: charged_micros(&fields).or(self.usage.charged_micros),
            ..ProviderUsage::default()
        };
        let total = incoming_total.or(self.usage_total);
        let mut final_fields = self.usage_final_fields;
        if final_event {
            final_fields.input |= incoming.input_tokens.is_some();
            final_fields.output |= incoming.output_tokens.is_some();
            final_fields.cache_read |= incoming.cache_read_tokens.is_some();
            final_fields.reasoning |= incoming.reasoning_tokens.is_some();
            final_fields.total |= incoming_total.is_some();
        }
        if let Some(tokens) = total {
            let sum = usage
                .input_tokens
                .unwrap_or(0)
                .checked_add(usage.output_tokens.unwrap_or(0))
                .ok_or(ReducerError::InvalidChunk)?;
            let exact = (incoming.input_tokens.is_some() && incoming.output_tokens.is_some())
                || (final_fields.input && final_fields.output);
            if incoming_total.is_some() || final_fields.total {
                if tokens < sum || (exact && tokens != sum) {
                    return Err(ReducerError::InvalidChunk);
                }
            } else if exact && sum < tokens {
                return Err(ReducerError::InvalidChunk);
            }
        }
        for (previous, current, was_final) in [
            (
                self.usage.input_tokens,
                usage.input_tokens,
                self.usage_final_fields.input,
            ),
            (
                self.usage.output_tokens,
                usage.output_tokens,
                self.usage_final_fields.output,
            ),
            (
                self.usage.cache_read_tokens,
                usage.cache_read_tokens,
                self.usage_final_fields.cache_read,
            ),
            (
                self.usage.reasoning_tokens,
                usage.reasoning_tokens,
                self.usage_final_fields.reasoning,
            ),
            (self.usage_total, total, self.usage_final_fields.total),
        ] {
            if let Some(prior) = previous {
                let current = current.ok_or(ReducerError::InvalidChunk)?;
                if current < prior || (was_final && current != prior) {
                    return Err(ReducerError::ConflictingIdentity);
                }
            }
        }
        self.usage = usage;
        self.usage_total = total;
        self.usage_final_fields = final_fields;
        Ok(())
    }

    /// Requires `finish_reason` followed by `[DONE]`.
    ///
    /// # Errors
    ///
    /// Returns [`ReducerError`] when the stream ended in an error state.
    pub fn finish(&mut self, cancelled: bool) -> Result<ProviderCompletion, ReducerError> {
        let result = self.finish_inner(cancelled);
        if result.is_err() {
            self.phase = Phase::Closed;
        }
        result
    }

    fn finish_inner(&mut self, cancelled: bool) -> Result<ProviderCompletion, ReducerError> {
        if cancelled {
            return Err(ReducerError::Cancelled);
        }
        if self.phase == Phase::Closed {
            return Err(ReducerError::StreamClosed);
        }
        if self.phase != Phase::Done {
            return Err(ReducerError::IncompleteStream);
        }
        let reason = self.finish_reason.ok_or(ReducerError::IncompleteStream)?;
        match reason {
            // A filter is the provider's answer, not a broken stream: settle it
            // the way an Anthropic refusal settles.
            FinishReason::ContentFilter => {
                self.phase = Phase::Closed;
                let content =
                    (!self.content.is_empty()).then(|| std::str::from_utf8(&self.content).expect("utf-8").to_owned());
                let generation_id = self.generation_id.take().and_then(|id| GenerationId::parse(&id).ok());
                return Ok(crate::completion::declined_turn(
                    content,
                    generation_id,
                    self.usage,
                    "content_filter",
                ));
            }
            FinishReason::Stop | FinishReason::ToolCalls | FinishReason::Length => {}
            _ => return Err(ReducerError::InvalidFinishReason),
        }
        if self.refusal_seen {
            return Err(ReducerError::Refused);
        }
        // NVIDIA-served models finish a turn that called tools with `stop`. The
        // calls are complete, so settle the turn as the tool turn it is.
        let reason = if reason == FinishReason::Stop && !self.tools.is_empty() {
            FinishReason::ToolCalls
        } else {
            reason
        };
        if reason != FinishReason::Length && (reason == FinishReason::ToolCalls) == self.tools.is_empty() {
            return Err(ReducerError::InconsistentFinishReason);
        }
        if reason != FinishReason::Length && self.choice == ToolChoice::Required && self.tools.is_empty() {
            return Err(ReducerError::RequiredToolMissing);
        }
        for tool in &self.tools {
            if tool.id.is_none() {
                return Err(ReducerError::InvalidToolCallId);
            }
            let name = std::str::from_utf8(&tool.name).expect("utf-8");
            validate_name(name)?;
            check_json_depth(std::str::from_utf8(&tool.arguments).unwrap_or(""))?;
        }
        let provider_state_json = self.reasoning_state()?;
        let mut calls = Vec::with_capacity(self.tools.len());
        while let Some(mut tool) = self.tools.pop() {
            let id = tool.id.take().ok_or(ReducerError::InvalidToolCallId)?;
            let name = std::str::from_utf8(&tool.name).expect("utf-8").to_owned();
            let arguments = std::str::from_utf8(&tool.arguments).expect("utf-8").to_owned();
            calls.push(ToolCall::local(
                ToolCallId::new(&id).map_err(|_| ReducerError::InvalidToolCallId)?,
                ToolName::new(name).map_err(|_| ReducerError::InvalidToolName)?,
                arguments,
            ));
        }
        calls.reverse();
        let content = (!self.content.is_empty()).then(|| std::str::from_utf8(&self.content).expect("utf-8").to_owned());
        let generation_id = self.generation_id.take().and_then(|id| GenerationId::parse(&id).ok());
        self.phase = Phase::Closed;
        Ok(ProviderCompletion {
            content,
            tool_calls: calls,
            generation_id,
            usage: self.usage,
            provider_state_json,
            finish_reason: Some(reason),
            ..ProviderCompletion::default()
        })
    }

    /// The usage the stream has reported so far.
    #[must_use]
    pub(crate) const fn reported_usage(&self) -> ProviderUsage {
        self.usage
    }

    /// Whether the stream has reached `[DONE]`.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    pub(super) fn stream_tool_events(&mut self) -> Result<Vec<StreamEvent>, ReducerError> {
        let mut events = Vec::new();
        let done = self.phase == Phase::Done;
        for tool in &mut self.tools {
            let Some(id) = tool.id.as_deref() else {
                continue;
            };
            let name = std::str::from_utf8(&tool.name).map_err(|_| ReducerError::InvalidToolName)?;
            let complete = done || !tool.arguments.is_empty() || self.names.iter().any(|candidate| candidate == name);
            if name.is_empty() || !complete {
                continue;
            }
            let id = ToolCallId::new(id).map_err(|_| ReducerError::InvalidToolCallId)?;
            if !tool.announced {
                events.push(StreamEvent::ToolCallStarted {
                    id: id.clone(),
                    name: ToolName::new(name).map_err(|_| ReducerError::InvalidToolName)?,
                });
                tool.announced = true;
            }
            if tool.arguments.len() > tool.emitted_arguments {
                events.push(StreamEvent::ToolArguments {
                    id,
                    chunk: std::str::from_utf8(&tool.arguments[tool.emitted_arguments..])
                        .map_err(|_| ReducerError::InvalidToolArguments)?
                        .to_owned(),
                });
                tool.emitted_arguments = tool.arguments.len();
            }
        }
        Ok(events)
    }
}

impl Default for Reducer {
    fn default() -> Self {
        Self::default_fields(Limits::default())
    }
}

/// Reads one Chat Completions SSE body into a completion.
///
/// # Errors
///
/// Returns [`ReducerError`] or [`SseError`] when framing or reduction fails.
pub fn consume_stream<S: SseSource>(
    source: &mut S,
    request: &RequestData,
    limits: Limits,
    sink: &mut dyn ChatCompletionsStreamSink,
    cancel: &CancelToken,
) -> Result<ProviderCompletion, ConsumeStreamError> {
    if cancel.is_cancelled() {
        return Err(ReducerError::Cancelled.into());
    }
    let mut reducer = Reducer::new(request, limits)?;
    let mut framing = SseReader::new(limits.event_bytes, None);
    loop {
        let remaining = limits.total_wire_bytes.saturating_sub(framing.total_wire_bytes());
        let event_limited = limits.event_bytes < remaining;
        framing.set_max_total_bytes(framing.total_wire_bytes() + limits.event_bytes.min(remaining));
        let data = match framing.next(source, cancel) {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return Err(ReducerError::IncompleteStream.into()),
            Err(SseError::StreamTooLarge) => {
                return Err(if event_limited {
                    ReducerError::EventTooLarge
                } else {
                    ReducerError::StreamTooLarge
                }
                .into());
            }
            Err(SseError::Cancelled) => return Err(ReducerError::Cancelled.into()),
            Err(SseError::ReadFailed) => return Err(ReducerError::ReadFailed.into()),
            Err(SseError::EventTooLarge) => return Err(ReducerError::EventTooLarge.into()),
        };
        let deltas = reducer.accept(data, cancel.is_cancelled())?;
        for delta in deltas.reasoning.into_iter().flatten() {
            if cancel.is_cancelled() {
                return Err(ReducerError::Cancelled.into());
            }
            sink.reasoning_delta(&delta);
        }
        if let Some(text) = deltas.content {
            if cancel.is_cancelled() {
                return Err(ReducerError::Cancelled.into());
            }
            sink.content_delta(&text);
        }
        if reducer.is_done() {
            return reducer.finish(cancel.is_cancelled()).map_err(Into::into);
        }
    }
}

/// Why one Chat Completions SSE body could not be consumed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConsumeStreamError {
    #[error(transparent)]
    Reducer(#[from] ReducerError),
    #[error(transparent)]
    Sse(#[from] SseError),
}

fn select_function_names(request: &RequestData) -> Result<Vec<String>, ReducerError> {
    let mut names = Vec::new();
    if request.tool_choice == ToolChoice::None {
        return Ok(names);
    }
    let tools = &request.tools;
    if tools.advertised.len() > MAX_SELECTED_TOOLS
        || tools.additional.len() > MAX_SELECTED_TOOLS
        || tools.selected_dynamic.len() > MAX_SELECTED_TOOLS
    {
        return Err(ReducerError::TooManyTools);
    }
    for tool in &tools.advertised {
        append_function_name(&mut names, tool.name.as_str())?;
    }
    for tool in &tools.additional {
        if names.iter().any(|name| name == tool.name.as_str()) {
            continue;
        }
        append_function_name(&mut names, tool.name.as_str())?;
    }
    for tool in &tools.selected_dynamic {
        if names.iter().any(|name| name == tool.name.as_str()) {
            continue;
        }
        append_function_name(&mut names, tool.name.as_str())?;
    }
    if request.tool_choice == ToolChoice::Required && names.is_empty() {
        return Err(ReducerError::RequiredToolMissing);
    }
    Ok(names)
}

fn append_function_name(names: &mut Vec<String>, name: &str) -> Result<(), ReducerError> {
    validate_name(name)?;
    if names.len() == MAX_SELECTED_TOOLS {
        return Err(ReducerError::TooManyTools);
    }
    if names.iter().any(|candidate| candidate == name) {
        return Err(ReducerError::InvalidToolName);
    }
    names.push(name.to_owned());
    Ok(())
}

fn validate_name(name: &str) -> Result<(), ReducerError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(ReducerError::InvalidToolName);
    }
    for byte in name.bytes() {
        if !byte.is_ascii_alphanumeric() && byte != b'_' && byte != b'-' && byte != b'.' {
            return Err(ReducerError::InvalidToolName);
        }
    }
    Ok(())
}

fn check_json_depth(text: &str) -> Result<(), ReducerError> {
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for byte in text.bytes() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    if depth == MAX_JSON_DEPTH {
                        return Err(ReducerError::JsonTooDeep);
                    }
                    depth += 1;
                }
                b'}' | b']' => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn merge_identity_field(
    destination: &mut Option<String>,
    value: Option<Value>,
    max_bytes: usize,
) -> Result<(), ReducerError> {
    let Some(value) = value else {
        return Ok(());
    };
    let text = string(value)?;
    if text.is_empty() {
        return Err(ReducerError::InvalidChunk);
    }
    if text.len() > max_bytes {
        return Err(ReducerError::IdentityTooLarge);
    }
    if let Some(prior) = destination.as_deref() {
        if prior != text {
            return Err(ReducerError::ConflictingIdentity);
        }
    } else {
        *destination = Some(text);
    }
    Ok(())
}

fn non_null(fields: &Map<String, Value>, key: &str) -> Option<Value> {
    let value = fields.get(key)?;
    if value.is_null() { None } else { Some(value.clone()) }
}

fn string(value: Value) -> Result<String, ReducerError> {
    match value {
        Value::String(text) => Ok(text),
        _ => Err(ReducerError::InvalidChunk),
    }
}

fn integer(value: &Value) -> Result<i64, ReducerError> {
    match value {
        Value::Number(number) => number.as_i64().ok_or(ReducerError::InvalidChunk),
        Value::String(text) => text.parse().map_err(|_| ReducerError::InvalidChunk),
        _ => Err(ReducerError::InvalidChunk),
    }
}

fn index_value(value: &Value) -> Result<usize, ReducerError> {
    usize::try_from(integer(value)?).map_err(|_| ReducerError::InvalidChunk)
}

fn token_count(fields: &Map<String, Value>, key: &str) -> Result<Option<u64>, ReducerError> {
    let Some(value) = non_null(fields, key) else {
        return Ok(None);
    };
    u64::try_from(integer(&value)?)
        .map_err(|_| ReducerError::InvalidChunk)
        .map(Some)
}

fn append_bounded(
    destination: &mut Vec<u8>,
    text: &[u8],
    limit: usize,
    failure: ReducerError,
) -> Result<(), ReducerError> {
    if text.len() > limit.saturating_sub(destination.len()) {
        return Err(failure);
    }
    destination.extend_from_slice(text);
    Ok(())
}

fn parse_finish_reason(raw: &str) -> Result<FinishReason, ReducerError> {
    match raw {
        "stop" => Ok(FinishReason::Stop),
        "tool_calls" => Ok(FinishReason::ToolCalls),
        "length" => Ok(FinishReason::Length),
        "content_filter" => Ok(FinishReason::ContentFilter),
        _ => Err(ReducerError::InvalidFinishReason),
    }
}

/// Classifies an `error` object sent inside a stream.
///
/// Routers in front of many model hosts report an upstream throttle this way,
/// with an HTTP-like status in `code`, after the response head already said
/// 200. A `code` that is a name rather than a number is matched on the few
/// names whose meaning is unambiguous. An error this cannot classify ends the
/// turn as it always has: retrying a failure nobody named could repeat a
/// request the provider will never accept.
fn stream_failure(error: &Value) -> ReducerError {
    let kind = match error.get("code") {
        Some(Value::Number(code)) => code.as_u64().and_then(status_failure_kind),
        Some(Value::String(code)) => match code.parse::<u64>() {
            Ok(status) => status_failure_kind(status),
            Err(_) => named_failure_kind(code),
        },
        _ => None,
    };
    let message = error.get("message").and_then(Value::as_str).unwrap_or_default();
    let detail = if message.is_empty() {
        "the provider reported an error".to_owned()
    } else {
        bounded_detail(message)
    };
    match kind {
        Some(kind) => ReducerError::Provider { kind, detail },
        None => ReducerError::ProviderError { detail },
    }
}

/// The failure an HTTP-like status names, when it names one the runtime
/// classifies rather than its catch-all.
fn status_failure_kind(status: u64) -> Option<StreamFailureKind> {
    let status = u16::try_from(status)
        .ok()
        .filter(|status| (400..=599).contains(status))?;
    Some(failure_kind(HttpStatus::new(status))).filter(|kind| *kind != StreamFailureKind::ProviderError)
}

fn named_failure_kind(code: &str) -> Option<StreamFailureKind> {
    match code {
        "rate_limit_exceeded" | "rate_limited" | "rate_limit_error" => Some(StreamFailureKind::RateLimited),
        "server_error" => Some(StreamFailureKind::ServerError),
        "overloaded" | "overloaded_error" | "service_unavailable" => Some(StreamFailureKind::Unavailable),
        _ => None,
    }
}

fn bounded_detail(message: &str) -> String {
    if message.len() <= MAX_ERROR_DETAIL_BYTES {
        return message.to_owned();
    }
    let mut end = MAX_ERROR_DETAIL_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message[..end].to_owned()
}

/// What a router says it charged for the request, in millionths of a US
/// dollar: the `cost` number OpenRouter and OpenCode put in `usage`.
///
/// It is the amount billed, not a price-table estimate, so it is kept as
/// given. A missing, negative or non-numeric `cost` is not a charge and is
/// ignored rather than failing the turn: the field is an extension, and the
/// answer is still usable without it.
fn charged_micros(fields: &serde_json::Map<String, Value>) -> Option<u64> {
    let dollars = fields.get("cost")?.as_f64()?;
    if !dollars.is_finite() || dollars < 0.0 {
        return None;
    }
    let micros = (dollars * 1_000_000.0).round();
    // A charge too large for the counter is not one a turn makes.
    (micros <= u64::MAX as f64).then_some(micros as u64)
}

#[cfg(test)]
mod tests;
