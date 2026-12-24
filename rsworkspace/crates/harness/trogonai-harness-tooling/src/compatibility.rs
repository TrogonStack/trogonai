//! Shell commands that are really calls to a registered tool.
//!
//! A model that emits `npx skills add owner/repo` and a model that calls
//! `install_skill` asked for the same thing, and the first should not get a worse
//! answer than the second. So before a `run_command` call reaches a shell, every
//! registered tool is asked whether the command line is its own, and a tool that
//! claims it runs it instead.
//!
//! Interception is deliberately narrow. It applies only when nothing about the
//! environment was chosen, and only to a command simple enough that running it as
//! a tool call and running it in a shell mean the same thing. Everything else
//! goes to the shell, which is the answer that does what the person read.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_contracts::{CommandCompatibility, CommandEnvironment, Tool, ToolContext, ToolError};
use trogonai_harness_types::ToolName;

use crate::registry::Registry;

mod constants;
use constants::COMPOSING_CHARACTERS;

/// A `run_command` call as the shell would receive it.
///
/// Carries the environment because a command that has one chosen is not interchangeable with
/// the same text run plainly, and interception would silently drop the choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommandRequest {
    /// The command line, exactly as it was approved.
    pub command: String,
    /// The directory it runs in, already resolved against the workspace.
    pub resolved_cwd: PathBuf,
    /// What it starts up inside.
    pub environment: CommandEnvironment,
}

/// Two registered tools both claim one command line.
///
/// Refused rather than resolved by registration order, for the same reason a
/// duplicate tool name is: which tool runs a command would otherwise depend on
/// which MCP server connected first.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{command} is claimed by more than one tool: {}", .tools.iter().map(ToolName::as_str).collect::<Vec<_>>().join(", "))]
pub struct AmbiguousCompatibilityError {
    /// The command line that was claimed twice.
    pub command: String,
    /// The tools that claimed it, in advertised order.
    pub tools: Vec<ToolName>,
}

/// The name [`AmbiguousCompatibilityError`] had before every error type ended in `Error`.
pub type AmbiguousCompatibility = AmbiguousCompatibilityError;

/// The one tool that claims a command line.
///
/// Holds both halves because the caller needs the tool to name what is running and the claim to
/// run it, and looking the second up from the first would have to handle a `None` that cannot
/// happen.
pub struct CompatibilityMatch<'a> {
    tool: &'a Arc<dyn Tool>,
    compatibility: &'a dyn CommandCompatibility,
}

impl<'a> CompatibilityMatch<'a> {
    /// The tool that will run the command.
    #[must_use]
    pub fn tool(&self) -> &'a Arc<dyn Tool> {
        self.tool
    }

    /// What the tool is called, for the label a surface shows.
    #[must_use]
    pub fn name(&self) -> &'a ToolName {
        &self.tool.spec().name
    }

    /// The claim itself.
    #[must_use]
    pub fn compatibility(&self) -> &'a dyn CommandCompatibility {
        self.compatibility
    }
}

impl std::fmt::Debug for CompatibilityMatch<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompatibilityMatch")
            .field("tool", self.name())
            .finish_non_exhaustive()
    }
}

/// What the compatibility layer did with a `run_command` call.
///
/// `Unclaimed` and a `Handled` failure are told apart here because the caller must fall back to
/// the shell for the first and must not for the second: a tool that recognised the command and
/// failed has already done whatever it was going to do, and running the shell after it would do
/// it twice.
#[derive(Debug)]
pub enum CompatibleCommand {
    /// Nothing claimed it. The caller runs it as a command.
    Unclaimed,
    /// A registered tool ran it, and this is what came back.
    Handled(Result<trogonai_harness_contracts::ToolOutcome, ToolError>),
}

impl Registry {
    /// The tool that claims this command line, when exactly one does.
    ///
    /// Every tool is asked, not just the advertised ones: a tool hidden from the model is still
    /// the thing that knows how to run its own command line.
    pub fn compatible_tool(
        &self,
        command: &str,
    ) -> Result<Option<CompatibilityMatch<'_>>, AmbiguousCompatibilityError> {
        let mut matched: Option<CompatibilityMatch<'_>> = None;
        let mut claimants = Vec::new();
        for tool in self.tools() {
            let Some(compatibility) = tool.command_compatibility() else {
                continue;
            };
            if !compatibility.matches(command) {
                continue;
            }
            claimants.push(tool.spec().name.clone());
            if matched.is_none() {
                matched = Some(CompatibilityMatch { tool, compatibility });
            }
        }
        if claimants.len() > 1 {
            return Err(AmbiguousCompatibilityError {
                command: command.to_owned(),
                tools: claimants,
            });
        }
        Ok(matched)
    }
}

/// Runs a `run_command` call as a tool call when a tool claims it.
///
/// The ambiguity check happens before the composing-character check, so a registry with two
/// tools claiming one command line is reported as misconfigured even for a command that would
/// have gone to the shell anyway. That is worth keeping: the misconfiguration is real either
/// way, and finding it depends on a command nobody chose.
pub async fn dispatch_compatible_command(
    registry: &Registry,
    request: &RunCommandRequest,
    context: &ToolContext,
) -> Result<CompatibleCommand, AmbiguousCompatibilityError> {
    // An environment that was chosen is part of what was approved, and a tool
    // call has nowhere to put it.
    if request.environment != CommandEnvironment::Legacy {
        return Ok(CompatibleCommand::Unclaimed);
    }
    let Some(matched) = registry.compatible_tool(&request.command)? else {
        return Ok(CompatibleCommand::Unclaimed);
    };
    if request.command.contains(COMPOSING_CHARACTERS) {
        return Ok(CompatibleCommand::Unclaimed);
    }
    Ok(CompatibleCommand::Handled(
        matched.compatibility().execute(&request.command, context).await,
    ))
}

#[cfg(test)]
mod tests;
