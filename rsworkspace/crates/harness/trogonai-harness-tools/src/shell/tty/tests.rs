use crate::shell::call::call;
use futures_executor::block_on;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{NoHostLauncher, NoPrivateListeners, UserId};
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_terminal::client::ClientHost;
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, CommandExecutionMode, ShellAuthorizationSource,
};
use trogonai_harness_tooling::command_replay::UnsavedReplay;
use trogonai_harness_tooling::managed_execution::Runtime;

use std::path::Path;

use trogonai_harness_contracts::ShellProfile;
use trogonai_harness_permissions::command_effect::TargetOs;

use super::*;
use crate::shell::input::{Action, ShellInput, ShellKind};

#[test]
fn an_explicit_shell_path_is_used_for_tty_runs() {
    let spec = tty_shell(
        &Input {
            action: Action::Run,
            command: Some("true".to_owned()),
            cwd: None,
            profile: None,
            shell: Some(ShellInput {
                kind: ShellKind::Executable,
                path: "/bin/zsh".to_owned(),
                clean_start: true,
            }),
            tty: true,
            yield_time_ms: 0,
            timeout_ms: None,
            reload: false,
            session_id: None,
            chars: None,
            keys: Vec::new(),
            force: false,
        },
        Some(Path::new("/bin/bash")),
        TargetOs::Linux,
    )
    .expect("an explicit shell is accepted");
    assert!(matches!(spec, ShellSpec::Executable { clean_start: true, .. }));
}

#[test]
fn a_profile_resolves_through_the_permission_shell() {
    let spec = tty_shell(
        &Input {
            action: Action::Run,
            command: Some("true".to_owned()),
            cwd: None,
            profile: Some(ShellProfile::Clean),
            shell: None,
            tty: true,
            yield_time_ms: 0,
            timeout_ms: None,
            reload: false,
            session_id: None,
            chars: None,
            keys: Vec::new(),
            force: false,
        },
        Some(Path::new("/bin/bash")),
        TargetOs::Linux,
    )
    .expect("clean profile resolves");
    assert!(matches!(spec, ShellSpec::Executable { clean_start: true, .. }));
}

/// A `tty: true` run driven through [`crate::shell::call::call`], the
/// same entry point [`crate::shell::tool::ShellTool::call`] dispatches
/// through, must reach this module's own [`call_tty_run`] rather than
/// stopping at [`ShellCallError::Unavailable`] the moment wiring exists.
///
/// Built entirely from the in-memory fakes [`action_executor`]'s own
/// tests use for the same [`ClientHost`](trogonai_harness_terminal::client::ClientHost):
/// [`NoHostLauncher`] and [`NoPrivateListeners`] both fail fast and
/// deterministically rather than reaching a real terminal host, so the
/// call still finishes as [`ShellCallError::TerminalFailure`], the
/// terminal host's own structured answer, not the generic
/// [`ShellCallError::Unavailable`] `terminal.ok_or_else` in
/// [`crate::shell::call::call_run`] would have produced had `wiring`
/// been absent.
struct FakeCurrentProcess(trogonai_harness_host::UserId);

#[async_trait::async_trait]
impl trogonai_harness_host::CurrentProcess for FakeCurrentProcess {
    fn user(&self) -> Result<trogonai_harness_host::UserId, trogonai_harness_host::CurrentProcessError> {
        Ok(self.0)
    }
}

/// Runs `body` with wiring whose terminal host can never be reached:
/// [`trogonai_harness_host::NoHostLauncher`] and [`trogonai_harness_host::NoPrivateListeners`] both
/// fail fast, so any call that asks a host anything fails with the
/// host's own structured answer.
fn with_unreachable_host<R>(body: impl FnOnce(&mut ShellTerminalWiring<'_, '_>) -> R) -> R {
    const FAKE_HOME: &str = "/Homes/fake";

    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default().with("HOME", FAKE_HOME);
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root(
        FAKE_HOME,
        Arc::clone(&home) as Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    );
    let current_process = FakeCurrentProcess(UserId::new(501));
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut terminal_client = trogonai_harness_terminal::client::Runtime::new(&host);

    let mut owner = block_on(SessionChildCapability::init_terminal_state(
        Arc::clone(&home) as Arc<dyn trogonai_harness_host::PrivateDirHandle>,
        "shell-tty-acceptance",
        Mode::Writable,
    ))
    .expect("an in-memory private dir is one a terminal owner can be filed in");

    let entropy = FixedEntropy::zeroed();
    let tracer = Tracer::disabled();

    let mut wiring = ShellTerminalWiring {
        terminal_client: &mut terminal_client,
        owner: &mut owner,
        durable_session_id: SessionId::new("r-terminal").expect("a session id"),
        profile_user: AuthorityText::new("profile-user").expect("a profile"),
        workspace_root: AbsolutePath::new("/tmp").expect("a workspace root"),
        transport_role: TransportRole::Interactive,
        entropy: &entropy,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
        tracer: &tracer,
    };
    body(&mut wiring)
}

fn tool_context() -> trogonai_harness_contracts::ToolContext {
    trogonai_harness_contracts::ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new().with_directory("/tmp")),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: trogonai_harness_types::ToolCallId::new("c1").expect("static call id"),
        mode: trogonai_harness_contracts::PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/tmp")],
        home: None,
        tool_result_store: None,
    }
}

fn managed_runtime() -> Arc<Runtime> {
    Arc::new(Runtime::init(
        None,
        Arc::new(FixedClock::new()),
        Arc::new(FixedTimer::default()),
        TargetOs::Linux,
    ))
}

fn execution_context<'a>(
    tool: &'a trogonai_harness_contracts::ToolContext,
    runtime: &Arc<Runtime>,
    authority: Option<trogonai_harness_tooling::command_admission::CommandExecutionAuthority>,
) -> ShellExecutionContext<'a> {
    ShellExecutionContext {
        tool,
        runtime: Arc::clone(runtime),
        authority,
        captured_command_host: trogonai_harness_contracts::CapturedCommandHost::Native,
        login_shell: Some(Path::new("/bin/bash")),
        target_os: TargetOs::Linux,
        max_command_output_bytes: 4096,
        max_tool_result_bytes: 16 * 1024,
        command_timeout_ms: None,
        command_artifacts: None,
        replay_capability: Arc::new(UnsavedReplay),
        cancel_flag: None,
        publish_command_result: false,
        publish_tool_result_memory: false,
        result_commit_sink: None,
    }
}

/// A `tty: true` run driven through [`crate::shell::call::call`], the
/// same entry point [`crate::shell::tool::ShellTool::call`] dispatches
/// through, must reach this module's own [`call_tty_run`] rather than
/// stopping at [`ShellCallError::Unavailable`] the moment wiring exists.
#[test]
fn a_tty_run_with_wiring_reaches_the_terminal_host_instead_of_answering_unavailable() {
    with_unreachable_host(|wiring| {
        let input = Input {
            action: Action::Run,
            command: Some("true".to_owned()),
            cwd: None,
            profile: None,
            shell: None,
            tty: true,
            yield_time_ms: 0,
            timeout_ms: None,
            reload: false,
            session_id: None,
            chars: None,
            keys: Vec::new(),
            force: false,
        };
        let login_shell = Path::new("/bin/bash");
        let shell = tty_shell(&input, Some(login_shell), TargetOs::Linux).expect("a configured login shell resolves");
        let command_environment = tty_command_environment(Some(login_shell), &shell, TargetOs::Linux)
            .expect("a configured login shell's environment resolves");
        let command_context = CommandContext {
            command: "true".to_owned(),
            resolved_cwd: "/tmp".to_owned(),
            background: false,
            target_os: TargetOs::Linux,
            environment: command_environment,
            execution_mode: CommandExecutionMode::Tty,
            startup: StartupApproval::Unbound,
        };
        let authority = CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&command_context),
            source: ShellAuthorizationSource::Yolo,
        };

        let tool_context = tool_context();
        let result = block_on(call(
            input,
            execution_context(&tool_context, &managed_runtime(), Some(authority)),
            Some(wiring),
        ));

        let error = result.expect_err("no real terminal host is listening for this call");
        assert!(
            !matches!(error, ShellCallError::Unavailable(_)),
            "a tty call with wiring must reach the terminal host's own answer, not the \
                 wiring-absent short circuit; got {error:?}"
        );
    });
}

const ENDED_TERMINAL: &str = "ended-terminal";
const ENDED_OUTPUT: &str = "TROGONAI_OWNED_OUTPUT";

fn index_lost(runtime: &Runtime) {
    let prepared = block_on(runtime.register_tty(TtyUpdate {
        execution_id: ENDED_TERMINAL.to_owned(),
        command: "printf TROGONAI_OWNED_OUTPUT".to_owned(),
        cwd: Some("/tmp".to_owned()),
        state: SnapshotState::Lost,
        output: ENDED_OUTPUT.as_bytes().to_vec(),
        replay_output: Some(ENDED_OUTPUT.as_bytes().to_vec()),
        next_cursor: None,
        output_incomplete: false,
        error_name: None,
        max_output_bytes: 4096,
        published_running: true,
        capacity_reserved: false,
        replay_capability: Arc::new(UnsavedReplay),
    }))
    .expect("a lost terminal indexes");
    runtime
        .cancel_delivery(&prepared.snapshot.execution_id, prepared.reservation_id)
        .expect("the index leaves nothing delivered");
}

fn ended_terminal_input(action: Action, chars: Option<&str>) -> Input {
    Input {
        action,
        command: None,
        cwd: None,
        profile: None,
        shell: None,
        tty: true,
        yield_time_ms: 0,
        timeout_ms: None,
        reload: false,
        session_id: Some(ENDED_TERMINAL.to_owned()),
        chars: chars.map(str::to_owned),
        keys: Vec::new(),
        force: false,
    }
}

fn assert_owner_ended(body: &str) -> serde_json::Value {
    let answer: serde_json::Value = serde_json::from_str(body).expect("a JSON answer");
    assert_eq!(answer["session_id"], ENDED_TERMINAL);
    assert_eq!(answer["state"], "lost");
    assert_eq!(answer["termination_indeterminate"], true);
    assert!(
        answer["retry_guidance"]
            .as_str()
            .is_some_and(|guidance| guidance.contains("do not blindly rerun"))
    );
    answer
}

#[test]
fn an_interact_with_an_ended_owner_answers_lost_without_reaching_a_host() {
    let runtime = managed_runtime();
    index_lost(&runtime);
    let tool_context = tool_context();
    let answered = with_unreachable_host(|wiring| {
        block_on(call(
            ended_terminal_input(Action::Interact, Some("echo stale\n")),
            execution_context(&tool_context, &runtime, None),
            Some(wiring),
        ))
    })
    .expect("a lost terminal answers from what was indexed");

    let answer = assert_owner_ended(&answered.body);
    assert!(answer["accepted_bytes"].is_null());
    assert!(
        answer["output_delta"]
            .as_str()
            .is_some_and(|output| output.contains(ENDED_OUTPUT))
    );
    assert_eq!(runtime.state_for(ENDED_TERMINAL), Some(SnapshotState::Lost));
}

#[test]
fn a_stop_of_an_ended_owner_answers_lost_without_reaching_a_host() {
    let runtime = managed_runtime();
    index_lost(&runtime);
    let tool_context = tool_context();
    let answered = with_unreachable_host(|wiring| {
        block_on(call(
            ended_terminal_input(Action::Stop, None),
            execution_context(&tool_context, &runtime, None),
            Some(wiring),
        ))
    })
    .expect("a lost terminal answers from what was indexed");

    assert_owner_ended(&answered.body);
}

fn mid_wait_read(state: SnapshotState, output: &[u8], repainted: bool) -> managed_observer::Observation {
    managed_observer::Observation {
        state,
        output: output.to_vec(),
        replay_output: output.to_vec(),
        next_cursor: TtyCursor::default(),
        output_incomplete: false,
        timed_out: false,
        repainted,
    }
}

#[test]
fn a_read_partway_through_a_wait_does_not_finish_the_entry() {
    let mut observed = mid_wait_read(
        SnapshotState::Completed(trogonai_harness_tooling::command_contract::CommandStatus::ExitCode(0)),
        b"done\n",
        false,
    );
    let mut repainted = false;

    mid_wait_view(&mut observed, &mut repainted);

    assert_eq!(observed.state, SnapshotState::Running);
    assert_eq!(observed.output, b"done\n");
}

#[test]
fn reads_after_a_repaint_show_no_bytes_even_without_an_escape() {
    let mut repainted = false;
    let mut first = mid_wait_read(SnapshotState::Running, b"\x1b[2J\x1b[", true);
    mid_wait_view(&mut first, &mut repainted);
    let mut continuation = mid_wait_read(SnapshotState::Running, b"1;1Hframe", false);

    mid_wait_view(&mut continuation, &mut repainted);

    assert!(first.output.is_empty());
    assert!(continuation.output.is_empty());
    assert_eq!(continuation.replay_output, b"1;1Hframe");
}
