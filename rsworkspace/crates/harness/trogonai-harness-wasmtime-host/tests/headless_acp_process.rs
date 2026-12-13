//! Headless ACP served by the host binary itself, the way a client starts it.
//!
//! The other ACP suites drive the `core` world through in-process pipes. A
//! real client spawns the runner and speaks over its standard streams, so the
//! argument handling and the stdio wiring in `main.rs` are only reached here.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The first reply waits for a debug build to compile the guest, which is slow
/// under a loaded suite.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);
/// Every later step is cheap, so a hang there should be reported quickly.
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
const OFFLINE_MODEL: &str = "reference/offline";

/// A runner process with an ACP client on its standard streams.
struct Runner {
    child: Child,
    frames: Receiver<Value>,
    next_id: u64,
    /// The runner's HOME and working directory, removed when the test ends.
    home: tempfile::TempDir,
}

impl Runner {
    fn spawn(arguments: &[&str]) -> Self {
        // A native run resolves its durable home from HOME; keep it off the
        // developer's own profile.
        let home = tempfile::tempdir_in(support::temp_dir()).expect("a test home can be created");
        let mut child = host_command(home.path())
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the component host can be spawned");
        let output = child.stdout.take().expect("stdout is piped");
        let (sender, frames) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(frame) = serde_json::from_str::<Value>(&line)
                    && sender.send(frame).is_err()
                {
                    break;
                }
            }
        });
        Self {
            child,
            frames,
            next_id: 0,
            home,
        }
    }

    /// Sends one request and returns its response with the notifications that
    /// arrived before it.
    fn call(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.call_within(STEP_TIMEOUT, method, params)
    }

    fn call_within(&mut self, timeout: Duration, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let input = self.child.stdin.as_mut().expect("stdin is open");
        writeln!(input, "{request}").expect("the request is written");
        input.flush().expect("the request is flushed");

        let deadline = Instant::now() + timeout;
        let mut notifications = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let frame = self.frames.recv_timeout(remaining).unwrap_or_else(|_| {
                panic!(
                    "{method} got no response; exit status so far: {:?}",
                    self.child.try_wait()
                )
            });
            if frame.get("id").and_then(Value::as_u64) == Some(id) {
                return (frame, notifications);
            }
            notifications.push(frame);
        }
    }

    /// Closes the client's end and waits for the runner to leave on its own.
    fn finish(mut self) -> ExitStatus {
        drop(self.child.stdin.take());
        let deadline = Instant::now() + STEP_TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("the runner can be polled") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the runner outlived its client's end of input"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn host_command(home: &Path) -> Command {
    let mut command = Command::new(host_executable());
    command.env("HOME", home).current_dir(home);
    command
}

/// Runs the host to its exit and returns what it wrote to stderr, having
/// checked that it refused to start.
fn refusal(arguments: &[&str]) -> String {
    let home = tempfile::tempdir_in(support::temp_dir()).expect("a test home can be created");
    let output = host_command(home.path())
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .expect("the component host can be spawned");
    assert!(!output.status.success());
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn initialize_at_protocol_v1(runner: &mut Runner) {
    let (initialized, _) = runner.call_within(
        STARTUP_TIMEOUT,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    );
    assert_eq!(initialized["result"]["protocolVersion"], 1, "{initialized}");
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn a_native_run_answers_a_prompt_through_a_provider_component() {
    let Some(core) = support::required_component("trogonai-core.wasm") else {
        return;
    };
    let Some(provider) = support::required_component("trogonai-reference-provider.wasm") else {
        return;
    };
    let configuration = json!({"defaultModel": OFFLINE_MODEL}).to_string();
    let mut runner = Runner::spawn(&[
        "core",
        core.to_str().expect("the component path is UTF-8"),
        "--native",
        "--session-store",
        "memory",
        "--provider-component",
        provider.to_str().expect("the component path is UTF-8"),
        "--configuration",
        &configuration,
    ]);

    initialize_at_protocol_v1(&mut runner);

    let workspace = json!(runner.home.path());
    let (created, _) = runner.call("session/new", json!({"cwd":workspace,"mcpServers":[]}));
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new returned no session: {created}"))
        .to_owned();
    let model = created["result"]["configOptions"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["id"] == "model"))
        .unwrap_or_else(|| panic!("session/new offered no model option: {created}"));
    assert_eq!(model["currentValue"], OFFLINE_MODEL, "{created}");

    let (prompted, updates) = runner.call(
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":"hello"}]}),
    );
    assert_eq!(prompted["result"]["stopReason"], "end_turn", "{prompted}");
    let reply: String = updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|update| update["content"]["text"].as_str())
        .collect();
    assert!(
        !reply.is_empty(),
        "the provider component's reply never reached the client: {updates:?}"
    );

    assert!(runner.finish().success());
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built"
)]
#[test]
fn a_default_deny_run_answers_initialize_and_names_the_missing_session_store() {
    let Some(core) = support::required_component("trogonai-core.wasm") else {
        return;
    };
    let mut runner = Runner::spawn(&["core", core.to_str().expect("the component path is UTF-8")]);

    // Without standard streams the guest reads end-of-input and the runner
    // exits 0 having answered nothing, which a client cannot tell from a crash.
    initialize_at_protocol_v1(&mut runner);

    // The code is the documented contract in docs/reference/protocols.md.
    let (created, _) = runner.call("session/new", json!({"cwd":"/","mcpServers":[]}));
    assert_eq!(created["error"]["code"], -32603, "{created}");
    assert_eq!(
        created["error"]["data"]["code"], "SESSION_STORE_UNAVAILABLE",
        "{created}"
    );

    assert!(runner.finish().success());
}

// The world check sits in `main` itself, past what the unit tests of the
// option parser reach. Neither path is opened: the refusal comes first.
#[test]
fn a_provider_component_is_refused_outside_the_core_world() {
    let stderr = refusal(&[
        "terminal",
        "unused.wasm",
        "--provider-component",
        "unused-provider.wasm",
    ]);

    assert!(stderr.contains("only applies to the core world"), "{stderr}");
}

/// Bazel bakes the binary in as a path relative to the runfiles root, so it is
/// made absolute from the starting directory before any child changes its own.
fn host_executable() -> std::path::PathBuf {
    std::path::absolute(env!("CARGO_BIN_EXE_trogonai-harness-wasmtime-host")).expect("the host binary path resolves")
}
