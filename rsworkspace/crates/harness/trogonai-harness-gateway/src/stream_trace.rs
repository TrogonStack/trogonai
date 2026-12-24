//! What the stream reader writes down about what it saw.
//!
//! Two rules shape it. An event type is one of a closed set or it is `unknown`,
//! because a trace line is written from provider-supplied text and a provider
//! that names its event type `finish\nevent type=start` must not be able to
//! write a second line. And a payload preview goes through
//! [`trogonai_harness_host::trace::keyless_value_preview`], which drops the keys, so a trace
//! left open in a terminal does not accumulate the contents of a conversation.

use serde_json::Value;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace::{TraceContext, keyless_value_preview};
use trogonai_harness_host::{trace_event, trace_log};
use trogonai_harness_types::FinishReason;

mod constants;
use constants::{GATEWAY_SCOPE, SSE_SCOPE, STREAM_SCOPE};

/// An event type the runtime knows how to read.
///
/// Here it is the enum it always was, so a provider cannot get arbitrary text onto a trace line
/// by naming an event after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseEventType {
    /// The provider naming the model and request it is answering as.
    ResponseMetadata,
    /// Assistant text is about to arrive.
    TextStart,
    /// More assistant text.
    TextDelta,
    /// The assistant text is complete.
    TextEnd,
    /// Reasoning is about to arrive.
    ReasoningStart,
    /// More reasoning.
    ReasoningDelta,
    /// The reasoning is complete.
    ReasoningEnd,
    /// A tool call's arguments are about to arrive.
    ToolInputStart,
    /// More of a tool call's arguments.
    ToolInputDelta,
    /// A tool call's arguments are complete.
    ToolInputEnd,
    /// A whole tool call at once.
    ToolCall,
    /// A result for a tool the provider ran itself.
    ToolResult,
    /// A citation.
    Source,
    /// A file the provider produced.
    File,
    /// A passthrough the provider did not classify.
    Raw,
    /// The provider reporting a failure mid-stream.
    Error,
    /// The stream opening.
    Start,
    /// A step within the stream opening.
    StartStep,
    /// A step within the stream ending.
    FinishStep,
    /// The stream ending.
    Finish,
    /// Something the runtime has no name for.
    Unknown,
    /// An event with no readable type at all.
    ///
    /// All three mean the same thing to whoever reads the trace, which is that there was
    /// nothing to classify.
    Invalid,
}

impl SseEventType {
    /// The type this payload names, as far as the runtime can tell.
    #[must_use]
    pub fn of(payload: &Value) -> Self {
        match payload.get("type") {
            Some(Value::String(named)) => Self::named(named),
            Some(_) | None => Self::Invalid,
        }
    }

    /// The type this name refers to, or [`Self::Unknown`].
    #[must_use]
    pub fn named(name: &str) -> Self {
        match name {
            "response-metadata" => Self::ResponseMetadata,
            "text-start" => Self::TextStart,
            "text-delta" => Self::TextDelta,
            "text-end" => Self::TextEnd,
            "reasoning-start" => Self::ReasoningStart,
            "reasoning-delta" => Self::ReasoningDelta,
            "reasoning-end" => Self::ReasoningEnd,
            "tool-input-start" => Self::ToolInputStart,
            "tool-input-delta" => Self::ToolInputDelta,
            "tool-input-end" => Self::ToolInputEnd,
            "tool-call" => Self::ToolCall,
            "tool-result" => Self::ToolResult,
            "source" => Self::Source,
            "file" => Self::File,
            "raw" => Self::Raw,
            "error" => Self::Error,
            "start" => Self::Start,
            "start-step" => Self::StartStep,
            "finish-step" => Self::FinishStep,
            "finish" => Self::Finish,
            _ => Self::Unknown,
        }
    }

    /// The name this type is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ResponseMetadata => "response-metadata",
            Self::TextStart => "text-start",
            Self::TextDelta => "text-delta",
            Self::TextEnd => "text-end",
            Self::ReasoningStart => "reasoning-start",
            Self::ReasoningDelta => "reasoning-delta",
            Self::ReasoningEnd => "reasoning-end",
            Self::ToolInputStart => "tool-input-start",
            Self::ToolInputDelta => "tool-input-delta",
            Self::ToolInputEnd => "tool-input-end",
            Self::ToolCall => "tool-call",
            Self::ToolResult => "tool-result",
            Self::Source => "source",
            Self::File => "file",
            Self::Raw => "raw",
            Self::Error => "error",
            Self::Start => "start",
            Self::StartStep => "start-step",
            Self::FinishStep => "finish-step",
            Self::Finish => "finish",
            Self::Unknown => "unknown",
            Self::Invalid => "invalid",
        }
    }
}

/// A stream that said something out of order.
///
/// None of these stop a turn. They are recorded because a provider whose events
/// do not nest is the first thing to suspect when a turn comes out wrong, and
/// without the line there is nothing to suspect it from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamStateAnomaly {
    /// A start event the runtime could not make sense of.
    InvalidStart,
    /// A start for something already started.
    ConflictingStart,
    /// A start after the thing it starts had ended.
    LateStart,
    /// A delta for something that never started, or that already ended.
    UnmatchedOrLateDelta,
    /// An end for something that never started, or that already ended.
    UnmatchedOrDuplicateEnd,
}

impl StreamStateAnomaly {
    /// The name this anomaly is traced under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InvalidStart => "invalid_start",
            Self::ConflictingStart => "conflicting_start",
            Self::LateStart => "late_start",
            Self::UnmatchedOrLateDelta => "unmatched_or_late_delta",
            Self::UnmatchedOrDuplicateEnd => "unmatched_or_duplicate_end",
        }
    }
}

/// How a finish reason is named on a trace line, including when there is none.
#[must_use]
pub fn finish_reason_label(finish_reason: Option<FinishReason>) -> &'static str {
    match finish_reason {
        Some(reason) => reason.label(),
        None => "(none)",
    }
}

/// What one stream writes down as it is read.
///
/// Resolved-model logging belongs to each stream, so another session in the same process cannot
/// suppress it.
#[derive(Debug)]
pub struct StreamDiagnostics {
    tracer: Tracer,
    context: TraceContext,
    requested_model: Option<String>,
    resolved_model_reported: bool,
}

impl StreamDiagnostics {
    /// Diagnostics that record nothing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tracer: Tracer::disabled(),
            context: TraceContext::new(),
            requested_model: None,
            resolved_model_reported: false,
        }
    }

    /// Records to this tracer.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Names the turn and step these lines belong to.
    #[must_use]
    pub const fn with_context(mut self, context: TraceContext) -> Self {
        self.context = context;
        self
    }

    /// Names the model that was asked for.
    ///
    /// Without it there is no resolved-model line at all, because the line
    /// exists to compare what was asked for against what answered, and half of
    /// that comparison is not worth writing down.
    #[must_use]
    pub fn for_model(mut self, requested_model: impl Into<String>) -> Self {
        self.requested_model = Some(requested_model.into());
        self
    }

    /// Records a provider whose events did not nest.
    pub fn stream_state_anomaly(&self, anomaly: StreamStateAnomaly) {
        trace_log!(
            self.tracer,
            SSE_SCOPE,
            "event=stream_state_anomaly reason={}",
            anomaly.label()
        );
    }

    /// Records one event the runtime could read, with a preview of its payload.
    pub fn parsed_event(&self, payload: &Value, json_bytes: usize) {
        if !self.tracer.scope_enabled(SSE_SCOPE) {
            return;
        }
        let preview = keyless_value_preview(payload);
        trace_log!(
            self.tracer,
            SSE_SCOPE,
            "event type={} bytes={json_bytes} preview={preview}",
            SseEventType::of(payload).label()
        );
    }

    /// Records one event the runtime could not read at all.
    ///
    /// The byte count is the whole line, because the size of what could not be
    /// parsed is the only thing left to say about it.
    pub fn malformed_event(&self, json_bytes: usize) {
        trace_log!(
            self.tracer,
            SSE_SCOPE,
            "event type=invalid bytes={json_bytes} preview=<invalid-json>"
        );
    }

    /// Records how a stream ended, and what it said it ended as.
    ///
    /// Twice, under two scopes: once for somebody watching streams, and once as
    /// an event under the request's own context, so a stream that ended in a way
    /// the turn did not expect can be found from either side.
    pub fn sse_termination(&self, cause: &str, finish_reason: Option<FinishReason>) {
        let finish_reason = finish_reason_label(finish_reason);
        trace_log!(
            self.tracer,
            STREAM_SCOPE,
            "termination cause={cause} finish_reason={finish_reason}"
        );
        if self.requested_model.is_some() {
            trace_event!(
                self.tracer,
                GATEWAY_SCOPE,
                "sse_termination",
                self.context,
                "cause={cause} finish_reason={finish_reason}"
            );
        }
    }

    /// Records which model actually answered, once.
    pub fn resolved_model(&mut self, source: &str, resolved_model: &str) {
        let Some(requested_model) = self.claim_resolved_model_line() else {
            return;
        };
        trace_event!(
            self.tracer,
            GATEWAY_SCOPE,
            "resolved_model",
            self.context,
            "requested_model={requested_model} source={source} resolved_model={resolved_model}"
        );
    }

    /// Records that nothing said which model answered, once.
    pub fn resolved_model_missing(&mut self) {
        let Some(requested_model) = self.claim_resolved_model_line() else {
            return;
        };
        trace_event!(
            self.tracer,
            GATEWAY_SCOPE,
            "resolved_model_missing",
            self.context,
            "requested_model={requested_model}"
        );
    }

    /// The requested model, the first time either resolved-model line is asked
    /// for and never again.
    fn claim_resolved_model_line(&mut self) -> Option<String> {
        if self.resolved_model_reported {
            return None;
        }
        let requested_model = self.requested_model.clone()?;
        self.resolved_model_reported = true;
        Some(requested_model)
    }
}

impl Default for StreamDiagnostics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
