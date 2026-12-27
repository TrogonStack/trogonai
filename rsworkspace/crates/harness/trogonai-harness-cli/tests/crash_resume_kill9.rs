//! What a SIGKILL mid-turn leaves behind, and what each resume path does with it.
//!
//! A loopback chat-completions fixture serves the model. The agent is killed
//! with SIGKILL while the model is streaming, or while a shell tool call is
//! running, and the same session is resumed in a fresh process. The fixture
//! records every request so the history the model sees after the crash is the
//! thing under test.
//!
//! A code-mode program killed while one of its calls runs is resumed the same
//! way, and the model is told which of the program's calls finished and which
//! was still running.
//!
//! An interrupted turn is never dropped: whether the session is continued or
//! answered with a new prompt, the interrupted user message stays in history,
//! and a call that was running when the process died is shown to the model
//! with a result saying it may have executed.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/private_modes.rs"]
mod private_modes;
#[path = "support/turn_guidance.rs"]
mod turn_guidance;

static NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Stream,
    Tool,
    /// `run_script`, killed while its second call runs.
    Script,
    /// `run_script`, killed while its second command runs.
    ScriptCommand,
}

/// The program the model runs in [`Scenario::Script`]: one call that
/// finishes, then one that never does.
const SCRIPT: &str = r#"
const first = await mcp.call("mcp_steps_quick", {});
await mcp.call("mcp_steps_slow", {});
return first;
"#;

/// The program the model runs in [`Scenario::ScriptCommand`]: a command that
/// finishes with a status, then one that is still running when the agent dies.
const COMMAND_SCRIPT: &str = r#"
const first = await tools.shell({ command: "echo first >> ../calls.log; exit 3" });
await tools.shell({ command: "echo slow >> ../calls.log; sleep 4; echo survived >> ../calls.log" });
return first;
"#;

struct Fixture {
    dir: PathBuf,
    requests: Arc<Mutex<Vec<Value>>>,
    port: u16,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn read_request(mut stream: &TcpStream) -> Option<Value> {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut buffer = Vec::new();
    let mut byte = [0; 1];
    while !buffer.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).ok()?;
        buffer.push(byte[0]);
    }
    let header = String::from_utf8(buffer).ok()?;
    let length = header.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    })?;
    let mut body = vec![0; length];
    stream.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn chunk(delta: Value, finish: Option<&str>) -> String {
    format!(
        "data: {}\n\n",
        json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"mock",
               "choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
    )
}

fn serve(stream: TcpStream, scenario: Scenario, dir: PathBuf, requests: Arc<Mutex<Vec<Value>>>) {
    let Some(body) = read_request(&stream) else {
        return;
    };
    let streamed = body["stream"].as_bool().unwrap_or(false);
    let answered_before = {
        let mut requests = requests.lock().unwrap();
        let before = requests.iter().filter(|r| r["stream"] == true).count();
        requests.push(body.clone());
        before
    };
    let mut stream = stream;
    if !streamed {
        let reply = json!({"id":"c0","object":"chat.completion","created":1,"model":"mock",
            "choices":[{"index":0,"message":{"role":"assistant","content":"title"},"finish_reason":"stop"}]})
        .to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        return;
    }
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
    );
    if answered_before > 0 {
        let _ = stream.write_all(chunk(json!({"role":"assistant","content":"recovered answer"}), None).as_bytes());
        let _ = stream.write_all(chunk(json!({}), Some("stop")).as_bytes());
        let _ = stream.write_all(b"data: [DONE]\n\n");
        return;
    }
    match scenario {
        Scenario::Stream => {
            for i in 0..40 {
                if stream
                    .write_all(chunk(json!({"content": format!("word{i} ")}), None).as_bytes())
                    .is_err()
                {
                    return;
                }
                let _ = std::fs::write(dir.join("streamed"), i.to_string());
                std::thread::sleep(Duration::from_millis(250));
            }
            let _ = stream.write_all(chunk(json!({}), Some("stop")).as_bytes());
            let _ = stream.write_all(b"data: [DONE]\n\n");
        }
        Scenario::Tool => {
            let effects = dir.join("effects.log");
            let command = format!(
                "echo EFFECT >> {0}; sleep 4; echo EFFECT_DONE >> {0}",
                effects.display()
            );
            let arguments = json!({"action":"run","command":command,"yield_time_ms":30000}).to_string();
            let _ = stream.write_all(chunk(json!({"role":"assistant","content":"Running it."}), None).as_bytes());
            let _ = stream.write_all(
                chunk(
                    json!({"tool_calls":[{"index":0,"id":"call_trogonai1","type":"function",
                "function":{"name":"shell","arguments":arguments}}]}),
                    None,
                )
                .as_bytes(),
            );
            let _ = stream.write_all(chunk(json!({}), Some("tool_calls")).as_bytes());
            let _ = stream.write_all(b"data: [DONE]\n\n");
        }
        Scenario::Script | Scenario::ScriptCommand => {
            let code = if scenario == Scenario::Script {
                SCRIPT
            } else {
                COMMAND_SCRIPT
            };
            let arguments = json!({ "code": code }).to_string();
            let _ = stream.write_all(
                chunk(
                    json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_script","type":"function",
                "function":{"name":"run_script","arguments":arguments}}]}),
                    None,
                )
                .as_bytes(),
            );
            let _ = stream.write_all(chunk(json!({}), Some("tool_calls")).as_bytes());
            let _ = stream.write_all(b"data: [DONE]\n\n");
        }
    }
}

fn fixture(scenario: Scenario) -> Fixture {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "trogonai-kill9-{stamp}-{}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    private_modes::create_private_dir_all(dir.join("home")).unwrap();
    std::fs::create_dir_all(dir.join("work")).unwrap();
    std::fs::create_dir_all(dir.join("user-home")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (served, served_dir) = (requests.clone(), dir.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (requests, dir) = (served.clone(), served_dir.clone());
            std::thread::spawn(move || serve(stream, scenario, dir, requests));
        }
    });
    let settings = json!({"session_titles": false, "providers":{"mock":{
        "protocol":"openai-chat-completions","base_url":format!("http://127.0.0.1:{port}/v1"),
        "auth":{"type":"none"},
        "model_metadata":{"mock":{"context_window":100000,"max_output_tokens":4000,"supports_tool_use":true}}}}});
    private_modes::write_private(dir.join("home/settings.json"), settings.to_string()).unwrap();
    if scenario == Scenario::Script {
        let server = fixture::path("mcp_script_steps_server.py");
        let config = json!({"mcp":{"steps":{
            "command":"/usr/bin/python3",
            "args":["-I","-S",server,dir.join("calls.log")],
            "required":true
        }}});
        private_modes::write_private(dir.join("home/mcp.json"), config.to_string()).unwrap();
    }
    Fixture { dir, requests, port }
}

fn agent(fixture: &Fixture, args: &[&str]) -> Command {
    let mut command = Command::new(agent_binary::path());
    command
        .args(["ask", "--provider", "mock", "--model", "mock", "--yolo", "--json"])
        .args(args)
        .current_dir(fixture.dir.join("work"))
        // Nothing of the developer's home, such as an installed skill, may reach the prompt.
        .env_clear()
        // A coverage run names where each child writes its profile.
        .envs(
            SystemEnv
                .var_os("LLVM_PROFILE_FILE")
                .map(|profile| ("LLVM_PROFILE_FILE", profile)),
        )
        .env("HOME", fixture.dir.join("user-home"))
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TROGONAI_AGENT_HOME", fixture.dir.join("home"))
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("NO_COLOR", "1")
        .env("TROGONAI_AGENT_SCRIPT_SANDBOX", "djs")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn wait_for(path: &Path, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until `path` has a line reading `line`.
fn wait_for_line(path: &Path, line: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .any(|written| written == line)
    {
        assert!(Instant::now() < deadline, "timed out waiting for {line}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Starts a turn, SIGKILLs the agent at the scenario's point, and returns the session id.
fn crash(fixture: &Fixture, scenario: Scenario) -> String {
    let mut child = agent(fixture, &["Do the thing."]).spawn().unwrap();
    match scenario {
        Scenario::Stream => wait_for(&fixture.dir.join("streamed"), "the stream to start"),
        Scenario::Tool => wait_for(&fixture.dir.join("effects.log"), "the tool effect"),
        Scenario::Script | Scenario::ScriptCommand => wait_for_line(&fixture.dir.join("calls.log"), "slow"),
    }
    std::thread::sleep(Duration::from_millis(500));
    child.kill().unwrap(); // SIGKILL on unix
    child.wait().unwrap();
    let sessions = fixture.dir.join("home/sessions");
    std::fs::read_dir(&sessions)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| !name.contains("latest") && !name.contains("index") && !name.ends_with(".lock"))
        .expect("the crashed run left a session")
}

fn resume(fixture: &Fixture, session: &str, args: &[&str]) -> Value {
    let mut all = vec!["--resume", session];
    all.extend_from_slice(args);
    let output = agent(fixture, &all).output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "resume printed no JSON: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The user messages of each streamed request, in order, joined.
fn user_turns(fixture: &Fixture) -> Vec<String> {
    fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r["stream"] == true)
        .map(|r| {
            r["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "user")
                .map(|m| m["content"].as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
                .join(" || ")
        })
        .collect()
}

/// The non-system messages of the last streamed request.
fn last_conversation(fixture: &Fixture) -> Vec<Value> {
    let last = fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .rfind(|r| r["stream"] == true)
        .cloned()
        .unwrap();
    last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] != "system")
        .cloned()
        .collect()
}

fn effects(fixture: &Fixture) -> Vec<String> {
    std::fs::read_to_string(fixture.dir.join("effects.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn session_log(fixture: &Fixture, session: &str) -> String {
    std::fs::read_to_string(fixture.dir.join("home/sessions").join(session).join("events.jsonl")).unwrap()
}

/// Asserts the conversation shows the interrupted shell call answered as possibly executed.
fn assert_interrupted_call_is_shown(conversation: &[Value]) {
    let call = conversation
        .iter()
        .position(|m| {
            m["role"] == "assistant"
                && m["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| calls.iter().any(|call| call["id"] == "call_trogonai1"))
        })
        .unwrap_or_else(|| panic!("no assistant message carries the interrupted call: {conversation:#?}"));
    let result = &conversation[call + 1];
    assert_eq!(result["role"], "tool", "{conversation:#?}");
    assert_eq!(result["tool_call_id"], "call_trogonai1", "{conversation:#?}");
    let content = result["content"].to_string();
    assert!(content.contains("may have executed"), "{content}");
    assert!(content.contains("not automatically replayed"), "{content}");
}

#[test]
fn continue_recovery_after_a_kill_during_the_stream_reruns_the_same_request_without_the_partial_text() {
    let fixture = fixture(Scenario::Stream);
    let session = crash(&fixture, Scenario::Stream);
    let resumed = resume(&fixture, &session, &["--continue-recovery"]);
    eprintln!("port {} resumed: {resumed}", fixture.port);

    assert_eq!(resumed["output"], "recovered answer");
    assert_eq!(resumed["recovery"]["state"], "recovered");
    assert_eq!(
        resumed["recovery"]["attempt"], 2,
        "the killed request counts as attempt 1"
    );
    let turns = user_turns(&fixture);
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert!(turns[1].starts_with("Do the thing."), "{turns:?}");
    assert!(turns[1].contains("<network_recovery>"), "{turns:?}");
    // The words already streamed before the kill were never saved; nothing replays them.
    assert!(!turns[1].contains("word0"), "{turns:?}");
}

#[test]
fn a_new_prompt_after_a_kill_during_the_stream_keeps_the_interrupted_prompt_in_history() {
    let fixture = fixture(Scenario::Stream);
    let session = crash(&fixture, Scenario::Stream);
    let resumed = resume(&fixture, &session, &["Are you done?"]);
    eprintln!("resumed: {resumed}");

    assert_eq!(resumed["output"], "recovered answer");
    let turns = user_turns(&fixture);
    assert_eq!(turns.len(), 2, "{turns:?}");
    let conversation = last_conversation(&fixture);
    let first = conversation
        .iter()
        .position(|m| m["role"] == "user" && m["content"] == turn_guidance::guided_first_step("Do the thing."))
        .unwrap_or_else(|| panic!("the interrupted prompt is missing: {conversation:#?}"));
    let next = conversation
        .iter()
        .position(|m| m["role"] == "user" && m["content"] == turn_guidance::guided_first_step("Are you done?"))
        .unwrap_or_else(|| panic!("the new prompt is missing: {conversation:#?}"));
    assert!(first < next, "{conversation:#?}");
    // Streamed words never reached a durable record, so nothing replays them.
    assert!(
        !conversation.iter().any(|m| m.to_string().contains("word0")),
        "{conversation:#?}"
    );
    let log = session_log(&fixture, &session);
    assert!(
        log.contains("Do the thing."),
        "the interrupted prompt is gone from the log"
    );
    assert!(log.contains("Are you done?"), "{log}");
}

#[test]
fn continue_recovery_after_a_kill_during_a_tool_shows_the_model_the_interrupted_call() {
    let fixture = fixture(Scenario::Tool);
    let session = crash(&fixture, Scenario::Tool);
    let resumed = resume(&fixture, &session, &["--continue-recovery"]);
    eprintln!("resumed: {resumed}");

    assert_eq!(resumed["recovery"]["state"], "recovered");
    let conversation = last_conversation(&fixture);
    assert_eq!(conversation[0]["role"], "user", "{conversation:#?}");
    assert_eq!(
        conversation[0]["content"],
        turn_guidance::guided_first_step("Do the thing."),
        "{conversation:#?}"
    );
    // The recovery note still reaches the model, now after the call it is about.
    let note = conversation.last().unwrap()["content"].to_string();
    assert!(note.contains("uncertain outcome"), "{conversation:#?}");
    assert!(note.contains("Do not blindly replay the tool"), "{conversation:#?}");
    assert_interrupted_call_is_shown(&last_conversation(&fixture));
    // The runtime itself did not rerun the tool.
    assert_eq!(effects(&fixture).iter().filter(|line| *line == "EFFECT").count(), 1);
    assert!(session_log(&fixture, &session).contains("Do the thing."));
}

#[test]
fn a_new_prompt_after_a_kill_during_a_tool_keeps_the_interrupted_turn_and_its_call() {
    let fixture = fixture(Scenario::Tool);
    let session = crash(&fixture, Scenario::Tool);
    let resumed = resume(&fixture, &session, &["Are you done?"]);
    eprintln!("resumed: {resumed}");

    assert_eq!(resumed["output"], "recovered answer");
    let turns = user_turns(&fixture);
    assert_eq!(turns.len(), 2, "{turns:?}");
    let conversation = last_conversation(&fixture);
    assert_eq!(conversation[0]["role"], "user", "{conversation:#?}");
    assert_eq!(
        conversation[0]["content"],
        turn_guidance::guided_first_step("Do the thing."),
        "{conversation:#?}"
    );
    assert_interrupted_call_is_shown(&conversation);
    let last = conversation.last().unwrap();
    assert_eq!(last["role"], "user", "{conversation:#?}");
    assert_eq!(
        last["content"],
        turn_guidance::guided_first_step("Are you done?"),
        "{conversation:#?}"
    );
    assert_eq!(
        effects(&fixture).iter().filter(|line| *line == "EFFECT").count(),
        1,
        "the interrupted call was not run again"
    );
    let log = session_log(&fixture, &session);
    assert!(
        log.contains("Do the thing."),
        "the interrupted prompt is gone from the log"
    );
    assert!(
        log.contains("call_trogonai1"),
        "the interrupted call is gone from the log"
    );
}

/// How many times the program's MCP server was asked to run `tool`.
fn calls_to(fixture: &Fixture, tool: &str) -> usize {
    std::fs::read_to_string(fixture.dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| *line == tool)
        .count()
}

#[test]
fn continue_recovery_after_a_kill_during_a_script_names_the_call_that_was_running() {
    let fixture = fixture(Scenario::Script);
    let session = crash(&fixture, Scenario::Script);
    let resumed = resume(&fixture, &session, &["--continue-recovery"]);
    eprintln!("resumed: {resumed}");

    assert_eq!(resumed["recovery"]["state"], "recovered");
    let conversation = last_conversation(&fixture);
    let result = conversation
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_script")
        .unwrap_or_else(|| panic!("the script's call is not answered: {conversation:#?}"));
    let told = result["content"].as_str().unwrap_or_default();
    assert!(told.contains("not automatically replayed"), "{told}");
    assert!(told.contains("The script had made 2 tool calls"), "{told}");
    assert!(told.contains("- mcp_steps_quick: finished"), "{told}");
    assert!(
        told.contains("- mcp_steps_slow: still running when the session stopped; it may have executed"),
        "{told}"
    );
    assert!(
        told.contains("Calls the script would have made after these never started."),
        "{told}"
    );
    // Nothing ran again: each tool was asked for once, before the kill.
    assert_eq!(calls_to(&fixture, "quick"), 1);
    assert_eq!(calls_to(&fixture, "slow"), 1);
}

#[test]
fn continue_recovery_after_a_kill_during_a_scripts_command_names_it_and_runs_nothing_again() {
    let fixture = fixture(Scenario::ScriptCommand);
    let session = crash(&fixture, Scenario::ScriptCommand);
    let resumed = resume(&fixture, &session, &["--continue-recovery"]);
    eprintln!("resumed: {resumed}");

    assert_eq!(resumed["recovery"]["state"], "recovered");
    let conversation = last_conversation(&fixture);
    let result = conversation
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_script")
        .unwrap_or_else(|| panic!("the script's call is not answered: {conversation:#?}"));
    let told = result["content"].as_str().unwrap_or_default();
    assert!(told.contains("The script had made 2 tool calls"), "{told}");
    assert!(told.contains("Commands it ran or may have run:"), "{told}");
    assert!(
        told.contains("- `echo first >> ../calls.log; exit 3`: exit code 3"),
        "{told}"
    );
    assert!(
        told.contains("echo survived >> ../calls.log` was stopped partway: it may have taken effect"),
        "{told}"
    );
    assert_eq!(calls_to(&fixture, "first"), 1);
    assert_eq!(calls_to(&fixture, "slow"), 1);
}
