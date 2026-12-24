//! What a tool is described as, and what it is handed when it runs.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use trogonai_harness_host::Host;
use trogonai_harness_types::{SessionId, ToolCallId, ToolName, TurnId};

use crate::permission_mode::PermissionMode;
use crate::permission_name::{PermissionName, PermissionSubject};

/// How dangerous a tool's effects are.
///
/// One enum makes that unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRisk {
    /// Observes without changing anything.
    ReadOnly,
    /// Changes state in a way that can be undone or reviewed first.
    Reversible,
    /// Changes state in a way that cannot be taken back.
    Irreversible,
}

impl ToolRisk {
    /// Whether the default `Auto` mode may run this without asking.
    #[must_use]
    pub fn is_auto_approvable(self) -> bool {
        matches!(self, Self::ReadOnly)
    }
}

/// What asking a person about a call is allowed to mean for this tool.
///
/// Separate from [`ToolRisk`], which says what a call does: two tools that both change nothing
/// can still differ on whether a prompt is the right thing to raise. `open_file` opens
/// something on the person's own screen, so a run that cannot reach them to ask has no answer
/// worth waiting for; `vision` is dispatched on the model's behalf and is only ever run once a
/// person has said yes, so a rule that would pre-approve it must not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    /// A rule may settle the call, and otherwise a person is asked.
    #[default]
    Standard,
    /// Only a person may settle the call; no rule pre-approves it.
    AskOnly,
    /// A call that would have to ask is refused instead.
    AutoDenyOnAsk,
}

/// What a tool's permission rules are matched against.
///
/// The tool declares this rather than the permission layer sniffing argument names, because
/// only the tool knows whether its `path` is a file it will read or a file it will create, and
/// the two resolve differently: one must already exist, the other is judged by the directory it
/// lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionTarget {
    /// The tool's own name, for tools whose arguments name nothing to scope to.
    #[default]
    ToolName,
    /// A `path` argument that must already exist.
    PathExisting,
    /// A `path` argument defaulting to the workspace root when absent or `.`.
    PathOptionalExisting,
    /// The parent directory a `path` argument will be created in.
    PathCreateParent,
    /// The parent directory of an existing `path` argument.
    PathExistingParent,
    /// A `command` argument, scoped to the directory it runs in.
    CommandCwd,
    /// A `url` argument, taken verbatim.
    Url,
}

/// Which sort of entry one of a call's targets is.
///
/// Two answers, because what reads this is deciding whether the turn context already carries
/// the entry, and a directory and a file are gathered differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetEntryKind {
    /// A single file.
    File,
    /// A directory and what it holds.
    Directory,
}

/// Which of a call's targets is the entry, when it has to be looked at.
///
/// Naming the two cases is the same rule without the position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedEntry {
    /// The one thing the call is about, and the call names only it.
    Only,
    /// Where a move reads from.
    Source,
}

/// What kind of entries a call to this tool names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetEntries {
    /// Nothing this tool's arguments name is an entry worth tracking.
    #[default]
    Untracked,
    /// Every target the call names is an entry of this kind.
    Every(TargetEntryKind),
    /// One entry, of whatever kind is at the path right now.
    Observed(ObservedEntry),
}

/// What the model is told about a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Registered name.
    pub name: ToolName,
    /// One-line purpose, sent to the provider.
    pub description: String,
    /// JSON Schema for the arguments.
    pub input_schema: serde_json::Value,
    /// Effect classification.
    pub risk: ToolRisk,
    /// What the permission rules are matched against.
    ///
    /// Defaulted when absent so a spec written before this field, or by an
    /// external server that does not know about it, is judged by tool name
    /// rather than rejected.
    #[serde(default)]
    pub permission_target: PermissionTarget,
    /// The permission category this tool's calls are filed under, when its name does not say.
    ///
    /// A tool playing a role under a name of its own, such as an `edit` that changes files the
    /// way `edit_file` does, declares the category so the rules written for that role hold it
    /// too. Omitted from the serialized spec when absent, so a tool that declares none is
    /// written exactly as it was before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_category: Option<PermissionName>,
}

/// Why a result held out of the transcript could not be read back.
///
/// Both states are here: the one the model is given advice about, and the word for every other.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolResultError {
    /// Nothing is held under that handle.
    #[error("ResultHandleNotFound")]
    HandleNotFound,
    /// The store refused, in the word it refused with.
    #[error("{0}")]
    Refused(String),
}

/// The name this error type had before error types carried the `Error` suffix.
pub type ToolResultFailure = ToolResultError;

/// The active session facts a host can make available to an opted-in shell.
pub struct ShellSession {
    /// Absolute location of the session's event log.
    pub log: std::path::PathBuf,
    /// Public provider route name.
    pub provider: String,
    /// Model selected by the session.
    pub model: String,
    /// Named reasoning preference, if one was selected.
    pub reasoning: Option<String>,
}

/// Where a session holds the results too large to keep in its transcript.
///
/// A trait because the store belongs to `trogonai-harness-session`, which is built on this
/// crate: a tool that goes back for a stored result cannot name the type that holds it.
#[async_trait]
pub trait ToolResultStore: Send + Sync {
    /// Facts the host chose to share with this shell call.
    fn shell_session(&self) -> Option<&ShellSession> {
        None
    }

    /// Opens only this session's private shell output directory.
    ///
    /// # Errors
    ///
    /// Returns a refusal if the host did not grant private output storage.
    async fn bash_output_directory(
        &self,
    ) -> Result<(trogonai_harness_host::private_state::PrivateStore, std::path::PathBuf), ToolResultError> {
        Err(ToolResultError::Refused("no private shell output directory".to_owned()))
    }

    /// A window onto a stored result, framed so the model can ask for the next.
    ///
    /// # Errors
    ///
    /// Returns [`ToolResultError`] when nothing is held under the handle or
    /// the store refuses.
    async fn read_window(&self, handle: &str, start_byte: usize, byte_count: usize) -> Result<String, ToolResultError>;

    /// Every line of a stored result carrying `query`, numbered.
    ///
    /// # Errors
    ///
    /// Returns [`ToolResultError`] when nothing is held under the handle or
    /// the store refuses.
    async fn search(&self, handle: &str, query: &str) -> Result<String, ToolResultError>;
}

/// Everything a tool needs from its surroundings.
///
/// Passing the [`Host`] rather than letting tools call `std::fs` is what keeps
/// them usable under WASM, and lets tests observe every effect.
pub struct ToolContext {
    /// Host capabilities.
    pub host: Host,
    /// Session this call belongs to.
    pub session_id: SessionId,
    /// The call being served.
    pub call_id: ToolCallId,
    /// Active permission mode.
    pub mode: PermissionMode,
    /// Workspace roots, in precedence order. The first is the primary workspace.
    pub workspace_roots: Vec<std::path::PathBuf>,
    /// The home directory a `~` path expands against, when the host has one.
    ///
    /// Here it arrives with the call, because a tool that ran under WASM has no process
    /// environment to read and a test that wants to know what `~` did should not have to change
    /// the one the runner is in. `None` is a host that cannot answer the question, and a `~`
    /// path is then refused rather than guessed at.
    pub home: Option<std::path::PathBuf>,
    /// Where this session holds the results too large to keep in its transcript.
    ///
    /// `None` is a call with no session store behind it, which is what a tool
    /// asked to read one back has to say rather than guess at.
    pub tool_result_store: Option<std::sync::Arc<dyn ToolResultStore>>,
    /// Asks whatever holds the other end of this call's cancellation to stop.
    pub cancel: trogonai_harness_host::cancel::CancelToken,
    /// This call's span, when the turn reports telemetry: what a tool that
    /// reaches another service names as the parent of the work it asks for,
    /// so that service's spans join the turn's trace.
    pub trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
}

impl ToolContext {
    /// The same surroundings, serving another call.
    ///
    /// The span does not carry over: it belongs to the call it was made for,
    /// and the other call's comes with [`Self::with_trace_parent`].
    #[must_use]
    pub fn for_call(&self, call_id: ToolCallId) -> Self {
        Self {
            host: self.host.clone(),
            session_id: self.session_id.clone(),
            call_id,
            mode: self.mode,
            workspace_roots: self.workspace_roots.clone(),
            home: self.home.clone(),
            tool_result_store: self.tool_result_store.clone(),
            cancel: self.cancel.clone(),
            trace_parent: None,
        }
    }

    /// The same context, with `span` as the call's span.
    #[must_use]
    pub fn with_trace_parent(mut self, span: Option<trogonai_harness_telemetry::SpanContext>) -> Self {
        self.trace_parent = span;
        self
    }

    /// The primary workspace root, when one is configured.
    #[must_use]
    pub fn primary_root(&self) -> Option<&std::path::Path> {
        self.workspace_roots.first().map(std::path::PathBuf::as_path)
    }
}

/// Host-bound limits and turn identity attached after admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdmittedToolInvocation {
    /// Turn that admitted the call.
    pub turn_id: TurnId,
    /// Exact byte length of the serialized input crossing the boundary.
    pub input_bytes: std::num::NonZeroU64,
    /// Maximum result bytes accepted by the caller.
    pub max_result_bytes: std::num::NonZeroU64,
    /// Host-clock deadline when the caller has one.
    pub deadline: Option<ToolDeadline>,
}

/// When a host tool call must finish, on the host's monotonic clock.
///
/// Read through [`trogonai_harness_host::Clock::elapsed`] rather than `std::time::Instant`,
/// which panics on the component target, where the host owns every clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ToolDeadline(std::time::Duration);

impl ToolDeadline {
    /// A deadline `budget` after the moment `clock` reads now.
    #[must_use]
    pub fn after(clock: &dyn trogonai_harness_host::Clock, budget: std::time::Duration) -> Self {
        Self(clock.elapsed().saturating_add(budget))
    }

    /// How much of the budget is still ahead of `clock`.
    #[must_use]
    pub fn remaining(self, clock: &dyn trogonai_harness_host::Clock) -> std::time::Duration {
        self.0.saturating_sub(clock.elapsed())
    }
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext")
            .field("session_id", &self.session_id)
            .field("call_id", &self.call_id)
            .field("mode", &self.mode)
            .field("workspace_roots", &self.workspace_roots)
            .field("home", &self.home)
            .field("tool_result_store", &self.tool_result_store.is_some())
            .field("cancel", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl PermissionSubject for ToolSpec {
    fn subject_name(&self) -> &ToolName {
        &self.name
    }

    fn declared_permission(&self) -> Option<&PermissionName> {
        self.permission_category.as_ref()
    }
}

#[cfg(test)]
mod tests;
