//! A `bash` tool that runs one command to completion and returns what it printed.

mod constants;
mod input;
mod presentation;
mod recovery;
mod shown;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, CapturedCommandHost, PermissionTarget, ScriptCommand, ScriptCommands, Tool, ToolContext,
    ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_host::{Command, ExitStatus, Host, ProcessError, ProcessOutput, ProcessSpawn, RetainedProcess};
use trogonai_harness_tooling::command_admission::CommandExecutionAuthority;
use trogonai_harness_tooling::command_contract::CommandResult;
use trogonai_harness_tooling::script_command::{command_not_started, command_run};
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::output_shape::OutputShape;

use constants::BASH_PROGRAM;
pub use constants::{BASH_TOOL_NAME, DEFAULT_TIMEOUT_S, MAX_TIMEOUT_S};
use input::{decode, input_schema};

/// The presentation a `bash` tool uses.
///
/// Presentation owns the public schema, argument decoding, shell invocation
/// and result text. It does not own authorization, the workspace root, or how
/// long output is kept; those stay on the tool and [`OutputShape`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashPresentation {
    /// The original shared schema: `timeout_s` defaulting to 120 seconds, a
    /// login shell, and an exit footer on every result.
    Shared,
    /// FreeHand: a required `description`, `timeout_s`, and a login shell.
    FreeHand,
    /// Pi: an optional `timeout` with no default, no `description`, and a
    /// non-login shell.
    Pi,
}

type StartTimer = fn() -> Box<dyn FnOnce() -> Duration>;

/// Runs a Bash command in the workspace. The presentation selects the
/// shell invocation, argument contract and status formatting. Output
/// shaping independently limits the combined stdout and stderr.
///
/// A call runs only on a shell authority admitted for exactly its command,
/// which the agent runtime binds through [`Tool::with_execution_authority`].
#[derive(Debug, Clone)]
pub struct BashTool {
    spec: ToolSpec,
    presentation: BashPresentation,
    shape: OutputShape,
    session_output: bool,
    workspace_shell: Option<WorkspaceShell>,
    timer: Option<StartTimer>,
    preferred_leaf: Option<LeafName>,
    authority: Option<CommandExecutionAuthority>,
    /// Whether each command is run for a code-mode program.
    to_the_end: bool,
}

#[derive(Clone)]
struct WorkspaceShell {
    interpreter: Arc<dyn trogonai_harness_host::ProcessSpawn>,
    results: Option<Arc<dyn trogonai_harness_contracts::ToolResultStore>>,
}

impl std::fmt::Debug for WorkspaceShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkspaceShell")
    }
}

impl BashTool {
    /// Bind a clean, workspace-only interpreter. It must enforce its own
    /// workspace grant and must never use host startup files or processes.
    #[must_use]
    pub fn with_workspace_shell(mut self, shell: Arc<dyn trogonai_harness_host::ProcessSpawn>) -> Self {
        self.workspace_shell = Some(WorkspaceShell {
            interpreter: shell,
            results: None,
        });
        self.authority = None;
        self
    }

    /// Grant a workspace interpreter a session-bound store for recovery and
    /// public model facts. A new interpreter never inherits this grant.
    #[must_use]
    pub fn with_workspace_session(
        mut self,
        shell: Arc<dyn trogonai_harness_host::ProcessSpawn>,
        results: Arc<dyn trogonai_harness_contracts::ToolResultStore>,
    ) -> Self {
        self.workspace_shell = Some(WorkspaceShell {
            interpreter: shell,
            results: Some(results),
        });
        self.authority = None;
        self
    }

    /// The tool, shaping each command's output with `shape`.
    ///
    /// This keeps the original shared schema so a caller that only chooses a
    /// cut still offers the tool it offered before.
    #[must_use]
    pub fn new(shape: OutputShape) -> Self {
        Self::presented(BashPresentation::Shared, shape)
    }

    /// The tool, advertising and decoding `presentation` and shaping output
    /// with `shape`.
    #[must_use]
    pub fn presented(presentation: BashPresentation, shape: OutputShape) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::from_static(BASH_TOOL_NAME),
                description: presentation.description().to_owned(),
                input_schema: input_schema(presentation),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            presentation,
            shape,
            session_output: false,
            workspace_shell: None,
            timer: None,
            preferred_leaf: None,
            authority: None,
            to_the_end: false,
        }
    }

    /// Selects the wording shown to the model.
    #[must_use]
    pub fn with_wording(mut self, wording: &crate::ToolWording<'_>) -> Self {
        wording.apply(&mut self.spec);
        self
    }

    /// Asks the host to bind the shell to its session. A missing or refused
    /// private store never redirects output into the workspace.
    #[must_use]
    pub const fn with_shell_session(mut self) -> Self {
        self.session_output = !matches!(self.presentation, BashPresentation::Shared);
        self
    }

    /// Start a separate stopwatch per native command for the elapsed footer.
    /// Host scheduling, cancellation and process deadlines use their own clocks.
    #[must_use]
    pub const fn with_command_timer(mut self, start: fn() -> Box<dyn FnOnce() -> Duration>) -> Self {
        self.timer = Some(start);
        self
    }

    /// Try this leaf in the granted session output directory before allocating
    /// a unique name. An existing file is never overwritten.
    #[must_use]
    pub fn with_preferred_recovery_name(mut self, leaf: LeafName) -> Self {
        self.preferred_leaf = Some(leaf);
        self
    }

    /// How this tool advertises, decodes, invokes and renders a call.
    #[must_use]
    pub const fn bash_presentation(&self) -> BashPresentation {
        self.presentation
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

    fn admit(&self, command: &str, root: &Path) -> Result<(), ToolError> {
        match &self.authority {
            Some(CommandExecutionAuthority::ShellAllowed { fingerprint, .. })
                if fingerprint.context().command == command
                    && (self.workspace_shell.is_none()
                        || (fingerprint.context().environment
                            == trogonai_harness_contracts::CommandEnvironment::WorkspaceClean
                            && !fingerprint.context().background
                            && fingerprint.context().execution_mode
                                == trogonai_harness_tooling::command_admission::CommandExecutionMode::Captured
                            && Path::new(&fingerprint.context().resolved_cwd) == root)) =>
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
        input: &input::BashInput,
        result: Result<ProcessOutput, ProcessError>,
        elapsed: Duration,
    ) -> Result<ToolOutcome, ToolError> {
        self.presentation.report(input, self.shape, result, elapsed)
    }
}

#[async_trait(?Send)]
impl Tool for BashTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_available(&self, host: &Host) -> bool {
        self.workspace_shell.is_some() || host.process().is_some()
    }

    fn unavailable_reason(&self, _host: &Host) -> String {
        "bash needs a host that can run processes".to_owned()
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        decode(self.presentation, arguments).map(|_| ())
    }

    fn uses_command_authority(&self, arguments: &Value) -> bool {
        decode(self.presentation, arguments).is_ok()
    }

    fn with_execution_authority(&self, authority: &dyn std::any::Any) -> Option<Arc<dyn Tool>> {
        authority
            .downcast_ref::<CommandExecutionAuthority>()
            .map(|authority| Arc::new(self.clone().authorized(authority.clone())) as Arc<dyn Tool>)
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn uses_shell_session(&self) -> bool {
        self.session_output
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        if self.workspace_shell.is_some() {
            CapturedCommandHost::WorkspaceClean
        } else {
            CapturedCommandHost::Native
        }
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Command).labelled("Running", "Ran")
    }

    fn script_callable(&self) -> bool {
        true
    }

    fn script_commands(&self) -> Option<&dyn ScriptCommands> {
        Some(self)
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode(self.presentation, &arguments).map_err(ToolError::InvalidArguments)?;
        let process = match &self.workspace_shell {
            Some(binding) => binding.interpreter.as_ref(),
            None => context
                .host
                .process()
                .ok_or_else(|| ToolError::Unsupported(self.unavailable_reason(&context.host)))?,
        };
        let root = context
            .primary_root()
            .ok_or_else(|| ToolError::Failed("bash needs a workspace root to run in".to_owned()))?;
        self.admit(&input.command, root)?;
        let mut command = Command::new(BASH_PROGRAM).current_dir(root);
        let script = self.bind_session(&mut command, context);
        command = command
            .arg("-c")
            .arg(script)
            .arg(BASH_PROGRAM)
            .arg(input.command.as_str());
        if let Some(timeout) = input.timeout {
            command = command.timeout(timeout);
        }
        if self.to_the_end {
            return self.run_to_the_end(&input, command, process, root, context).await;
        }
        let started = context.host.clock().elapsed();
        match self.presentation {
            BashPresentation::Shared => {
                let result = process.run_cancellable(command, &context.cancel).await;
                let elapsed = context.host.clock().elapsed().saturating_sub(started);
                self.report(&input, result, elapsed)
            }
            BashPresentation::FreeHand | BashPresentation::Pi => {
                let timer = self.timer.map(|start| start());
                let retained = process.run_cancellable_retaining(command, &context.cancel).await;
                let elapsed =
                    timer.map_or_else(|| context.host.clock().elapsed().saturating_sub(started), |stop| stop());
                self.native_report(&input, retained, elapsed, context, root).await
            }
        }
    }
}

impl ScriptCommands for BashTool {
    fn script_command(&self, arguments: &Value) -> Result<ScriptCommand, String> {
        let input = decode(self.presentation, arguments)?;
        ScriptCommand::new(input.command, input.timeout)
    }

    fn running_to_the_end(&self) -> Arc<dyn Tool> {
        Arc::new(Self {
            to_the_end: true,
            ..self.clone()
        })
    }
}

impl BashTool {
    /// Runs `command` for a code-mode program: nothing it started outlives it,
    /// and its output goes to the program instead of into a file.
    async fn run_to_the_end(
        &self,
        input: &input::BashInput,
        command: Command,
        process: &dyn ProcessSpawn,
        root: &Path,
        context: &ToolContext,
    ) -> Result<ToolOutcome, ToolError> {
        let limits = ScriptCommand::new(input.command.as_str(), input.timeout).map_err(ToolError::InvalidArguments)?;
        let command = command.timeout(limits.timeout()).ending_detached();
        let mut result = CommandResult::new(input.command.as_str(), root.display().to_string());
        let run = match process.run_cancellable_retaining(command, &context.cancel).await {
            Ok(RetainedProcess::Finished(output)) => {
                match output.status {
                    ExitStatus::Code(code) => result.exit_code = Some(i64::from(code)),
                    ExitStatus::Signal(signal) => result.signal = u32::try_from(signal).ok(),
                }
                result.output_incomplete = output.completeness.is_incomplete();
                command_run(&result, presentation::combined(&output).as_bytes(), None)
            }
            Ok(RetainedProcess::TimedOut { output, .. }) => {
                result.timed_out = true;
                command_run(&result, presentation::combined(&output).as_bytes(), None)
            }
            Err(ProcessError::Timeout(_)) => {
                result.timed_out = true;
                result.output_incomplete = true;
                command_run(&result, &[], None)
            }
            Err(ProcessError::Cancelled) => return Err(ToolError::Cancelled),
            Err(error @ ProcessError::NotFound(_)) => command_not_started(&error.to_string()),
            // The host says this both of a command it could not start and of
            // one it lost, and only the first did nothing.
            Err(error @ ProcessError::SpawnFailed(_)) => {
                result.termination_indeterminate = true;
                result.output_incomplete = true;
                command_run(&result, &[], Some(error.to_string()))
            }
        };
        let mut outcome = ToolOutcome::text(run.output.clone());
        outcome.observations.get_or_insert_with(Box::default).command_run = Some(run);
        Ok(outcome)
    }

    fn results<'a>(&'a self, context: &'a ToolContext) -> Option<&'a dyn trogonai_harness_contracts::ToolResultStore> {
        match &self.workspace_shell {
            Some(binding) => binding.results.as_deref(),
            None => context.tool_result_store.as_deref(),
        }
    }

    fn bind_session(&self, command: &mut Command, context: &ToolContext) -> String {
        let script = self.presentation.output_script();
        if !self.session_output {
            return script.to_owned();
        }
        let session = self.results(context).and_then(|store| store.shell_session());
        match self.presentation {
            BashPresentation::Shared => script.to_owned(),
            BashPresentation::FreeHand => {
                if let Some(directory) = session.and_then(|session| session.log.parent()) {
                    command
                        .env
                        .insert("FREEHAND_SESSION".to_owned(), directory.display().to_string());
                    script.to_owned()
                } else {
                    format!("unset FREEHAND_SESSION; {script}")
                }
            }
            BashPresentation::Pi => {
                command.env.insert("PI_CODING_AGENT".to_owned(), "true".to_owned());
                command
                    .env
                    .insert("PI_SESSION_ID".to_owned(), context.session_id.as_str().to_owned());
                let clear = if let Some(session) = session {
                    command
                        .env
                        .insert("PI_SESSION_FILE".to_owned(), session.log.display().to_string());
                    command.env.insert("PI_PROVIDER".to_owned(), session.provider.clone());
                    command.env.insert("PI_MODEL".to_owned(), session.model.clone());
                    if let Some(reasoning) = &session.reasoning {
                        command.env.insert("PI_REASONING_LEVEL".to_owned(), reasoning.clone());
                        ""
                    } else {
                        "unset PI_REASONING_LEVEL; "
                    }
                } else {
                    "unset PI_SESSION_FILE PI_PROVIDER PI_MODEL PI_REASONING_LEVEL; "
                };
                format!("{clear}{}{script}", constants::PI_OFFLINE_SCRIPT)
            }
        }
    }

    async fn native_report(
        &self,
        input: &input::BashInput,
        retained: Result<RetainedProcess, ProcessError>,
        elapsed: Duration,
        context: &ToolContext,
        root: &Path,
    ) -> Result<ToolOutcome, ToolError> {
        let (output, timed_out) = match retained {
            Ok(RetainedProcess::Finished(output)) => (output, false),
            Ok(RetainedProcess::TimedOut { output, .. }) => (output, true),
            Err(ProcessError::Timeout(_)) => {
                return self.presentation.native_timeout_without_output(input);
            }
            Err(ProcessError::Cancelled) => return Err(ToolError::Cancelled),
            Err(error) => return Err(ToolError::Failed(error.to_string())),
        };
        let combined = presentation::combined(&output);
        let preview = shown::cut(self.presentation, self.shape, &combined, None);
        let recovery = if preview.truncated && !context.cancel.is_cancelled() {
            Some(if self.session_output {
                // FreeHand records the command in the private file only. The
                // inline result is still rendered from the process streams.
                let mut saved = combined;
                if self.presentation == BashPresentation::FreeHand {
                    saved.insert_str(0, &format!("$ {}\n", input.command));
                }
                recovery::save_private(
                    self.results(context),
                    context.call_id.as_str(),
                    &saved,
                    self.preferred_leaf.as_ref(),
                )
                .await
            } else {
                recovery::save(
                    context.host.files(),
                    root,
                    context.session_id.as_str(),
                    context.call_id.as_str(),
                    &combined,
                )
                .await
            })
        } else {
            None
        };
        self.presentation
            .native_report(input, self.shape, &output, timed_out, recovery.as_ref(), elapsed)
    }
}

#[cfg(test)]
mod tests;
