//! The native `shell` tool the model runs commands through.

use crate::tool_schema::shipped_name;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::{
    CallPresentation, CapturedCommandHost, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk,
    ToolSpec,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::ResultCommitToken;
use trogonai_harness_tooling::command_admission::CommandExecutionAuthority;
use trogonai_harness_tooling::command_artifact::CommandArtifacts;
use trogonai_harness_tooling::command_replay::{ReplaySpoolStore, UnsavedReplay};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::managed_execution::Runtime;

#[cfg(not(all(unix, not(target_arch = "wasm32"))))]
use super::call::call;
use super::call_types::{ShellCallError, ShellExecutionContext};
use super::classification::{presentation, reads_only};
use super::decode::{DecodeError, decode_for, try_decode, try_decode_for};
use super::fields::ShellSurface;
use super::input::Action;
#[cfg(all(unix, not(target_arch = "wasm32")))]
use super::native::{ShellTerminalSource, call_with_terminal};
use super::schema;
use super::validation::validate;

/// The managed shell tool, offered as `shell` or as `shell_session`.
#[derive(Clone)]
pub struct ShellTool {
    spec: ToolSpec,
    surface: ShellSurface,
    runtime: Option<Arc<Runtime>>,
    authority: Option<CommandExecutionAuthority>,
    captured_command_host: CapturedCommandHost,
    login_shell: Option<PathBuf>,
    target_os: TargetOs,
    max_command_output_bytes: usize,
    output_limit: OutputLimit,
    command_timeout_ms: Option<u64>,
    command_artifacts: Option<Arc<dyn CommandArtifacts>>,
    replay_capability: Arc<dyn ReplaySpoolStore>,
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    terminal: Option<Arc<ShellTerminalSource>>,
}

impl std::fmt::Debug for ShellTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ShellTool")
            .field("surface", &self.surface)
            .field("runtime", &self.runtime.is_some())
            .field("authority", &self.authority.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for ShellTool {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellTool {
    /// The tool as it ships, with nothing behind its execution path.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: spec_for(ShellSurface::Shell),
            surface: ShellSurface::Shell,
            runtime: None,
            authority: None,
            captured_command_host: CapturedCommandHost::Native,
            login_shell: None,
            target_os: if cfg!(target_os = "macos") {
                TargetOs::MacOs
            } else {
                TargetOs::Linux
            },
            max_command_output_bytes: 256 * 1024,
            output_limit: OutputLimit::DEFAULT,
            command_timeout_ms: None,
            command_artifacts: None,
            replay_capability: Arc::new(UnsavedReplay),
            #[cfg(all(unix, not(target_arch = "wasm32")))]
            terminal: None,
        }
    }

    /// The same tool, offered as `shell_session`: everything `shell` does, plus a TTY, typed
    /// input, and the choice of shell and startup files.
    ///
    /// Build it from the `shell` a runtime registers, so both share one runtime, terminal and
    /// set of sessions, and a session either starts can be observed or stopped through the other.
    #[must_use]
    pub fn session(&self) -> Self {
        Self {
            spec: spec_for(ShellSurface::Session),
            surface: ShellSurface::Session,
            ..self.clone()
        }
    }

    /// The same tool, backed by a managed execution runtime.
    #[must_use]
    pub fn served_by(mut self, runtime: Arc<Runtime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// The same tool, authorized for the next captured run.
    #[must_use]
    pub fn authorized(mut self, authority: CommandExecutionAuthority) -> Self {
        self.authority = Some(authority);
        self
    }

    /// The same tool, reading the login shell from this path when one is known.
    #[must_use]
    pub fn login_shell(mut self, path: impl Into<PathBuf>) -> Self {
        self.login_shell = Some(path.into());
        self
    }

    /// The same tool, giving a command this long when its call names no
    /// timeout of its own. A call that names one keeps it.
    #[must_use]
    pub const fn command_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.command_timeout_ms = Some(timeout_ms);
        self
    }

    /// The same tool, spilling output past its allowance to `artifacts`.
    #[must_use]
    pub fn spilling_to(mut self, artifacts: Arc<dyn CommandArtifacts>) -> Self {
        self.command_artifacts = Some(artifacts);
        self
    }

    /// The same tool, spooling replay bytes to `spool`.
    ///
    /// Without one a command's output is not saved, and its result names no
    /// saved output to read back.
    #[must_use]
    pub fn spilling_replay_to(mut self, spool: Arc<dyn ReplaySpoolStore>) -> Self {
        self.replay_capability = spool;
        self
    }

    /// The same tool, with `tty: true` calls reaching a real terminal host
    /// through `source` instead of answering `Unavailable`.
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    #[must_use]
    pub fn terminal_served_by(mut self, source: Arc<ShellTerminalSource>) -> Self {
        self.terminal = Some(source);
        self
    }

    fn execution_context<'a>(
        &'a self,
        tool: &'a ToolContext,
        result_commit_sink: Option<&'a mut Option<ResultCommitToken>>,
    ) -> Result<ShellExecutionContext<'a>, ToolError> {
        let runtime = self
            .runtime
            .as_ref()
            .ok_or_else(|| ToolError::Failed(super::errors::unavailable()))?;
        Ok(ShellExecutionContext {
            tool,
            runtime: Arc::clone(runtime),
            authority: self.authority.clone(),
            captured_command_host: self.captured_command_host,
            login_shell: self.login_shell.as_deref(),
            target_os: self.target_os,
            max_command_output_bytes: self.max_command_output_bytes,
            max_tool_result_bytes: self.output_limit.max_bytes,
            command_timeout_ms: self.command_timeout_ms,
            command_artifacts: self.command_artifacts.clone(),
            replay_capability: Arc::clone(&self.replay_capability),
            cancel_flag: Some(Arc::clone(tool.cancel.as_flag())),
            publish_command_result: true,
            publish_tool_result_memory: true,
            result_commit_sink,
        })
    }
}

#[async_trait(?Send)]
impl Tool for ShellTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_available(&self, _host: &trogonai_harness_host::Host) -> bool {
        #[cfg(all(unix, not(target_arch = "wasm32")))]
        let has_terminal_backend = self.terminal.is_some();
        #[cfg(not(all(unix, not(target_arch = "wasm32"))))]
        let has_terminal_backend = false;
        self.runtime
            .as_ref()
            .is_some_and(|runtime| runtime.has_captured_backend() || has_terminal_backend)
    }

    fn unavailable_reason(&self, _host: &trogonai_harness_host::Host) -> String {
        super::errors::unavailable()
    }

    fn with_execution_authority(&self, authority: &dyn std::any::Any) -> Option<Arc<dyn Tool>> {
        authority.downcast_ref::<CommandExecutionAuthority>().map(|authority| {
            #[cfg_attr(
                all(unix, not(target_arch = "wasm32")),
                expect(
                    clippy::arc_with_non_send_sync,
                    reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
                )
            )]
            let authorized = Arc::new(self.clone().authorized(authority.clone())) as Arc<dyn Tool>;
            authorized
        })
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(trogonai_harness_types::ToolActivityKind::Command).labelled("Running", "Ran")
    }

    fn presentation_for(&self, arguments: &Value) -> CallPresentation {
        presentation(arguments).unwrap_or_else(|| self.presentation())
    }

    fn requires_approval(&self) -> bool {
        true
    }

    /// Read with every field the runtime accepts, whichever tool was called: a `shell` call
    /// naming `tty` is refused before it runs, and until then it is judged as the command it asks
    /// to run rather than as something less.
    fn uses_command_authority(&self, arguments: &Value) -> bool {
        try_decode(arguments)
            .ok()
            .is_some_and(|input| input.action == Action::Run)
    }

    fn call_reads_only(&self, arguments: &Value) -> bool {
        try_decode_for(self.surface, arguments)
            .ok()
            .is_some_and(|input| reads_only(&input))
    }

    fn captured_command_host(&self) -> CapturedCommandHost {
        self.captured_command_host
    }

    fn canonical_arguments(&self, arguments: &Value) -> Option<Value> {
        let object = arguments.as_object()?;
        if object.contains_key("action") {
            return None;
        }
        let input = try_decode_for(self.surface, arguments).ok()?;
        validate(&input).ok()?;
        let mut canonical = object.clone();
        canonical.insert("action".to_owned(), Value::String(input.action.label().to_owned()));
        Some(Value::Object(canonical))
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        let input = try_decode_for(self.surface, arguments).map_err(|DecodeError| {
            super::correction::request_correction_for(self.surface, arguments, self.runtime.is_some())
        })?;
        validate(&input)
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode_for(self.surface, &arguments, self.runtime.is_some()).map_err(ToolError::Failed)?;
        let mut result_commit_sink = None;
        let exec = self.execution_context(context, Some(&mut result_commit_sink))?;
        #[cfg(all(unix, not(target_arch = "wasm32")))]
        let result = call_with_terminal(self.terminal.as_deref(), input, exec, context).await;
        #[cfg(not(all(unix, not(target_arch = "wasm32"))))]
        let result = call(input, exec, None).await;
        let result = match (result, result_commit_sink.take()) {
            (Ok(result), Some(token)) => {
                token.commit().map_err(|error| ToolError::Failed(error.to_string()))?;
                result
            }
            (Ok(result), None) => result,
            (Err(error), token) => {
                if let Some(token) = token {
                    token.cancel();
                }
                return Err(map_call_error(error));
            }
        };
        let mut outcome = if result.is_error {
            ToolOutcome::text(result.body).with_error(true)
        } else {
            ToolOutcome::text(result.body)
        };
        if let Some(memory) = result.metadata.tool_result_memory {
            outcome = outcome.reporting_shell_memory(memory);
        }
        if let Some(record) = result.metadata.command_result_json {
            outcome
                .observations
                .get_or_insert_with(Box::default)
                .command_result_json = Some(record);
        }
        Ok(outcome)
    }
}

trait ShellOutcomeExt {
    fn with_error(self, is_error: bool) -> Self;
    fn reporting_shell_memory(self, memory: trogonai_harness_types::ToolResultMemory) -> Self;
}

impl ShellOutcomeExt for ToolOutcome {
    fn with_error(mut self, is_error: bool) -> Self {
        self.is_error = is_error;
        self
    }

    fn reporting_shell_memory(mut self, memory: trogonai_harness_types::ToolResultMemory) -> Self {
        self.artifacts = memory.artifacts().cloned().map(Box::new);
        self
    }
}

fn map_call_error(error: ShellCallError) -> ToolError {
    match error {
        ShellCallError::Unavailable(message) | ShellCallError::Runtime(message) => ToolError::Failed(message),
        ShellCallError::Finish(finish) => ToolError::Failed(finish.to_string()),
        ShellCallError::TerminalFailure(body) => ToolError::Failed(body),
        ShellCallError::Cancelled => ToolError::Cancelled,
    }
}

fn spec_for(surface: ShellSurface) -> ToolSpec {
    ToolSpec {
        name: shipped_name(surface.tool_name()),
        description: schema::description_for(surface).to_owned(),
        input_schema: schema::input_schema_for(surface).to_json(),
        risk: ToolRisk::Reversible,
        permission_target: PermissionTarget::ToolName,
        permission_category: None,
    }
}

/// The `shell` tool spec exec-only ask turns advertise.
#[must_use]
pub fn shell_process_only_spec() -> ToolSpec {
    ToolSpec {
        input_schema: schema::process_input_schema().to_json(),
        ..spec_for(ShellSurface::Shell)
    }
}

#[cfg(test)]
mod tests;
