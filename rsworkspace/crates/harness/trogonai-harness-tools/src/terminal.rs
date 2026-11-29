//! The captured-command seam the browser shell and workspace tools run commands through.

pub mod captured_commands;

use std::path::PathBuf;

use async_trait::async_trait;
use trogonai_harness_contracts::{ShellProfile, ToolError, ToolOutcome};
use trogonai_harness_terminal::text::CommandText;

/// What an `exec` call asks to be run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCommand {
    /// What to run.
    pub command: CommandText,
    /// Where to run it.
    pub cwd: PathBuf,
    /// Which startup files its shell reads, when the call asked for a profile.
    pub profile: Option<ShellProfile>,
}

/// What runs a captured command.
#[async_trait]
pub trait CapturedCommands: Send + Sync {
    /// Runs one, and reports what it printed.
    async fn execute(&self, command: CapturedCommand) -> Result<ToolOutcome, ToolError>;
}
