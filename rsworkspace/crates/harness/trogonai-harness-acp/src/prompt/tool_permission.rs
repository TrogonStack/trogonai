//! What an ACP tool call is admitted to run, judged against, and described.
//!
//! [`AcpAdmission`] follows the shape of
//! [`trogonai_harness_agent::subagent_adapter::permission::ChildAdmission`], the workspace's
//! other adapter over the same `trogonai_harness_tooling` decision ladder, with one
//! departure from it: the dynamic tool catalogue is not built here.
//! `ChildAdmission` builds its own catalogue from a `ToolMachine` and a
//! per-step advertised-name list, because a child inherits a machine to build
//! one from. ACP has no such machine yet, so [`AcpAdmission::new`] takes
//! whatever [`trogonai_harness_tooling::CallJudgement`] its caller already built, dynamic
//! catalogue included, and a live authority here never overrides it: there is
//! no `ToolMachine`-backed catalogue to widen it TO. That plumbing belongs to
//! whichever slice composes ACP's tool dispatch against MCP.

use trogonai_harness_agent::tool_contracts::{LivePermissionRevalidation, LiveToolAuthority};
use trogonai_harness_mcp::runtime::{Access, DynamicToolAdmission};
use trogonai_harness_permissions::classification::ReviewTurnContext;
use trogonai_harness_tooling::command_admission::PermissionOutcome;
use trogonai_harness_tooling::{
    AmbiguousCompatibility, CallJudgement, CallTargetError, CommandHost, FileMutationPreflight, Registry,
    ResolvedAdmission, RevalidationError, label::ActionInput, prepared_file_mutation_outcome, revalidate_live_action,
};
use trogonai_harness_types::{ToolCall, ToolName};

use super::dynamic_mcp::dynamic_mcp_tool_available;

/// What one ACP call is admitted against, with its live authority applied.
///
/// A live authority overrides rules, grants, and permission state; the advertised dynamic tool
/// names and catalogue stay on the caller's [`CallJudgement::dynamic`].
///
/// A live authority overrides unconditionally, so one that carries no permission state clears
/// the state the caller had.
pub struct AcpAdmission<'call> {
    command: CommandHost<'call>,
    base: ResolvedAdmission<'call>,
    live: Option<&'call LiveToolAuthority>,
}

impl std::fmt::Debug for AcpAdmission<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpAdmission")
            .field("live", &self.live.is_some())
            .finish_non_exhaustive()
    }
}

impl<'call> AcpAdmission<'call> {
    /// What `base` is admitted against, once `live` is applied over it.
    ///
    /// `base` is everything the caller settled about the session and the call,
    /// its judgement's dynamic catalogue included; `live` is the authority
    /// this call was handed, when it was handed one.
    #[must_use]
    pub fn new(base: ResolvedAdmission<'call>, live: Option<&'call LiveToolAuthority>) -> Self {
        let host = base.judgement.command;
        Self {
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

    /// The judgement this admission is read against.
    ///
    /// Everything but the command host is the one the caller built. Written
    /// out rather than updated from it, so a new field on [`CallJudgement`]
    /// cannot join the untouched ones without somebody deciding that here.
    fn judgement(&self) -> CallJudgement<'_> {
        CallJudgement {
            registry: self.base.judgement.registry,
            targets: self.base.judgement.targets,
            context: self.base.judgement.context,
            command: &self.command,
            dynamic: self.base.judgement.dynamic,
        }
    }

    /// The admission itself, over a judgement the caller is holding.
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
    /// # Errors
    ///
    /// Returns [`RevalidationError`] when the ladder cannot settle the call,
    /// when its targets cannot be judged, or when a held call no longer
    /// describes the authority it was admitted under.
    pub async fn tool_permission<'mutation>(
        &self,
        call: &ToolCall,
        arguments: &serde_json::Value,
        review: Option<ReviewTurnContext<'_>>,
        revalidation: Option<&LivePermissionRevalidation<'_>>,
    ) -> Result<PermissionOutcome<'mutation>, RevalidationError> {
        let judgement = self.judgement();
        let admission = self.resolved(&judgement);
        match revalidation {
            Some(LivePermissionRevalidation::Action {
                authority,
                human_approval,
            }) => revalidate_live_action(&admission, call, arguments, review, authority, *human_approval).await,
            None => Ok(admission.outcome(call, arguments, review).await?),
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

/// The name `name` is judged against, under `judgement`.
///
/// See the module documentation for why this calls the plain
/// [`CallJudgement::target`] rather than
/// [`CallJudgement::live_authority_target`].
///
/// `judgement` arrives already carrying whatever dynamic catalogue and
/// advertised names this step selected; widening it is not this function's
/// job, the same way it is not [`AcpAdmission`]'s.
///
/// # Errors
///
/// Returns whatever [`CallJudgement::target`] could not settle.
pub async fn permission_target_for_call(
    judgement: &CallJudgement<'_>,
    name: &ToolName,
    arguments: &serde_json::Value,
) -> Result<String, CallTargetError> {
    Ok(judgement.target(name, arguments).await?.to_string())
}

/// What a call that is starting, or that just finished, is doing.
///
/// `admission` is `None` on a host with no MCP runtime to ask, answered the same as a runtime
/// that said no: see [`dynamic_mcp_tool_available`].
#[must_use]
pub async fn describe_tool_action(
    registry: &Registry,
    workspace_root: &str,
    call: &ToolCall,
    file_display_path: Option<&str>,
    advertised_dynamic_tool_names: &[ToolName],
    admission: Option<&dyn DynamicToolAdmission>,
    access: Access<'_>,
) -> String {
    label(
        registry,
        workspace_root,
        call,
        file_display_path,
        advertised_dynamic_tool_names,
        admission,
        access,
    )
    .await
    .unwrap_or_else(|error| error.to_string())
}

/// What a call that finished did.
#[must_use]
pub async fn describe_tool_action_completed(
    registry: &Registry,
    workspace_root: &str,
    call: &ToolCall,
    file_display_path: Option<&str>,
    advertised_dynamic_tool_names: &[ToolName],
    admission: Option<&dyn DynamicToolAdmission>,
    access: Access<'_>,
) -> String {
    describe_tool_action(
        registry,
        workspace_root,
        call,
        file_display_path,
        advertised_dynamic_tool_names,
        admission,
        access,
    )
    .await
}

/// What a call that produced nothing was going to do, under `denial_label`.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per describe_tool_action parameter, plus the denial label"
)]
pub async fn describe_tool_action_denied(
    registry: &Registry,
    workspace_root: &str,
    call: &ToolCall,
    file_display_path: Option<&str>,
    denial_label: &str,
    advertised_dynamic_tool_names: &[ToolName],
    admission: Option<&dyn DynamicToolAdmission>,
    access: Access<'_>,
) -> String {
    match label(
        registry,
        workspace_root,
        call,
        file_display_path,
        advertised_dynamic_tool_names,
        admission,
        access,
    )
    .await
    {
        Ok(action) => format!("{denial_label}: {action}"),
        Err(error) => error.to_string(),
    }
}

/// The one line naming `call`, with its dynamic-mcp availability resolved.
async fn label(
    registry: &Registry,
    workspace_root: &str,
    call: &ToolCall,
    file_display_path: Option<&str>,
    advertised_dynamic_tool_names: &[ToolName],
    admission: Option<&dyn DynamicToolAdmission>,
    access: Access<'_>,
) -> Result<String, AmbiguousCompatibility> {
    let available =
        dynamic_mcp_tool_available(registry, &call.name, advertised_dynamic_tool_names, admission, access).await;
    let input = ActionInput::new(registry, call).in_workspace(workspace_root);
    let input = match file_display_path {
        Some(path) => input.showing_file(path),
        None => input,
    };
    let input = if available {
        input.as_available_mcp_tool()
    } else {
        input
    };
    input.plain_label()
}

#[cfg(test)]
mod tests;
