//! What the agent loop hands an executor, and what it gets back.

use crate::parallel_execution::ToolRunError;
use std::sync::Arc;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_permissions::grant::SessionGrants;

use trogonai_harness_contracts::ModelContentKind;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::session_state::SessionPermissions;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, ToolExecutionAuthority};
use trogonai_harness_tooling::command_replay::Capture;
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;
use trogonai_harness_types::chat::{ImageAttachment, Message, ToolCall};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::notice::SemanticNotice;
use trogonai_harness_types::tokens::ToolUsage;
use trogonai_harness_types::web::{WebFetchCompletion, WebSearchCompletion};
use trogonai_harness_types::{ToolImage, ToolLifecycleId, ToolOutputFragment, UnixMillis};

/// The authority a child action runs under, read again just before it acts.
///
/// A main-agent request leaves this unset and keeps the authority it started
/// with. A child's authority can be revised between two of its own tool calls,
/// so it travels with the call rather than with the loop.
///
/// This owns them instead: an authority is minted once per action and read a handful of times,
/// so the copies are cheap next to the lifetime rule they replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveToolAuthority {
    /// Which revision of the authority this is.
    pub generation: u64,
    /// The root the child is acting on behalf of.
    pub root_id: String,
    /// The tools the child may call.
    pub tools: Vec<String>,
    /// The integrations the child may reach.
    pub integrations: Vec<String>,
    /// The rules in force for the child.
    pub rules: PermissionRuleSet,
    /// What the person has already allowed this session.
    pub grants: SessionGrants,
    /// The session's permission engine, when the child shares one.
    pub permission_state: Option<Arc<SessionPermissions>>,
    /// How much the child asks before acting.
    pub permission_mode: PermissionMode,
}

impl LiveToolAuthority {
    /// An authority that shares no permission state and holds no tools.
    #[must_use]
    pub fn new(generation: u64, root_id: impl Into<String>, permission_mode: PermissionMode) -> Self {
        Self {
            generation,
            root_id: root_id.into(),
            tools: Vec::new(),
            integrations: Vec::new(),
            rules: PermissionRuleSet::default(),
            grants: SessionGrants::new(),
            permission_state: None,
            permission_mode,
        }
    }
}

/// Whether a tool call did what it was asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ToolExecutionStatus {
    /// The call did what it was asked.
    #[default]
    Success,
    /// The call did not.
    Failure,
}

impl ToolExecutionStatus {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
        }
    }
}

/// Machine-readable provenance for a failed tool execution.
///
/// Downstream diagnostics use this to distinguish a denial from a failure of
/// an already-authorized execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ToolFailureKind {
    /// Producer did not declare a kind.
    #[default]
    None,
    /// The action was not authorized to execute.
    Denied,
    /// Authorized execution failed before any effect.
    Preflight,
    /// Authorized execution failed at the effect boundary.
    Apply,
}

/// What a call that produced no result at all becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionFault {
    /// The turn was stopping, and the call was stopped part-way through.
    Cancelled,
    /// The turn was stopping, and the call never started.
    CancelledBeforeStarting,
    /// Nothing asked the turn to stop, so the call simply failed.
    Failed,
}

impl ExecutionFault {
    /// What the call that produced this error becomes.
    #[must_use]
    pub const fn of(error: &ToolRunError, turn_cancelled: bool) -> Self {
        if !turn_cancelled {
            return Self::Failed;
        }
        match error {
            ToolRunError::Cancelled => Self::Cancelled,
            ToolRunError::CancelledBeforeExecution => Self::CancelledBeforeStarting,
            ToolRunError::Failed(_) => Self::Failed,
        }
    }

    /// Whether this is the turn stopping rather than the call going wrong.
    #[must_use]
    pub const fn is_cancellation(self) -> bool {
        matches!(self, Self::Cancelled | Self::CancelledBeforeStarting)
    }

    /// Whether the attempt that hit this ever actually ran.
    #[must_use]
    pub const fn retry_started(self) -> bool {
        !matches!(self, Self::CancelledBeforeStarting)
    }
}

/// A child action held while it is checked against a newer authority.
///
/// Keeps the exact authority the action was admitted under and how a person
/// answered, because a revalidation that reconstructed either would be answering
/// about a different action.
#[derive(Debug)]
pub enum LivePermissionRevalidation<'a> {
    /// An ordinary action.
    Action {
        /// What the action was admitted to do.
        authority: ToolExecutionAuthority<'a>,
        /// Whether a person answered, and how durably.
        human_approval: HumanApprovalProvenance,
    },
}

/// A tool result that arrives after the call it belongs to has returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredToolCompletion {
    /// The transport call this completes.
    pub transport_id: String,
    /// What to tell the model.
    pub content_text: String,
    /// What to record about the command, when it was one.
    pub command_result_json: Option<String>,
}

impl DeferredToolCompletion {
    /// A completion for one transport call.
    #[must_use]
    pub fn new(transport_id: impl Into<String>, content_text: impl Into<String>) -> Self {
        Self {
            transport_id: transport_id.into(),
            content_text: content_text.into(),
            command_result_json: None,
        }
    }
}

/// Whether the result reached the surface the model is watching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportPublicationOutcome {
    /// It reached the surface.
    Published,
    /// It did not.
    Failed,
}

impl TransportPublicationOutcome {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Failed => "failed",
        }
    }
}

/// Whether a result reached a surface that is not the model's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecondarySinkOutcome {
    /// There was nothing to send there.
    Skipped,
    /// It reached the surface.
    Published,
    /// It did not.
    Failed,
}

impl SecondarySinkOutcome {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Published => "published",
            Self::Failed => "failed",
        }
    }
}

/// What became of the surfaces beyond the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SecondaryPublicationReport {
    /// What became of the change preview.
    pub diff: SecondarySinkOutcome,
    /// What became of the change record.
    pub tracker: SecondarySinkOutcome,
}

impl SecondaryPublicationReport {
    /// Whether a surface that had something to show failed to show it.
    #[must_use]
    pub fn degraded(self) -> bool {
        self.diff == SecondarySinkOutcome::Failed || self.tracker == SecondarySinkOutcome::Failed
    }
}

/// The dynamic tool a call resolved to, and the schema it resolved against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedDynamicTool {
    /// The tool that was selected.
    pub name: String,
    /// The schema it was advertised with.
    pub schema_json: String,
    /// Which catalog publication the schema came from, when the runtime vouched
    /// for one.
    pub mcp_binding: Option<trogonai_harness_types::McpToolBinding>,
}

/// The MCP tools a turn offers from its first request, and whether they are all of them.
///
/// Built with [`UpfrontMcpTools::offered`], so whether the set is complete follows from what
/// was offered rather than from each host remembering to clear a flag for every tool it dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpfrontMcpTools {
    /// The tools offered, each already selected.
    pub(crate) tools: Vec<SelectedDynamicTool>,
    /// No MCP tool is left behind search, so the turn need not offer search for them. The
    /// default is `false`: a host that cannot say keeps search.
    pub(crate) complete: bool,
}

impl UpfrontMcpTools {
    /// The `tools` a host offers out of the `chosen` its catalog picked for the first request.
    ///
    /// Complete only when the catalog left nothing behind search (`catalog_complete`) and the host
    /// offered every tool it picked: a tool the host dropped is only reachable through search.
    #[must_use]
    pub fn offered(tools: Vec<SelectedDynamicTool>, chosen: usize, catalog_complete: bool) -> Self {
        let complete = catalog_complete && tools.len() == chosen;
        Self { tools, complete }
    }

    /// The tools offered, each already selected.
    #[must_use]
    pub fn tools(&self) -> &[SelectedDynamicTool] {
        &self.tools
    }

    /// Whether no MCP tool is left behind search once `recorded` of [`Self::tools`] made it into
    /// the turn.
    #[must_use]
    pub fn complete_with(&self, recorded: usize) -> bool {
        self.complete && recorded == self.tools.len()
    }
}

/// Everything one tool call produced.
#[derive(Debug)]
pub struct ToolExecutionResult {
    /// What the model is told.
    pub model_output: String,
    /// Complete text awaiting actual writable-session result retention.
    pub durable_text: Option<trogonai_harness_types::DurableToolText>,
    /// Images delivered beside the model-facing text.
    pub images: Vec<ToolImage>,
    /// Structured values and resource links retained beside the text projection.
    pub output_fragments: Vec<ToolOutputFragment>,
    /// Whether the call did what it was asked.
    pub status: ToolExecutionStatus,
    /// Whether the call was stopped rather than finished.
    pub cancelled: bool,
    /// Whether the call was refused by a permission rule rather than run.
    pub denied: bool,
    /// A short machine-readable reason, when the status alone is not enough.
    pub status_detail: Option<String>,
    /// Why this failure happened, when the producer declared one.
    pub failure_kind: ToolFailureKind,
    /// The change this call made, for a surface that shows changes.
    pub diff_entry: Option<DiffEntryPayload>,
    /// Whether the turn ends here rather than going back to the model.
    pub finish_turn: bool,
    /// A line for the session record.
    pub system_notice: Option<String>,
    /// A line for the person watching.
    pub interactive_notice: Option<SemanticNotice>,
    /// Lines the next request carries back to the model.
    pub context_notices: Vec<String>,
    /// What to record about the command, when it was one.
    pub command_result_json: Option<String>,
    /// What became of the command, for a call that ran one for a code-mode
    /// program.
    pub command_run: Option<trogonai_harness_contracts::CommandRun>,
    /// What a web search found.
    pub web_search_completion: Option<WebSearchCompletion>,
    /// What a web fetch found.
    pub web_fetch_completion: Option<WebFetchCompletion>,
    /// Every request the call sent out to the network, failed ones included.
    pub network_calls: Vec<trogonai_harness_types::web::ToolNetworkCall>,
    /// Terminal status facts for a finished subagent child.
    pub subagent_completion: Option<trogonai_harness_types::SubagentStatus>,
    /// What a nested model call spent.
    pub inner_usage: Option<ToolUsage>,
    /// The dynamic tool this call resolved to.
    pub selected_dynamic_tool: Option<SelectedDynamicTool>,
    /// The Agent Skill this call loaded, or the resource of one it read.
    pub skill: Option<trogonai_harness_types::skill_use::SkillUse>,
    /// Dynamic tools this call retired from the turn's advertisement.
    pub retired_dynamic_tool_names: Vec<String>,
    /// What the session should remember about this result.
    pub tool_result_memory: Option<ToolResultMemory>,
    /// What the session should remember about the call that produced it.
    pub prepared_result_memory: Option<ToolResultMemory>,
    /// The file change this call committed.
    pub committed_file_handoff: Option<Box<CommittedFileHandoff>>,
    /// The result that has not arrived yet.
    pub deferred_tool_completion: Option<DeferredToolCompletion>,
    /// The accepted bytes of this call, for a later replay or a retry.
    pub command_replay_capture: Option<Box<Capture>>,
    /// What the model is told this result was, when it is not ordinary.
    pub model_content_kind: ModelContentKind,
    /// Calls a code-mode program made that were refused for what they asked,
    /// for the turn to hold against a repeat.
    pub script_refusals: Vec<crate::script_refusal::ScriptRefusal>,
    /// What a code-mode program changed, for the turn to publish and to keep
    /// when it is stopped.
    pub script_changes: crate::script_run::ScriptChanges,
}

pub(crate) use crate::constants::CANCELLED_OUTPUT;

impl ToolExecutionResult {
    /// A call that did what it was asked, and said this.
    #[must_use]
    pub fn success(model_output: impl Into<String>) -> Self {
        Self {
            model_output: model_output.into(),
            durable_text: None,
            images: Vec::new(),
            output_fragments: Vec::new(),
            status: ToolExecutionStatus::Success,
            cancelled: false,
            denied: false,
            status_detail: None,
            failure_kind: ToolFailureKind::None,
            diff_entry: None,
            finish_turn: false,
            system_notice: None,
            interactive_notice: None,
            context_notices: Vec::new(),
            command_result_json: None,
            command_run: None,
            web_search_completion: None,
            web_fetch_completion: None,
            network_calls: Vec::new(),
            subagent_completion: None,
            inner_usage: None,
            selected_dynamic_tool: None,
            skill: None,
            retired_dynamic_tool_names: Vec::new(),
            tool_result_memory: None,
            prepared_result_memory: None,
            committed_file_handoff: None,
            deferred_tool_completion: None,
            command_replay_capture: None,
            model_content_kind: ModelContentKind::default(),
            script_refusals: Vec::new(),
            script_changes: crate::script_run::ScriptChanges::default(),
        }
    }

    /// A call that did not, and said this.
    #[must_use]
    pub fn failure(model_output: impl Into<String>) -> Self {
        Self {
            status: ToolExecutionStatus::Failure,
            ..Self::success(model_output)
        }
    }

    /// A call that was refused: marked denied in both the permission accounting
    /// and its failure kind, so the row and the durable record agree.
    #[must_use]
    pub fn denied(model_output: impl Into<String>) -> Self {
        Self {
            denied: true,
            failure_kind: ToolFailureKind::Denied,
            ..Self::failure(model_output)
        }
    }

    /// Whether a call that ran was refused rather than failed: the host or the
    /// tool said no after admission, for example at commit time.
    #[must_use]
    pub fn was_denied(&self) -> bool {
        !self.cancelled
            && self.status == ToolExecutionStatus::Failure
            && (self.denied || self.failure_kind == ToolFailureKind::Denied)
    }

    /// A call the turn was cancelled out from under.
    #[must_use]
    pub fn cancelled() -> Self {
        Self {
            cancelled: true,
            ..Self::failure(CANCELLED_OUTPUT)
        }
    }

    /// What a host that cannot run tools at all answers with.
    #[must_use]
    pub fn unavailable_host() -> Self {
        Self::failure("Tools are unavailable in the current JavaScript host.")
    }
}

/// Everything one tool call needs to run.
#[derive(Debug)]
pub struct ToolExecutionRequest<'a> {
    /// The call as the model wrote it.
    pub call: ToolCall,
    /// What the call was admitted to do.
    pub authority: ToolExecutionAuthority<'a>,
    /// What the root user asked for, for a child acting on their behalf.
    ///
    /// Never written from a prompt the assistant authored.
    pub root_user_intent_context: &'a str,
    /// What the root user said, in the order they said it.
    pub root_user_messages: &'a [String],
    /// Whether the root user's side of the conversation is complete.
    pub root_user_evidence_complete: bool,
    /// The images this call may read.
    pub authorized_image_catalog: &'a [ImageAttachment],
    /// What has happened in the turn so far.
    pub current_turn_messages: &'a [Message],
    /// What the person has already allowed this session.
    pub session_grants: &'a SessionGrants,
    /// The authority a child action was refreshed with.
    pub live_authority: Option<LiveToolAuthority>,
    /// The dynamic tools the model was shown.
    pub advertised_dynamic_tool_names: &'a [String],
    /// The definition each advertised MCP tool had when the model was shown it.
    pub advertised_mcp_bindings: &'a [(String, trogonai_harness_types::McpToolBinding)],
    /// How much of the result the model is given.
    pub max_tool_result_bytes: usize,
    /// Whether the loop has already classified this exact call.
    pub classification_complete: bool,
    /// When the first attempt's timeout started, for a broader retry.
    pub command_timeout_started_at: Option<UnixMillis>,
    /// The accepted bytes of the first attempt, for a reactive retry.
    pub command_replay_capture: Option<Box<Capture>>,
    /// Whether the first attempt lost bytes it could not spool.
    pub command_replay_unavailable: bool,
    /// The status row streamed output belongs to, for an interactive call.
    pub lifecycle_id: Option<ToolLifecycleId>,
    /// Who decides whether a call this one makes in turn may run, when the
    /// turn has someone to ask.
    pub approver: Option<NestedCallApprover<'a>>,
    /// Who approved the call, when it is a retained file change the host
    /// commits on that approval's say-so.
    pub mutation_approver: Option<trogonai_harness_contracts::MutationApprover>,
    /// The call's span, when the turn reports telemetry, for the host to put
    /// on the call's [`trogonai_harness_contracts::tool::ToolContext`].
    pub trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
}

/// Who decides whether a call a running tool makes in turn may run, such as
/// one of a code-mode program's: the same approver the turn asks about the
/// model's own calls, so the program's calls meet the same rules, grants and
/// person.
///
/// A call under live authority, such as a subagent's, carries that authority
/// so the calls it makes are judged against the same rules, mode and grants.
#[derive(Clone, Copy)]
pub struct NestedCallApprover<'a> {
    /// The turn's approver.
    pub permission: &'a dyn crate::step_run::CallPermission,
    /// The live authority the outer call was admitted under, if any.
    pub authority: Option<&'a crate::runtime_deps::ResolvedLiveToolAuthority>,
    /// What a call that changes a file is prepared and judged with, so it goes
    /// through what a direct one does. Without it such a call is refused.
    pub changes: Option<crate::change_admission::NestedChanges<'a>>,
}

impl std::fmt::Debug for NestedCallApprover<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NestedCallApprover")
            .field("live_authority", &self.authority.is_some())
            .field("changes", &self.changes.is_some())
            .finish_non_exhaustive()
    }
}

impl<'a> ToolExecutionRequest<'a> {
    /// The definition the model was shown for the MCP tool this call names.
    #[must_use]
    pub fn advertised_mcp_binding(&self) -> Option<trogonai_harness_types::McpToolBinding> {
        self.advertised_mcp_bindings
            .iter()
            .find_map(|(name, binding)| (name == self.call.name.as_str()).then_some(*binding))
    }

    /// A first attempt at one call, with nothing carried over.
    #[must_use]
    pub const fn new(
        call: ToolCall,
        authority: ToolExecutionAuthority<'a>,
        session_grants: &'a SessionGrants,
        advertised_dynamic_tool_names: &'a [String],
        max_tool_result_bytes: usize,
    ) -> Self {
        Self {
            call,
            authority,
            root_user_intent_context: "",
            root_user_messages: &[],
            root_user_evidence_complete: false,
            authorized_image_catalog: &[],
            current_turn_messages: &[],
            session_grants,
            live_authority: None,
            advertised_dynamic_tool_names,
            advertised_mcp_bindings: &[],
            max_tool_result_bytes,
            classification_complete: false,
            command_timeout_started_at: None,
            command_replay_capture: None,
            command_replay_unavailable: false,
            lifecycle_id: None,
            approver: None,
            mutation_approver: None,
            trace_parent: None,
        }
    }
}

/// Whether a call the model wrote can be run at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallValidationResult {
    /// No tool by that name is registered.
    NotRegistered,
    /// The call can be run.
    Valid,
    /// The call cannot be run, for this reason.
    Failure(String),
}

#[cfg(test)]
mod tests;
