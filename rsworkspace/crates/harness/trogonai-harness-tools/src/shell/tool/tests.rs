use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::{PermissionMode, PermissionTarget, Tool, ToolContext};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, ScriptedPipeline, memory_host};
use trogonai_harness_host::{ExitStatus, PipelineEvent, PipelineStream};
use trogonai_harness_tooling::command_admission::{
    AdmissionFingerprint, CommandContext, CommandExecutionAuthority, ShellAuthorizationSource,
};
use trogonai_harness_tooling::managed_execution::Runtime;
use trogonai_harness_types::{SessionId, ToolCallId};

use super::{ShellTool, shell_process_only_spec};
use crate::shell::resolution::command_environment;

const COMMAND: &str = "sleep 2; printf done";

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new().with_directory("/tmp")),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/tmp")],
        home: None,
        tool_result_store: None,
    }
}

fn served_tool() -> ShellTool {
    let spawn = Arc::new(ScriptedPipeline::answering(vec![
        PipelineEvent::Wrote {
            stage: 0,
            stream: PipelineStream::Stdout,
            bytes: b"done".to_vec(),
        },
        PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
        },
    ]));
    let clock = FixedClock::new();
    let tool = ShellTool::new().login_shell("/bin/bash");
    let runtime = Arc::new(Runtime::init(
        Some(spawn as Arc<dyn trogonai_harness_host::PipelineSpawn>),
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        tool.target_os,
    ));
    let environment = command_environment(
        tool.captured_command_host,
        tool.login_shell.as_deref(),
        None,
        tool.target_os,
    )
    .expect("test environment");
    let command_context = CommandContext::new(COMMAND, "/tmp", false, tool.target_os).with_environment(environment);
    tool.served_by(runtime)
        .authorized(CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(&command_context),
            source: ShellAuthorizationSource::Yolo,
        })
}

#[test]
fn a_default_command_timeout_reaches_every_call_that_names_none() {
    let context = context();
    let unset = served_tool();
    let set = served_tool().command_timeout_ms(1_500);

    assert_eq!(
        unset
            .execution_context(&context, None)
            .expect("a served tool")
            .command_timeout_ms,
        None
    );
    assert_eq!(
        set.execution_context(&context, None)
            .expect("a served tool")
            .command_timeout_ms,
        Some(1_500)
    );
}

fn runtime_without_captured_backend() -> Arc<Runtime> {
    let clock = FixedClock::new();
    Arc::new(Runtime::init(
        None,
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        trogonai_harness_permissions::command_effect::TargetOs::Linux,
    ))
}

fn registry_for(tool: ShellTool) -> trogonai_harness_tooling::Registry {
    #[cfg_attr(
        all(unix, not(target_arch = "wasm32")),
        expect(
            clippy::arc_with_non_send_sync,
            reason = "the production registry retains the shell's native terminal owner seam"
        )
    )]
    let tool = Arc::new(tool);
    trogonai_harness_tooling::Registry::new()
        .with(tool)
        .expect("the shell name is unique")
}

struct NoPermissionShaping;

impl trogonai_harness_contracts::ToolAdvertisement for NoPermissionShaping {}

#[async_trait::async_trait]
impl trogonai_harness_contracts::PermissionGate for NoPermissionShaping {
    async fn evaluate(
        &self,
        _spec: &trogonai_harness_contracts::ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> trogonai_harness_contracts::PermissionDecision {
        panic!("an unavailable shell must be refused before permission shaping")
    }
}

#[test]
fn shell_without_a_backend_is_not_advertised_or_sent_to_permission_shaping() {
    let context = context();
    for tool in [
        ShellTool::new(),
        ShellTool::new().served_by(runtime_without_captured_backend()),
    ] {
        assert!(!tool.is_available(&context.host));
        let name = tool.spec().name.clone();
        let registry = registry_for(tool);
        let offered = registry.advertise(&context.host, &NoPermissionShaping, PermissionMode::Yolo);
        assert!(!offered.advertises(&name));
        assert!(offered.tools.is_empty());
        let dispatcher = trogonai_harness_tooling::Dispatcher::new(registry, Arc::new(NoPermissionShaping));
        let call = trogonai_harness_types::ToolCall::local(
            context.call_id.clone(),
            name,
            json!({"action":"run", "command":"printf marker"}).to_string(),
        );
        let refusal = block_on(dispatcher.dispatch(&call, &context));
        assert_eq!(refusal.status, trogonai_harness_types::ToolStatus::Error);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&refusal.content).expect("the shell unavailable envelope"),
            json!({"error":{"tool":"shell","code":"unavailable","retryable":false}}),
        );
    }
}

#[test]
fn shell_with_a_captured_backend_remains_advertised_without_tty_wiring() {
    let context = context();
    let tool = served_tool();
    assert!(tool.is_available(&context.host));
    let name = tool.spec().name.clone();
    assert!(
        registry_for(tool)
            .advertise(
                &context.host,
                &trogonai_harness_contracts::AllowAll,
                PermissionMode::Yolo
            )
            .advertises(&name)
    );
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
#[test]
fn shell_with_only_native_tty_wiring_still_requires_and_accepts_a_runtime() {
    let context = context();
    let owner: Arc<std::sync::Mutex<Option<trogonai_harness_session::NativeWritableSession>>> =
        Arc::new(std::sync::Mutex::new(None));
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "native shell registration retains the terminal owner seam"
    )]
    let source = Arc::new(
        crate::shell::native::ShellTerminalSource::new(
            owner,
            std::env::temp_dir().join("shell-availability-sessions"),
            trogonai_harness_terminal::TransportRole::Acp,
            Arc::new(trogonai_harness_host::trace::Tracer::disabled()),
        )
        .expect("a native terminal source"),
    );
    let tool = ShellTool::new().terminal_served_by(source);
    assert!(!tool.is_available(&context.host));
    let tool = tool.served_by(runtime_without_captured_backend());
    assert!(tool.is_available(&context.host));
    let name = tool.spec().name.clone();
    assert!(
        registry_for(tool)
            .advertise(
                &context.host,
                &trogonai_harness_contracts::AllowAll,
                PermissionMode::Yolo
            )
            .advertises(&name)
    );
}

#[test]
fn a_delivered_result_settles_its_reservation_so_the_next_call_is_not_busy() {
    let tool = served_tool();
    let context = context();

    let started = block_on(tool.call(
        json!({ "action": "run", "command": COMMAND, "cwd": "/tmp", "yield_time_ms": 0 }),
        &context,
    ))
    .expect("the run starts");
    let session_id = serde_json::from_str::<serde_json::Value>(&started.content).expect("json")["session_id"]
        .as_str()
        .expect("a session id")
        .to_owned();

    let waited = block_on(tool.call(
        json!({ "action": "interact", "session_id": session_id, "yield_time_ms": 1_000 }),
        &context,
    ))
    .expect("a follow-up call is not refused as busy");
    assert!(waited.content.contains("\"state\":\"completed\""));
    let stopped = block_on(tool.call(json!({ "action": "stop", "session_id": session_id }), &context))
        .expect("a stop after a delivered result is not refused as busy");
    assert!(!stopped.content.contains("busy"));
}

#[test]
fn shell_approval_is_scoped_to_the_tool_since_interact_and_stop_name_no_command() {
    assert_eq!(ShellTool::new().spec().permission_target, PermissionTarget::ToolName);
    assert_eq!(shell_process_only_spec().permission_target, PermissionTarget::ToolName);
}

#[derive(Default)]
struct CanonicalGate(std::sync::Mutex<Vec<serde_json::Value>>);

impl trogonai_harness_contracts::ToolAdvertisement for CanonicalGate {}

#[async_trait::async_trait]
impl trogonai_harness_contracts::PermissionGate for CanonicalGate {
    async fn evaluate(
        &self,
        _spec: &trogonai_harness_contracts::ToolSpec,
        _requires_approval: bool,
        arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> trogonai_harness_contracts::PermissionDecision {
        self.0.lock().unwrap().push(arguments.clone());
        trogonai_harness_contracts::PermissionDecision::policy_denied("fixture denied")
    }
}

#[test]
fn dispatcher_admission_sees_the_same_explicit_action_as_shell_decode() {
    let gate = Arc::new(CanonicalGate::default());
    let dispatcher = trogonai_harness_tooling::Dispatcher::new(registry_for(served_tool()), gate.clone());
    let context = context();
    for arguments in [
        json!({"command": COMMAND, "cwd":"/tmp"}),
        json!({"session_id":"shell-r", "chars":"hello"}),
        json!({"session_id":"shell-r", "force":true}),
    ] {
        let decoded = crate::shell::try_decode(&arguments).unwrap();
        let call = trogonai_harness_types::ToolCall::local(
            context.call_id.clone(),
            trogonai_harness_types::ToolName::new("shell").unwrap(),
            arguments.to_string(),
        );
        let result = block_on(dispatcher.dispatch(&call, &context));
        assert_eq!(result.status, trogonai_harness_types::ToolStatus::Denied);
        assert_eq!(gate.0.lock().unwrap().last().unwrap()["action"], decoded.action.label());
    }
    let count = gate.0.lock().unwrap().len();
    for arguments in [
        json!({"session_id":"shell-r"}),
        json!({"command":COMMAND, "session_id":"shell-r"}),
        json!({"request":{"command":COMMAND}}),
        json!({"action":null, "command":COMMAND}),
        json!({"action":"write", "session_id":"shell-r", "chars":"hello"}),
        json!({"action":"poll", "session_id":"shell-r"}),
        json!({"command":3}),
    ] {
        let call = trogonai_harness_types::ToolCall::local(
            context.call_id.clone(),
            trogonai_harness_types::ToolName::new("shell").unwrap(),
            arguments.to_string(),
        );
        assert_eq!(
            block_on(dispatcher.dispatch(&call, &context)).status,
            trogonai_harness_types::ToolStatus::Error
        );
    }
    assert_eq!(
        gate.0.lock().unwrap().len(),
        count,
        "invalid or ambiguous calls never reach permission"
    );
}

#[test]
fn a_run_without_an_action_still_spends_command_authority() {
    let tool = ShellTool::new();

    assert!(tool.uses_command_authority(&json!({ "command": "printf marker" })));
    assert!(!tool.uses_command_authority(&json!({ "session_id": "shell-r" })));
    assert!(!tool.uses_command_authority(&json!({
        "session_id": "shell-r",
        "force": true,
    })));
}

#[test]
fn every_run_uses_command_authority_including_tty_runs() {
    let tool = ShellTool::new();

    assert!(tool.uses_command_authority(&json!({
        "action": "run",
        "command": "printf marker",
    })));
    assert!(tool.uses_command_authority(&json!({
        "action": "run",
        "command": "printf marker",
        "tty": true,
    })));
    assert!(!tool.uses_command_authority(&json!({
        "action": "stop",
        "session_id": "shell-r",
    })));
}
