//! What a call that runs a command is a permission decision about.

use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{CapturedCommandHost, CommandEnvironment, CommandIdentity, ShellProfile};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::login_shell::{LoginShellError, shell_environment};
use trogonai_harness_permissions::shell_invocation::{InvocationError, ShellSpec, shell_environment_for_spec};
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::{PathResolver, PathScope, ResolveError, ResolveMode, WorkspaceRoot};

use crate::command_admission::{CommandContext, CommandExecutionMode};
use crate::registry::Registry;
use crate::shell_snapshot::{StartupApproval, installed, startup_approval};
use crate::tool_args::{InvalidToolArgumentsError, ToolArguments};

mod constants;
use constants::CURRENT_DIRECTORY;

/// What the machine contributes to a command decision.
pub struct CommandHost<'a> {
    /// The directory a bare command runs in.
    pub workspace_root: &'a WorkspaceRoot,
    /// How a named directory becomes a path.
    pub resolver: &'a PathResolver,
    /// The operating system the run is planned for.
    pub target_os: TargetOs,
    /// The login shell this machine reports, if it reports one.
    pub login_shell: Option<&'a Path>,
}

/// Why a call could not be settled into a command decision.
#[derive(Debug, thiserror::Error)]
pub enum RunCommandError {
    /// The call does not spend command authority, so there is no command to
    /// decide about.
    #[error("this call does not run a command")]
    NotRunCommand,
    /// The arguments are not an object.
    #[error("the arguments of a command call are an object")]
    NotAnObject,
    /// The call spends command authority without naming a command.
    #[error("a command call names the command to run")]
    MissingCommand,
    /// The arguments are not something a command call could describe.
    #[error(transparent)]
    InvalidToolArguments(#[from] InvalidToolArgumentsError),
    /// The call named an environment profile that is not one.
    #[error("{0} is not an environment profile")]
    InvalidCommandProfile(String),
    /// No shell could be settled for the profile the call asked for.
    #[error(transparent)]
    LoginShell(#[from] LoginShellError),
    /// The named shell could not be turned into an environment.
    #[error(transparent)]
    Shell(#[from] InvocationError),
    /// The directory the call named could not be resolved.
    #[error(transparent)]
    Resolve(#[from] ResolveError),
}

/// Everything a permission answer about this call would be given for.
///
/// # Errors
///
/// Returns [`RunCommandError`] when the call is not a command, when its
/// arguments do not describe one, or when the directory or the shell it names
/// cannot be settled.
pub async fn run_command_context(
    registry: &Registry,
    name: &ToolName,
    arguments: &serde_json::Value,
    host: &CommandHost<'_>,
) -> Result<CommandContext, RunCommandError> {
    let tool = registry.get(name).ok_or(RunCommandError::NotRunCommand)?;
    if !tool.uses_command_authority(arguments) {
        return Err(RunCommandError::NotRunCommand);
    }
    let args = ToolArguments::from(arguments.as_object().cloned().ok_or(RunCommandError::NotAnObject)?);
    let command = args.required_string("command")?;
    let execution_mode = if args.optional_bool("tty").unwrap_or(false) {
        CommandExecutionMode::Tty
    } else {
        CommandExecutionMode::Captured
    };

    let captured_host = tool.captured_command_host();
    let resolved_cwd = resolved_cwd(args.nullable_placeholder_string("cwd"), captured_host, host).await?;
    let environment = match captured_host {
        CapturedCommandHost::WorkspaceClean => CommandEnvironment::WorkspaceClean,
        CapturedCommandHost::Native => native_command_environment(&args, execution_mode, host)?,
    };

    Ok(CommandContext {
        command: command.to_owned(),
        resolved_cwd,
        background: false,
        target_os: host.target_os,
        startup: if args.optional_bool("reload").unwrap_or(false) {
            StartupApproval::Unbound
        } else {
            startup_for(&environment, execution_mode)
        },
        environment,
        execution_mode,
    })
}

/// What an approval of this command binds to: the owner's epoch when the
/// command will replay captured startup state, nothing otherwise.
fn startup_for(environment: &CommandEnvironment, execution_mode: CommandExecutionMode) -> StartupApproval {
    match (environment, execution_mode) {
        (
            CommandEnvironment::Shell {
                profile: ShellProfile::User,
                ..
            },
            CommandExecutionMode::Captured,
        ) => startup_approval(installed()),
        _ => StartupApproval::Unbound,
    }
}

/// The permission identity for one settled command context.
#[must_use]
pub fn command_permission_identity(context: &CommandContext) -> CommandIdentity {
    match context.execution_mode {
        CommandExecutionMode::Captured => context.environment.permission_identity(&context.command),
        CommandExecutionMode::Tty => context.environment.tty_permission_identity(&context.command),
    }
}

/// Where the command actually runs.
async fn resolved_cwd(
    argument: Option<&str>,
    captured_host: CapturedCommandHost,
    host: &CommandHost<'_>,
) -> Result<String, RunCommandError> {
    let root = host.workspace_root.as_path().display().to_string();
    if matches!(captured_host, CapturedCommandHost::WorkspaceClean) {
        return Ok(root);
    }
    let named = argument.unwrap_or(CURRENT_DIRECTORY);
    if named == CURRENT_DIRECTORY {
        return Ok(root);
    }
    let resolved = host
        .resolver
        .resolve(
            host.workspace_root,
            named,
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
        )
        .await?;
    Ok(resolved.as_path().display().to_string())
}

/// What a native captured command starts up inside.
fn native_command_environment(
    args: &ToolArguments,
    execution_mode: CommandExecutionMode,
    host: &CommandHost<'_>,
) -> Result<CommandEnvironment, RunCommandError> {
    if execution_mode == CommandExecutionMode::Tty
        && let Some(shell) = explicit_tty_shell(args)?
    {
        return Ok(shell_environment_for_spec(host.login_shell, &shell, host.target_os)?);
    }
    profiled_environment(args.nullable_placeholder_string("profile"), host)
}

/// What the command starts up inside from a profile alone.
fn profiled_environment(argument: Option<&str>, host: &CommandHost<'_>) -> Result<CommandEnvironment, RunCommandError> {
    let profile = argument
        .map(|raw| ShellProfile::parse(raw).ok_or_else(|| RunCommandError::InvalidCommandProfile(raw.to_owned())))
        .transpose()?;
    Ok(shell_environment(host.login_shell, profile, host.target_os)?)
}

/// Reads an explicit executable shell from a TTY call.
fn explicit_tty_shell(args: &ToolArguments) -> Result<Option<ShellSpec>, RunCommandError> {
    let Some(mut value) = args.fields().get("shell").cloned() else {
        return Ok(None);
    };
    if value.is_null() || value.as_str().is_some_and(crate::tool_args::is_null_placeholder_text) {
        return Ok(None);
    }
    args.normalize_composite_object_value(&mut value)?;
    let object = value.as_object().ok_or(InvalidToolArgumentsError)?;
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or(InvalidToolArgumentsError)?;
    if kind != "executable" {
        return Err(InvalidToolArgumentsError.into());
    }
    let path = object
        .get("path")
        .and_then(serde_json::Value::as_str)
        .ok_or(InvalidToolArgumentsError)?;
    let clean_start = object
        .get("clean_start")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Ok(Some(ShellSpec::Executable {
        path: PathBuf::from(path),
        clean_start,
    }))
}
