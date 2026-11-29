//! One record per finished operation, in the shape an exporter needs.
//!
//! Each record says where its span sits and what happened, and stops there. No
//! record carries a prompt, an answer, a tool's arguments or its result: those
//! are what a person typed or what a workspace holds, and telemetry leaves the
//! machine. The fields are the ones the OpenTelemetry generative-AI conventions
//! describe, so an exporter maps them without consulting the agent.

use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use trogonai_harness_types::{ProviderUsage, SessionId, ToolCallId, ToolName};

use crate::context::{SpanContext, SpanId, TraceState};

/// Which part of a session an operation belonged to.
///
/// These are the harness's own numbers, kept beside the span identity because
/// an exporter may want them as attributes and because they are what the
/// harness's own trace log prints, so the two can be read side by side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelemetryScope {
    /// The session, when the operation ran in one.
    pub session: Option<SessionId>,
    /// The turn within that session.
    pub turn: Option<NonZeroU64>,
    /// The step within that turn.
    pub step: Option<NonZeroU64>,
    /// The subagent that did the work, when it was not the main loop.
    pub subagent: Option<NonZeroU64>,
}

/// A span's identity and the span it hangs from in the same trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpanPosition {
    /// The span itself.
    pub context: SpanContext,
    /// Its parent, absent only for the first span of a trace.
    ///
    /// A turn continuing a trace a client started has that client's span here.
    pub parent: Option<SpanId>,
}

/// Everything the harness reports, one variant per kind of operation.
#[derive(Debug, Clone, PartialEq)]
pub enum TelemetryRecord {
    /// A turn opened. Sent so a turn that never finishes can still be closed.
    TurnStarted(TurnStartedRecord),
    /// A turn ended, however it ended.
    TurnFinished(TurnFinishedRecord),
    /// One request to a model provider finished.
    ModelCall(Box<ModelCallRecord>),
    /// One tool call finished, including one policy refused.
    ToolCall(ToolCallRecord),
    /// One HTTP request a tool sent on the model's behalf settled.
    NetworkCall(NetworkCallRecord),
}

impl TelemetryRecord {
    /// Where the record's span sits.
    #[must_use]
    pub fn span(&self) -> &SpanPosition {
        match self {
            Self::TurnStarted(record) => &record.span,
            Self::TurnFinished(record) => &record.span,
            Self::ModelCall(record) => &record.span,
            Self::ToolCall(record) => &record.span,
            Self::NetworkCall(record) => &record.span,
        }
    }
}

/// A turn opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnStartedRecord {
    /// The turn's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: TelemetryScope,
    /// When it opened.
    pub started_at: SystemTime,
    /// The `tracestate` the client sent with its `traceparent`, carried on unread.
    pub trace_state: Option<TraceState>,
    /// The span of the turn before it in the same session.
    ///
    /// Each turn is its own trace, because a session can run for hours; this is
    /// the link a trace viewer follows from one turn to the last.
    pub previous_turn: Option<SpanContext>,
}

/// A turn ended.
///
/// Complete on its own: an exporter that never saw the matching
/// [`TurnStartedRecord`] can still write the span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFinishedRecord {
    /// The turn's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: TelemetryScope,
    /// When it opened.
    pub started_at: SystemTime,
    /// How long it ran.
    pub duration: Duration,
    /// How it ended.
    ///
    /// The record carries no token total: the turn's own count mixes in
    /// estimates, and an exporter that sums the provider-reported usage on the
    /// turn's [`ModelCallRecord`]s gets the number it can stand behind.
    pub outcome: TurnOutcome,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The model finished its answer.
    Completed,
    /// The person stopped it.
    Interrupted,
    /// It could not continue.
    Failed,
    /// It is waiting on something outside the harness and will resume.
    Paused,
}

impl TurnOutcome {
    /// The stable spelling of the outcome, for an attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Paused => "paused",
        }
    }

    /// Whether the span should carry an error status.
    ///
    /// A person stopping a turn is not an error, and neither is a pause.
    #[must_use]
    pub const fn is_error(self) -> bool {
        matches!(self, Self::Failed)
    }
}

/// One request to a model provider.
///
/// A retried request is two records, each with its own attempt number, because
/// each one spent time and may have spent tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCallRecord {
    /// The request's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: TelemetryScope,
    /// When the request went out.
    pub started_at: SystemTime,
    /// How long until the response ended or failed.
    pub duration: Duration,
    /// When the first output arrived, when any did.
    pub first_output_at: Option<SystemTime>,
    /// Why the request was made.
    pub purpose: ModelPurpose,
    /// Which try this was, counting from one.
    pub attempt: u32,
    /// The provider that served it, as the route or the gateway named it.
    pub provider: Option<String>,
    /// The model the request asked for.
    pub requested_model: String,
    /// The model the provider says answered, when it said.
    pub response_model: Option<String>,
    /// The provider's identity for the response, when it gave one.
    pub response_id: Option<String>,
    /// The usage the provider reported. Absent when it reported none; never an estimate.
    pub usage: Option<ProviderUsage>,
    /// Why the model stopped, in the provider's terms.
    pub finish_reason: Option<String>,
    /// Why the request failed, when it did.
    pub failure: Option<ModelCallFailure>,
}

/// Why a model request was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelPurpose {
    /// The conversation itself.
    Agent,
    /// Summarising older turns.
    Compaction,
    /// Describing an image for a text-only model.
    Vision,
    /// Naming the session.
    Title,
    /// Reviewing a permission request.
    PermissionReview,
    /// Anything else.
    Auxiliary,
}

impl ModelPurpose {
    /// The stable spelling of the purpose, for an attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Compaction => "compaction",
            Self::Vision => "vision",
            Self::Title => "title",
            Self::PermissionReview => "permission_review",
            Self::Auxiliary => "auxiliary",
        }
    }
}

/// Why a model request failed.
///
/// A short closed list, because it becomes the `error.type` attribute on a
/// metric and every distinct value is another series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelCallFailure {
    /// The account has no quota left.
    QuotaExhausted,
    /// The credential was refused.
    Unauthorized,
    /// The provider asked the harness to slow down.
    RateLimited,
    /// The provider refused the request as malformed.
    BadRequest,
    /// The provider failed on its side.
    Upstream,
    /// The connection failed.
    Transport,
    /// The response could not be read.
    Malformed,
    /// The harness stopped waiting.
    Cancelled,
}

impl ModelCallFailure {
    /// The value an exporter writes as `error.type`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QuotaExhausted => "quota_exhausted",
            Self::Unauthorized => "unauthorized",
            Self::RateLimited => "rate_limited",
            Self::BadRequest => "bad_request",
            Self::Upstream => "upstream",
            Self::Transport => "transport",
            Self::Malformed => "malformed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// One tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallRecord {
    /// The call's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: TelemetryScope,
    /// When it started, or when policy refused it.
    pub started_at: SystemTime,
    /// How long it ran; close to zero for a refused call.
    pub duration: Duration,
    /// The tool the model called.
    pub tool: ToolName,
    /// The model's identity for the call.
    pub call_id: ToolCallId,
    /// Where the tool comes from.
    pub kind: ToolKind,
    /// How it ended.
    pub outcome: ToolOutcome,
}

/// One HTTP request a tool sent on the model's behalf, such as a page fetch.
///
/// It carries no address: the address is the tool's argument, and no record
/// carries one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCallRecord {
    /// The request's span, a child of the tool call that sent it.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: TelemetryScope,
    /// When the request went out.
    pub started_at: SystemTime,
    /// How long until it settled.
    pub duration: Duration,
    /// What it was for.
    pub kind: NetworkCallKind,
    /// The HTTP status it was answered with, when it was answered.
    pub status: Option<u16>,
    /// The name of the way it failed, when it did.
    pub failure: Option<String>,
}

impl NetworkCallRecord {
    /// The longest failure name a record keeps.
    pub const FAILURE_NAME_LIMIT: usize = 64;

    /// `raw` as a failure name: its leading identifier, at most
    /// [`Self::FAILURE_NAME_LIMIT`] bytes, or `None` when it starts with none.
    ///
    /// The name becomes a metric label, so it must stay one of a few short
    /// values whatever a tool reported, such as an error's variant name with
    /// its message after it.
    #[must_use]
    pub fn failure_name(raw: &str) -> Option<String> {
        let name: String = raw
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
            .take(Self::FAILURE_NAME_LIMIT)
            .collect();
        (!name.is_empty()).then_some(name)
    }
}

/// What a tool's own request was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkCallKind {
    /// A search sent on the model's behalf.
    WebSearch,
    /// A page fetched for the model to read.
    WebFetch,
}

impl NetworkCallKind {
    /// The stable spelling of the kind, for an attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebSearch => "web_search",
            Self::WebFetch => "web_fetch",
        }
    }
}

/// Where a tool comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// Built into the harness or loaded as a tool component.
    Builtin,
    /// Served by an MCP server.
    Mcp,
}

impl ToolKind {
    /// The value an exporter writes as `gen_ai.tool.type`.
    ///
    /// The conventions call a tool the client runs a `function` and one that
    /// reaches an outside service an `extension`.
    #[must_use]
    pub const fn gen_ai_tool_type(self) -> &'static str {
        match self {
            Self::Builtin => "function",
            Self::Mcp => "extension",
        }
    }
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOutcome {
    /// The tool did what it was asked.
    Succeeded,
    /// Admission or policy refused the call before it ran.
    Rejected,
    /// A command the tool ran failed.
    CommandFailed,
    /// The tool ran and reported failure.
    ToolFailed,
    /// The harness could not finish the call.
    RuntimeFailed,
}

impl ToolOutcome {
    /// The value an exporter writes as `error.type`, or `None` when the call succeeded.
    #[must_use]
    pub const fn error_type(self) -> Option<&'static str> {
        match self {
            Self::Succeeded => None,
            Self::Rejected => Some("rejected"),
            Self::CommandFailed => Some("command_failed"),
            Self::ToolFailed => Some("tool_failed"),
            Self::RuntimeFailed => Some("runtime_failed"),
        }
    }
}

#[cfg(test)]
mod tests;
