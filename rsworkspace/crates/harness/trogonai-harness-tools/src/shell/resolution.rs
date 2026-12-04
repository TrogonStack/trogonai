//! Resolving where a run happens and what environment it starts in.

use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{CapturedCommandHost, CommandEnvironment, ShellProfile, ToolContext};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::login_shell::{LoginShellError, shell_environment};
use trogonai_harness_workspace::{PathScope, ResolveError, ResolveMode};

use super::input::Input;
use crate::fs;

/// Why `commandEnvironment` could not settle an environment to run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum CommandEnvironmentError {
    /// A profile was named for a command host with no shell to run it in.
    #[error("InvalidWorkspaceInput")]
    InvalidWorkspaceInput,
    /// The configured login shell could not be settled.
    #[error("{0:?}")]
    LoginShell(LoginShellError),
}

/// Where a run executes.
///
/// An absent directory, and the one the model writes as `.`, are the workspace itself; anything
/// else is resolved the way every other path argument is.
///
/// # Errors
///
/// A resolution failure from the workspace layer.
pub async fn resolve_cwd(requested: Option<&str>, context: &ToolContext) -> Result<PathBuf, String> {
    let root = fs::workspace(context).map_err(|error| error.to_string())?;
    let Some(requested) = requested.filter(|value| *value != ".") else {
        return Ok(root.as_path().to_path_buf());
    };
    fs::locate(
        requested,
        ResolveMode::Existing,
        PathScope::WorkspaceOrExternal,
        &root,
        context,
    )
    .await
    .map(|resolved| resolved.into_path())
    .map_err(|error| resolve_error_name(&error).to_owned())
}

/// What a captured run starts up inside.
///
/// # Errors
///
/// [`CommandEnvironmentError`] when a profile is incompatible with the host or
/// the login shell cannot be settled.
pub fn command_environment(
    captured_command_host: CapturedCommandHost,
    login_shell: Option<&Path>,
    profile: Option<ShellProfile>,
    target_os: TargetOs,
) -> Result<CommandEnvironment, String> {
    if matches!(captured_command_host, CapturedCommandHost::WorkspaceClean) {
        return if profile.is_some() {
            Err(CommandEnvironmentError::InvalidWorkspaceInput.to_string())
        } else {
            Ok(CommandEnvironment::WorkspaceClean)
        };
    }
    shell_environment(login_shell, profile, target_os)
        .map_err(|error| CommandEnvironmentError::LoginShell(error).to_string())
}

/// Every host-dependent rule about a run call.
///
/// # Errors
///
/// One sentence naming what the model should fix or what the host refused.
pub async fn validate_run_resolved(
    input: &Input,
    captured_command_host: CapturedCommandHost,
    login_shell: Option<&Path>,
    target_os: TargetOs,
    context: &ToolContext,
) -> Result<(), String> {
    resolve_cwd(input.cwd.as_deref(), context)
        .await
        .map_err(|error| format!("shell run cwd is invalid: {error}"))?;
    if !input.tty {
        command_environment(captured_command_host, login_shell, input.profile, target_os)
            .map_err(|error| format!("shell run profile is invalid: {error}",))?;
    }
    Ok(())
}

fn resolve_error_name(error: &ResolveError) -> &'static str {
    match error {
        ResolveError::Empty => "Empty",
        ResolveError::InvalidPath { .. } => "InvalidPath",
        ResolveError::HomeNotSet => "HomeNotSet",
        ResolveError::PathOutsideWorkspace(_) => "PathOutsideWorkspace",
        ResolveError::Fs(failure) => fs::host_error_name(failure),
    }
}

#[cfg(test)]
mod tests;
