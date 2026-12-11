//! A tool that ignores cancellation: cancelling its turn, or ending the
//! connection, does not wait on it, and the processes it started do not
//! outlive it.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::{Command, Pipeline, PipelineSpawn};
use trogonai_harness_host_native::NativeProcessSpawn;
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName};

use super::*;

/// The most these tests wait for something they expect.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long these tests wait between looks at a process.
const POLL: Duration = Duration::from_millis(10);

/// Starts `sh -c 'sleep 1000 & wait'`, records the grandchild's pid, and
/// then waits forever without looking at its cancellation.
struct Stubborn {
    spec: ToolSpec,
    pid_file: PathBuf,
}

#[async_trait(?Send)]
impl Tool for Stubborn {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let script = format!("sleep 1000 & echo $! > '{}'; wait", self.pid_file.display());
        let _events = NativeProcessSpawn::new()
            .start(Pipeline::of(vec![Command::new("sh").arg("-c").arg(script)]))
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        std::future::pending().await
    }
}

fn recorded_pid(pid_file: &Path) -> Option<i32> {
    std::fs::read_to_string(pid_file).ok()?.trim().parse().ok()
}

/// Whether `pid` has stopped running: gone, or a zombie nothing here reaps.
fn ended(pid: i32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    let state = String::from_utf8_lossy(&output.stdout);
    state.trim().is_empty() || state.trim_start().starts_with('Z')
}

/// Runs a turn whose one call is [`Stubborn`] under the session's
/// cancellation and the connection's cancel deadline, lets `end` end it
/// once the grandchild is running, and asserts the grandchild goes with it.
fn assert_ending_the_turn_ends_its_grandchild(
    end: impl FnOnce(ServerState<OfflineTransport>) + Send + 'static,
    how: &str,
) {
    let scratch = tempfile::tempdir().expect("scratch");
    let pid_file = scratch.path().join("grandchild.pid");
    let (ended_turn, turn_end) = mpsc::channel();
    let (started, grandchild) = mpsc::channel();
    let tool_pid_file = pid_file.clone();
    std::thread::spawn(move || {
        let mut state = crate::fixture::server_state();
        let session = crate::fixture::active_session();
        let name = ToolName::new("stubborn").expect("tool name");
        let registry = Registry::new()
            .with(Arc::new(Stubborn {
                spec: ToolSpec {
                    name: name.clone(),
                    description: String::new(),
                    input_schema: serde_json::json!({}),
                    permission_target: PermissionTarget::ToolName,
                    risk: ToolRisk::ReadOnly,
                    permission_category: None,
                },
                pid_file: tool_pid_file.clone(),
            }))
            .expect("registered tool");
        let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll))
            .with_cancel_deadline(Arc::clone(&state.host.timer), state.cfg.tool_cancel_deadline);
        let context = ToolContext {
            host: state.host.platform.clone(),
            session_id: SessionId::new("stubborn-session").expect("session"),
            call_id: ToolCallId::new("stubborn-call").expect("call"),
            mode: PermissionMode::Ask,
            workspace_roots: Vec::new(),
            home: None,
            tool_result_store: None,
            cancel: session.cancel_token.clone(),
            trace_parent: None,
        };
        state.active_session = Some(session);
        state.active_prompt = Some(ActivePrompt {
            id: Some(RequestId::Integer(9)),
            future: Box::pin(async move {
                let call = ToolCall::local(context.call_id.clone(), name, "{}".to_owned());
                let _ = dispatcher.dispatch(&call, &context).await;
                TerminalOutcome::StopReason(StopReason::Cancelled)
            }),
            lifecycle: crate::prompt_lifecycle::PromptLifecycle::default(),
            operation: None,
        });
        let waited = Instant::now();
        let pid = loop {
            state.reap_active_prompt_if_ready().expect("nothing to publish yet");
            if let Some(pid) = recorded_pid(&tool_pid_file) {
                break pid;
            }
            assert!(waited.elapsed() < PATIENCE, "the tool never started its grandchild");
            std::thread::sleep(POLL);
        };
        let _ = started.send(pid);
        end(state);
        let _ = ended_turn.send(());
    });

    let pid = grandchild
        .recv_timeout(PATIENCE)
        .expect("the tool started its grandchild");
    let released = turn_end.recv_timeout(PATIENCE);
    let waited = Instant::now();
    while !ended(pid) && waited.elapsed() < PATIENCE {
        std::thread::sleep(POLL);
    }
    let survived = !ended(pid);
    if survived {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    }
    released.unwrap_or_else(|_| panic!("{how} must not wait on a tool that ignores cancellation"));
    assert!(!survived, "grandchild {pid} outlived the {how}");
}

#[test]
fn cancelling_the_turn_ends_its_grandchild() {
    assert_ending_the_turn_ends_its_grandchild(
        |mut state| block_on(state.cancel_and_reap_active_prompt()).expect("answer delivered"),
        "cancelled turn",
    );
}

#[test]
fn ending_the_connection_ends_the_processes_of_a_tool_still_running() {
    assert_ending_the_turn_ends_its_grandchild(|state| block_on(state.shutdown()), "connection");
}
