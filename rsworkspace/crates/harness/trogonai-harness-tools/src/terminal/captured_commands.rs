//! Runs an `exec` call's command in this machine's own shell.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{CapturedCommandHost, CommandEnvironment, ShellProfile, ToolError, ToolOutcome};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, PipelineSpawn};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::login_shell::{LoginShellError, shell_environment};
use trogonai_harness_tooling::command_execution::{CommandRun, Machine, execute_command};
use trogonai_harness_tooling::direct_execution::Unwatched;

use crate::terminal::{CapturedCommand, CapturedCommands};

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

/// Runs a captured command on this machine's own login shell.
pub struct ShellCapturedCommands {
    /// Which machine a command handed to this runs on, and so which branch of
    /// `commandEnvironment` a call resolves through.
    pub captured_command_host: CapturedCommandHost,
    /// The login shell configured for this machine, when one is.
    pub login_shell: Option<PathBuf>,
    /// The operating system commands run under.
    pub target_os: TargetOs,
    /// Starts the child process a command runs as.
    pub spawn: Arc<dyn PipelineSpawn>,
    /// Reads the wall clock a run's deadline is measured against.
    pub clock: Arc<dyn Clock>,
}

impl ShellCapturedCommands {
    /// What a call naming `profile` starts up inside, on this machine.
    fn environment(&self, profile: Option<ShellProfile>) -> Result<CommandEnvironment, CommandEnvironmentError> {
        if matches!(self.captured_command_host, CapturedCommandHost::WorkspaceClean) {
            return if profile.is_some() {
                Err(CommandEnvironmentError::InvalidWorkspaceInput)
            } else {
                Ok(CommandEnvironment::WorkspaceClean)
            };
        }
        shell_environment(self.login_shell.as_deref(), profile, self.target_os)
            .map_err(CommandEnvironmentError::LoginShell)
    }
}

#[async_trait]
impl CapturedCommands for ShellCapturedCommands {
    async fn execute(&self, command: CapturedCommand) -> Result<ToolOutcome, ToolError> {
        let environment = self
            .environment(command.profile)
            .map_err(|error| ToolError::Failed(format!("Unable to resolve terminal exec profile: {error}")))?;
        let cwd = command.cwd.display().to_string();
        let run = CommandRun::of(command.command.as_str(), &cwd, &environment, self.target_os);
        let machine = Machine {
            spawn: self.spawn.as_ref(),
            clock: self.clock.as_ref(),
            snapshots: trogonai_harness_tooling::shell_snapshot::installed(),
        };
        let result = execute_command(&run, &machine, &Tracer::disabled(), &mut Unwatched)
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(ToolOutcome::text(result.output))
    }
}

#[cfg(test)]
mod tests;
