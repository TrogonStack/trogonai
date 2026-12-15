//! Reduces one Anthropic Messages event stream into a completion.

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_contracts::provider::{RequestData, StreamEvent, ToolChoice, names_quota_exhaustion};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::tokens::ProviderUsage;
use trogonai_harness_types::turn::FinishReason;
use trogonai_harness_types::{GenerationId, ToolCall, ToolCallId, ToolName};

use crate::anthropic_replay::write_replay;
use crate::chat_completions_reducer::Limits;
use crate::completion::declined_turn;
use crate::stream_failure::StreamFailureKind;
use crate::wire::{TextPart, ToolUseReference, to_value};

/// A thinking block saved with the signature that lets it be sent back.
#[derive(Serialize)]
struct ThinkingBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    thinking: &'a str,
    signature: &'a str,
}

/// A call the API ran itself, saved so the turn goes back as it was.
#[derive(Serialize)]
struct ServerToolUseBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    name: &'a str,
    input: Value,
}

/// A thinking block the provider redacted, kept as the opaque data it sent.
#[derive(Serialize)]
struct RedactedThinkingBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    data: &'a str,
}

/// Why one Anthropic Messages stream could not be reduced.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnthropicReducerError {
    /// An event is not the JSON the protocol describes.
    #[error("malformed anthropic stream event")]
    InvalidEvent,
    /// The stream carried more events than one turn may.
    #[error("too many stream events")]
    TooManyEvents,
    /// The stream carried more JSON than one turn may.
    #[error("stream too large")]
    StreamTooLarge,
    /// The assistant text outgrew its limit.
    #[error("content too large")]
    ContentTooLarge,
    /// The thinking to save outgrew the replay limit.
    #[error("replay too large")]
    ReplayTooLarge,
    /// The turn made more tool calls than one message may.
    #[error("too many tool calls")]
    TooManyToolCalls,
    /// A tool call id is empty, oversized or repeated.
    #[error("invalid tool call id")]
    InvalidToolCallId,
    /// A tool name is empty or oversized.
    #[error("invalid tool name")]
    InvalidToolName,
    /// One call's arguments outgrew their limit.
    #[error("arguments too large")]
    ArgumentsTooLarge,
    /// A token count overflowed or moved backwards.
    #[error("invalid usage")]
    InvalidUsage,
    /// The stop reason is not one this route can settle.
    #[error("invalid finish reason")]
    InvalidFinishReason,
    /// The stop reason and the tool calls contradict each other.
    #[error("inconsistent finish reason")]
    InconsistentFinishReason,
    /// A tool call was required and the model made none.
    #[error("required tool missing")]
    RequiredToolMissing,
    /// The stream ended before `message_stop`.
    #[error("anthropic messages stream ended before completion")]
    IncompleteStream,
    /// The reducer was used after it failed or finished.
    #[error("stream closed")]
    StreamClosed,
    /// Cancellation was observed.
    #[error("cancelled")]
    Cancelled,
    /// The provider reported a failure inside the stream.
    #[error("{detail}")]
    Provider {
        /// How the failure is classified.
        kind: StreamFailureKind,
        /// The provider's own words.
        detail: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Start,
    Open,
    Stopped,
    Done,
    Closed,
}

#[derive(Debug)]
enum Block {
    Text(String),
    Thinking {
        text: String,
        signature: String,
    },
    Redacted(String),
    ToolUse {
        id: String,
        name: String,
        arguments: String,
    },
    /// Where another model took over after the requested one declined, as
    /// the API sent it.
    Fallback(Value),
    /// A tool the API ran itself, a tool search: nothing here runs it, but its
    /// call is sent back with the turn.
    ServerToolUse {
        id: String,
        name: String,
        input: String,
    },
    /// What a tool search found, as the API sent it.
    ToolSearchResult(Value),
    /// A block type this route does not know. Its deltas are skipped.
    Unknown,
}

#[derive(Debug)]
struct Slot {
    index: u64,
    block: Block,
    closed: bool,
}

/// Single-owner, request-local state machine for one Messages stream.
#[derive(Debug)]
pub struct AnthropicReducer {
    limits: Limits,
    choice: ToolChoice,
    slots: Vec<Slot>,
    phase: Phase,
    message_id: Option<String>,
    input_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
    stop_reason: Option<String>,
    refusal: Option<String>,
    events: usize,
    json_bytes: usize,
    content_bytes: usize,
    replay_bytes: usize,
}

type Reduce<T> = Result<T, AnthropicReducerError>;

impl AnthropicReducer {
    /// Opens a reducer for `request` with the given limits.
    #[must_use]
    pub fn new(request: &RequestData, limits: Limits) -> Self {
        Self {
            limits,
            choice: request.tool_choice.clone(),
            slots: Vec::new(),
            phase: Phase::Start,
            message_id: None,
            input_tokens: None,
            cache_write_tokens: None,
            cache_read_tokens: None,
            output_tokens: None,
            stop_reason: None,
            refusal: None,
            events: 0,
            json_bytes: 0,
            content_bytes: 0,
            replay_bytes: 0,
        }
    }

    /// The usage the stream has reported so far. A count that overflowed is
    /// not one anything could bill, so it reports nothing.
    #[must_use]
    pub(crate) fn reported_usage(&self) -> ProviderUsage {
        self.usage().unwrap_or_default()
    }

    /// Whether the stream has reached `message_stop`.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    /// Accepts one already-framed data payload.
    ///
    /// # Errors
    ///
    /// Returns [`AnthropicReducerError`] when the payload is malformed, a limit
    /// is exceeded, or the provider reports a failure.
    pub fn accept(&mut self, data: &str, cancelled: bool) -> Reduce<Vec<StreamEvent>> {
        let result = self.accept_inner(data, cancelled);
        if result.is_err() {
            self.phase = Phase::Closed;
        }
        result
    }

    fn accept_inner(&mut self, data: &str, cancelled: bool) -> Reduce<Vec<StreamEvent>> {
        if cancelled {
            return Err(AnthropicReducerError::Cancelled);
        }
        if matches!(self.phase, Phase::Closed) {
            return Err(AnthropicReducerError::StreamClosed);
        }
        if self.events == self.limits.events {
            return Err(AnthropicReducerError::TooManyEvents);
        }
        self.events += 1;
        self.json_bytes = self
            .json_bytes
            .checked_add(data.len())
            .filter(|total| *total <= self.limits.total_wire_bytes)
            .ok_or(AnthropicReducerError::StreamTooLarge)?;
        // Some gateways append the chat-completions sentinel. It is not JSON
        // and says nothing this protocol needs.
        if data.trim() == "[DONE]" {
            return Ok(Vec::new());
        }
        let event: Value = serde_json::from_str(data).map_err(|_| AnthropicReducerError::InvalidEvent)?;
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or(AnthropicReducerError::InvalidEvent)?;
        if kind == "error" {
            return Err(stream_failure(&event));
        }
        if matches!(self.phase, Phase::Done) {
            // Nothing after the terminal event changes the turn.
            return Ok(Vec::new());
        }
        match kind {
            "message_start" => self.message_start(&event).map(|()| Vec::new()),
            "content_block_start" => self.block_start(&event),
            "content_block_delta" => self.block_delta(&event),
            "content_block_stop" => self.block_stop(&event),
            "message_delta" => self.message_delta(&event).map(|()| Vec::new()),
            "message_stop" => {
                if !matches!(self.phase, Phase::Stopped) {
                    return Err(AnthropicReducerError::IncompleteStream);
                }
                self.phase = Phase::Done;
                Ok(Vec::new())
            }
            // `ping`, and anything added to the protocol later.
            _ => Ok(Vec::new()),
        }
    }

    fn message_start(&mut self, event: &Value) -> Reduce<()> {
        if !matches!(self.phase, Phase::Start) {
            return Err(AnthropicReducerError::InvalidEvent);
        }
        let message = event.get("message").ok_or(AnthropicReducerError::InvalidEvent)?;
        self.message_id = message.get("id").and_then(Value::as_str).map(str::to_owned);
        if let Some(usage) = message.get("usage") {
            self.merge_usage(usage)?;
        }
        self.phase = Phase::Open;
        Ok(())
    }

    /// Takes each count the event carries and leaves the others alone: a
    /// later event that omits a field must not zero what an earlier one said.
    fn merge_usage(&mut self, usage: &Value) -> Reduce<()> {
        fn merge(slot: &mut Option<u64>, usage: &Value, name: &str) -> Reduce<()> {
            match usage.get(name) {
                None | Some(Value::Null) => Ok(()),
                Some(value) => {
                    let count = value.as_u64().ok_or(AnthropicReducerError::InvalidUsage)?;
                    *slot = Some(count);
                    Ok(())
                }
            }
        }
        merge(&mut self.input_tokens, usage, "input_tokens")?;
        merge(&mut self.cache_write_tokens, usage, "cache_creation_input_tokens")?;
        merge(&mut self.cache_read_tokens, usage, "cache_read_input_tokens")?;
        merge(&mut self.output_tokens, usage, "output_tokens")
    }

    fn index(event: &Value) -> Reduce<u64> {
        event
            .get("index")
            .and_then(Value::as_u64)
            .ok_or(AnthropicReducerError::InvalidEvent)
    }

    fn slot(&mut self, index: u64) -> Reduce<&mut Slot> {
        self.slots
            .iter_mut()
            .find(|slot| slot.index == index && !slot.closed)
            .ok_or(AnthropicReducerError::InvalidEvent)
    }

    fn block_start(&mut self, event: &Value) -> Reduce<Vec<StreamEvent>> {
        if !matches!(self.phase, Phase::Open) {
            return Err(AnthropicReducerError::InvalidEvent);
        }
        let index = Self::index(event)?;
        if self.slots.iter().any(|slot| slot.index == index) {
            return Err(AnthropicReducerError::InvalidEvent);
        }
        let start = event.get("content_block").ok_or(AnthropicReducerError::InvalidEvent)?;
        let text = |name: &str| start.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
        let mut events = Vec::new();
        let block = match start.get("type").and_then(Value::as_str) {
            Some("text") => {
                let initial = text("text");
                self.grow_content(initial.len())?;
                if !initial.is_empty() {
                    events.push(StreamEvent::Content(initial.clone()));
                }
                Block::Text(initial)
            }
            Some("thinking") => {
                let initial = text("thinking");
                self.grow_replay(initial.len())?;
                if !initial.is_empty() {
                    events.push(StreamEvent::Reasoning(initial.clone()));
                }
                Block::Thinking {
                    text: initial,
                    signature: text("signature"),
                }
            }
            Some("redacted_thinking") => {
                let data = text("data");
                self.grow_replay(data.len())?;
                Block::Redacted(data)
            }
            Some("tool_use") => {
                let tools = self
                    .slots
                    .iter()
                    .filter(|slot| matches!(slot.block, Block::ToolUse { .. }))
                    .count();
                if tools == self.limits.tool_calls {
                    return Err(AnthropicReducerError::TooManyToolCalls);
                }
                let id = text("id");
                let name = text("name");
                if id.is_empty()
                    || id.len() > self.limits.identity_bytes
                    || self
                        .slots
                        .iter()
                        .any(|slot| matches!(&slot.block, Block::ToolUse { id: prior, .. } if *prior == id))
                {
                    return Err(AnthropicReducerError::InvalidToolCallId);
                }
                if name.is_empty() || name.len() > self.limits.identity_bytes {
                    return Err(AnthropicReducerError::InvalidToolName);
                }
                events.push(StreamEvent::ToolCallStarted {
                    id: ToolCallId::new(&id).map_err(|_| AnthropicReducerError::InvalidToolCallId)?,
                    name: ToolName::new(name.clone()).map_err(|_| AnthropicReducerError::InvalidToolName)?,
                });
                // The start event's own `input` is always empty when
                // streaming; the arguments arrive as deltas.
                Block::ToolUse {
                    id,
                    name,
                    arguments: String::new(),
                }
            }
            Some("fallback") => {
                // The model that declined leaves its thinking and calls behind.
                // The one taking over never saw them, nothing runs them, and the
                // API refuses them when they are sent back.
                for slot in &mut self.slots {
                    if matches!(
                        slot.block,
                        Block::Thinking { .. }
                            | Block::Redacted(_)
                            | Block::ToolUse { .. }
                            | Block::ServerToolUse { .. }
                            | Block::ToolSearchResult(_)
                    ) {
                        slot.block = Block::Unknown;
                    }
                }
                self.grow_replay(start.to_string().len())?;
                Block::Fallback(start.clone())
            }
            Some("server_tool_use") => {
                let id = text("id");
                let name = text("name");
                if id.is_empty() || id.len() > self.limits.identity_bytes {
                    return Err(AnthropicReducerError::InvalidToolCallId);
                }
                if name.is_empty() || name.len() > self.limits.identity_bytes {
                    return Err(AnthropicReducerError::InvalidToolName);
                }
                self.grow_replay(id.len() + name.len())?;
                // As for a local call, the input arrives as deltas.
                Block::ServerToolUse {
                    id,
                    name,
                    input: String::new(),
                }
            }
            Some("tool_search_tool_result") => {
                self.grow_replay(start.to_string().len())?;
                Block::ToolSearchResult(start.clone())
            }
            _ => Block::Unknown,
        };
        self.slots.push(Slot {
            index,
            block,
            closed: false,
        });
        Ok(events)
    }

    fn block_delta(&mut self, event: &Value) -> Reduce<Vec<StreamEvent>> {
        if !matches!(self.phase, Phase::Open) {
            return Err(AnthropicReducerError::InvalidEvent);
        }
        let index = Self::index(event)?;
        let delta = event.get("delta").ok_or(AnthropicReducerError::InvalidEvent)?;
        let piece = |name: &str| {
            delta
                .get(name)
                .and_then(Value::as_str)
                .ok_or(AnthropicReducerError::InvalidEvent)
        };
        let kind = delta.get("type").and_then(Value::as_str);
        match kind {
            Some("text_delta") => {
                let chunk = piece("text")?;
                self.grow_content(chunk.len())?;
                let Block::Text(text) = &mut self.slot(index)?.block else {
                    return Err(AnthropicReducerError::InvalidEvent);
                };
                text.push_str(chunk);
                Ok(non_empty(chunk, StreamEvent::Content))
            }
            Some("thinking_delta") => {
                let chunk = piece("thinking")?;
                self.grow_replay(chunk.len())?;
                let Block::Thinking { text, .. } = &mut self.slot(index)?.block else {
                    return Err(AnthropicReducerError::InvalidEvent);
                };
                text.push_str(chunk);
                Ok(non_empty(chunk, StreamEvent::Reasoning))
            }
            Some("signature_delta") => {
                let chunk = piece("signature")?;
                self.grow_replay(chunk.len())?;
                let Block::Thinking { signature, .. } = &mut self.slot(index)?.block else {
                    return Err(AnthropicReducerError::InvalidEvent);
                };
                signature.push_str(chunk);
                Ok(Vec::new())
            }
            Some("input_json_delta") => {
                let chunk = piece("partial_json")?;
                let limit = self.limits.arguments_bytes;
                if matches!(self.slot(index)?.block, Block::ServerToolUse { .. }) {
                    self.grow_replay(chunk.len())?;
                    let Block::ServerToolUse { input, .. } = &mut self.slot(index)?.block else {
                        return Err(AnthropicReducerError::InvalidEvent);
                    };
                    input.push_str(chunk);
                    return Ok(Vec::new());
                }
                let Block::ToolUse { id, arguments, .. } = &mut self.slot(index)?.block else {
                    return Err(AnthropicReducerError::InvalidEvent);
                };
                if arguments.len() + chunk.len() > limit {
                    return Err(AnthropicReducerError::ArgumentsTooLarge);
                }
                arguments.push_str(chunk);
                if chunk.is_empty() {
                    return Ok(Vec::new());
                }
                Ok(vec![StreamEvent::ToolArguments {
                    id: ToolCallId::new(id.as_str()).map_err(|_| AnthropicReducerError::InvalidToolCallId)?,
                    chunk: chunk.to_owned(),
                }])
            }
            // A delta type added later, or one for a block this route skips.
            _ => Ok(Vec::new()),
        }
    }

    fn block_stop(&mut self, event: &Value) -> Reduce<Vec<StreamEvent>> {
        if !matches!(self.phase, Phase::Open) {
            return Err(AnthropicReducerError::InvalidEvent);
        }
        let slot = self.slot(Self::index(event)?)?;
        slot.closed = true;
        if let Block::ToolUse { id, arguments, .. } = &mut slot.block
            && arguments.is_empty()
        {
            // A call with no arguments streams no deltas at all.
            arguments.push_str("{}");
            return Ok(vec![StreamEvent::ToolArguments {
                id: ToolCallId::new(id.as_str()).map_err(|_| AnthropicReducerError::InvalidToolCallId)?,
                chunk: "{}".to_owned(),
            }]);
        }
        Ok(Vec::new())
    }

    fn message_delta(&mut self, event: &Value) -> Reduce<()> {
        if !matches!(self.phase, Phase::Open | Phase::Stopped) {
            return Err(AnthropicReducerError::InvalidEvent);
        }
        if let Some(usage) = event.get("usage") {
            self.merge_usage(usage)?;
        }
        let Some(delta) = event.get("delta") else {
            return Ok(());
        };
        if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
            self.stop_reason = Some(reason.to_owned());
            self.phase = Phase::Stopped;
        }
        if let Some(details) = delta.get("stop_details").filter(|value| value.is_object()) {
            let category = details.get("category").and_then(Value::as_str).unwrap_or("unspecified");
            let explanation = details
                .get("explanation")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty());
            self.refusal = Some(match explanation {
                Some(explanation) => format!("{category}: {explanation}"),
                None => category.to_owned(),
            });
        }
        Ok(())
    }

    fn grow_content(&mut self, bytes: usize) -> Reduce<()> {
        self.content_bytes = self
            .content_bytes
            .checked_add(bytes)
            .filter(|total| *total <= self.limits.content_bytes)
            .ok_or(AnthropicReducerError::ContentTooLarge)?;
        Ok(())
    }

    fn grow_replay(&mut self, bytes: usize) -> Reduce<()> {
        self.replay_bytes = self
            .replay_bytes
            .checked_add(bytes)
            .filter(|total| *total <= self.limits.reasoning_bytes)
            .ok_or(AnthropicReducerError::ReplayTooLarge)?;
        Ok(())
    }

    /// Settles the turn after `message_stop`.
    ///
    /// # Errors
    ///
    /// Returns [`AnthropicReducerError`] when the stream is incomplete or its
    /// stop reason and content contradict each other.
    pub fn finish(&mut self, cancelled: bool) -> Reduce<ProviderCompletion> {
        if cancelled {
            self.phase = Phase::Closed;
            return Err(AnthropicReducerError::Cancelled);
        }
        let ready = matches!(self.phase, Phase::Done);
        let closed = matches!(self.phase, Phase::Closed);
        self.phase = Phase::Closed;
        if closed {
            return Err(AnthropicReducerError::StreamClosed);
        }
        if !ready {
            return Err(AnthropicReducerError::IncompleteStream);
        }
        let reason = self.stop_reason.take().ok_or(AnthropicReducerError::IncompleteStream)?;
        let usage = self.usage()?;
        let generation_id = self.message_id.take().and_then(|id| GenerationId::parse(&id).ok());
        let slots = std::mem::take(&mut self.slots);

        let mut content = String::new();
        let mut calls = Vec::new();
        let mut ids = Vec::new();
        let mut saved = Vec::new();
        for slot in slots {
            match slot.block {
                Block::Fallback(block) => saved.push(block),
                Block::Text(text) => {
                    if !text.is_empty() {
                        content.push_str(&text);
                        saved.push(to_value(&TextPart {
                            kind: "text",
                            text: &text,
                        }));
                    }
                }
                // A block is saved only once its signature has arrived: an
                // unsigned block is refused when it is sent back.
                Block::Thinking { text, signature } => {
                    if slot.closed && !signature.is_empty() {
                        saved.push(to_value(&ThinkingBlock {
                            kind: "thinking",
                            thinking: &text,
                            signature: &signature,
                        }));
                    }
                }
                Block::Redacted(data) => {
                    if slot.closed && !data.is_empty() {
                        saved.push(to_value(&RedactedThinkingBlock {
                            kind: "redacted_thinking",
                            data: &data,
                        }));
                    }
                }
                Block::ToolUse { id, name, arguments } => {
                    saved.push(to_value(&ToolUseReference {
                        kind: "tool_use",
                        id: &id,
                    }));
                    calls.push(ToolCall::local(
                        ToolCallId::new(&id).map_err(|_| AnthropicReducerError::InvalidToolCallId)?,
                        ToolName::new(name).map_err(|_| AnthropicReducerError::InvalidToolName)?,
                        arguments,
                    ));
                    ids.push(id);
                }
                // Saved only once whole: the API refuses a search call
                // without its result, and half an input is not one.
                Block::ServerToolUse { id, name, input } => {
                    if slot.closed {
                        let input = if input.is_empty() {
                            Value::Object(serde_json::Map::new())
                        } else {
                            serde_json::from_str(&input).map_err(|_| AnthropicReducerError::InvalidEvent)?
                        };
                        saved.push(to_value(&ServerToolUseBlock {
                            kind: "server_tool_use",
                            id: &id,
                            name: &name,
                            input,
                        }));
                    }
                }
                Block::ToolSearchResult(block) => {
                    if slot.closed {
                        saved.push(block);
                    }
                }
                Block::Unknown => {}
            }
        }
        let content = (!content.is_empty()).then_some(content);

        let finish_reason = match reason.as_str() {
            "end_turn" | "stop_sequence" => FinishReason::Stop,
            "tool_use" => FinishReason::ToolCalls,
            "max_tokens" => FinishReason::Length,
            "refusal" => {
                // A refusal is the provider's answer, not a broken stream:
                // settle it as one, with the reason for the person to read.
                let category = self.refusal.take().unwrap_or_else(|| "unspecified".to_owned());
                return Ok(declined_turn(content, generation_id, usage, &category));
            }
            "model_context_window_exceeded" => {
                return Err(AnthropicReducerError::Provider {
                    kind: StreamFailureKind::InvalidRequest,
                    detail: "the response exceeded the context window".to_owned(),
                });
            }
            // `pause_turn` belongs to server tools, which this route never
            // sends, and anything else is unknown.
            _ => return Err(AnthropicReducerError::InvalidFinishReason),
        };
        if finish_reason != FinishReason::Length {
            if (finish_reason == FinishReason::ToolCalls) == calls.is_empty() {
                return Err(AnthropicReducerError::InconsistentFinishReason);
            }
            // A required call is asked for with `auto`, so it is enforced here.
            // A named tool is only satisfied by a call to that tool.
            let satisfied = match &self.choice {
                ToolChoice::Required => !calls.is_empty(),
                ToolChoice::Named(name) => calls.iter().any(|call| call.name == *name),
                ToolChoice::Auto | ToolChoice::None => true,
            };
            if !satisfied {
                return Err(AnthropicReducerError::RequiredToolMissing);
            }
        }
        Ok(ProviderCompletion {
            content,
            tool_calls: calls,
            generation_id,
            usage,
            provider_state_json: Some(write_replay(saved, &ids)),
            finish_reason: Some(finish_reason),
            ..ProviderCompletion::default()
        })
    }

    /// The wire counts cached tokens apart from `input_tokens`; the runtime's
    /// input count is the whole prompt, cached or not.
    fn usage(&self) -> Reduce<ProviderUsage> {
        let input_tokens = match self.input_tokens {
            None => None,
            Some(fresh) => Some(
                fresh
                    .checked_add(self.cache_write_tokens.unwrap_or(0))
                    .and_then(|sum| sum.checked_add(self.cache_read_tokens.unwrap_or(0)))
                    .ok_or(AnthropicReducerError::InvalidUsage)?,
            ),
        };
        Ok(ProviderUsage {
            input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            reasoning_tokens: None,
            charged_micros: None,
        })
    }
}

fn non_empty(chunk: &str, event: fn(String) -> StreamEvent) -> Vec<StreamEvent> {
    if chunk.is_empty() {
        Vec::new()
    } else {
        vec![event(chunk.to_owned())]
    }
}

/// Classifies an `error` event, which arrives on a stream whose HTTP status
/// was already 200.
fn stream_failure(event: &Value) -> AnthropicReducerError {
    let error = event.get("error");
    let field = |name: &str| {
        error
            .and_then(|error| error.get(name))
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    // A spend cap is a `rate_limit_error` told apart only by its detail code.
    let quota = event.as_object().is_some_and(names_quota_exhaustion);
    AnthropicReducerError::Provider {
        kind: if quota {
            StreamFailureKind::QuotaExhausted
        } else {
            failure_kind_for_error_type(field("type"))
        },
        detail: match field("message") {
            "" => "the provider reported an error".to_owned(),
            message => message.to_owned(),
        },
    }
}

/// Maps the API's error `type` to the failure kind a stream reports.
#[must_use]
pub(crate) fn failure_kind_for_error_type(kind: &str) -> StreamFailureKind {
    match kind {
        "invalid_request_error" | "not_found_error" => StreamFailureKind::InvalidRequest,
        "authentication_error" => StreamFailureKind::Unauthorized,
        "permission_error" | "billing_error" => StreamFailureKind::Forbidden,
        "request_too_large" => StreamFailureKind::RequestTooLarge,
        "rate_limit_error" => StreamFailureKind::RateLimited,
        "overloaded_error" => StreamFailureKind::Unavailable,
        "timeout_error" => StreamFailureKind::GatewayTimeout,
        "api_error" => StreamFailureKind::ServerError,
        _ => StreamFailureKind::ProviderError,
    }
}
