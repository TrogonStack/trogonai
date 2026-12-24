//! Tool roles served to a guest as `host-tools` entries.
//!
//! Loading, admission, and each call's store live in
//! `trogonai-harness-tool-roles`. This module is where a role's call and
//! outcome meet the `host-tools` WIT types the guest worlds speak.

use std::path::Path;
use std::sync::Arc;

use trogonai_harness_tool_roles::native_tool_roles as roles;
use trogonai_harness_tool_roles::tool_types::trogonstack::trogonai_tool::types::{CallError, Outcome};
use trogonai_harness_types::ToolName;

pub use roles::{CompiledToolRoles, EmptyToolComponentPathError, ToolComponentPath};

use crate::core::trogonstack::trogonai::host_tools::{
    Definition, ImageContent, RichContent, ToolCall, ToolError, ToolResult,
};
use crate::desktop_service::DesktopAdmission;
use crate::host_mutations::{ComponentMutationApproval, MutationWorkspace};
use crate::process_service::ProcessAdmission;
use crate::pty_service::PtyAdmission;
use crate::{HostToolCallContext, NetworkGrant, ResourceBudget};

/// Shared tool-role code with independently admitted session authority and budgets.
#[derive(Debug)]
pub struct NativeToolRoles {
    roles: roles::NativeToolRoles,
}

impl NativeToolRoles {
    /// Admits session authority separately from retained compiled tool-role code.
    ///
    /// Required grants are checked as in [`Self::load_admitted`]. This neither
    /// reloads artifacts nor describes code again. Calls still use fresh stores.
    pub fn from_compiled_admitted(
        compiled: Arc<CompiledToolRoles>,
        workspace: Option<&Path>,
        process: Option<&ProcessAdmission>,
        network: Option<&NetworkGrant>,
        pty: Option<&PtyAdmission>,
        desktop: Option<&DesktopAdmission>,
    ) -> anyhow::Result<Self> {
        roles::NativeToolRoles::from_compiled_admitted(compiled, workspace, process, network, pty, desktop)
            .map(|roles| Self { roles })
    }

    /// Loads, registers, and describes each component.
    ///
    /// `workspace` is the one root the host admits to roles that import
    /// `workspace-read`, `workspace-search`, or `workspace-mutate`; a component that needs it is
    /// refused when `None`.
    /// Two components may not provide the same tool name.
    pub async fn load(paths: &[ToolComponentPath], workspace: Option<&Path>) -> anyhow::Result<Self> {
        Self::load_with_process(paths, workspace, None).await
    }

    /// Like [`Self::load`], and also admits `process-tool` components to run
    /// commands in the workspace under `process`.
    ///
    /// A `process-tool` component is refused unless both a workspace and
    /// `process` are given.
    pub async fn load_with_process(
        paths: &[ToolComponentPath],
        workspace: Option<&Path>,
        process: Option<&ProcessAdmission>,
    ) -> anyhow::Result<Self> {
        Self::load_admitted(paths, workspace, process, None, None, None).await
    }

    /// Like [`Self::load_with_process`], and also admits `http-tool`
    /// components to send requests under `network`, `pty-tool` components
    /// to run commands on a pseudo-terminal under `pty`, and `desktop-tool`
    /// components to open approved targets through `desktop`.
    ///
    /// An `http-tool` component is refused unless `network` is given. The
    /// grant is the same policy the other `wasi:http` guests run under:
    /// HTTPS only, to the hosts it names. A `pty-tool` component is refused
    /// unless both a workspace and `pty` are given. A `desktop-tool` component
    /// is refused unless both a workspace and `desktop` are given.
    pub async fn load_admitted(
        paths: &[ToolComponentPath],
        workspace: Option<&Path>,
        process: Option<&ProcessAdmission>,
        network: Option<&NetworkGrant>,
        pty: Option<&PtyAdmission>,
        desktop: Option<&DesktopAdmission>,
    ) -> anyhow::Result<Self> {
        roles::NativeToolRoles::load_admitted(paths, workspace, process, network, pty, desktop)
            .await
            .map(|roles| Self { roles })
    }

    /// Replaces the budget each call's store runs under.
    #[must_use]
    pub fn with_budget(mut self, budget: ResourceBudget) -> Self {
        self.roles = self.roles.with_budget(budget);
        self
    }

    /// Whether no tool was loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roles.is_empty()
    }

    /// The tool names the roles provide, in load order.
    pub fn names(&self) -> impl Iterator<Item = &ToolName> {
        self.roles.names()
    }

    /// The definitions the roles described, exactly as the roles declared them.
    #[must_use]
    pub fn definitions(&self) -> Vec<Definition> {
        self.roles.definitions()
    }

    /// Whether a role provides `name`.
    #[must_use]
    pub fn serves(&self, name: &str) -> bool {
        self.roles.serves(name)
    }

    /// Whether a role runs commands in the admitted workspace.
    ///
    /// Read from the world the host admitted each component as, by the imports
    /// it names, never from what the component says about its own tools.
    #[must_use]
    pub fn run_workspace_commands(&self) -> bool {
        self.roles.described().any(|(_, world)| {
            matches!(
                world,
                trogonai_harness_tool_roles::tool_role::ToolRoleWorld::Process
                    | trogonai_harness_tool_roles::tool_role::ToolRoleWorld::Pty
            )
        })
    }

    pub(crate) fn mutation_workspace(&self, name: &str) -> Result<MutationWorkspace, ToolError> {
        self.roles.mutation_workspace(name).map_err(role_error)
    }

    pub(crate) async fn call_staged_mutation(
        &self,
        request: ToolCall,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<ToolResult, ToolError> {
        let call_id = request.id.clone();
        self.roles
            .call_staged_mutation(role_request(request), context, approval)
            .await
            .map(|outcome| tool_result(call_id, outcome))
            .map_err(role_error)
    }

    /// Runs one admitted call in a fresh store.
    ///
    /// The role sees only the admitted workspace, under a host-chosen id; ids
    /// the guest put in the request are not trusted. The invocation's
    /// cancellation is the role's cancellation, and its deadline bounds the
    /// call.
    pub async fn call(&self, request: ToolCall, context: HostToolCallContext) -> Result<ToolResult, ToolError> {
        let call_id = request.id.clone();
        self.roles
            .call(role_request(request), context)
            .await
            .map(|outcome| tool_result(call_id, outcome))
            .map_err(role_error)
    }
}

fn role_request(request: ToolCall) -> roles::RoleCallRequest {
    roles::RoleCallRequest {
        session_id: request.session_id,
        turn_id: request.turn_id,
        id: request.id,
        name: request.name,
        input_json: request.input_json,
        input_byte_length: request.input_byte_length,
        // The embedding protocol names no approved external target, so its
        // roles keep only the workspace they were admitted with.
        approved_read: None,
        // Nor does it carry a home, so a search reads only the repository's
        // own git config.
        home: None,
        read_judge: None,
    }
}

fn role_error(error: roles::RoleCallError) -> ToolError {
    match error {
        roles::RoleCallError::Unavailable => ToolError::Unavailable,
        roles::RoleCallError::InvalidRequest => ToolError::InvalidRequest,
        roles::RoleCallError::Denied => ToolError::Denied,
        roles::RoleCallError::Cancelled => ToolError::Cancelled,
        roles::RoleCallError::Deadline => ToolError::Deadline,
        roles::RoleCallError::Failed => ToolError::Failed,
        roles::RoleCallError::Role(error) => call_error(*error),
    }
}

fn tool_result(call_id: String, outcome: Outcome) -> ToolResult {
    let mut content = vec![RichContent::Text(outcome.content)];
    content.extend(outcome.images.into_iter().map(|image| {
        RichContent::Image(ImageContent {
            media_type: image.media_type,
            data: image.data,
            alt: None,
        })
    }));
    ToolResult {
        call_id,
        is_error: outcome.is_error,
        content,
        spill: None,
        touched_paths: outcome.touched_paths,
        coverage: outcome.coverage,
        read: outcome.read,
        usage: outcome.observations.and_then(|observations| observations.usage),
        metadata: Vec::new(),
    }
}

fn call_error(error: CallError) -> ToolError {
    match error {
        CallError::InvalidArguments(_) | CallError::Unsupported(_) => ToolError::InvalidRequest,
        CallError::Denied(_) => ToolError::Denied,
        CallError::Cancelled => ToolError::Cancelled,
        CallError::Failed(_) | CallError::Reported(_) => ToolError::Failed,
    }
}

#[cfg(test)]
mod tests;
