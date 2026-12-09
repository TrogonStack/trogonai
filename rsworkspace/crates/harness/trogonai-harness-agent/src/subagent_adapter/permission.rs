//! What a child's tool call is judged against, and under what name.

use std::sync::Arc;

use trogonai_harness_mcp::runtime::{Access, DynamicToolCaller};
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_permissions::target::CallTarget;
use trogonai_harness_tooling::command_admission::PermissionOutcome;
use trogonai_harness_tooling::mcp_registry::{Resolution, resolve};
use trogonai_harness_tooling::{
    CallJudgement, CallTargetError, CommandHost, DynamicToolCatalog, FileMutationPreflight, ResolvedAdmission,
    RevalidationError, prepared_file_mutation_outcome, revalidate_live_action,
};
use trogonai_harness_types::{ToolCall, ToolName};

use crate::tool_contracts::{LivePermissionRevalidation, LiveToolAuthority};
use crate::tool_runtime::ToolMachine;

use super::tools::ChildTools;

/// The dynamic MCP tools one model step both selected and can reach.
///
/// Neither half is safe alone on a permission path. Trusting the advertised list would let a
/// model name a tool into existence; trusting the runtime would make a server's whole catalogue
/// reachable without the model having selected anything.
///
/// It asks that question through [`trogonai_harness_tooling::mcp_registry::resolve`], the same
/// function `crate::tool_runtime::validate_tool_call` dispatches on, rather than
/// through a second copy of the conjunction. That is the point of it: if
/// permission answered "available" where dispatch answers "unsupported", or the
/// reverse, a call would be judged under rules that do not describe what runs.
/// One function cannot disagree with itself.
///
/// This is not [`trogonai_harness_tooling::AdvertisedDynamicTools`], which asks the same
/// question of a `trogonai_harness_mcp::runtime::RuntimeCapabilities`. Nothing in this
/// workspace constructs one of those yet, and what a child actually holds is the
/// caller on its [`ToolMachine`]. The narrowing that follows is the one
/// `trogonai_harness_tooling::mcp_registry` already documents in its header: "is there a
/// caller" stands in for "does the runtime hold this name", because
/// [`DynamicToolCaller`] has no per-name membership question to ask.
pub struct SelectedDynamicTools<'call> {
    advertised: &'call [String],
    caller: Option<&'call Arc<dyn DynamicToolCaller>>,
    access: Access<'call>,
}

impl<'call> SelectedDynamicTools<'call> {
    /// The dynamic tools `advertised` to a model step running against `machine`.
    #[must_use]
    pub const fn new(machine: &'call ToolMachine<'call>, advertised: &'call [String]) -> Self {
        Self {
            advertised,
            caller: machine.dynamic_tools,
            access: Access::Unrestricted,
        }
    }
    /// Narrows availability to the child's captured and live MCP authority.
    #[must_use]
    pub const fn with_access(mut self, access: Access<'call>) -> Self {
        self.access = access;
        self
    }
}

impl std::fmt::Debug for SelectedDynamicTools<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedDynamicTools")
            .field("advertised", &self.advertised)
            .field("caller", &self.caller.is_some())
            .finish()
    }
}

#[async_trait::async_trait(?Send)]
impl DynamicToolCatalog for SelectedDynamicTools<'_> {
    async fn is_available(&self, name: &ToolName) -> bool {
        match self.access {
            Access::Disabled => return false,
            Access::Scoped(scope) => {
                if trogonai_harness_mcp::server_runtime::access_guard::authorize_live_access(
                    self.access,
                    scope.captured.runtime_generation,
                    trogonai_harness_mcp::access_policy::Target::Tool(name.as_str()),
                )
                .await
                .is_err()
                {
                    return false;
                }
            }
            Access::Unrestricted => {}
        }
        let advertised: Vec<&str> = self.advertised.iter().map(String::as_str).collect();
        matches!(
            resolve(&advertised, self.caller, name.as_str()),
            Resolution::Registered(_)
        )
    }

    /// Nothing, because a child has no catalogue to read one out of.
    ///
    /// A [`ToolMachine`] carries something to CALL a dynamic tool with and nothing to ask about
    /// one, so there is no schema to return rather than a schema this declines to fetch. It is
    /// off this file's path either way: judging a call consults
    /// [`DynamicToolCatalog::is_available`] and nothing else.
    async fn schema(&self, _name: &ToolName) -> Option<String> {
        None
    }
}

impl ChildTools<'_> {
    /// The target `name` is judged against, with `advertised` as this step's set.
    ///
    /// Everything else about how a call is judged belongs to whoever built the judgement and is
    /// not this function's to change.
    ///
    /// `arguments` is taken already parsed, as [`CallJudgement::live_authority_target`] takes
    /// it.
    ///
    /// # Errors
    ///
    /// Returns [`CallTargetError`] for whatever
    /// [`CallJudgement::live_authority_target`] ran into.
    pub async fn permission_target_for_call(
        &self,
        judgement: CallJudgement<'_>,
        advertised: &[String],
        name: &ToolName,
        arguments: &serde_json::Value,
    ) -> Result<CallTarget, CallTargetError> {
        let dynamic = SelectedDynamicTools::new(self.machine(), advertised).with_access(self.access());
        let mut judgement = judgement;
        judgement.dynamic = &dynamic;
        judgement.live_authority_target(name, arguments).await
    }
}

impl<'call> ChildTools<'call> {
    /// What this child's calls are admitted against for one model step.
    ///
    /// `base` is everything the caller settled about the session, `advertised`
    /// is the set this step selected, and `live` is the authority the child was
    /// handed for this call, when it was handed one. The names arrive as an
    /// argument for the same reason they do in
    /// [`ChildTools::permission_target_for_call`], and the child's own stored
    /// set is unreachable from here.
    #[must_use]
    pub fn admission<'step>(
        &self,
        base: ResolvedAdmission<'step>,
        advertised: &'step [String],
        live: Option<&'step LiveToolAuthority>,
    ) -> ChildAdmission<'step>
    where
        'call: 'step,
    {
        let host = base.judgement.command;
        ChildAdmission {
            dynamic: SelectedDynamicTools::new(
                self.machine(),
                live.map_or(advertised, |authority| authority.integrations.as_slice()),
            )
            .with_access(self.access()),
            command: CommandHost {
                workspace_root: host.workspace_root,

                resolver: host.resolver,

                target_os: host.target_os,
                login_shell: host.login_shell,
            },
            base,
            live,
        }
    }
}

/// What a child's call is admitted against, with its live authority applied.
///
/// That fusion also fixes the precedence in the type rather than in the order of
/// two statements: a child with a live authority is judged against the
/// authority's integrations, and the set the orchestrator passed for this step
/// is discarded. Without a live authority the passed set is what stands.
///
/// A surface that can ask reads that and asks.
pub struct ChildAdmission<'call> {
    dynamic: SelectedDynamicTools<'call>,
    command: CommandHost<'call>,
    base: ResolvedAdmission<'call>,
    live: Option<&'call LiveToolAuthority>,
}

impl std::fmt::Debug for ChildAdmission<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChildAdmission")
            .field("dynamic", &self.dynamic)
            .field("live", &self.live.is_some())
            .finish_non_exhaustive()
    }
}

impl<'call> ChildAdmission<'call> {
    /// The judgement this admission is read against.
    ///
    /// Everything but the two overridden fields is the one the caller built.
    /// Written out rather than updated from it, because the fields left alone
    /// are the fields a live authority has no opinion about, and a struct update
    /// would let a new field join them without anyone deciding that.
    fn judgement(&self) -> CallJudgement<'_> {
        CallJudgement {
            registry: self.base.judgement.registry,
            targets: self.base.judgement.targets,
            context: self.base.judgement.context,
            command: &self.command,
            dynamic: &self.dynamic,
        }
    }

    /// The admission itself, over a judgement the caller is holding.
    ///
    /// `permission_mode` is not among the five: the mode stays the one the caller passed, even
    /// when a live authority carries one of its own.
    ///
    /// A live authority overrides unconditionally, so one that carries no permission state
    /// clears the state the caller had.
    fn resolved<'view>(&'view self, judgement: &'view CallJudgement<'view>) -> ResolvedAdmission<'view> {
        ResolvedAdmission {
            judgement,
            rules: self.live.map_or(self.base.rules, |authority| &authority.rules),
            scope: self.base.scope,
            grants: self.live.map_or(self.base.grants, |authority| &authority.grants),
            state: self
                .live
                .map_or(self.base.state, |authority| authority.permission_state.as_deref()),
            answered_now: None,
            review: self.base.review,
            sandbox_default: self.base.sandbox_default,
            mode: self.base.mode,
        }
    }

    /// What a call may do, or why it may not.
    ///
    /// Re-reading a held action through the ordinary ladder would answer about the call rather
    /// than about the approval somebody already gave it.
    ///
    /// # Errors
    ///
    /// Returns [`RevalidationError`] when the ladder cannot settle the call, when
    /// its targets cannot be judged, or when a held vision call no longer
    /// describes the authority it was admitted under.
    pub async fn tool_permission<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        review_turn: Option<ReviewTurnContext<'_>>,
        revalidation: Option<&LivePermissionRevalidation<'_>>,
    ) -> Result<PermissionOutcome<'mutation>, RevalidationError> {
        let judgement = self.judgement();
        let admission = self.resolved(&judgement);
        match revalidation {
            Some(LivePermissionRevalidation::Action {
                authority,
                human_approval,
            }) => revalidate_live_action(&admission, call, arguments, review_turn, authority, *human_approval).await,
            None => Ok(admission.outcome(call, arguments, review_turn).await?),
        }
    }

    /// What a prepared change to a file may do, or why it may not.
    pub async fn prepared_file_mutation_permission<'change>(
        &self,
        preflight: FileMutationPreflight<'change>,
        call: &ToolCall,
        review_turn: Option<ReviewTurnContext<'_>>,
    ) -> PermissionOutcome<'change> {
        let judgement = self.judgement();
        let admission = self.resolved(&judgement);
        prepared_file_mutation_outcome(preflight, &admission, call, review_turn).await
    }
}

#[cfg(test)]
mod tests;
