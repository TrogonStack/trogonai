//! Running the `run_command` tool call, from an admitted request to a result.
//!
//! Running the `run_command` tool call, from an admitted request to a result.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use trogonai_harness_contracts::{CommandEnvironment, ToolContext, ToolError, ToolOutcome};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::command_admission::{CommandContext, CommandExecutionAuthority, CommandExecutionMode};
use trogonai_harness_tooling::command_artifact::CommandArtifacts;
use trogonai_harness_tooling::command_contract::{CommandResult, RunCommandResult};
use trogonai_harness_tooling::command_execution::Machine;
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::command_replay::{Capture, ReplaySpoolStore};
use trogonai_harness_tooling::command_route::{
    RouteError, RouteKind, RouteSettings, RoutedRunError, execute_prepared_command, prepare_authorized_route,
    validate_config_context,
};
use trogonai_harness_tooling::compatibility::{
    AmbiguousCompatibility, CompatibleCommand, RunCommandRequest, dispatch_compatible_command,
};
use trogonai_harness_tooling::direct_execution::RunWatcher;
use trogonai_harness_tooling::direct_output::{CallbackProjection, Delivery, LiveChunk};
use trogonai_harness_tooling::direct_run::{RunDeadline, elapsed_ms, now_ms};
use trogonai_harness_tooling::shell_snapshot::StartupApproval;
use trogonai_harness_types::{CommandOutputReplay, CommandProcessOutcome, ToolResultMemory, UnixMillis};

use crate::command_result_mapping::foreground;
use crate::tool_contracts::ToolExecutionResult;

/// Why a `run_command` call has no result to report.
///
/// Both are here, and both mean the call is reported as having failed to run rather than as
/// having run and failed.
#[derive(Debug, thiserror::Error)]
pub enum RunCommandToolError {
    /// More than one registered tool claims this command line.
    #[error(transparent)]
    AmbiguousCompatibility(#[from] AmbiguousCompatibility),
    /// A tool claimed a command line that was not admitted to a shell.
    #[error("a tool claimed a command line that was not admitted to a shell")]
    CommandAdmissionChanged,
    /// The command could not be routed, or could not be run.
    #[error(transparent)]
    Routed(#[from] RoutedRunError),
}

/// The registered tools that may claim a command line for themselves.
///
/// A caller with no registry to offer simply does not offer one, and every command goes to the
/// route.
pub struct CompatibilityHandoff<'a> {
    /// The tools that are asked whether the command line is theirs.
    pub registry: &'a Registry,
    /// What the tool that claims it would be called with.
    pub context: &'a ToolContext,
}

/// One `run_command` call, and everything about how it is meant to run.
///
/// Built with [`of`](Self::of) and narrowed by the builders, so a caller states
/// only what is true of the call it is making.
pub struct RunCommandTool<'a> {
    target_os: TargetOs,
    #[expect(dead_code, reason = "retained for the run-command call record")]
    workspace_root: &'a str,
    max_output_bytes: usize,
    timeout: Option<Duration>,
    started_at: Option<UnixMillis>,
    cancel: CancelToken,
    interactive: bool,
    spool: Option<Arc<dyn ReplaySpoolStore>>,
    artifacts: Option<&'a dyn CommandArtifacts>,
    compatibility: Option<CompatibilityHandoff<'a>>,
}

impl<'a> RunCommandTool<'a> {
    /// A call in `workspace_root`, keeping at most `max_output_bytes` of what
    /// the command writes.
    #[must_use]
    pub fn of(workspace_root: &'a str, target_os: TargetOs, max_output_bytes: usize) -> Self {
        Self {
            target_os,
            workspace_root,
            max_output_bytes,
            timeout: None,
            started_at: None,
            cancel: CancelToken::new(),
            interactive: false,
            spool: None,
            artifacts: None,
            compatibility: None,
        }
    }

    /// The same call, given `timeout` to finish from `started_at` onwards.
    #[must_use]
    pub const fn within(mut self, timeout: Duration, started_at: Option<UnixMillis>) -> Self {
        self.timeout = Some(timeout);
        self.started_at = started_at;
        self
    }

    /// The same call, stopped when `cancel` is cancelled.
    #[must_use]
    pub fn stopped_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// The same call, with a person watching it run.
    ///
    /// Watching is what makes the output worth keeping: only a call somebody is looking at can
    /// be asked to show the same output again.
    #[must_use]
    pub const fn watched(mut self) -> Self {
        self.interactive = true;
        self
    }

    /// The same call, spilling output too large to hold to `spool`.
    #[must_use]
    pub fn spilling_replay_to(mut self, spool: Arc<dyn ReplaySpoolStore>) -> Self {
        self.spool = Some(spool);
        self
    }

    /// The same call, spilling oversized results to `artifacts`.
    #[must_use]
    pub const fn spilling_to(mut self, artifacts: &'a dyn CommandArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// The same call, offering the command line to the registered tools first.
    #[must_use]
    pub const fn offered_to(mut self, compatibility: CompatibilityHandoff<'a>) -> Self {
        self.compatibility = Some(compatibility);
        self
    }

    /// What the request is judged and routed as.
    ///
    /// `background` is `false` because a command left running is a different tool call with a
    /// different result.
    fn command_context(&self, request: &RunCommandRequest, startup: StartupApproval) -> CommandContext {
        CommandContext {
            command: request.command.clone(),
            resolved_cwd: request.resolved_cwd.to_string_lossy().into_owned(),
            background: false,
            target_os: self.target_os,
            environment: request.environment.clone(),
            execution_mode: CommandExecutionMode::Captured,
            startup,
        }
    }

    /// How the command runs, whichever route it turns out to take.
    fn settings<'run>(&'run self, deadline: RunDeadline) -> RouteSettings<'run> {
        let mut settings = RouteSettings::of(self.target_os)
            .keeping_at_most(self.max_output_bytes)
            .within(deadline)
            .stopped_by(self.cancel.clone())
            .showing(if self.interactive {
                CallbackProjection::Raw
            } else {
                CallbackProjection::ModelSafe
            });
        if let Some(artifacts) = self.artifacts {
            settings = settings.spilling_to(artifacts);
        }
        settings
    }
}

/// What an earlier attempt at this command left for a retry to continue.
///
/// They are one value because the second is only ever true when the first is absent: a retry
/// either has the earlier bytes, or knows they are gone, or is the first attempt.
#[derive(Debug, Default)]
pub enum ReplayHandoff {
    /// Nothing has run yet.
    #[default]
    Fresh,
    /// An earlier attempt accepted these bytes.
    Continued(Box<Capture>),
    /// An earlier attempt's bytes could not be kept.
    Lost,
}

/// What this attempt records of what the command writes.
#[derive(Debug, Default)]
struct ReplayRecording {
    capture: Option<Box<Capture>>,
    unavailable: bool,
}

impl ReplayRecording {
    /// What a call keeps of its output, given what an earlier attempt kept.
    ///
    /// A call nobody is watching keeps nothing, because the only reason to keep it is to show
    /// it again.
    fn begin(
        interactive: bool,
        inline_limit: usize,
        comparison_limit: usize,
        spool: Option<Arc<dyn ReplaySpoolStore>>,
        continued: ReplayHandoff,
    ) -> Self {
        if !interactive {
            return Self::default();
        }
        let mut capture = match continued {
            ReplayHandoff::Lost => {
                return Self {
                    capture: None,
                    unavailable: true,
                };
            }
            ReplayHandoff::Continued(capture) => capture,
            ReplayHandoff::Fresh => Box::new(Capture::new(inline_limit, spool)),
        };
        capture.set_comparison_limit(comparison_limit);
        Self {
            capture: Some(capture),
            unavailable: false,
        }
    }
}

/// A watcher that files what a run accepted before passing it on.
struct ReplayWatcher<'a> {
    capture: Option<&'a mut Capture>,
    accepted_anything: bool,
    watcher: &'a mut dyn RunWatcher,
}

#[async_trait]
impl RunWatcher for ReplayWatcher<'_> {
    async fn saw(&mut self, delivery: Delivery) {
        if let Some(accepted) = delivery.accepted.as_ref()
            && !accepted.bytes.is_empty()
        {
            self.accepted_anything = true;
            if let Some(capture) = self.capture.as_deref_mut() {
                capture.append_accepted(accepted.stream, &accepted.bytes).await;
            }
        }
        self.watcher.saw(delivery).await;
    }
}

/// How a command's process ended, when it ended in a way worth remembering.
///
/// A command left running has not ended, and one that exited zero ended the way it was asked
/// to; neither is worth a line in the transcript.
#[must_use]
fn command_process_outcome(result: &RunCommandResult) -> Option<CommandProcessOutcome> {
    let command = result.command_result.as_ref()?;
    if let Some(signal) = command.signal {
        return Some(CommandProcessOutcome::Signaled { signal });
    }
    match command.exit_code {
        Some(code) if code != 0 => Some(CommandProcessOutcome::Exited { code }),
        _ => None,
    }
}

/// Hands what this attempt kept on to the result that carries it.
fn finish(
    recording: ReplayRecording,
    accepted_anything: bool,
    lost_before: bool,
    process_result: Option<&RunCommandResult>,
    mut result: ToolExecutionResult,
) -> ToolExecutionResult {
    let unavailable = recording.unavailable && (lost_before || accepted_anything);
    if let Some(outcome) = process_result.and_then(command_process_outcome) {
        result.tool_result_memory = Some(result.tool_result_memory.unwrap_or_else(empty_memory).ending(outcome));
    }
    if unavailable {
        result.tool_result_memory = Some(
            result
                .tool_result_memory
                .unwrap_or_else(empty_memory)
                .replayable(CommandOutputReplay::Unavailable),
        );
    }
    result.command_replay_capture = recording.capture;
    result
}

/// The memory a result that had none starts from.
fn empty_memory() -> ToolResultMemory {
    ToolResultMemory::inline(0, 0, false)
}

/// Runs an admitted `run_command` call and says what it produced.
///
/// # Errors
///
/// Returns [`RunCommandToolError`] when more than one tool claims the command
/// line, when a tool claims a line that was not admitted to a shell, or when
/// the command could not be routed or run. A command that ran and failed is not
/// an error: it is a result whose status is a failure.
pub async fn run_command_tool(
    call: &RunCommandTool<'_>,
    request: &RunCommandRequest,
    authority: &CommandExecutionAuthority,
    continued: ReplayHandoff,
    machine: &Machine<'_>,
    tracer: &Tracer,
    watcher: &mut dyn RunWatcher,
) -> Result<ToolExecutionResult, RunCommandToolError> {
    let lost_before = matches!(continued, ReplayHandoff::Lost);
    let command_ctx = call.command_context(request, authority.fingerprint().context().startup);
    let started_at = call
        .started_at
        .or_else(|| call.timeout.is_some().then(|| UnixMillis::new(now_ms(machine.clock))));

    validate_config_context(&command_ctx, call.target_os).map_err(RoutedRunError::from)?;
    let route =
        prepare_authorized_route(tracer, &command_ctx, authority, call.target_os).map_err(RoutedRunError::from)?;

    if let Some(handoff) = call.compatibility.as_ref() {
        let claimed = dispatch_compatible_command(handoff.registry, request, handoff.context)
            .await
            .map_err(RunCommandToolError::AmbiguousCompatibility)?;
        if let CompatibleCommand::Handled(answer) = claimed {
            if route.kind() != RouteKind::ApprovedShell {
                return Err(RunCommandToolError::CommandAdmissionChanged);
            }
            return Ok(finish_compatible(call, continued, lost_before, watcher, answer).await);
        }
    }

    let deadline = match (call.timeout, started_at) {
        (Some(timeout), Some(started_at)) => RunDeadline::new(
            started_at.as_millis(),
            u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        ),
        _ => RunDeadline::none(),
    };
    let settings = call.settings(deadline);

    let mut recording = ReplayRecording::begin(
        call.interactive,
        call.max_output_bytes,
        route.foreground_result_comparison_limit(call.max_output_bytes),
        call.spool.clone(),
        continued,
    );

    let mut recorder = ReplayWatcher {
        capture: recording.capture.as_deref_mut(),
        accepted_anything: false,
        watcher,
    };
    let routed = execute_prepared_command(&route, &settings, machine, tracer, &mut recorder).await;
    let accepted_anything = recorder.accepted_anything;

    let routed = match routed {
        Ok(routed) => routed,
        Err(error) if error.is_timeout() => {
            let ran_for =
                started_at.map(|started| Duration::from_millis(elapsed_ms(started.as_millis(), now_ms(machine.clock))));
            return Ok(finish(
                recording,
                accepted_anything,
                lost_before,
                None,
                foreground::timeout_failure(&request.command, &command_ctx.resolved_cwd, call.timeout, ran_for),
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let result = routed.result;

    if let Some(cancelled) = foreground::cancelled_failure(&result) {
        return Ok(cancelled);
    }

    if let Some(failure) = foreground::non_zero_failure(&result) {
        return Ok(finish(
            recording,
            accepted_anything,
            lost_before,
            Some(&result),
            failure,
        ));
    }

    let succeeded = ToolExecutionResult {
        command_result_json: result.command_result.as_ref().map(CommandResult::to_json),
        ..ToolExecutionResult::success(result.output.clone())
    };
    Ok(finish(
        recording,
        accepted_anything,
        lost_before,
        Some(&result),
        succeeded,
    ))
}

/// Reports a command line a registered tool ran instead of the shell.
///
/// Only a tool that succeeded has its output shown: a tool that failed has already said why,
/// and showing its explanation as though the command had printed it would put words in the
/// command's mouth.
async fn finish_compatible(
    call: &RunCommandTool<'_>,
    continued: ReplayHandoff,
    lost_before: bool,
    watcher: &mut dyn RunWatcher,
    answer: Result<ToolOutcome, ToolError>,
) -> ToolExecutionResult {
    let mut recording = ReplayRecording::begin(
        call.interactive,
        call.max_output_bytes,
        call.max_output_bytes,
        call.spool.clone(),
        continued,
    );
    let (succeeded, output) = match answer {
        Ok(outcome) => (true, outcome.content),
        Err(error) => (false, error.to_string()),
    };

    let mut accepted_anything = false;
    if succeeded && call.interactive && !output.is_empty() {
        let mut recorder = ReplayWatcher {
            capture: recording.capture.as_deref_mut(),
            accepted_anything: false,
            watcher,
        };
        let chunk = LiveChunk {
            stream: Stream::Stdout,
            bytes: output.clone().into_bytes(),
        };
        recorder
            .saw(Delivery {
                accepted: Some(chunk.clone()),
                watched: vec![chunk],
            })
            .await;
        accepted_anything = recorder.accepted_anything;
    }

    let result = if succeeded {
        ToolExecutionResult::success(output)
    } else {
        ToolExecutionResult::failure(output)
    };
    finish(recording, accepted_anything, lost_before, None, result)
}

pub use crate::constants::{WORKSPACE_MAX_TIMEOUT, WORKSPACE_MIN_TIMEOUT};

/// Why a workspace host could not run the command it was handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceExecuteError {
    /// The host was asked for something it will not run.
    #[error("the workspace host was asked for something it cannot run")]
    InvalidInput,
    /// The host answered with something that is not a result.
    #[error("the workspace host answered with something that is not a result")]
    InvalidResult,
    /// The command outlasted the window the host was given.
    #[error("the command outlasted the window the workspace host was given")]
    Deadline,
    /// The host failed while running the command.
    #[error("the workspace host failed while running the command")]
    HostFailure,
    /// There is no host to run the command.
    #[error("there is no workspace host to run the command")]
    Unavailable,
}

/// Somewhere a command runs that is not this process.
///
/// The implementor is that unit's to port; what is here is the seam, so a workspace command can
/// be run and tested without a JavaScript embedder on the other side of it.
#[async_trait]
pub trait WorkspaceExecutor: Send + Sync {
    /// Runs `command` in `cwd`, giving it at most `timeout` to finish.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceExecuteError`] when the host will not run the request,
    /// when it cannot be reached, or when it answers with something that is not
    /// a result.
    async fn execute(
        &self,
        command: &str,
        cwd: &str,
        timeout: Duration,
    ) -> Result<RunCommandResult, WorkspaceExecuteError>;
}

/// Why a command handed to a workspace host has no result to report.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceRunError {
    /// The request was not made in a clean workspace environment.
    #[error("this command was not requested in a clean workspace environment")]
    NotWorkspaceClean,
    /// The command was not allowed onto a route.
    #[error(transparent)]
    Route(#[from] RouteError),
    /// The workspace host could not run it.
    #[error(transparent)]
    Executor(#[from] WorkspaceExecuteError),
}

/// Runs an admitted `run_command` call on a host that owns the workspace.
///
/// Nothing is recorded for a replay. A workspace host reports what the command
/// wrote once it has finished, so there is no stream of reads to file away as
/// they arrive, and nothing for a widened retry to continue.
///
/// # Errors
///
/// Returns [`WorkspaceRunError`] when the request was not made in a clean
/// workspace environment, when the authority no longer covers it, or when the
/// host could not run it. A command that ran and failed is not an error.
pub async fn run_workspace_command_tool(
    request: &RunCommandRequest,
    command_ctx: &CommandContext,
    authority: &CommandExecutionAuthority,
    executor: &dyn WorkspaceExecutor,
    timeout: Option<Duration>,
    clock: &dyn Clock,
    tracer: &Tracer,
) -> Result<ToolExecutionResult, WorkspaceRunError> {
    if request.environment != CommandEnvironment::WorkspaceClean {
        return Err(WorkspaceRunError::NotWorkspaceClean);
    }
    prepare_authorized_route(tracer, command_ctx, authority, command_ctx.target_os)?;

    let timeout = timeout
        .unwrap_or(WORKSPACE_MAX_TIMEOUT)
        .clamp(WORKSPACE_MIN_TIMEOUT, WORKSPACE_MAX_TIMEOUT);
    let started_at = now_ms(clock);
    let result = match executor
        .execute(&request.command, &command_ctx.resolved_cwd, timeout)
        .await
    {
        Ok(result) => result,
        Err(WorkspaceExecuteError::Deadline) => {
            let ran_for = Duration::from_millis(elapsed_ms(started_at, now_ms(clock)));
            return Ok(foreground::timeout_failure(
                &request.command,
                &command_ctx.resolved_cwd,
                Some(timeout),
                Some(ran_for),
            ));
        }
        Err(error) => return Err(error.into()),
    };

    let reported = foreground::cancelled_failure(&result)
        .or_else(|| foreground::non_zero_failure(&result))
        .unwrap_or_else(|| ToolExecutionResult {
            command_result_json: result.command_result.as_ref().map(CommandResult::to_json),
            ..ToolExecutionResult::success(result.output.clone())
        });
    Ok(finish(
        ReplayRecording::default(),
        false,
        false,
        Some(&result),
        reported,
    ))
}

#[cfg(test)]
mod tests;
