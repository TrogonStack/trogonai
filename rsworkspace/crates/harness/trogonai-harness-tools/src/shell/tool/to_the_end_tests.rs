//! The shell running commands for a code-mode program, on real processes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::{CommandEnding, CommandRun, PermissionMode};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host_native::NativeProcessSpawn;
use trogonai_harness_host_native::clock::{BlockingTimer, SystemClock};
use trogonai_harness_tooling::command_admission::{AdmissionFingerprint, CommandContext, ShellAuthorizationSource};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;
use crate::shell::resolution::command_environment;

/// Leaves its session, writes its number down, and stays.
const DAEMON: &str = "import os, sys, time\nif os.fork(): os._exit(0)\nos.setsid()\nopen(sys.argv[1] + '.new', 'w').write(str(os.getpid()))\nos.rename(sys.argv[1] + '.new', sys.argv[1])\ntime.sleep(60)\n";

/// A directory of this test's own, gone with it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "trogonai-shell-to-the-end-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).expect("a scratch directory");
        Self(path.canonicalize().expect("a real path"))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A command that leaves a daemon in a session of its own and a job in the
    /// background, and waits until both are up.
    fn leaving_processes(&self) -> String {
        std::fs::write(self.file("daemon.py"), DAEMON).expect("the daemon");
        "python3 daemon.py daemon.pid >/dev/null 2>&1; sleep 60 >/dev/null 2>&1 & echo $! > job.pid; \
         while [ ! -f daemon.pid ]; do sleep 0.01; done"
            .to_owned()
    }

    /// Fails while either of those is still there.
    fn assert_nothing_left(&self) {
        for record in ["daemon.pid", "job.pid"] {
            let pid = std::fs::read_to_string(self.file(record)).expect("it started");
            let pid = pid.trim();
            let gone = (0..200).any(|_| {
                let alive = std::process::Command::new("kill")
                    .args(["-0", pid])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success());
                if alive {
                    std::thread::sleep(Duration::from_millis(10));
                }
                !alive
            });
            assert!(gone, "{record} {pid} is still running");
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn shell() -> ShellTool {
    let tool = ShellTool::new().login_shell("/bin/sh");
    let runtime = Runtime::init(
        Some(Arc::new(NativeProcessSpawn::new())),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        tool.target_os,
    );
    tool.served_by(Arc::new(runtime))
}

fn context(root: &Path) -> ToolContext {
    ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new().with_directory(root)),
        session_id: SessionId::new("s1").expect("a session id"),
        call_id: ToolCallId::new("c1").expect("a call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![root.to_path_buf()],
        home: None,
        tool_result_store: None,
    }
}

/// Runs `arguments` as the agent does for a program: the authority admission
/// gave bound to the tool that runs commands to their end.
fn run_in(arguments: &Value, context: &ToolContext) -> Result<CommandRun, ToolError> {
    let tool = shell();
    let root = context.workspace_roots[0].display().to_string();
    let environment = command_environment(
        tool.captured_command_host,
        tool.login_shell.as_deref(),
        None,
        tool.target_os,
    )
    .expect("an environment");
    let command = arguments["command"].as_str().expect("a command");
    let admitted = CommandContext::new(command, root, false, tool.target_os).with_environment(environment);
    let authority = CommandExecutionAuthority::ShellAllowed {
        fingerprint: AdmissionFingerprint::new(&admitted),
        source: ShellAuthorizationSource::Yolo,
    };
    let bound = tool
        .running_to_the_end()
        .with_execution_authority(&authority)
        .expect("the shell takes a command authority");
    block_on(bound.call(arguments.clone(), context)).map(|outcome| {
        outcome
            .observations
            .and_then(|observed| observed.command_run)
            .expect("a run")
    })
}

fn run(arguments: &Value, root: &Path) -> CommandRun {
    run_in(arguments, &context(root)).expect("it was run")
}

#[test]
fn a_command_is_waited_for_past_its_yield_time_and_reported_by_its_status() {
    let scratch = Scratch::new();
    let run = run(
        &json!({ "command": "sleep 0.3; echo out; echo err >&2; exit 5", "yield_time_ms": 1 }),
        &scratch.0,
    );
    assert_eq!(run.ending, CommandEnding::Exited(5));
    assert!(run.output.contains("out\n") && run.output.contains("err\n"), "{run:?}");
    assert!(!run.truncated);
}

#[test]
fn a_finished_command_leaves_no_process_behind() {
    let scratch = Scratch::new();
    let command = format!("{}; echo up", scratch.leaving_processes());
    let run = run(&json!({ "command": command }), &scratch.0);
    assert_eq!((run.ending, run.output.as_str()), (CommandEnding::Exited(0), "up\n"));
    scratch.assert_nothing_left();
}

#[test]
fn a_command_past_its_time_is_ended_with_everything_it_started() {
    let scratch = Scratch::new();
    let command = format!("{}; echo up; sleep 60", scratch.leaving_processes());
    let started = Instant::now();
    let run = run(&json!({ "command": command, "timeout_ms": 3_000 }), &scratch.0);
    assert_eq!((run.ending, run.output.as_str()), (CommandEnding::TimedOut, "up\n"));
    assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    scratch.assert_nothing_left();
}

#[test]
fn a_cancelled_command_is_ended_with_everything_it_started() {
    let scratch = Scratch::new();
    let command = format!("{}; sleep 60", scratch.leaving_processes());
    let context = context(&scratch.0);
    let (cancel, up) = (context.cancel.clone(), scratch.file("daemon.pid"));
    let canceller = std::thread::spawn(move || {
        while !up.exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel.cancel();
    });
    let ended = run_in(&json!({ "command": command }), &context);
    canceller.join().expect("it was cancelled");
    assert!(matches!(ended, Err(ToolError::Cancelled)), "{ended:?}");
    scratch.assert_nothing_left();
}

#[test]
fn a_command_that_cannot_be_started_says_it_never_did() {
    let scratch = Scratch::new();
    let run = run(&json!({ "command": "true", "cwd": "nowhere" }), &scratch.0);
    assert_eq!(run.ending, CommandEnding::NotStarted);
    assert!(run.problem.is_some());
}

#[test]
fn the_timeout_is_the_calls_own_then_the_tools_then_a_bound() {
    let seconds =
        |tool: &ShellTool, arguments: Value| tool.script_command(&arguments).expect("a command").timeout().as_secs();
    let limited = shell().command_timeout_ms(90_000);
    assert_eq!(seconds(&limited, json!({ "command": "make", "timeout_ms": 5_000 })), 5);
    assert_eq!(seconds(&limited, json!({ "command": "make" })), 90);
    assert_eq!(seconds(&shell(), json!({ "command": "make" })), 600);
    let refused = shell().script_command(&json!({ "command": "make", "timeout_ms": 90_000_000_u64 }));
    assert!(refused.is_err_and(|reason| reason.contains("86400 seconds")));
}

#[test]
fn only_the_one_shot_shell_offers_itself_to_programs() {
    assert!(shell().script_callable() && shell().script_commands().is_some());
    let session = shell().session();
    assert!(!session.script_callable() && session.script_commands().is_none());
}
