use std::path::PathBuf;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::{
    CommandCompatibility, CommandEnvironment, PermissionMode, PermissionTarget, Tool, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, ScriptedPipeline, memory_host};
use trogonai_harness_host::{ExitStatus, PipelineEvent, PipelineStream};
use trogonai_harness_tooling::command_admission::{AdmissionFingerprint, ShellAuthorizationSource};
use trogonai_harness_tooling::direct_execution::Unwatched;
use trogonai_harness_types::{SessionId, ToolCallId, ToolName};

use super::*;
use crate::tool_contracts::ToolExecutionStatus;

const LIMIT: usize = 4096;

/// A tool that claims every command line starting with its prefix.
struct Installer {
    spec: ToolSpec,
    fails: bool,
}

impl Installer {
    fn new(fails: bool) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new("installer").expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::default(),
                risk: ToolRisk::Irreversible,
                permission_category: None,
            },
            fails,
        }
    }
}

#[async_trait(?Send)]
impl Tool for Installer {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("called by name"))
    }

    fn command_compatibility(&self) -> Option<&dyn CommandCompatibility> {
        Some(self)
    }
}

#[async_trait]
impl CommandCompatibility for Installer {
    fn matches(&self, command: &str) -> bool {
        command.starts_with("npm ") || command.starts_with("pwd")
    }

    async fn execute(&self, command: &str, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        if self.fails {
            return Err(ToolError::Failed(format!("could not install: {command}")));
        }
        Ok(ToolOutcome::text(format!("installed via {command}")))
    }
}

/// A watcher that keeps what it was shown.
#[derive(Debug, Default)]
struct Watching {
    accepted: Vec<String>,
}

#[async_trait]
impl RunWatcher for Watching {
    async fn saw(&mut self, delivery: Delivery) {
        if let Some(accepted) = delivery.accepted.as_ref() {
            self.accepted
                .push(String::from_utf8_lossy(&accepted.bytes).into_owned());
        }
    }
}

fn request(command: &str) -> RunCommandRequest {
    RunCommandRequest {
        command: command.to_owned(),
        resolved_cwd: PathBuf::from("/workspace"),
        environment: CommandEnvironment::Legacy,
    }
}

fn context(command: &str, target_os: TargetOs) -> CommandContext {
    CommandContext::new(command, "/workspace", false, target_os)
}

fn shell_authority(context: &CommandContext) -> CommandExecutionAuthority {
    CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(context),
        source: ShellAuthorizationSource::InteractiveOnce,
    }
}

fn direct_authority(context: &CommandContext) -> CommandExecutionAuthority {
    CommandExecutionAuthority::DirectOnly(AdmissionFingerprint::new(context))
}

fn tool_context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/workspace")],
        home: None,
        tool_result_store: None,
    }
}

fn registry(fails: bool) -> Registry {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Installer::new(fails)))
        .expect("distinct tool names");
    registry
}

fn wrote(stream: PipelineStream, bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage: 0,
        stream,
        bytes: bytes.to_vec(),
    }
}

fn ended(code: i32) -> PipelineEvent {
    PipelineEvent::Ended {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(code),
    }
}

fn ran(
    call: &RunCommandTool<'_>,
    command: &str,
    authority: &CommandExecutionAuthority,
    continued: ReplayHandoff,
    spawn: &ScriptedPipeline,
    watcher: &mut dyn RunWatcher,
) -> Result<ToolExecutionResult, RunCommandToolError> {
    let clock = FixedClock::new();
    block_on(run_command_tool(
        call,
        &request(command),
        authority,
        continued,
        &Machine {
            spawn,
            clock: &clock,
            snapshots: None,
        },
        &Tracer::disabled(),
        watcher,
    ))
}

#[test]
fn a_command_that_plans_is_run_as_the_plan_rather_than_through_a_shell() {
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"/workspace\n"), ended(0)]);
    let command_ctx = context("pwd", TargetOs::Linux);

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT),
        "pwd",
        &direct_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect("the command ran");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(spawn.started()[0][0].program, "/bin/pwd");
    assert!(result.model_output.contains("/workspace"));
    assert!(result.command_result_json.is_some());
}

#[test]
fn a_command_that_ended_badly_is_reported_as_a_failure_carrying_how_it_ended() {
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stderr, b"nope\n"), ended(1)]);
    let command_ctx = context("echo hi > out", TargetOs::Linux);

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT),
        "echo hi > out",
        &shell_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect("a command that failed still ran");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(result.model_output.contains("nope"));
    assert_eq!(
        result
            .tool_result_memory
            .as_ref()
            .and_then(ToolResultMemory::command_process),
        Some(CommandProcessOutcome::Exited { code: 1 })
    );
}

#[test]
fn a_command_that_outlasted_its_window_is_reported_as_having_timed_out() {
    let spawn = ScriptedPipeline::answering(vec![ended(0)]);
    let command_ctx = context("echo hi > out", TargetOs::Linux);

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT).within(Duration::ZERO, None),
        "echo hi > out",
        &shell_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect("a command out of time is a result, not an error");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(result.model_output.contains("timeout=true"));
    assert!(spawn.started().is_empty(), "nothing may have been run");
}

#[test]
fn a_command_the_person_had_already_stopped_has_nothing_to_report() {
    let spawn = ScriptedPipeline::answering(vec![ended(0)]);
    let command_ctx = context("echo hi > out", TargetOs::Linux);
    let cancel = CancelToken::new();
    cancel.cancel();

    let refused = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT).stopped_by(cancel),
        "echo hi > out",
        &shell_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect_err("a stopped command never ran");

    assert!(matches!(refused, RunCommandToolError::Routed(_)));
    assert!(spawn.started().is_empty(), "nothing may have been run");
}

#[test]
fn a_registered_tool_that_claims_the_command_line_runs_it_instead_of_the_shell() {
    let spawn = ScriptedPipeline::answering(vec![ended(0)]);
    let command_ctx = context("npm install", TargetOs::Linux);
    let registry = registry(false);
    let tool_context = tool_context();

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT).offered_to(CompatibilityHandoff {
            registry: &registry,
            context: &tool_context,
        }),
        "npm install",
        &shell_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect("the tool ran the command line");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(result.model_output, "installed via npm install");
    assert!(spawn.started().is_empty(), "no shell may have been run");
}

#[test]
fn a_tool_that_failed_the_command_line_speaks_for_itself() {
    let spawn = ScriptedPipeline::answering(vec![ended(0)]);
    let command_ctx = context("npm install", TargetOs::Linux);
    let registry = registry(true);
    let tool_context = tool_context();

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT)
            .watched()
            .offered_to(CompatibilityHandoff {
                registry: &registry,
                context: &tool_context,
            }),
        "npm install",
        &shell_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect("a tool that failed still answered");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(result.model_output.contains("could not install"));
}

#[test]
fn a_tool_claiming_a_line_that_was_never_admitted_to_a_shell_stops_the_call() {
    let spawn = ScriptedPipeline::answering(vec![ended(0)]);
    let command_ctx = context("pwd", TargetOs::Linux);
    let registry = registry(false);
    let tool_context = tool_context();

    let refused = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT).offered_to(CompatibilityHandoff {
            registry: &registry,
            context: &tool_context,
        }),
        "pwd",
        &direct_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect_err("a direct command is not a tool's to claim");

    assert!(matches!(refused, RunCommandToolError::CommandAdmissionChanged));
    assert!(spawn.started().is_empty(), "nothing may have been run");
}

#[test]
fn a_call_nobody_is_watching_keeps_nothing_of_what_it_accepted() {
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"/workspace\n"), ended(0)]);
    let command_ctx = context("pwd", TargetOs::Linux);

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT),
        "pwd",
        &direct_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut Unwatched,
    )
    .expect("the command ran");

    assert!(result.command_replay_capture.is_none());
}

#[test]
fn a_watched_call_keeps_what_it_accepted_and_still_shows_it() {
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"/workspace\n"), ended(0)]);
    let command_ctx = context("pwd", TargetOs::Linux);
    let mut watching = Watching::default();

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT).watched(),
        "pwd",
        &direct_authority(&command_ctx),
        ReplayHandoff::Fresh,
        &spawn,
        &mut watching,
    )
    .expect("the command ran");

    assert!(result.command_replay_capture.is_some());
    assert!(
        watching.accepted.iter().any(|seen| seen.contains("/workspace")),
        "the watcher is still shown what the recording took"
    );
}

/// A workspace host that answers the same way every time it is asked.
struct Elsewhere {
    answer: Result<RunCommandResult, WorkspaceExecuteError>,
    asked: Mutex<Vec<Duration>>,
}

impl Elsewhere {
    fn answering(answer: Result<RunCommandResult, WorkspaceExecuteError>) -> Self {
        Self {
            answer,
            asked: Mutex::new(Vec::new()),
        }
    }

    fn windows(&self) -> Vec<Duration> {
        self.asked.lock().expect("nothing panicked here").clone()
    }
}

#[async_trait]
impl WorkspaceExecutor for Elsewhere {
    async fn execute(
        &self,
        _command: &str,
        _cwd: &str,
        timeout: Duration,
    ) -> Result<RunCommandResult, WorkspaceExecuteError> {
        self.asked.lock().expect("nothing panicked here").push(timeout);
        self.answer.clone()
    }
}

fn workspace_context(command: &str) -> CommandContext {
    context(command, TargetOs::Linux).with_environment(CommandEnvironment::WorkspaceClean)
}

fn ran_elsewhere(
    command: &str,
    environment: CommandEnvironment,
    executor: &dyn WorkspaceExecutor,
    timeout: Option<Duration>,
) -> Result<ToolExecutionResult, WorkspaceRunError> {
    let command_ctx = workspace_context(command);
    let mut asked = request(command);
    asked.environment = environment;
    block_on(run_workspace_command_tool(
        &asked,
        &command_ctx,
        &shell_authority(&command_ctx),
        executor,
        timeout,
        &FixedClock::new(),
        &Tracer::disabled(),
    ))
}

fn workspace_result(output: &str, exit_code: i64) -> RunCommandResult {
    let mut record = CommandResult::new("pwd", "/workspace");
    record.exit_code = Some(exit_code);
    RunCommandResult {
        command_result: Some(record),
        ..RunCommandResult::new(output)
    }
}

#[test]
fn a_command_a_workspace_host_ran_is_reported_with_what_it_wrote() {
    let elsewhere = Elsewhere::answering(Ok(workspace_result("/workspace\n", 0)));

    let result = ran_elsewhere(
        "pwd",
        CommandEnvironment::WorkspaceClean,
        &elsewhere,
        Some(Duration::from_secs(5)),
    )
    .expect("the host ran the command");

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(result.model_output, "/workspace\n");
    assert!(result.command_result_json.is_some());
    assert_eq!(elsewhere.windows(), vec![Duration::from_secs(5)]);
}

#[test]
fn a_command_a_workspace_host_reported_badly_is_a_failure_carrying_how_it_ended() {
    let elsewhere = Elsewhere::answering(Ok(workspace_result("exit_code=2\n", 2)));

    let result = ran_elsewhere("pwd", CommandEnvironment::WorkspaceClean, &elsewhere, None)
        .expect("a command that failed still ran");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(
        result
            .tool_result_memory
            .as_ref()
            .and_then(ToolResultMemory::command_process),
        Some(CommandProcessOutcome::Exited { code: 2 })
    );
}

#[test]
fn a_workspace_host_is_never_given_longer_than_it_is_allowed_to_take() {
    let elsewhere = Elsewhere::answering(Ok(workspace_result("", 0)));

    ran_elsewhere(
        "pwd",
        CommandEnvironment::WorkspaceClean,
        &elsewhere,
        Some(Duration::from_secs(600)),
    )
    .expect("the host ran the command");

    assert_eq!(elsewhere.windows(), vec![WORKSPACE_MAX_TIMEOUT]);
}

#[test]
fn a_workspace_host_with_no_window_named_is_given_the_longest_one() {
    let elsewhere = Elsewhere::answering(Ok(workspace_result("", 0)));

    ran_elsewhere("pwd", CommandEnvironment::WorkspaceClean, &elsewhere, None).expect("the host ran the command");

    assert_eq!(elsewhere.windows(), vec![WORKSPACE_MAX_TIMEOUT]);
}

#[test]
fn a_command_a_workspace_host_ran_out_of_time_on_is_reported_as_having_timed_out() {
    let elsewhere = Elsewhere::answering(Err(WorkspaceExecuteError::Deadline));

    let result = ran_elsewhere(
        "pwd",
        CommandEnvironment::WorkspaceClean,
        &elsewhere,
        Some(Duration::from_secs(1)),
    )
    .expect("a command out of time is a result, not an error");

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(result.model_output.contains("timeout=true"));
}

#[test]
fn a_workspace_host_that_is_not_there_has_nothing_to_report() {
    let elsewhere = Elsewhere::answering(Err(WorkspaceExecuteError::Unavailable));

    let refused = ran_elsewhere("pwd", CommandEnvironment::WorkspaceClean, &elsewhere, None)
        .expect_err("a host that is not there ran nothing");

    assert!(matches!(
        refused,
        WorkspaceRunError::Executor(WorkspaceExecuteError::Unavailable)
    ));
}

#[test]
fn a_command_that_was_not_asked_for_in_a_clean_workspace_is_never_handed_to_one() {
    let elsewhere = Elsewhere::answering(Ok(workspace_result("", 0)));

    let refused = ran_elsewhere("pwd", CommandEnvironment::Legacy, &elsewhere, None)
        .expect_err("only a clean workspace request goes to a workspace host");

    assert!(matches!(refused, WorkspaceRunError::NotWorkspaceClean));
    assert!(elsewhere.windows().is_empty());
}

#[test]
fn a_retry_that_lost_the_earlier_bytes_says_they_cannot_be_replayed() {
    let spawn = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stdout, b"/workspace\n"), ended(0)]);
    let command_ctx = context("pwd", TargetOs::Linux);

    let result = ran(
        &RunCommandTool::of("/workspace", TargetOs::Linux, LIMIT).watched(),
        "pwd",
        &direct_authority(&command_ctx),
        ReplayHandoff::Lost,
        &spawn,
        &mut Unwatched,
    )
    .expect("the command ran");

    assert!(result.command_replay_capture.is_none());
    assert_eq!(
        result
            .tool_result_memory
            .as_ref()
            .and_then(ToolResultMemory::command_output_replay),
        Some(&CommandOutputReplay::Unavailable)
    );
}
