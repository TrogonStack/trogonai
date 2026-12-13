//! A `bash` tool that runs one command to completion and returns what it printed.

mod constants;
mod input;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, CapturedCommandHost, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk,
    ToolSpec,
};
use trogonai_harness_host::{Command, ExitStatus, Host, OutputCompleteness, ProcessError, ProcessOutput};
use trogonai_harness_tooling::command_admission::CommandExecutionAuthority;
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::duration_text::seconds;
use crate::output_shape::OutputShape;

use constants::{BASH_PROGRAM, COMBINED_OUTPUT_SCRIPT, DESCRIPTION};
pub use constants::{BASH_TOOL_NAME, DEFAULT_TIMEOUT_S, MAX_TIMEOUT_S};
use input::{BashInput, decode, input_schema};

/// Runs `bash -lc <command>` in the workspace root and waits for it.
///
/// The command runs in a process group of its own. When its time runs out the
/// whole group is ended, so nothing it started outlives the call. Standard
/// output and standard error come back as one stream in the order they were
/// written, shaped by the tool's [`OutputShape`], followed by a footer naming
/// the exit code and the time the command took. The footer is never cut.
///
/// A call runs only on a shell authority admitted for exactly its command,
/// which the agent runtime binds through [`Tool::with_execution_authority`].
#[derive(Debug, Clone)]
pub struct BashTool {
    spec: ToolSpec,
    shape: OutputShape,
    authority: Option<CommandExecutionAuthority>,
}

impl BashTool {
    /// The tool, shaping each command's output with `shape`.
    #[must_use]
    pub fn new(shape: OutputShape) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::from_static(BASH_TOOL_NAME),
                description: DESCRIPTION.to_owned(),
                input_schema: input_schema(),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            shape,
            authority: None,
        }
    }

    /// The same tool, carrying the authority admission gave the next call.
    #[must_use]
    pub fn authorized(mut self, authority: CommandExecutionAuthority) -> Self {
        self.authority = Some(authority);
        self
    }

    /// How this tool shapes a command's output.
    #[must_use]
    pub const fn shape(&self) -> OutputShape {
        self.shape
    }

    fn admit(&self, command: &str) -> Result<(), ToolError> {
        match &self.authority {
            Some(CommandExecutionAuthority::ShellAllowed { fingerprint, .. })
                if fingerprint.context().command == command =>
            {
                Ok(())
            }
            Some(CommandExecutionAuthority::ShellAllowed { .. }) => Err(ToolError::Denied(
                "bash was authorized for a different command".to_owned(),
            )),
            Some(CommandExecutionAuthority::DirectOnly(_)) => Err(ToolError::Denied(
                "this command was authorized to run without a shell, and bash always runs one".to_owned(),
            )),
            None => Err(ToolError::Denied(
                "bash runs only on a shell authority admitted for its command".to_owned(),
            )),
        }
    }

    fn report(
        &self,
        input: &BashInput,
        result: Result<ProcessOutput, ProcessError>,
        elapsed: Duration,
    ) -> Result<ToolOutcome, ToolError> {
        let took = seconds(elapsed);
        let output = match result {
            Ok(output) => output,
            Err(ProcessError::Timeout(_)) => {
                let footer = format!(
                    "[timed out after {}s, process group killed, output lost, elapsed {took}]",
                    input.timeout_s
                );
                return Ok(ToolOutcome::text(footer).as_error());
            }
            Err(ProcessError::Cancelled) => return Err(ToolError::Cancelled),
            Err(error @ (ProcessError::NotFound(_) | ProcessError::SpawnFailed(_))) => {
                return Err(ToolError::Failed(error.to_string()));
            }
        };
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        let mut content = self.shape.apply(&combined);
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        let ending = match output.status {
            ExitStatus::Code(code) => format!("exit code {code}"),
            ExitStatus::Signal(signal) => format!("killed by signal {signal}"),
        };
        let incomplete = match output.completeness {
            OutputCompleteness::Complete => "",
            OutputCompleteness::Incomplete => ", output incomplete",
        };
        content.push_str(&format!("[{ending}{incomplete}, elapsed {took}]"));
        let outcome = ToolOutcome::text(content);
        Ok(if output.status.is_success() {
            outcome
        } else {
            outcome.as_error()
        })
    }
}

#[async_trait(?Send)]
impl Tool for BashTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_available(&self, host: &Host) -> bool {
        host.process().is_some()
    }

    fn unavailable_reason(&self, _host: &Host) -> String {
        "bash needs a host that can run processes".to_owned()
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        decode(arguments).map(|_| ())
    }

    fn uses_command_authority(&self, arguments: &Value) -> bool {
        decode(arguments).is_ok()
    }

    fn with_execution_authority(&self, authority: &dyn std::any::Any) -> Option<Arc<dyn Tool>> {
        authority
            .downcast_ref::<CommandExecutionAuthority>()
            .map(|authority| Arc::new(self.clone().authorized(authority.clone())) as Arc<dyn Tool>)
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::Native
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Command).labelled("Running", "Ran")
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode(&arguments).map_err(ToolError::InvalidArguments)?;
        self.admit(&input.command)?;
        let process = context
            .host
            .process()
            .ok_or_else(|| ToolError::Unsupported(self.unavailable_reason(&context.host)))?;
        let root = context
            .primary_root()
            .ok_or_else(|| ToolError::Failed("bash needs a workspace root to run in".to_owned()))?;
        let command = Command::new(BASH_PROGRAM)
            .arg("-c")
            .arg(COMBINED_OUTPUT_SCRIPT)
            .arg(BASH_PROGRAM)
            .arg(input.command.as_str())
            .current_dir(root)
            .timeout(input.timeout);
        let started = context.host.clock().elapsed();
        let result = process.run_cancellable(command, &context.cancel).await;
        let elapsed = context.host.clock().elapsed().saturating_sub(started);
        self.report(&input, result, elapsed)
    }
}

#[cfg(test)]
mod tests;
