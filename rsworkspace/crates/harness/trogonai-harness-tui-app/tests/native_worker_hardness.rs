//! Native resume and delegated failures reach their public runtime boundaries.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[expect(dead_code, reason = "shared MCP fixtures include other admission scenarios")]
#[path = "../../trogonai-harness-cli/tests/support/stale_tool_scenarios.rs"]
mod stale_tool_scenarios;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

use futures_executor::block_on;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use terminal_acceptance::{Profile, Provider, Reply};
use trogonai_harness_host::memory::SequentialEntropy;
use trogonai_harness_host::{CancelToken, Clock, Tracer};
use trogonai_harness_host_native::clock::{BlockingTimer, SystemClock};
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::HistoryTurnCommitted;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::loaded_writable::SessionUpdate;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::{HistoryTurn, InterruptedHistoryTurn, ModelId, SessionId, UnixMillis, UserTurn};

fn committed(profile: &Profile, expected: usize, master: &rustix::fd::OwnedFd) {
    let deadline = Instant::now() + pty_harness::HANG_GUARD;
    while profile.committed_turn_count() < expected {
        assert!(Instant::now() < deadline, "the turn was not committed");
        pty_harness::read_master_for(master, Duration::from_millis(20));
    }
}

fn mcp_configuration(profile: &Profile) -> std::path::PathBuf {
    let wire = profile.home().join("resume-worker-wire.internal.trogonai.md");
    std::fs::write(
        profile.home().join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"wire":{
            "command":"/usr/bin/python3",
            "args":["-I","-S",stale_tool_scenarios::fixture(),"stdio-mutable-large",wire],
            "required":true
        }}})
        .to_string(),
    )
    .unwrap();
    wire
}

fn echo(id: &'static str) -> Reply {
    Reply::Tool {
        id,
        name: "mcp_wire_echo_0",
        arguments: json!({}),
    }
}

fn full_access(profile: &Profile) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission_mode"] = json!("yolo");
    std::fs::write(path, settings.to_string()).unwrap();
}

/// Leaves the fixture's MCP tools behind search, so a tool is registered only once selected.
fn defer_mcp_tools(profile: &Profile) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["context_limits"] = json!({"mcp_upfront_schema_bytes": 0});
    std::fs::write(path, settings.to_string()).unwrap();
}

fn managed_registry(profile: &Profile) -> Option<Value> {
    std::fs::read_dir(profile.home().join(".trogonai-agent/sessions"))
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let bytes = std::fs::read(entry.path().join("subagent/children.json")).ok()?;
            Some(serde_json::from_slice(&bytes).unwrap())
        })
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_fresh_native_resume_registers_a_remembered_tool_before_its_first_call() {
    const TEST: &str = "a_fresh_native_resume_registers_a_remembered_tool_before_its_first_call";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "select",
            name: "mcp_select_tool",
            arguments: json!({"name":"mcp_wire_echo_0"}),
        },
        echo("seed-call"),
        Reply::Text("RESUME_WORKER_SEED"),
        echo("first-after-resume"),
        Reply::Text("RESUME_WORKER_DONE"),
    ]);
    let profile = stale_tool_scenarios::prepared_profile("resume-worker-ready", &provider);
    defer_mcp_tools(&profile);
    provider.retain_requests(&profile);
    let wire = mcp_configuration(&profile);
    let first_deadline = Instant::now() + pty_harness::SCENARIO_WATCHDOG;
    let mut first =
        pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], pty_harness::SCENARIO_WATCHDOG);
    let first_workflow = pty_harness::WorkflowWait::capture(&first, first_deadline);
    first.submit("Select and call the fixture echo tool.");
    first.until_workflow("RESUME_WORKER_SEED", &first_workflow);
    committed(&profile, 1, &first.master);
    let session = profile.only_session_id();
    first.finish();

    let resumed_deadline = Instant::now() + pty_harness::SCENARIO_WATCHDOG;
    let mut resumed = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        pty_harness::SCENARIO_WATCHDOG,
    );
    let resumed_workflow = pty_harness::WorkflowWait::capture(&resumed, resumed_deadline);
    resumed.submit("Call the remembered echo tool immediately without another selection.");
    resumed.until_workflow("RESUME_WORKER_DONE", &resumed_workflow);
    committed(&profile, 2, &resumed.master);
    resumed.finish();

    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    let resumed_tools: Vec<_> = requests[3]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(resumed_tools.contains(&"mcp_wire_echo_0"), "{resumed_tools:?}");
    let answer = pty_harness::tool_result(&requests[4], "first-after-resume");
    assert!(answer.contains("executed-variant-0"), "{answer}");
    assert_eq!(stale_tool_scenarios::executions(&wire).len(), 2);
    assert_eq!(profile.only_session_id(), session);
    terminal_acceptance::persist_requests(&profile, &provider);
}

struct ReplyGate {
    entered: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
    stopped: std::sync::atomic::AtomicBool,
    deadline: Instant,
}

impl ReplyGate {
    fn active(&self) -> bool {
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        assert!(
            Instant::now() < self.deadline,
            "the reply proxy exceeded its original scenario"
        );
        true
    }

    fn io<T>(&self, mut operation: impl FnMut() -> std::io::Result<T>) -> Option<T> {
        while self.active() {
            match operation() {
                Ok(value) => return Some(value),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => {
                    if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                        return None;
                    }
                    panic!("reply proxy I/O: {error}");
                }
            }
        }
        None
    }

    fn write(&self, stream: &mut std::net::TcpStream, bytes: &[u8]) -> Option<()> {
        let mut offset = 0;
        while offset < bytes.len() {
            let written = self.io(|| stream.write(&bytes[offset..]))?;
            assert!(written > 0, "the proxy peer accepts its response");
            offset += written;
        }
        Some(())
    }

    fn request(&self, stream: &mut std::net::TcpStream) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut byte = [0_u8; 1];
            let count = self.io(|| stream.read(&mut byte))?;
            if count == 0 && bytes.is_empty() {
                return None;
            }
            assert_eq!(count, 1, "the actual request header is complete");
            bytes.push(byte[0]);
            assert!(bytes.len() < 64 * 1024, "bounded request headers");
        }
        let header = std::str::from_utf8(&bytes).unwrap();
        assert!(header.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        let length = header
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .expect("the real request has its content length");
        assert!(length < 4 * 1024 * 1024, "bounded request body");
        let mut body = vec![0; length];
        let mut offset = 0;
        while offset < length {
            let count = self.io(|| stream.read(&mut body[offset..]))?;
            assert!(count > 0, "the real request body is complete");
            offset += count;
        }
        bytes.extend(body);
        Some(bytes)
    }

    fn response(&self, stream: &mut std::net::TcpStream) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let count = self.io(|| stream.read(&mut buffer))?;
            if count == 0 {
                return Some(bytes);
            }
            bytes.extend_from_slice(&buffer[..count]);
            assert!(bytes.len() <= 4 * 1024 * 1024, "bounded fixture response");
        }
    }
}

struct FirstReplyDelay {
    url: String,
    gate: std::sync::Arc<ReplyGate>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl FirstReplyDelay {
    fn start(provider: &Provider, deadline: Instant) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let upstream_address: std::net::SocketAddr = provider
            .url()
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/v1")
            .unwrap()
            .parse()
            .unwrap();
        let mut upstreams = std::collections::VecDeque::new();
        for _ in 0..3 {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .expect("the original scenario has time to connect");
            let stream = TcpStream::connect_timeout(&upstream_address, remaining).unwrap();
            stream.set_nonblocking(true).unwrap();
            upstreams.push_back(stream);
        }
        let gate = std::sync::Arc::new(ReplyGate {
            entered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            deadline,
        });
        let thread_gate = gate.clone();
        let worker = std::thread::spawn(move || {
            let mut pending = Vec::<TcpStream>::new();
            let mut first = true;
            while thread_gate.active() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(true).unwrap();
                        pending.push(stream);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => panic!("proxy accept: {error}"),
                }
                pending.retain(|stream| match stream.peek(&mut [0_u8; 1]) {
                    Ok(0) => false,
                    Ok(_) => true,
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        true
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                        ) =>
                    {
                        false
                    }
                    Err(error) => panic!("proxy connection probe: {error}"),
                });
                let Some(index) = pending
                    .iter()
                    .position(|stream| stream.peek(&mut [0_u8; 1]).is_ok_and(|count| count > 0))
                else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let mut downstream = pending.remove(index);
                let Some(request) = thread_gate.request(&mut downstream) else {
                    if !thread_gate.active() {
                        return;
                    }
                    continue;
                };
                let mut upstream = upstreams.pop_front().expect("only the original three requests");
                if thread_gate.write(&mut upstream, &request).is_none() {
                    return;
                }
                let Some(response) = thread_gate.response(&mut upstream) else {
                    return;
                };
                if first {
                    assert!(response.starts_with(b"HTTP/1.1 200 "));
                    assert!(
                        response
                            .windows(b"spawn-failing-child".len())
                            .any(|bytes| bytes == b"spawn-failing-child")
                    );
                    thread_gate.entered.store(true, Ordering::SeqCst);
                    while !thread_gate.released.load(Ordering::SeqCst) {
                        if !thread_gate.active() {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let until = Instant::now() + Duration::from_secs(6);
                    while Instant::now() < until {
                        if !thread_gate.active() {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    first = false;
                }
                if thread_gate.write(&mut downstream, &response).is_none() {
                    return;
                }
            }
        });
        Self {
            url,
            gate,
            worker: Some(worker),
        }
    }

    fn release_after_observation(
        &self,
        terminal: &mut pty_harness::AcceptancePty,
        workflow: &pty_harness::WorkflowWait,
        provider: &Provider,
        profile: &Profile,
    ) {
        while !self.gate.entered.load(Ordering::SeqCst) {
            workflow.assert_live(terminal);
            assert!(self.gate.active(), "the first actual reply must reach its gate");
            assert!(
                !self.worker.as_ref().unwrap().is_finished(),
                "the proxy must remain live"
            );
            let _ = pty_harness::read_master_for(&terminal.master, Duration::from_millis(20));
        }
        assert_eq!(provider.request_count(), 1);
        assert!(
            managed_registry(profile).is_none_or(|registry| registry["children"].as_array().is_some_and(Vec::is_empty))
        );
        std::fs::write(
            profile.home().join("first-reply-phase.internal.trogonai.md"),
            json!({"phase":"actual_first_tool_reply_entered_before_release","provider_requests":1,"managed_child_created":false}).to_string(),
        ).unwrap();
        self.gate.released.store(true, Ordering::SeqCst);
        eprintln!(
            "first reply phase: actual parent request and tool response observed; released before old five-second final-output predicate"
        );
    }
}

struct FirstReplyStop<'a>(&'a FirstReplyDelay);

impl Drop for FirstReplyStop<'_> {
    fn drop(&mut self) {
        self.0.gate.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for FirstReplyDelay {
    fn drop(&mut self) {
        self.gate.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let joined = worker.join();
            if !std::thread::panicking() {
                joined.expect("the cancellable reply proxy must not panic");
            }
        }
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_native_parent_observes_a_child_failure_and_can_finish_its_turn() {
    const TEST: &str = "a_native_parent_observes_a_child_failure_and_can_finish_its_turn";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    child_failure_observation_case(TEST, FirstReply::Immediate);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn parent_child_failure_observation_waits_for_a_valid_first_reply() {
    const TEST: &str = "parent_child_failure_observation_waits_for_a_valid_first_reply";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    child_failure_observation_case(TEST, FirstReply::GatedDelay);
}

enum FirstReply {
    Immediate,
    GatedDelay,
}

fn child_failure_observation_case(test: &str, first_reply: FirstReply) {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "spawn-failing-child",
            name: "subagent",
            arguments: json!({"request":{"action":"run", "task":"Perform the fixture child request."}}),
        },
        Reply::Refusal("fixture-child-failed"),
        Reply::Text("PARENT_OBSERVED_CHILD_FAILURE"),
    ]);
    let deadline = Instant::now() + pty_harness::SCENARIO_WATCHDOG;
    let delayed = matches!(first_reply, FirstReply::GatedDelay).then(|| FirstReplyDelay::start(&provider, deadline));
    let profile = Profile::new(
        if delayed.is_some() {
            "child-failure-delayed-first-reply"
        } else {
            "child-failure-visible"
        },
        Some(delayed.as_ref().map_or(provider.url(), |proxy| proxy.url.as_str())),
        false,
    );
    provider.retain_requests(&profile);
    full_access(&profile);
    let mut terminal =
        pty_harness::AcceptancePty::start_with_watchdog(test, &profile, &["tui"], &[], pty_harness::SCENARIO_WATCHDOG);
    let _stop_proxy_before_terminal = delayed.as_ref().map(FirstReplyStop);
    let workflow = pty_harness::WorkflowWait::capture(&terminal, deadline);
    terminal.submit("Delegate the fixture task and report the child failure.");
    if let Some(proxy) = delayed.as_ref() {
        proxy.release_after_observation(&mut terminal, &workflow, &provider, &profile);
    }
    terminal.until_workflow("PARENT_OBSERVED_CHILD_FAILURE", &workflow);
    terminal.finish();
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let answer = pty_harness::tool_result(&requests[2], "spawn-failing-child");
    assert!(
        answer.contains("provider_http_error") && answer.contains("400"),
        "{answer}"
    );
    assert!(!answer.contains("child_result_unavailable"), "{answer}");
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn cancelling_a_native_child_publishes_its_terminal_state_and_releases_the_parent() {
    const TEST: &str = "cancelling_a_native_child_publishes_its_terminal_state_and_releases_the_parent";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "spawn-cancelled-child",
            name: "subagent",
            arguments: json!({"request":{"action":"run", "task":"Wait for cancellation in the fixture child."}}),
        },
        Reply::PendingStream("CHILD_WAITING_FOR_CANCELLATION"),
        Reply::Text("PARENT_RECOVERED_AFTER_CHILD_CANCEL"),
    ]);
    let profile = Profile::new("native-child-cancellation", Some(provider.url()), false);
    full_access(&profile);
    provider.retain_requests(&profile);
    let terminal_deadline = Instant::now() + pty_harness::SCENARIO_WATCHDOG;
    let mut terminal =
        pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], pty_harness::SCENARIO_WATCHDOG);
    let terminal_workflow = pty_harness::WorkflowWait::capture(&terminal, terminal_deadline);
    terminal.submit("Delegate a task that waits for cancellation.");
    pty_harness::read_master_until(&terminal.master, terminal.remaining(), |_| {
        provider.request_count() >= 2
    });
    assert_eq!(provider.request_count(), 2, "the child must start before cancellation");
    let admitted = managed_registry(&profile).expect("the real managed registry exists");
    assert_eq!(admitted["children"][0]["phase"], "running");
    pty_harness::send_ctrl_c(&terminal.master);
    pty_harness::read_master_until(&terminal.master, terminal.remaining(), |_| {
        provider.stream_disconnected()
            && managed_registry(&profile).is_some_and(|registry| {
                matches!(
                    registry["children"][0]["last_outcome"].as_str(),
                    Some("cancelled" | "interrupted")
                )
            })
    });
    assert!(
        provider.stream_disconnected(),
        "the cancelled child closes its provider stream"
    );
    let settled = managed_registry(&profile).unwrap();
    assert!(
        matches!(
            settled["children"][0]["last_outcome"].as_str(),
            Some("cancelled" | "interrupted")
        ),
        "{settled}"
    );
    assert_ne!(settled["children"][0]["phase"], "running");
    terminal.submit("Continue the parent after the cancelled child.");
    terminal.until_workflow("PARENT_RECOVERED_AFTER_CHILD_CANCEL", &terminal_workflow);
    terminal.finish();
    assert_eq!(provider.request_count(), 3);
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_native_parent_reopen_recovers_a_child_interrupted_by_a_process_crash() {
    const TEST: &str = "a_native_parent_reopen_recovers_a_child_interrupted_by_a_process_crash";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let persistent_message = || {
        json!({"request":{
            "action":"message", "agent":"crash-worker", "message":"Continue the fixture task."
        }})
    };
    let provider = Provider::new(vec![
        Reply::Text("CHILD_CRASH_SEED"),
        Reply::Tool {
            id: "before-child-crash",
            name: "subagent",
            arguments: persistent_message(),
        },
        Reply::PendingStream("CHILD_INTERRUPTED_BY_PARENT_CRASH"),
        Reply::Tool {
            id: "after-child-crash",
            name: "subagent",
            arguments: persistent_message(),
        },
        Reply::Text("CHILD_RESUMED_AFTER_CRASH"),
        Reply::Text("PARENT_OBSERVED_CHILD_RECOVERY"),
    ]);
    let profile = Profile::new("native-child-crash-reopen", Some(provider.url()), false);
    full_access(&profile);
    provider.retain_requests(&profile);
    let terminal_deadline = Instant::now() + pty_harness::SCENARIO_WATCHDOG;
    let mut terminal =
        pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], pty_harness::SCENARIO_WATCHDOG);
    let terminal_workflow = pty_harness::WorkflowWait::capture(&terminal, terminal_deadline);
    terminal.submit("Remember the conversation before child execution.");
    terminal.until_workflow("CHILD_CRASH_SEED", &terminal_workflow);
    committed(&profile, 1, &terminal.master);
    let session = profile.only_session_id();
    terminal.submit("Start the persistent fixture child.");
    pty_harness::read_master_until(&terminal.master, terminal.remaining(), |_| {
        provider.request_count() >= 3
    });
    assert_eq!(provider.request_count(), 3);
    let before = managed_registry(&profile).unwrap();
    assert_eq!(before["children"][0]["phase"], "running");
    terminal.crash();

    let resumed_deadline = Instant::now() + pty_harness::SCENARIO_WATCHDOG;
    let mut resumed = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        pty_harness::SCENARIO_WATCHDOG,
    );
    let resumed_workflow = pty_harness::WorkflowWait::capture(&resumed, resumed_deadline);
    assert_eq!(
        provider.request_count(),
        3,
        "reopening never replays child work automatically"
    );
    let startup = pty_harness::read_master_for(&resumed.master, Duration::from_millis(100));
    assert!(
        resumed.shepherd.child.try_wait().unwrap().is_none(),
        "the resumed parent must remain available: startup={} tail={} stderr={}",
        String::from_utf8_lossy(&resumed.startup),
        String::from_utf8_lossy(&startup),
        resumed.shepherd.stderr_buffer.lock().unwrap()
    );
    resumed.submit("Continue the persistent child after the crash.");
    resumed.until_workflow("PARENT_OBSERVED_CHILD_RECOVERY", &resumed_workflow);
    resumed.finish();
    let after = managed_registry(&profile).unwrap();
    assert_eq!(after["children"][0]["id"], before["children"][0]["id"]);
    assert_eq!(after["children"][0]["work_generation"], 2);
    assert_eq!(after["children"][0]["phase"], "idle");
    assert_eq!(after["children"][0]["last_outcome"], "completed");
    let requests = provider.requests();
    assert_eq!(requests.len(), 6);
    let answer = pty_harness::tool_result(&requests[5], "after-child-crash");
    assert!(answer.contains("CHILD_RESUMED_AFTER_CRASH"), "{answer}");
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A test re-executes its own binary to run the shepherd half, and the parent marks that child through its process environment, so the marker can only be read from the real environment."
    )
)]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn failed_acceptance_retains_real_shepherd_panic_stderr() {
    const TEST: &str = "failed_acceptance_retains_real_shepherd_panic_stderr";
    const PANIC: &str = "deliberate shepherd panic after actual native child exit";
    if std::env::var_os(pty_harness::CHILD_MARKER_VAR).is_some() {
        let mut child = pty_harness::become_shepherd_and_hand_off();
        let status = futures_executor::block_on(
            child.wait(trogonai_harness_host::foreground_child::ForegroundRace::ReadOrWrite),
        )
        .expect("the actual native child is reaped before the fixture panic");
        assert_eq!(
            status,
            trogonai_harness_host::foreground_child::ForegroundTerm::Exited(0)
        );
        panic!("{PANIC}");
    }
    if pty_harness::skip_if_unsupported(TEST) {
        return;
    }
    let profile = Profile::new("retained-shepherd-panic", None, false);
    let terminal = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    terminal.submit("/exit");
    let deadline = terminal.deadline();
    loop {
        if terminal.shepherd.stderr_buffer.lock().unwrap().contains(PANIC) {
            break;
        }
        assert!(Instant::now() < deadline, "the real shepherd panic must be received");
        pty_harness::read_master_for(&terminal.master, Duration::from_millis(20));
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| terminal.finish()));
    assert!(result.is_err(), "the genuine shepherd panic must fail normal shutdown");
    let retained = std::fs::read_to_string(profile.home().join("acceptance-stderr.internal.trogonai.md"))
        .expect("failure retains the actual stderr pipe");
    assert!(retained.contains(PANIC), "{retained}");
}

#[test]
fn commit_wait_keeps_a_real_pty_producer_and_native_history_moving() {
    #[derive(Debug)]
    struct Settings;
    #[async_trait::async_trait]
    impl MigrationSettings for Settings {
        async fn for_workspace(&self, _: &WorkspaceRoot) -> DurableSessionPreferences {
            DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap())
        }
    }

    let profile = Profile::new("commit-wait-output-pressure", None, false);
    let home = profile.home().to_owned();
    let trogonai_harness_host_native::pty::Pty { master, slave } =
        trogonai_harness_host_native::pty::open_pty().expect("a real PTY is available");
    let (ready, saturated) = std::sync::mpsc::sync_channel(1);
    let producer = std::thread::spawn(move || {
        let native = trogonai_harness_host_native::open_private_dir(&home).unwrap();
        let root = block_on(SessionsRoot::from_home(native.as_ref(), &home, OpenMode::Writable)).unwrap();
        let workspace = WorkspaceRoot::new(&home.join("workspace").to_string_lossy()).unwrap();
        let store = SessionStore::new(root, workspace.clone(), Arc::new(Settings));
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let timer = BlockingTimer;
        let entropy = SequentialEntropy::new();
        let cancel = CancelToken::new();
        let tracer = Arc::new(Tracer::disabled());
        let host = SessionHost {
            clock: &clock,
            timer: &timer,
            entropy: &entropy,
            cancel: &cancel,
            tracer: &tracer,
        };
        let options = Options::default();
        let state = DurableSessionState::new(
            SessionId::new("pty-commit-wait").unwrap(),
            workspace,
            UnixMillis::new(1),
            DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
        );
        let mut session = block_on(start_writable_session(
            &store,
            state,
            &options,
            HeldCommitWait {
                within: options.commit_lock_deadline,
                clock: clock.clone(),
                timer: Arc::new(BlockingTimer),
                cancel: cancel.clone(),
            },
            &host,
        ))
        .unwrap();
        let flags = rustix::fs::fcntl_getfl(&slave).unwrap();
        rustix::fs::fcntl_setfl(&slave, flags | rustix::fs::OFlags::NONBLOCK).unwrap();
        let bytes = [b'x'; 4096];
        let mut accepted = 0;
        let saturation_deadline = Instant::now() + pty_harness::HANG_GUARD;
        loop {
            match rustix::io::write(&slave, &bytes) {
                Ok(count) => accepted += count,
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => panic!("PTY saturation failed: {error}"),
            }
            assert!(
                Instant::now() < saturation_deadline,
                "the real PTY did not exert pressure"
            );
        }
        rustix::fs::fcntl_setfl(&slave, flags).unwrap();
        ready.send(accepted).unwrap();
        std::fs::File::from(slave).write_all(&[b'y'; 65536]).unwrap();
        block_on(session.append_event(
            SessionUpdate::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: Default::default(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                work_id: None,
                turn: HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new(
                    "published after actual PTY output",
                )))),
            }),
            2,
            host.tracer,
        ))
        .expect("the actual native history publishes after output completes");
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(saturated.recv_timeout(pty_harness::HANG_GUARD).unwrap() > 0);
        assert_eq!(profile.committed_turn_count(), 0);
        committed(&profile, 1, &master);
    }));
    let rescue_deadline = Instant::now() + pty_harness::HANG_GUARD;
    while !producer.is_finished() && Instant::now() < rescue_deadline {
        pty_harness::read_master_for(&master, Duration::from_millis(20));
    }
    let completed = producer.is_finished();
    drop(master);
    let producer_result = producer.join();
    if let Err(panic) = result {
        eprintln!(
            "PTY rescue: producer_completed={completed}, native_history={}",
            profile.committed_turn_count()
        );
        std::panic::resume_unwind(panic);
    }
    assert!(completed, "draining must release the actual producer");
    producer_result.expect("the actual PTY and native writer completed");
    assert_eq!(profile.committed_turn_count(), 1);
}
