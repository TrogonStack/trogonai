//! How the terminal asks about a call that runs a command in the workspace.
//!
//! The terminal cannot read the workspace, so it cannot tell what the
//! repository's git config would make a command run. The host can, and the
//! terminal asks it for every such call that a person is asked about.

use trogonai_harness_contracts::{PermissionTarget, Tool};
use trogonai_harness_permissions::PermissionRequest;
use trogonai_harness_types::ToolCall;

use crate::bindings::trogonstack::trogonai::workspace::{self, WorkspaceError};

/// What the host says a command would make git run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostGitPrograms {
    pub programs: Vec<String>,
    pub incomplete: bool,
}

/// The command line `call` runs in the workspace, when `tool` runs one.
pub(crate) fn command_line(tool: &dyn Tool, call: &ToolCall) -> Option<String> {
    if !runs_a_command(tool) {
        return None;
    }
    command_argument(&call.arguments_json)
}

/// Whether `tool` runs a command in the workspace.
pub(crate) fn runs_a_command(tool: &dyn Tool) -> bool {
    tool.spec().permission_target == PermissionTarget::CommandCwd
}

/// The `command` argument of a call whose arguments are `arguments_json`.
pub(crate) fn command_argument(arguments_json: &str) -> Option<String> {
    let arguments: serde_json::Value = serde_json::from_str(arguments_json).ok()?;
    arguments.get("command")?.as_str().map(str::to_owned)
}

/// The question about `call`, which runs `command` in the workspace.
///
/// The person sees the command line, and beside it what the host found the
/// repository's git config would make it run. When the host could not say,
/// they are told nothing about that.
pub(crate) fn question(call: &ToolCall, command: String, shown: Option<HostGitPrograms>) -> Option<PermissionRequest> {
    let request = PermissionRequest::new(0, crate::interaction::label(call))
        .ok()?
        .about_a_command(command);
    Some(match shown {
        Some(shown) => request.showing_repository_git_programs(shown.programs, shown.incomplete),
        None => request,
    })
}

/// Asks the host what `command` would make git run in the workspace.
///
/// A host without a workspace, or one that will not say, gives nothing. A
/// host that tried and failed gives an empty list that admits it may miss
/// something, so the person is not told the command runs nothing.
pub(crate) async fn host_git_programs(command: &str) -> Option<HostGitPrograms> {
    match workspace::git_programs(command.to_owned()).await {
        Ok(found) => Some(HostGitPrograms {
            programs: found.programs,
            incomplete: found.incomplete,
        }),
        Err(WorkspaceError::Unavailable | WorkspaceError::Denied) => None,
        Err(_) => Some(HostGitPrograms {
            programs: Vec::new(),
            incomplete: true,
        }),
    }
}

#[cfg(test)]
mod tests;
