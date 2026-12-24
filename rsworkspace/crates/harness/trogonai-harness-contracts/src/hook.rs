//! The agent-lifecycle hook contract.
//!
//! Two shapes changed. A handler is a trait rather than a `name`, a
//! `ctx: *anyopaque` and a `run` function pointer, so its state is typed and its
//! lifetime is the object's. And each hook's action and its outcome, which in the
//! reference are two enums with the same cases differing only in whether the
//! payload is borrowed or owned, are one owning enum, which is what deletes both
//! `deinit`s.

use std::fmt;
use std::path::{Path, PathBuf};

use async_trait::async_trait;

use trogonai_harness_types::{Disposition, SessionId, StepId, ToolCallId, ToolName, TurnPresentationOutcome};

mod constants;
pub use constants::{
    CONTINUATION_PREFIX, MAX_HANDLER_NAME_BYTES, MAX_HOOK_ARGUMENTS_JSON_BYTES, MAX_HOOK_CONTEXT_BYTES,
    MAX_HOOK_INSTRUCTIONS_BYTES, MAX_HOOK_REASON_BYTES,
};

/// A point in the agent loop that handlers can be attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookKind {
    /// Before a tool call is validated, permitted, or run.
    PreToolUse,
    /// After the model produces a terminal candidate, before the turn is closed.
    Stop,
    /// After a terminal turn outcome is accepted.
    PostTurnEnd,
    /// After a decision prompt starts waiting on the user.
    AttentionRequired,
    /// Before a turn does any work.
    TurnStart,
    /// After a session becomes the live one.
    SessionStart,
    /// Before the live session stops being live.
    SessionEnd,
    /// Before a turn's first model request is built.
    PrepareRequest,
}

impl HookKind {
    /// All supported values in stable enumeration order.
    pub const ALL: [Self; 8] = [
        Self::PreToolUse,
        Self::Stop,
        Self::PostTurnEnd,
        Self::AttentionRequired,
        Self::TurnStart,
        Self::SessionStart,
        Self::SessionEnd,
        Self::PrepareRequest,
    ];

    /// The name the hook is configured and logged under.
    #[must_use]
    pub const fn lifecycle_event(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::Stop => "Stop",
            Self::PostTurnEnd => "PostTurnEnd",
            Self::AttentionRequired => "AttentionRequired",
            Self::TurnStart => "TurnStart",
            Self::SessionStart => "SessionStart",
            Self::SessionEnd => "SessionEnd",
            Self::PrepareRequest => "PrepareRequest",
        }
    }

    /// Where in the agent loop the hook runs.
    #[must_use]
    pub const fn agent_loop_point(self) -> &'static str {
        match self {
            Self::PreToolUse => "before local tool validation, permissions, and execution",
            Self::Stop => "after a terminal assistant candidate before turn finalization",
            Self::PostTurnEnd => "after a terminal turn outcome is accepted",
            Self::AttentionRequired => "after a user decision prompt becomes active",
            Self::TurnStart => "after a turn is admitted, before it opens or calls a provider",
            Self::SessionStart => "after a session is started, resumed, or forked into",
            Self::SessionEnd => "before a live session is replaced or the process shuts down",
            Self::PrepareRequest => "after a turn starts, before its first model request is built",
        }
    }

    /// What a handler on this hook is allowed to change.
    #[must_use]
    pub const fn purpose(self) -> &'static str {
        match self {
            Self::PreToolUse => "lets handlers keep a call unchanged, rewrite its arguments, or block it",
            Self::Stop => "lets handlers allow completion or request one synthetic continuation",
            Self::PostTurnEnd => {
                "lets handlers observe terminal turns and run side effects without changing the turn outcome"
            }
            Self::AttentionRequired => "lets handlers observe when a foreground turn is waiting for user attention",
            Self::TurnStart => "lets handlers observe that a turn has begun working",
            Self::SessionStart => "lets handlers observe which session is live and whether it can be resumed",
            Self::SessionEnd => "lets handlers release whatever they claimed for a session",
            Self::PrepareRequest => "lets handlers replace the system prompt or turn guidance the turn is sent",
        }
    }

    /// Whether a handler on this hook can change what happens next.
    #[must_use]
    pub const fn can_mutate(self) -> bool {
        matches!(self, Self::PreToolUse | Self::Stop | Self::PrepareRequest)
    }
}

impl fmt::Display for HookKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.lifecycle_event())
    }
}

/// The surface a turn is being served through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeKind {
    /// The terminal UI, with a person watching.
    Interactive,
    /// A one-shot `trogonai-agent ask`.
    Ask,
    /// An editor speaking the agent client protocol.
    Acp,
    /// Work a manager turn delegated.
    Subagent,
}

impl ScopeKind {
    /// Every surface hooks can run under.
    pub const ALL: [Self; 4] = [Self::Interactive, Self::Ask, Self::Acp, Self::Subagent];

    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Ask => "ask",
            Self::Acp => "acp",
            Self::Subagent => "subagent",
        }
    }
}

impl fmt::Display for ScopeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Where a hook is running.
///
/// [`Scope::subagent`] is the only way to reach [`ScopeKind::Subagent`], and it leaves the
/// ordinal unset; [`Scope::numbered`] names it afterward and checks in debug builds that the
/// scope it is chained onto is already subagent-kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    kind: ScopeKind,
    workspace_root: PathBuf,
    session: Option<SessionId>,
    subagent: Option<u64>,
}

impl Scope {
    /// A scope for a turn a person is watching.
    #[must_use]
    pub fn interactive(workspace_root: impl Into<PathBuf>) -> Self {
        Self::rooted(ScopeKind::Interactive, workspace_root)
    }

    /// A scope for a one-shot `trogonai-agent ask`.
    #[must_use]
    pub fn ask(workspace_root: impl Into<PathBuf>) -> Self {
        Self::rooted(ScopeKind::Ask, workspace_root)
    }

    /// A scope for an editor speaking the agent client protocol.
    #[must_use]
    pub fn acp(workspace_root: impl Into<PathBuf>) -> Self {
        Self::rooted(ScopeKind::Acp, workspace_root)
    }

    /// A scope for delegated work, with the ordinal unset.
    ///
    /// The ordinal is a separate step because the constructor has nothing to draw one from.
    /// Chain [`Scope::numbered`] wherever an ordinal can be drawn.
    #[must_use]
    pub fn subagent(workspace_root: impl Into<PathBuf>) -> Self {
        Self::rooted(ScopeKind::Subagent, workspace_root)
    }

    fn rooted(kind: ScopeKind, workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            kind,
            workspace_root: workspace_root.into(),
            session: None,
            subagent: None,
        }
    }

    /// Ties the scope to a persisted conversation.
    #[must_use]
    pub fn in_session(mut self, session: SessionId) -> Self {
        self.session = Some(session);
        self
    }

    /// Names the ordinal a delegated scope's subagent is tracked under.
    ///
    /// The id is the ordinal the surfaces track subagents by, not
    /// [`trogonai_harness_types::SubagentId`]. `crate::subagent_adapter`'s equivalent draws its
    /// ordinal from `Tracer::next_subagent` and chains this on, so a child's hook firings and
    /// traced tool calls name the child. A scope that genuinely has no ordinal to draw stops at
    /// [`Scope::subagent`].
    ///
    /// Meant to be chained onto [`Scope::subagent`], the only constructor
    /// that reaches [`ScopeKind::Subagent`]. Debug builds assert the scope is
    /// already that kind, so the invariant this type protects -- an ordinal
    /// implies subagent kind, never the converse -- is a caller bug caught
    /// immediately rather than a state that silently ships.
    ///
    /// # Panics
    ///
    /// In debug builds, when `self` is not [`ScopeKind::Subagent`].
    #[must_use]
    pub fn numbered(mut self, subagent: u64) -> Self {
        debug_assert_eq!(
            self.kind,
            ScopeKind::Subagent,
            "an ordinal belongs only on a subagent-kind scope"
        );
        self.subagent = Some(subagent);
        self
    }

    /// The surface.
    #[must_use]
    pub const fn kind(&self) -> ScopeKind {
        self.kind
    }

    /// The workspace the turn is running against.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// The conversation, when the turn belongs to one.
    #[must_use]
    pub const fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The ordinal [`Scope::numbered`] set, which only a
    /// [`ScopeKind::Subagent`] scope has.
    #[must_use]
    pub const fn ordinal(&self) -> Option<u64> {
        self.subagent
    }
}

/// One hook firing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// Where it is firing.
    pub scope: Scope,
    /// The turn it is firing for, when a turn is under way.
    pub turn: Option<trogonai_harness_types::TurnId>,
}

impl Invocation {
    /// A firing outside any turn.
    #[must_use]
    pub const fn new(scope: Scope) -> Self {
        Self { scope, turn: None }
    }

    /// Names the turn this firing belongs to.
    #[must_use]
    pub const fn in_turn(mut self, turn: trogonai_harness_types::TurnId) -> Self {
        self.turn = Some(turn);
        self
    }
}

/// A registered handler's name.
///
/// Carries `runtime.validateHandlerName`'s rule rather than leaving it at the
/// registration call: the name reaches log lines and configuration keys, so a
/// name that was never checked is a name that gets checked by whoever reads it
/// last.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HandlerName(String);

/// A name that cannot be registered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidHandlerNameError {
    /// The name held no bytes.
    #[error("a handler name must not be empty")]
    Empty,
    /// The name was longer than [`MAX_HANDLER_NAME_BYTES`].
    #[error("a handler name may not exceed {MAX_HANDLER_NAME_BYTES} bytes, got {bytes}")]
    TooLong {
        /// Length of the rejected name.
        bytes: usize,
    },
    /// The name held something other than letters, digits, `.`, `_` or `-`.
    #[error("a handler name may not contain {:?}", char::from(*byte))]
    UnsupportedByte {
        /// The first byte that was not allowed.
        byte: u8,
    },
}

/// The name this error type had before error types carried the `Error` suffix.
pub type InvalidHandlerName = InvalidHandlerNameError;

impl HandlerName {
    /// Checks a candidate name.
    pub fn new(candidate: impl Into<String>) -> Result<Self, InvalidHandlerNameError> {
        let candidate = candidate.into();
        if candidate.is_empty() {
            return Err(InvalidHandlerNameError::Empty);
        }
        if candidate.len() > MAX_HANDLER_NAME_BYTES {
            return Err(InvalidHandlerNameError::TooLong { bytes: candidate.len() });
        }
        if let Some(byte) = candidate
            .bytes()
            .find(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(InvalidHandlerNameError::UnsupportedByte { byte });
        }
        Ok(Self(candidate))
    }

    /// Borrows the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Unwraps into the checked text.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for HandlerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for HandlerName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A handler that could not be registered.
///
/// An unusable name is [`InvalidHandlerNameError`], raised where a [`HandlerName`] is built rather
/// than where one is registered. And `RuntimeFrozen` described registering into a frozen
/// runtime, which freezing by consuming the runtime makes a compile error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a handler named `{name}` is already registered")]
pub struct DuplicateHandlerNameError {
    /// The contested name.
    pub name: HandlerName,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type DuplicateHandlerName = DuplicateHandlerNameError;

/// A handler that did not answer.
///
/// Nothing branches on the text; it exists so an operator reading a log learns which handler
/// broke and why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HandlerError {
    /// The handler errored.
    #[error("hook handler failed: {message}")]
    Failed {
        /// What the handler said went wrong.
        message: String,
    },
    /// The turn was cancelled while the handler was running.
    #[error("hook handler cancelled")]
    Cancelled,
}

/// A hook that can change what happens next did not produce a usable answer.
///
/// Every case names the handler responsible.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MutationDispatchError {
    /// A handler errored.
    #[error("handler `{name}` failed: {message}")]
    HandlerFailed {
        /// The handler.
        name: HandlerName,
        /// What it said.
        message: String,
    },
    /// A handler was cancelled.
    #[error("handler `{name}` was cancelled")]
    Cancelled {
        /// The handler.
        name: HandlerName,
    },
    /// A handler returned something that was not a JSON object.
    #[error("handler `{name}` returned output that is not a JSON object")]
    InvalidHandlerOutput {
        /// The handler.
        name: HandlerName,
    },
    /// A handler returned more bytes than the hook accepts.
    #[error("handler `{name}` returned {bytes} bytes, over the {limit} byte limit")]
    HandlerOutputTooLarge {
        /// The handler.
        name: HandlerName,
        /// What it returned.
        bytes: usize,
        /// What it may return.
        limit: usize,
    },
}

impl MutationDispatchError {
    /// Attributes a handler error to the handler that raised it.
    #[must_use]
    pub fn from_handler(name: HandlerName, error: HandlerError) -> Self {
        match error {
            HandlerError::Failed { message } => Self::HandlerFailed { name, message },
            HandlerError::Cancelled => Self::Cancelled { name },
        }
    }
}

/// What a `PreToolUse` handler is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreToolUseInput {
    /// The firing.
    pub invocation: Invocation,
    /// The step within the turn that wants the call.
    pub step: StepId,
    /// The call's identity.
    pub call_id: ToolCallId,
    /// The tool being called.
    pub tool: ToolName,
    /// The arguments exactly as the model produced them.
    pub arguments_json: String,
}

/// What a `PreToolUse` handler decides.
///
/// Owning it is what removes `PreToolUseOutcome.deinit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolUseAction {
    /// Run the call as the model asked for it.
    Unchanged,
    /// Run the call with these arguments instead.
    Rewrite {
        /// The replacement argument document.
        arguments_json: String,
    },
    /// Do not run the call.
    Block {
        /// What the model is told instead.
        reason: String,
    },
}

/// Anything registered on a hook.
///
/// The event is the list a handler was registered into and the context is the object itself, so
/// a name is all that is left to say.
pub trait Hook: Send + Sync {
    /// The name it is registered under.
    fn name(&self) -> &HandlerName;
}

/// Something that runs before a tool call.
#[async_trait]
pub trait PreToolUseHandler: Hook {
    /// Decides what happens to the call.
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError>;
}

/// What a `Stop` handler is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopInput {
    /// The firing.
    pub invocation: Invocation,
    /// The step that produced the candidate.
    pub step: StepId,
    /// What the model said.
    pub assistant_text: String,
    /// How the provider settled the turn.
    pub provider_disposition: Disposition,
    /// Whether asking for another step is possible at all.
    pub can_continue: bool,
}

/// What a `Stop` handler decides.
///
/// Stands for both `StopAction` and `StopOutcome`, for the same reason
/// [`PreToolUseAction`] does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopAction {
    /// Let the turn finish.
    Allow,
    /// Run one more step, carrying this context.
    ContinueOnce {
        /// What the continuation tells the model.
        context: String,
    },
}

/// Something that runs when a turn is about to finish.
#[async_trait]
pub trait StopHandler: Hook {
    /// Decides whether the turn finishes.
    async fn run(&self, input: StopInput) -> Result<StopAction, HandlerError>;
}

/// What a `PostTurnEnd` handler is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostTurnEndInput {
    /// The firing.
    pub invocation: Invocation,
    /// How the turn ended.
    pub outcome: TurnPresentationOutcome,
    /// How the provider settled it, when a provider was involved.
    pub provider_disposition: Option<Disposition>,
}

/// Something that runs after a turn is over.
///
/// It cannot change the outcome; the hook exists to observe one.
#[async_trait]
pub trait PostTurnEndHandler: Hook {
    /// Observes the finished turn.
    async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError>;
}

/// What is waiting on the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttentionKind {
    /// A tool call needs permission.
    Permission,
    /// A tool asked the user something.
    Question,
    /// A failed provider route needs a decision.
    RouteRecovery,
}

/// What an `AttentionRequired` handler is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionRequiredInput {
    /// The firing.
    pub invocation: Invocation,
    /// What is waiting.
    pub kind: AttentionKind,
}

/// Something that runs when a turn starts waiting on the user.
#[async_trait]
pub trait AttentionRequiredHandler: Hook {
    /// Observes the wait.
    async fn run(&self, input: AttentionRequiredInput) -> Result<(), HandlerError>;
}

/// What a `TurnStart` handler is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnStartInput {
    /// The firing, inside the turn that is starting.
    pub invocation: Invocation,
}

/// Something that runs when a turn begins.
///
/// It cannot stop the turn; the hook exists to observe one.
#[async_trait]
pub trait TurnStartHandler: Hook {
    /// Observes the starting turn.
    async fn run(&self, input: TurnStartInput) -> Result<(), HandlerError>;
}

/// What a `PrepareRequest` handler is shown: the instructions the turn is about to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareRequestInput {
    /// The firing, inside the turn being prepared.
    pub invocation: Invocation,
    /// The model the turn asks.
    pub model: String,
    /// The system prompt every request of the turn opens with.
    pub system_prompt: String,
    /// The guidance attached to the turn's user message.
    pub turn_guidance: String,
}

/// What a `PrepareRequest` handler decides.
///
/// A replaced system prompt is part of what a provider caches, so a handler that returns the same
/// text turn after turn keeps that cache; one that changes it every turn pays for the whole prefix
/// each time. Guidance that changes per turn belongs in `turn_guidance`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareRequestAction {
    /// Send the instructions as they are.
    Unchanged,
    /// Replace whichever pieces are given; a piece left as `None` is kept.
    Replace {
        /// The system prompt to send instead.
        system_prompt: Option<String>,
        /// The turn guidance to send instead.
        turn_guidance: Option<String>,
    },
}

/// Something that may rewrite a turn's instructions before the turn asks a model.
#[async_trait]
pub trait PrepareRequestHandler: Hook {
    /// Decides what the turn is sent.
    async fn run(&self, input: PrepareRequestInput) -> Result<PrepareRequestAction, HandlerError>;
}

/// What a `SessionStart` handler is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStartInput {
    /// The firing. Its scope names the session that became live.
    pub invocation: Invocation,
    /// Whether the session is on disk, so that resuming it by id would find it.
    ///
    /// A fresh session is not, until its first prompt is written; the hook
    /// fires again with `true` once it is.
    pub resumable: bool,
}

/// Something that runs when a session becomes the live one.
#[async_trait]
pub trait SessionStartHandler: Hook {
    /// Observes the session.
    async fn run(&self, input: SessionStartInput) -> Result<(), HandlerError>;
}

/// What a `SessionEnd` handler is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEndInput {
    /// The firing. Its scope names the session that is ending.
    pub invocation: Invocation,
}

/// Something that runs before the live session stops being live.
#[async_trait]
pub trait SessionEndHandler: Hook {
    /// Observes the ending session.
    async fn run(&self, input: SessionEndInput) -> Result<(), HandlerError>;
}

/// The message a hook-requested continuation sends to the model.
#[must_use]
pub fn continuation_message(context: &str) -> String {
    format!("{CONTINUATION_PREFIX}{context}")
}

/// Joins two pieces of user-visible `Stop` text with a single blank-free break.
///
/// An absent segment and an empty one are the same thing here, which is what the
/// reference means by `orelse ""`: either way there is nothing to separate.
#[must_use]
pub fn join_visible_segments(first: Option<&str>, second: Option<&str>) -> String {
    let earlier = first.unwrap_or_default();
    let later = second.unwrap_or_default();
    match (earlier.is_empty(), later.is_empty()) {
        (true, _) => later.to_owned(),
        (false, true) => earlier.to_owned(),
        (false, false) => format!("{earlier}\n{later}"),
    }
}

#[cfg(test)]
mod tests;
