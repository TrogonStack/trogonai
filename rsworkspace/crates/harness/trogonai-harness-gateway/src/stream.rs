//! Reading the gateway's server-sent event stream into turn events.
//!
//! The decoder is a push machine rather than a reader loop: bytes go in, events
//! come out, and nothing here knows where the bytes came from. That keeps the
//! whole protocol testable without a socket, and lets the same decoder serve the
//! native transport and a wasm one.

use crate::replay::{ReplayBuilder, TextBoundary};
use crate::stream_trace::{StreamDiagnostics, StreamStateAnomaly};
use serde_json::{Map, Value};
use trogonai_harness_contracts::gateway::ProviderReplayError;
use trogonai_harness_contracts::provider::{ProviderError, StreamEvent, names_quota_exhaustion};
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_text::serialized_equal;
use trogonai_harness_types::chat::{ArgumentIntegrity, ProviderReplay};
use trogonai_harness_types::completion::{ProviderFailureCause, ProviderResultFault, ToolIdentityFault};
use trogonai_harness_types::{
    Billing, Credential, FinishReason, GatewayTimestamp, GenerationId, ModelId, ProviderCompletion, ProviderUsage,
    ServedProvider, ToolCall, ToolCallId, ToolName,
};

mod constants;
use constants::{MAX_CANONICAL_SLUG_BYTES, MAX_RESOLVED_MODEL_BYTES};
pub use constants::{MAX_EVENT_LINE_BYTES, MAX_PROVIDER_FAILURE_DETAIL_BYTES};

/// What one framed SSE line turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Frame {
    /// A `data:` payload, still to be parsed as JSON.
    Data(String),
    /// The end-of-stream sentinel.
    Done,
}

/// Splits a byte stream into SSE lines and classifies each one.
#[derive(Debug)]
struct FrameReader {
    pending: Vec<u8>,
    max_line_bytes: usize,
}

impl FrameReader {
    const fn new(max_line_bytes: usize) -> Self {
        Self {
            pending: Vec::new(),
            max_line_bytes,
        }
    }

    fn push(&mut self, bytes: &[u8], out: &mut Vec<Frame>) -> Result<(), ProviderError> {
        for &byte in bytes {
            if byte == b'\n' {
                let line = std::mem::take(&mut self.pending);
                if let Some(frame) = Self::classify(&line) {
                    out.push(frame);
                }
                continue;
            }
            if self.pending.len() == self.max_line_bytes {
                return Err(ProviderError::Malformed(format!(
                    "a single stream event exceeded {} bytes",
                    self.max_line_bytes
                )));
            }
            self.pending.push(byte);
        }
        Ok(())
    }

    /// Classifies whatever was buffered when the body ended without a newline.
    fn flush(&mut self, out: &mut Vec<Frame>) {
        let line = std::mem::take(&mut self.pending);
        if line.is_empty() {
            return;
        }
        if let Some(frame) = Self::classify(&line) {
            out.push(frame);
        }
    }

    fn classify(line: &[u8]) -> Option<Frame> {
        let text = String::from_utf8_lossy(line);
        let trimmed = text.trim_end_matches('\r');
        if trimmed.is_empty() || trimmed.starts_with(':') {
            return None;
        }
        if trimmed == "DONE" {
            return Some(Frame::Done);
        }
        let payload = trimmed.strip_prefix("data: ")?;
        if payload == "[DONE]" {
            return Some(Frame::Done);
        }
        Some(Frame::Data(payload.to_owned()))
    }
}

/// How far a streamed tool input has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamedState {
    /// Arguments are still arriving.
    Open,
    /// A `tool-input-end` closed it.
    Ended,
    /// A `tool-call` consumed it.
    Finalized,
}

/// Arguments accumulated for one call while they stream in.
#[derive(Debug)]
struct StreamedToolInput {
    id: String,
    name: String,
    arguments: String,
    state: StreamedState,
}

/// How far a provider-executed call's result has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderResultState {
    /// No `tool-result` has named this call.
    None,
    /// A result arrived, but the provider said it is not the last one.
    Preliminary,
    /// The result the provider stands behind.
    Final,
}

/// A tool call assembled from the stream, before it is handed out.
///
/// A call is not a [`ToolCall`] until the stream settles, because whether the
/// provider ran it is only fully known once the results have had their chance
/// to arrive. `Provenance` carries the result with the provenance, so the two
/// cannot be decided at different times.
#[derive(Debug)]
struct PendingToolCall {
    id: ToolCallId,
    name: ToolName,
    arguments: String,
    provisional_id: Option<ToolCallId>,
    provider_executed: bool,
    result: Option<String>,
    result_state: ProviderResultState,
}

impl PendingToolCall {
    /// Whether the provider ran this call and stood behind an answer.
    fn provider_answered(&self) -> Option<&str> {
        if !self.provider_executed || self.result_state != ProviderResultState::Final {
            return None;
        }
        self.result.as_deref()
    }

    fn materialize(&self) -> ToolCall {
        let call = match self.provider_answered() {
            Some(result) => ToolCall::provider_executed(
                self.id.clone(),
                self.name.clone(),
                self.arguments.clone(),
                result.to_owned(),
            ),
            None => ToolCall::local(self.id.clone(), self.name.clone(), self.arguments.clone()),
        };
        match &self.provisional_id {
            Some(provisional_id) => call.announced_as(provisional_id.clone()),
            None => call,
        }
    }
}

/// Reads gateway stream bytes into [`StreamEvent`]s.
#[derive(Debug)]
pub struct StreamDecoder {
    frames: FrameReader,
    content: String,
    content_ceiling: Option<usize>,
    generation_id: Option<GenerationId>,
    generation_metadata_invalid: bool,
    provider_failure_cause: Option<ProviderFailureCause>,
    provider_failure_detail: Option<String>,
    diagnostic_credential: Option<Credential>,
    replay: ReplayBuilder,
    messages: MessageBoundary,
    provider_result_fault: Option<ProviderResultFault>,
    finish_reason: Option<FinishReason>,
    streamed: Vec<StreamedToolInput>,
    tool_calls: Vec<PendingToolCall>,
    expected_provider_tool: Option<ToolName>,
    usage: ProviderUsage,
    billing: Option<Billing>,
    served_provider: Option<ServedProvider>,
    served_service_tier: Option<trogonai_harness_types::service_tier::ServedServiceTier>,
    response_timestamp: Option<GatewayTimestamp>,
    response_timestamp_disputed: bool,
    resolved_model: Option<String>,
    settled: bool,
    diagnostics: StreamDiagnostics,
}

impl Default for StreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamDecoder {
    /// Builds a decoder with the default event-size cap.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_event_line_bytes(MAX_EVENT_LINE_BYTES)
    }

    /// Builds a decoder that refuses events longer than `max_line_bytes`.
    #[must_use]
    pub fn with_max_event_line_bytes(max_line_bytes: usize) -> Self {
        Self {
            served_service_tier: None,
            frames: FrameReader::new(max_line_bytes),
            content: String::new(),
            content_ceiling: None,
            generation_id: None,
            generation_metadata_invalid: false,
            provider_failure_cause: None,
            provider_failure_detail: None,
            diagnostic_credential: None,
            replay: ReplayBuilder::new(),
            messages: MessageBoundary::default(),
            provider_result_fault: None,
            finish_reason: None,
            streamed: Vec::new(),
            tool_calls: Vec::new(),
            expected_provider_tool: None,
            usage: ProviderUsage::default(),
            billing: None,
            served_provider: None,
            response_timestamp: None,
            response_timestamp_disputed: false,
            resolved_model: None,
            settled: false,
            diagnostics: StreamDiagnostics::new(),
        }
    }

    pub(crate) fn redacting_diagnostics(mut self, credential: Credential) -> Self {
        self.diagnostic_credential = Some(credential);
        self
    }

    /// Writes down what the stream did as it is read.
    ///
    /// A decoder built without this one records nothing, which is what a caller
    /// that is not tracing wants and what every test but the ones about tracing
    /// wants too.
    #[must_use]
    pub fn observed_by(mut self, diagnostics: StreamDiagnostics) -> Self {
        self.diagnostics = diagnostics;
        self
    }

    /// Names the provider-side tool this request advertised.
    ///
    /// A gateway that runs a tool itself does not always say so on the call it
    /// sends back. When it does not, the only thing that can tell a
    /// provider-side call apart from one the runtime must run is the name the runtime asked the
    /// gateway to run on its own, which is why it comes from the request.
    #[must_use]
    pub fn expecting_provider_tool(mut self, tool: ToolName) -> Self {
        self.expected_provider_tool = Some(tool);
        self
    }

    /// Keeps at most `bytes` of what the turn said.
    ///
    /// A decoder built without this one keeps everything, which is what the
    /// reference does whenever the ceiling is left unset. The events still carry
    /// every delta whole: the ceiling bounds what is remembered, not what is
    /// handed on.
    #[must_use]
    pub const fn capturing_at_most(mut self, bytes: usize) -> Self {
        self.content_ceiling = Some(bytes);
        self
    }

    /// Keeps as much of `delta` as the ceiling still leaves room for.
    fn capture(&mut self, delta: &str) {
        let Some(ceiling) = self.content_ceiling else {
            self.content.push_str(delta);
            return;
        };
        let room = ceiling.saturating_sub(self.content.len());
        if room >= delta.len() {
            self.content.push_str(delta);
            return;
        }
        self.content
            .push_str(trogonai_harness_text::boundary::prefix_by_bytes(delta, room));
    }

    /// Whether the turn has already ended.
    ///
    /// A settled decoder still accepts bytes so a caller can drain the socket,
    /// but produces no further events.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        self.settled
    }

    /// Feeds the next bytes of the response body.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<StreamEvent>, ProviderError> {
        let mut frames = Vec::new();
        self.frames.push(bytes, &mut frames)?;
        self.drain(frames)
    }

    /// Reports the body ended, settling the turn if nothing else already did.
    pub fn end(&mut self) -> Result<Vec<StreamEvent>, ProviderError> {
        let mut frames = Vec::new();
        self.frames.flush(&mut frames);
        let mut events = self.drain(frames)?;
        if !self.settled {
            self.diagnostics
                .sse_termination("eof_without_finish", self.finish_reason);
            self.settled = true;
            events.push(StreamEvent::Finished(Box::new(self.completion()?)));
        }
        Ok(events)
    }

    fn drain(&mut self, frames: Vec<Frame>) -> Result<Vec<StreamEvent>, ProviderError> {
        let mut events = Vec::new();
        for frame in frames {
            if self.settled {
                break;
            }
            match frame {
                Frame::Done => {
                    self.diagnostics
                        .sse_termination("done_without_finish", self.finish_reason);
                    self.settled = true;
                    events.push(StreamEvent::Finished(Box::new(self.completion()?)));
                }
                Frame::Data(payload) => self.event(&payload, &mut events)?,
            }
        }
        Ok(events)
    }

    fn event(&mut self, payload: &str, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError> {
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            self.diagnostics.malformed_event(payload.len());
            return Ok(());
        };
        self.diagnostics.parsed_event(&event, payload.len());
        let Value::Object(root) = event else {
            return Ok(());
        };
        self.capture_generation_metadata(&root);

        let boundary = self.messages.observe(&root);
        if boundary == TextBoundary::Separated {
            self.capture(ProviderReplay::MESSAGE_SEPARATOR);
            out.push(StreamEvent::Content(ProviderReplay::MESSAGE_SEPARATOR.to_owned()));
        }
        if self.content_ceiling.is_none() {
            self.replay
                .observe(&root, self.content.len(), boundary)
                .map_err(replay_error)?;
        }

        let Some(event_type) = root.get("type").and_then(Value::as_str) else {
            return Ok(());
        };
        match event_type {
            "text-delta" => {
                if let Some(delta) = non_empty(root.get("delta")) {
                    self.capture(delta);
                    out.push(StreamEvent::Content(delta.to_owned()));
                }
            }
            "error" => {
                self.capture_classified_failure(&root);
            }
            "response-metadata" => self.response_metadata(&root),
            "tool-input-start" => self.tool_input_start(&root, out),
            "tool-input-delta" => self.tool_input_delta(&root, out),
            "tool-input-end" => self.tool_input_end(&root),
            "tool-call" => self.tool_call(&root),
            "tool-result" => self.tool_result(&root),
            "finish" => {
                let reason = parse_finish_reason(&root).inspect_err(|_| {
                    self.diagnostics.sse_termination("invalid_finish", None);
                })?;
                if reason == FinishReason::ProviderError {
                    self.capture_classified_failure(&root);
                } else {
                    self.provider_failure_cause = (reason != FinishReason::ContentFilter
                        && (self.provider_failure_cause == Some(ProviderFailureCause::GatewayStreamTimeout)
                            || names_gateway_stream_timeout(&root)))
                    .then_some(ProviderFailureCause::GatewayStreamTimeout);
                }
                self.usage = parse_usage(&root);
                self.billing = self.parse_billing(&root);
                self.served_provider = served_provider(&root);
                self.served_service_tier = served_service_tier(&root);
                self.finish_reason = Some(reason);
                self.diagnostics.sse_termination("valid_finish", Some(reason));
                self.settled = true;
                out.push(StreamEvent::Finished(Box::new(self.completion()?)));
            }
            // `isReasoningSseEvent` matches the whole family by prefix rather
            // than naming the one member that carries text, so a provider that
            // adds another reasoning event does not have its reasoning read as
            // an unknown event and dropped.
            other if other.starts_with("reasoning-") => {
                if let Some(delta) = non_empty(root.get("delta")) {
                    out.push(StreamEvent::Reasoning(delta.to_owned()));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn tool_input_start(&mut self, root: &Map<String, Value>, out: &mut Vec<StreamEvent>) {
        let Some(id) = non_empty(root.get("id")) else {
            self.diagnostics.stream_state_anomaly(StreamStateAnomaly::InvalidStart);
            return;
        };
        let name = root.get("toolName").and_then(Value::as_str).unwrap_or_default();
        if let Some(started) = self.streamed.iter().find(|record| record.id == id) {
            if started.state != StreamedState::Open {
                self.diagnostics.stream_state_anomaly(StreamStateAnomaly::LateStart);
            } else if started.name != name {
                self.diagnostics
                    .stream_state_anomaly(StreamStateAnomaly::ConflictingStart);
            }
            return;
        }
        self.streamed.push(StreamedToolInput {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: String::new(),
            state: StreamedState::Open,
        });
        if let (Ok(id), Ok(name)) = (ToolCallId::new(id), ToolName::new(name)) {
            out.push(StreamEvent::ToolCallStarted { id, name });
        }
    }

    fn tool_input_delta(&mut self, root: &Map<String, Value>, out: &mut Vec<StreamEvent>) {
        let anomaly = StreamStateAnomaly::UnmatchedOrLateDelta;
        let Some(id) = non_empty(root.get("id")) else {
            self.diagnostics.stream_state_anomaly(anomaly);
            return;
        };
        let Some(open) = self.open_streamed_input(id) else {
            self.diagnostics.stream_state_anomaly(anomaly);
            return;
        };
        let Some(delta) = root.get("delta").and_then(Value::as_str) else {
            return;
        };
        self.streamed[open].arguments.push_str(delta);
        if let Ok(id) = ToolCallId::new(id) {
            out.push(StreamEvent::ToolArguments {
                id,
                chunk: delta.to_owned(),
            });
        }
    }

    fn tool_input_end(&mut self, root: &Map<String, Value>) {
        let anomaly = StreamStateAnomaly::UnmatchedOrDuplicateEnd;
        let Some(id) = non_empty(root.get("id")) else {
            self.diagnostics.stream_state_anomaly(anomaly);
            return;
        };
        let Some(open) = self.open_streamed_input(id) else {
            self.diagnostics.stream_state_anomaly(anomaly);
            return;
        };
        self.streamed[open].state = StreamedState::Ended;
    }

    /// Where the still-open record for one streamed input is.
    fn open_streamed_input(&self, id: &str) -> Option<usize> {
        self.streamed
            .iter()
            .position(|record| record.id == id && record.state == StreamedState::Open)
    }

    fn tool_call(&mut self, root: &Map<String, Value>) {
        let id = match final_identity(root.get("toolCallId")) {
            Ok(id) => id.to_owned(),
            Err(fault) => {
                self.record_fault(ProviderResultFault::Identity(fault));
                return;
            }
        };
        // A repeated id means the two calls cannot be told apart, so neither one
        // may claim a streamed input by any route but its own id.
        let duplicate_id = self.tool_calls.iter().any(|call| call.id.as_str() == id);
        let mut index = self.streamed.iter().position(|record| record.id == id);

        let final_name = root.get("toolName");
        let name = self.call_name(final_name, index);
        let name_compatible = self.name_compatible(final_name, index);

        let (mut arguments, input_state) = match root.get("input") {
            Some(input) => {
                let arguments = final_input(input);
                let state = if ArgumentIntegrity::classify(&arguments) == ArgumentIntegrity::MalformedJson {
                    FinalInputState::Malformed
                } else {
                    FinalInputState::Valid
                };
                (arguments, state)
            }
            None => (String::new(), FinalInputState::Absent),
        };

        // The provider may close a call under an id it never opened it under.
        // Arguments that parse to the same document under the same tool name
        // identify the record it meant, and nothing else does.
        if index.is_none() && input_state == FinalInputState::Valid && name_compatible && !duplicate_id {
            index = find_equivalent_ended_streamed_tool_input(&self.streamed, &name, &arguments);
        }

        if input_state == FinalInputState::Absent && name_compatible && !duplicate_id {
            match index.map(|index| (index, self.streamed[index].state)) {
                Some((index, StreamedState::Ended)) => {
                    arguments = self.streamed[index].arguments.clone();
                }
                Some((_, StreamedState::Open)) => {
                    self.record_fault(ProviderResultFault::IncompleteStreamedInput);
                }
                // A call closing over a record another call already took, and a
                // call closing over no record at all, both leave the arguments
                // unaccounted for. There is nothing to run.
                Some((_, StreamedState::Finalized)) | None => {
                    self.record_fault(ProviderResultFault::InvalidToolInput);
                }
            }
        }

        let provisional_id = index
            .map(|index| self.streamed[index].id.as_str())
            .filter(|announced| *announced != id)
            .and_then(|announced| ToolCallId::new(announced).ok());

        let provider_executed = self.provider_executed(root, &name, name_compatible);

        let (Ok(id), Ok(name)) = (ToolCallId::new(id), ToolName::new(name)) else {
            self.record_fault(ProviderResultFault::Identity(ToolIdentityFault::Empty));
            return;
        };
        self.tool_calls.push(PendingToolCall {
            id,
            name,
            arguments,
            provisional_id,
            provider_executed,
            result: None,
            result_state: ProviderResultState::None,
        });
        if let Some(index) = index {
            self.streamed[index].state = StreamedState::Finalized;
        }
    }

    /// Whether the gateway ran this call rather than asking the runtime to.
    ///
    /// The flag on the event decides it when there is one. A flag that is not a
    /// boolean is a fault rather than a falsehood: reading it as "trogonai-agent runs this"
    /// would dispatch a call locally on the strength of a field the runtime could not
    /// read.
    fn provider_executed(&mut self, root: &Map<String, Value>, name: &str, name_compatible: bool) -> bool {
        match root.get("providerExecuted") {
            Some(Value::Bool(flag)) => *flag,
            Some(_) => {
                self.record_fault(ProviderResultFault::MalformedProviderExecuted);
                false
            }
            None => {
                name_compatible
                    && self
                        .expected_provider_tool
                        .as_ref()
                        .is_some_and(|expected| expected.as_str() == name)
            }
        }
    }

    /// Files the result of a call the gateway ran itself.
    fn tool_result(&mut self, root: &Map<String, Value>) {
        let id = match final_identity(root.get("toolCallId")) {
            Ok(id) => id,
            Err(fault) => {
                self.record_fault(ProviderResultFault::Identity(fault));
                return;
            }
        };
        let mut matches = self
            .tool_calls
            .iter()
            .enumerate()
            .filter(|(_, call)| call.id.as_str() == id);
        let (Some((index, _)), None) = (matches.next(), matches.next()) else {
            // A result nobody claims and a result two calls claim are the same
            // problem: the runtime cannot say which call the provider answered.
            let unmatched = !self.tool_calls.iter().any(|call| call.id.as_str() == id);
            self.record_fault(if unmatched {
                ProviderResultFault::Unmatched
            } else {
                ProviderResultFault::Ambiguous
            });
            return;
        };

        if !self.tool_calls[index].provider_executed {
            self.record_fault(ProviderResultFault::ProvenanceContradiction);
            return;
        }
        if self.tool_calls[index].result_state == ProviderResultState::Final {
            self.record_fault(ProviderResultFault::DuplicateResult);
            return;
        }
        let preliminary = match root.get("preliminary") {
            Some(Value::Bool(flag)) => *flag,
            Some(_) => {
                self.record_fault(ProviderResultFault::MalformedPreliminary);
                return;
            }
            None => false,
        };
        let Some(result) = root.get("result").filter(|result| !result.is_null()) else {
            self.record_fault(ProviderResultFault::MissingResult);
            return;
        };

        let call = &mut self.tool_calls[index];
        call.result = Some(result.to_string());
        call.result_state = if preliminary {
            ProviderResultState::Preliminary
        } else {
            ProviderResultState::Final
        };
    }

    /// The tool this call names, falling back to the streamed record only when
    /// the event said nothing at all about the name.
    fn call_name(&self, final_name: Option<&Value>, index: Option<usize>) -> String {
        match final_name {
            Some(value) => value.as_str().unwrap_or_default().to_owned(),
            None => index.map(|index| self.streamed[index].name.clone()).unwrap_or_default(),
        }
    }

    /// Whether the name this call closes under is the name it was opened under.
    fn name_compatible(&mut self, final_name: Option<&Value>, index: Option<usize>) -> bool {
        let (Some(value), Some(index)) = (final_name, index) else {
            return true;
        };
        if value.as_str() == Some(self.streamed[index].name.as_str()) {
            return true;
        }
        self.record_fault(ProviderResultFault::ConflictingToolName);
        false
    }

    /// The fault the settled turn carries.
    ///
    /// A call the gateway said it ran, whose result never arrived or only ever arrived as a
    /// draft, is missing its result.
    fn settled_provider_result_fault(&self) -> Option<ProviderResultFault> {
        if let Some(fault) = self.provider_result_fault {
            return Some(fault);
        }
        self.tool_calls
            .iter()
            .any(|call| call.provider_executed && call.provider_answered().is_none())
            .then_some(ProviderResultFault::MissingResult)
    }

    fn record_fault(&mut self, fault: ProviderResultFault) {
        if self.provider_result_fault.is_none() {
            self.provider_result_fault = Some(fault);
        }
    }

    /// Reads what a `response-metadata` event says about the whole response.
    ///
    /// A stream may repeat the event, and repeating it is only useful if it
    /// says the same thing twice. A second answer that disagrees with the first
    /// leaves the runtime with no answer rather than the newer one, because there is
    /// nothing in the stream that says which of the two is right.
    fn response_metadata(&mut self, root: &Map<String, Value>) {
        if let Some(value) = root.get("timestamp") {
            match value.as_str().and_then(|raw| GatewayTimestamp::parse(raw).ok()) {
                Some(parsed) => match self.response_timestamp {
                    Some(existing) if existing != parsed => {
                        self.response_timestamp_disputed = true;
                        self.response_timestamp = None;
                    }
                    Some(_) => {}
                    None if self.response_timestamp_disputed => {}
                    None => self.response_timestamp = Some(parsed),
                },
                None => {
                    self.response_timestamp_disputed = true;
                    self.response_timestamp = None;
                }
            }
        }
        let Some(value) = root.get("modelId") else {
            return;
        };
        let named = value
            .as_str()
            .filter(|model| !model.is_empty() && model.len() <= MAX_RESOLVED_MODEL_BYTES);
        let Some(model) = named else {
            self.generation_metadata_invalid = true;
            return;
        };
        match &self.resolved_model {
            Some(existing) if existing != model => self.generation_metadata_invalid = true,
            Some(_) => {}
            None => self.resolved_model = Some(model.to_owned()),
        }
    }

    /// Reads the priced record a `finish` event carries, if it carries one.
    ///
    /// A record the runtime cannot price in full is no record: a charge the runtime made up is
    /// worse than a charge nobody wrote down, because the missing one can still
    /// be looked up by generation id and the invented one cannot be told from a
    /// real one.
    fn parse_billing(&self, root: &Map<String, Value>) -> Option<Billing> {
        let created_at = self.response_timestamp?;
        let usage = root.get("usage")?.as_object()?;
        let input = usage.get("inputTokens")?.as_object()?;
        let output = usage.get("outputTokens")?.as_object()?;
        let gateway = root.get("providerMetadata")?.get("gateway")?;
        let slug = gateway.get("routing")?.get("canonicalSlug")?.as_str()?;
        if slug.is_empty()
            || slug.len() > MAX_CANONICAL_SLUG_BYTES
            || !slug.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        {
            return None;
        }
        let total_cost: f64 = gateway.get("cost")?.as_str()?.parse().ok()?;
        if !total_cost.is_finite() || total_cost < 0.0 {
            return None;
        }

        let input_tokens = billing_count(input.get("total"))?;
        let output_tokens = billing_count(output.get("total"))?;
        let cache_read_tokens = optional_billing_count(input.get("cacheRead"))?;
        let cache_write_tokens = optional_billing_count(input.get("cacheWrite"))?;
        let reasoning_tokens = match output.get("reasoning") {
            None | Some(Value::Null) => None,
            Some(value) => Some(billing_count(Some(value))?),
        };
        if cache_read_tokens > input_tokens
            || cache_write_tokens > input_tokens
            || reasoning_tokens.is_some_and(|reasoning| reasoning > output_tokens)
        {
            return None;
        }

        Some(Billing {
            created_at,
            model: ModelId::new(slug).ok()?,
            total_cost,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            billable_web_search_calls: self.billable_web_search_calls(),
        })
    }

    /// How many of the turn's provider-run tools were billable searches.
    fn billable_web_search_calls(&self) -> u64 {
        self.tool_calls
            .iter()
            .filter(|call| call.provider_executed)
            .filter(|call| call.name.as_str() == "web_search" || call.name.as_str().ends_with("_search"))
            .count() as u64
    }

    fn capture_generation_metadata(&mut self, root: &Map<String, Value>) {
        let Some(metadata) = root.get("providerMetadata") else {
            return;
        };
        let Some(gateway) = metadata.get("gateway") else {
            if metadata.is_object() {
                return;
            }
            self.generation_metadata_invalid = true;
            return;
        };
        let Some(raw) = gateway.get("generationId") else {
            if gateway.is_object() {
                return;
            }
            self.generation_metadata_invalid = true;
            return;
        };
        let Some(parsed) = raw.as_str().and_then(|raw| GenerationId::parse(raw).ok()) else {
            self.generation_metadata_invalid = true;
            return;
        };
        match &self.generation_id {
            Some(existing) if *existing != parsed => self.generation_metadata_invalid = true,
            Some(_) => {}
            None => self.generation_id = Some(parsed),
        }
    }

    fn capture_classified_failure(&mut self, root: &Map<String, Value>) {
        let candidate = provider_failure_cause(root);
        let rank = |cause| match cause {
            Some(ProviderFailureCause::QuotaExhausted) => 4,
            Some(ProviderFailureCause::NonRetryable) => 3,
            Some(ProviderFailureCause::RateLimited) => 2,
            Some(ProviderFailureCause::GatewayStreamTimeout) => 1,
            // Settled by the reducers, never named by a provider.
            Some(ProviderFailureCause::MalformedAnswer) | None => 0,
        };
        if rank(candidate) > rank(self.provider_failure_cause) {
            self.provider_failure_cause = candidate;
            self.provider_failure_detail = None;
        }
        if candidate == self.provider_failure_cause {
            self.capture_failure_detail(root);
        }
    }

    fn capture_failure_detail(&mut self, root: &Map<String, Value>) {
        if self.provider_failure_detail.is_some() {
            return;
        }
        let Some(candidate) = failure_candidate(root) else {
            return;
        };
        // A candidate with nothing left in it once trimmed says no more than no
        // candidate at all, but the search still stops here: the event did name
        // a reason, and the next key along would answer a question this one has
        // already answered.
        let candidate = match &self.diagnostic_credential {
            Some(credential) => crate::chat_completions_protocol::redact_error_detail(&candidate, credential.expose()),
            None => candidate,
        };
        self.provider_failure_detail = clipped_detail(&candidate);
    }

    fn completion(&self) -> Result<ProviderCompletion, ProviderError> {
        let tool_calls: Vec<ToolCall> = self.tool_calls.iter().map(PendingToolCall::materialize).collect();
        let provider_state_json = match self.finish_reason {
            Some(FinishReason::Stop) | Some(FinishReason::ToolCalls) => self
                .replay
                .finish(self.content.as_str(), &tool_calls)
                .map_err(replay_error)?,
            _ => None,
        };
        Ok(ProviderCompletion {
            content: if self.content.is_empty() {
                None
            } else {
                Some(self.content.clone())
            },
            tool_calls,
            generation_id: self.generation_id.clone(),
            served_provider: self.served_provider.clone(),
            served_service_tier: self.served_service_tier,
            billing: self.billing.clone(),
            usage: self.usage,
            generation_metadata_invalid: self.generation_metadata_invalid,
            delivery_ambiguous: false,
            provider_result_fault: self.settled_provider_result_fault(),
            provider_failure_cause: self.provider_failure_cause,
            provider_failure_detail: self.provider_failure_detail.clone(),
            provider_state_json,
            finish_reason: self.finish_reason.or_else(|| {
                matches!(
                    self.provider_failure_cause,
                    Some(ProviderFailureCause::NonRetryable | ProviderFailureCause::QuotaExhausted)
                )
                .then_some(FinishReason::ProviderError)
            }),
        })
    }
}

/// How a provider marks a block of text it streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextBlock {
    /// One of several blocks a provider splits a single message into, such as
    /// cited spans, which must stay joined.
    Unmarked,
    /// A whole message the provider names as its own item, such as an OpenAI
    /// Responses message.
    MessageItem,
}

impl TextBlock {
    const ITEM_MARKERS: [&'static str; 2] = ["itemId", "phase"];

    fn of(root: &Map<String, Value>) -> Self {
        let Some(Value::Object(metadata)) = root.get("providerMetadata") else {
            return Self::Unmarked;
        };
        let marked = metadata
            .iter()
            .filter(|(provider, _)| provider.as_str() != "gateway")
            .filter_map(|(_, options)| options.as_object())
            .any(|options| {
                Self::ITEM_MARKERS
                    .iter()
                    .any(|marker| non_empty(options.get(*marker)).is_some())
            });
        if marked { Self::MessageItem } else { Self::Unmarked }
    }
}

/// Finds where one provider message ends and the next begins in the turn's
/// text.
///
/// Only a message item that follows another message item is set apart, and
/// only once it has something to say.
#[derive(Debug, Default)]
struct MessageBoundary {
    silent: Option<TextBlock>,
    last_spoken: Option<TextBlock>,
}

impl MessageBoundary {
    fn observe(&mut self, root: &Map<String, Value>) -> TextBoundary {
        match root.get("type").and_then(Value::as_str) {
            Some("text-start") => {
                self.silent = Some(TextBlock::of(root));
                TextBoundary::Joined
            }
            Some("text-delta") if non_empty(root.get("delta")).is_some() => {
                let Some(block) = self.silent.take() else {
                    return TextBoundary::Joined;
                };
                let previous = self.last_spoken.replace(block);
                if block == TextBlock::MessageItem && previous == Some(TextBlock::MessageItem) {
                    TextBoundary::Separated
                } else {
                    TextBoundary::Joined
                }
            }
            _ => TextBoundary::Joined,
        }
    }
}

fn replay_error(error: ProviderReplayError) -> ProviderError {
    match error {
        ProviderReplayError::InvalidProviderState => ProviderError::Malformed("invalid provider state".to_owned()),
        ProviderReplayError::ProviderStateTooLarge => {
            ProviderError::Malformed("provider replay is too large".to_owned())
        }
    }
}

/// The gateway provider that served the turn, read off the finish event.
///
/// Display only: a missing or malformed report leaves the completion without
/// it rather than failing a turn that otherwise finished.
fn served_service_tier(root: &Map<String, Value>) -> Option<trogonai_harness_types::service_tier::ServedServiceTier> {
    let metadata = root
        .get("providerMetadata")
        .or_else(|| root.get("provider_metadata"))?
        .as_object()?;
    let gateway = metadata.get("gateway")?.as_object()?;
    trogonai_harness_types::service_tier::ServedServiceTier::parse(gateway.get("serviceTier")?.as_str()?)
}

fn served_provider(root: &Map<String, Value>) -> Option<ServedProvider> {
    let routing = root
        .get("providerMetadata")?
        .get("gateway")?
        .get("routing")?
        .as_object()?;
    let name = routing
        .get("finalProvider")
        .or_else(|| routing.get("resolvedProvider"))?
        .as_str()?;
    ServedProvider::parse(name).ok()
}

fn failure_objects(root: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    let mut objects = vec![root];
    for key in ["error", "providerError"] {
        if let Some(object) = root.get(key).and_then(Value::as_object) {
            objects.push(object);
            for wrapper in ["error", "param"] {
                if let Some(inner) = object.get(wrapper).and_then(Value::as_object) {
                    objects.push(inner);
                }
            }
        }
    }
    objects
}

fn provider_failure_cause(root: &Map<String, Value>) -> Option<ProviderFailureCause> {
    if names_quota_exhaustion(root) {
        return Some(ProviderFailureCause::QuotaExhausted);
    }
    let objects = failure_objects(root);
    for object in &objects {
        if ["code", "type"].into_iter().any(|key| {
            matches!(
                object.get(key).and_then(Value::as_str),
                Some(
                    "invalid_request_error"
                        | "invalid_request"
                        | "authentication_error"
                        | "permission_error"
                        | "context_length_exceeded"
                )
            )
        }) {
            return Some(ProviderFailureCause::NonRetryable);
        }
    }
    for object in &objects {
        if matches!(
            object.get("statusCode").and_then(Value::as_u64),
            Some(400 | 401 | 403 | 404 | 413 | 422)
        ) {
            return Some(ProviderFailureCause::NonRetryable);
        }
    }
    if objects.iter().any(|object| {
        object.get("statusCode").and_then(Value::as_u64) == Some(429)
            || ["code", "type"].iter().any(|key| {
                matches!(
                    object.get(*key).and_then(Value::as_str),
                    Some("rate_limit_exceeded" | "rate_limit_error")
                )
            })
    }) {
        return Some(ProviderFailureCause::RateLimited);
    }
    if names_gateway_stream_timeout(root) {
        return Some(ProviderFailureCause::GatewayStreamTimeout);
    }
    None
}

fn names_gateway_stream_timeout(root: &Map<String, Value>) -> bool {
    failure_objects(root)
        .iter()
        .any(|object| object_has_gateway_stream_timeout(object))
        || root
            .get("finishReason")
            .and_then(|reason| reason.get("raw"))
            .and_then(Value::as_str)
            .is_some_and(is_gateway_stream_timeout_code)
}

fn object_has_gateway_stream_timeout(object: &Map<String, Value>) -> bool {
    for key in ["code", "type"] {
        if let Some(value) = object.get(key)
            && is_gateway_stream_timeout_value(value)
        {
            return true;
        }
    }
    false
}

fn is_gateway_stream_timeout_value(value: &Value) -> bool {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .is_some_and(is_gateway_stream_timeout_code)
}

fn is_gateway_stream_timeout_code(text: &str) -> bool {
    text == "gateway_stream_timeout"
}

/// Reads the token totals a `finish` event reports.
///
/// A total the runtime cannot read is a total the provider did not report, not a zero:
/// a turn that spent tokens nobody counted has not become free. The reasoning
/// breakdown is useful only when it is a valid subset of the output total.
fn parse_usage(root: &Map<String, Value>) -> ProviderUsage {
    let Some(usage) = root.get("usage") else {
        return ProviderUsage::default();
    };
    ProviderUsage {
        input_tokens: token_total(usage, "inputTokens"),
        output_tokens: token_total(usage, "outputTokens"),
        cache_read_tokens: usage
            .get("inputTokens")
            .and_then(|input| input.get("cacheRead"))
            .and_then(Value::as_u64),
        cache_write_tokens: usage
            .get("inputTokens")
            .and_then(|input| input.get("cacheWrite"))
            .and_then(Value::as_u64),
        reasoning_tokens: reasoning_total(usage),
        charged_micros: None,
    }
}

fn reasoning_total(usage: &Value) -> Option<u64> {
    let output = usage.get("outputTokens")?;
    let total = output.get("total")?.as_u64()?;
    let reasoning = output.get("reasoning")?.as_u64()?;
    (reasoning <= total).then_some(reasoning)
}

/// The `total` under one of a usage report's token groups.
fn token_total(usage: &Value, key: &str) -> Option<u64> {
    usage.get(key)?.get("total")?.as_u64()
}

/// A count a priced record requires.
fn billing_count(value: Option<&Value>) -> Option<u64> {
    value?.as_u64()
}

/// A count a priced record may leave out, which then counts as none spent.
fn optional_billing_count(value: Option<&Value>) -> Option<u64> {
    match value {
        None => Some(0),
        Some(value) => value.as_u64(),
    }
}

/// Trims a captured failure detail and clips it to what a diagnostic keeps.
fn clipped_detail(text: &str) -> Option<String> {
    let trimmed = text.trim_matches([' ', '\r', '\n', '\t']);
    let clipped = prefix_by_bytes(trimmed, MAX_PROVIDER_FAILURE_DETAIL_BYTES);
    (!clipped.is_empty()).then(|| clipped.to_owned())
}

/// The reason a failing event gives for itself, in the order the runtime looks for one.
///
/// A reason under `error` that is neither text nor an object is not a reason,
/// and the search carries on to `providerError`. The same value under
/// `providerError` is the last place left to look, so it is serialized and kept
/// as it stands rather than thrown away.
fn failure_candidate(root: &Map<String, Value>) -> Option<String> {
    if provider_failure_cause(root) == Some(ProviderFailureCause::NonRetryable) {
        for object in failure_objects(root).into_iter().rev() {
            if object != root
                && provider_failure_cause(object) == Some(ProviderFailureCause::NonRetryable)
                && let Some(detail) = failure_detail(object, true)
            {
                return Some(detail);
            }
        }
    }
    if let Some(detail) = failure_detail(root, false) {
        return Some(detail);
    }
    if let Some(value) = root.get("error") {
        if let Some(text) = value.as_str().filter(|text| !text.is_empty()) {
            return Some(format!("provider_error: {text}"));
        }
        if let Value::Object(nested) = value {
            for key in ["error", "param"] {
                if let Some(inner) = nested.get(key).and_then(Value::as_object)
                    && let Some(detail) = failure_detail(inner, true)
                {
                    return Some(detail);
                }
            }
            return Some(failure_detail(nested, true).unwrap_or_else(|| value.to_string()));
        }
    }
    let value = root.get("providerError")?;
    if let Some(text) = value.as_str().filter(|text| !text.is_empty()) {
        return Some(format!("provider_error: {text}"));
    }
    if let Value::Object(nested) = value
        && let Some(detail) = failure_detail(nested, true)
    {
        return Some(detail);
    }
    Some(value.to_string())
}

/// The `code: message` pair an object carries, or the closest thing to one.
fn failure_detail(object: &Map<String, Value>, include_type: bool) -> Option<String> {
    let code = object
        .get("code")
        .or_else(|| include_type.then(|| object.get("type")).flatten())
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty());
    let message = object
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty());
    if let (Some(code), Some(message)) = (code, message) {
        return Some(format!("{code}: {message}"));
    }
    for key in ["message", "detail", "details", "reason"] {
        if let Some(text) = object.get(key).and_then(Value::as_str)
            && !text.is_empty()
        {
            return Some(format!("provider_error: {text}"));
        }
    }
    code.map(str::to_owned)
}

/// Reads the `toolCallId` a `tool-call` must carry.
fn final_identity(value: Option<&Value>) -> Result<&str, ToolIdentityFault> {
    match value {
        None => Err(ToolIdentityFault::Absent),
        Some(Value::String(raw)) if raw.is_empty() => Err(ToolIdentityFault::Empty),
        Some(Value::String(raw)) => Ok(raw),
        Some(_) => Err(ToolIdentityFault::WrongType),
    }
}

/// Reads `finishReason.unified`, which the gateway is required to send.
fn parse_finish_reason(root: &Map<String, Value>) -> Result<FinishReason, ProviderError> {
    let unified = root
        .get("finishReason")
        .and_then(|reason| reason.get("unified"))
        .and_then(Value::as_str)
        .ok_or_else(|| ProviderError::Malformed("the stream finished without a unified reason".to_owned()))?;
    FinishReason::parse(unified)
        .ok_or_else(|| ProviderError::Malformed(format!("the stream finished for an unknown reason `{unified}`")))
}

/// The first JSON string value in a tool call's arguments.
///
/// A streamed tool call is labelled from what it is about as soon as the first
/// argument has arrived, which is well before the arguments are parseable JSON.
/// The scan is deliberately structural rather than a parse: find the first
/// `:`, expect a quoted value after it, and read to the closing quote, honouring
/// backslash escapes so a quote inside the value does not end it early.
#[must_use]
pub fn first_json_string_value(arguments: &str) -> Option<&str> {
    let bytes = arguments.as_bytes();
    let colon = bytes.iter().position(|byte| *byte == b':')?;
    let mut cursor = colon + 1;
    while cursor < bytes.len() && bytes[cursor] == b' ' {
        cursor += 1;
    }
    if cursor >= bytes.len() || bytes[cursor] != b'"' {
        return None;
    }
    cursor += 1;
    let start = cursor;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\\' {
            cursor += 2;
            continue;
        }
        if bytes[cursor] == b'"' {
            return Some(&arguments[start..cursor]);
        }
        cursor += 1;
    }
    None
}

/// The provider-side tool a request advertised, if it advertised one.
///
/// Read back off the serialized request rather than remembered from what built
/// it, because what the gateway will run on its own side is decided by what was
/// actually sent. Only the two schemas the gateway publishes count, and each
/// has to match on all three of kind, id and name: a tool that merely calls
/// itself `parallel_search` is the runtime's to run, and treating it as the gateway's
/// would leave the runtime waiting for a result nobody is going to send.
#[must_use]
pub fn expected_provider_tool(payload: &str) -> Option<ToolName> {
    const ADVERTISED: [(&str, &str); 2] = [
        ("gateway.perplexity_search", "perplexity_search"),
        ("gateway.parallel_search", "parallel_search"),
    ];

    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(payload) else {
        return None;
    };
    let tools = root.get("tools")?.as_array()?;
    for tool in tools {
        let (Some("provider"), Some(id), Some(name)) = (
            tool.get("type").and_then(Value::as_str),
            tool.get("id").and_then(Value::as_str),
            tool.get("name").and_then(Value::as_str),
        ) else {
            continue;
        };
        if ADVERTISED
            .iter()
            .any(|(known_id, known_name)| *known_id == id && *known_name == name)
        {
            return ToolName::new(name).ok();
        }
    }
    None
}

/// How much of a `tool-call`'s own `input` field the runtime could make use of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinalInputState {
    /// The event carried no `input` at all.
    Absent,
    /// The `input` is arguments a tool can be handed.
    Valid,
    /// The `input` is there but is not one JSON document.
    Malformed,
}

/// Turns a `tool-call`'s `input` into the arguments a tool would receive.
///
/// Here the verdict is recomputed from the arguments themselves, so the bytes are kept as they
/// arrived and the verdict follows: a placeholder would report arguments the provider never
/// sent, and would report them as well-formed.
fn final_input(input: &Value) -> String {
    match input {
        Value::String(raw) => raw.clone(),
        Value::Object(_) | Value::Array(_) => input.to_string(),
        _ => String::new(),
    }
}

/// Finds the closed streamed input a renamed `tool-call` is closing.
///
/// Only a record that has ended can be claimed this way: one still open has
/// arguments that are still arriving, and one already finalized belongs to
/// another call. An unnamed call matches nothing, because the name is half of
/// what makes the match evidence rather than a guess.
fn find_equivalent_ended_streamed_tool_input(
    records: &[StreamedToolInput],
    final_name: &str,
    final_arguments: &str,
) -> Option<usize> {
    if final_name.is_empty() {
        return None;
    }
    records.iter().position(|record| {
        record.state == StreamedState::Ended
            && record.name == final_name
            && serialized_equal(&record.arguments, final_arguments)
    })
}

fn non_empty(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests;
