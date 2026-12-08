//! The records the exporter works on, independent of the generated bindings.
//!
//! The guest converts each WIT record into these once, so everything past the
//! boundary is plain Rust that the native tests construct directly.

/// Where one span sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanContext {
    /// The sixteen trace-id bytes.
    pub trace_id: [u8; 16],
    /// The eight span-id bytes.
    pub span_id: [u8; 8],
    /// The W3C trace flags.
    pub flags: u8,
}

/// A span and its parent in the same trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpanPosition {
    /// The span itself.
    pub context: SpanContext,
    /// Its parent, absent for the first span of a trace.
    pub parent: Option<[u8; 8]>,
}

/// Which part of a session an operation belonged to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    /// The session.
    pub session: Option<String>,
    /// The turn within it.
    pub turn: Option<u64>,
    /// The step within the turn.
    pub step: Option<u64>,
    /// The subagent, when it was not the main loop.
    pub subagent: Option<u64>,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TurnOutcome {
    /// The model finished its answer.
    Completed,
    /// A person stopped it.
    Interrupted,
    /// It could not continue.
    Failed,
    /// It is waiting and will resume.
    Paused,
}

impl TurnOutcome {
    /// The attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Paused => "paused",
        }
    }
}

/// Why a model request was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelPurpose {
    /// The conversation itself.
    Agent,
    /// Summarising older turns.
    Compaction,
    /// Describing an image.
    Vision,
    /// Naming the session.
    Title,
    /// Reviewing a permission request.
    PermissionReview,
    /// A web search answered by a model of its own.
    WebSearch,
    /// Anything else.
    Auxiliary,
}

impl ModelPurpose {
    /// The attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Compaction => "compaction",
            Self::Vision => "vision",
            Self::Title => "title",
            Self::PermissionReview => "permission_review",
            Self::WebSearch => "web_search",
            Self::Auxiliary => "auxiliary",
        }
    }
}

/// Why a model request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModelCallFailure {
    /// No quota left.
    QuotaExhausted,
    /// The credential was refused.
    Unauthorized,
    /// Asked to slow down.
    RateLimited,
    /// Refused as malformed.
    BadRequest,
    /// Failed on the provider's side.
    Upstream,
    /// The connection failed.
    Transport,
    /// The response could not be read.
    Malformed,
    /// The harness stopped waiting.
    Cancelled,
}

impl ModelCallFailure {
    /// The `error.type` value.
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

/// What the provider reported a request spent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    /// Prompt tokens, cached ones included.
    pub input: Option<u64>,
    /// Generated tokens, reasoning included.
    pub output: Option<u64>,
    /// Prompt tokens served from the provider's cache.
    pub cache_read: Option<u64>,
    /// Prompt tokens written to the provider's cache.
    pub cache_write: Option<u64>,
    /// Generated tokens spent reasoning.
    pub reasoning: Option<u64>,
    /// What the provider billed, in millionths of a US dollar.
    pub charged_micros: Option<u64>,
}

/// Where a tool comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ToolKind {
    /// Built in or loaded as a tool component.
    Builtin,
    /// Served by an MCP server.
    Mcp,
}

impl ToolKind {
    /// The `gen_ai.tool.type` value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "function",
            Self::Mcp => "extension",
        }
    }
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ToolOutcome {
    /// It did what it was asked.
    Succeeded,
    /// Refused before it ran.
    Rejected,
    /// A command it ran failed.
    CommandFailed,
    /// It ran and reported failure.
    ToolFailed,
    /// The harness could not finish it.
    RuntimeFailed,
}

impl ToolOutcome {
    /// The `error.type` value, absent for a success.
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

/// A turn opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnStarted {
    /// The turn's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: Scope,
    /// When it opened, in Unix nanoseconds.
    pub started_at: u64,
    /// The caller's `tracestate`.
    pub trace_state: Option<String>,
    /// The session's previous turn.
    pub previous_turn: Option<SpanContext>,
    /// The agent definition the turn ran under.
    pub agent_version: Option<String>,
    /// The model profile the turn ran under.
    pub model_profile: Option<String>,
}

/// A turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFinished {
    /// The turn's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: Scope,
    /// When it opened, in Unix nanoseconds.
    pub started_at: u64,
    /// How long it ran, in nanoseconds.
    pub duration: u64,
    /// How it ended.
    pub outcome: TurnOutcome,
    /// The agent definition the turn ran under.
    pub agent_version: Option<String>,
    /// The model profile the turn ran under.
    pub model_profile: Option<String>,
}

/// One model request finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCall {
    /// The request's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: Scope,
    /// When it went out, in Unix nanoseconds.
    pub started_at: u64,
    /// How long it took, in nanoseconds.
    pub duration: u64,
    /// When the first output arrived, in Unix nanoseconds.
    pub first_output_at: Option<u64>,
    /// Why it was made.
    pub purpose: ModelPurpose,
    /// Which request of its step it was.
    pub attempt: u32,
    /// The provider that served it.
    pub provider: Option<String>,
    /// The model it asked for.
    pub requested_model: String,
    /// The model that answered.
    pub response_model: Option<String>,
    /// The provider's identity for the response.
    pub response_id: Option<String>,
    /// What the provider reported it spent.
    pub usage: Option<TokenUsage>,
    /// Why the model stopped.
    pub finish_reason: Option<String>,
    /// Why it failed.
    pub failure: Option<ModelCallFailure>,
}

/// One tool call finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// The call's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: Scope,
    /// When it started, in Unix nanoseconds.
    pub started_at: u64,
    /// How long it ran, in nanoseconds.
    pub duration: u64,
    /// The tool's name.
    pub tool: String,
    /// The model's identity for the call.
    pub call_id: String,
    /// Where the tool comes from.
    pub kind: ToolKind,
    /// How it ended.
    pub outcome: ToolOutcome,
    /// The Agent Skill the call loaded, or the resource of one it read.
    pub skill: Option<SkillUse>,
}

/// An Agent Skill a tool call used, by name only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillUse {
    /// The skill's catalog name.
    pub name: String,
    /// The skill-relative path of the resource read, for a call that read one
    /// rather than loading the skill itself.
    pub resource: Option<String>,
}

/// What a tool's own request was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NetworkCallKind {
    /// A search sent on the model's behalf.
    WebSearch,
    /// A page fetched for the model to read.
    WebFetch,
}

impl NetworkCallKind {
    /// The `trogonai.network.kind` value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebSearch => crate::conventions::TROGONAI_NETWORK_KIND_WEB_SEARCH,
            Self::WebFetch => crate::conventions::TROGONAI_NETWORK_KIND_WEB_FETCH,
        }
    }
}

/// One HTTP request a tool sent on the model's behalf settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCall {
    /// The request's span.
    pub span: SpanPosition,
    /// Where it ran.
    pub scope: Scope,
    /// When it went out, in Unix nanoseconds.
    pub started_at: u64,
    /// How long until it settled, in nanoseconds.
    pub duration: u64,
    /// What it was for.
    pub kind: NetworkCallKind,
    /// The HTTP status it was answered with.
    pub status: Option<u16>,
    /// The name of the way it failed.
    pub failure: Option<String>,
}

impl NetworkCall {
    /// The `error.type` value, absent for a success.
    ///
    /// A request that came back is still a failure when the status says so,
    /// as the HTTP conventions have it: the status code becomes the value.
    #[must_use]
    pub fn error_type(&self) -> Option<String> {
        self.failure.clone().or_else(|| {
            self.status
                .filter(|status| *status >= 400)
                .map(|status| status.to_string())
        })
    }
}

/// A project instruction file and what became of it: an event, written as a
/// log record under the span it belongs to.
///
/// The values are the registry's spellings, settled at the boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRule {
    /// The span the event belongs to.
    pub within: SpanContext,
    /// Where it happened.
    pub scope: Scope,
    /// When, in Unix nanoseconds.
    pub at: u64,
    /// `trogonai.context.rule.path`.
    pub path: String,
    /// `trogonai.context.rule.scope`, when the file was found.
    pub rule_scope: Option<&'static str>,
    /// `trogonai.context.rule.load_reason`.
    pub load_reason: &'static str,
    /// `trogonai.context.rule.action`.
    pub action: &'static str,
    /// `trogonai.context.rule.omission_reason`, when it was left out.
    pub omission_reason: Option<&'static str>,
    /// `trogonai.context.rule.bytes`, when it was shown.
    pub bytes: Option<u64>,
    /// `trogonai.context.rule.observed_bytes`, when it was cut short.
    pub observed_bytes: Option<u64>,
    /// `trogonai.context.rule.revision`, when it was shown.
    pub revision: Option<String>,
}

/// Any record the exporter takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// A turn opened.
    TurnStarted(TurnStarted),
    /// A turn ended.
    TurnFinished(TurnFinished),
    /// A model request finished.
    ModelCall(ModelCall),
    /// A tool call finished.
    ToolCall(ToolCall),
    /// A tool's own HTTP request settled.
    NetworkCall(NetworkCall),
    /// An instruction file was shown, cut short or left out.
    ContextRule(ContextRule),
}
