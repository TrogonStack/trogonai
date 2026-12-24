//! Drives the real `trogonai-agent acp` binary against the scripted provider and reads the
//! outbound chat-completions requests the provider captured.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_session::event_log::RecoveryCheckpointSet;
use trogonai_harness_session::loaded_writable::SessionUpdate;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::writable::SessionHost;

const FRAME_WAIT: Duration = Duration::from_secs(30);

struct AcpClient {
    child: Child,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
    next_id: u64,
}

impl AcpClient {
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn spawn(profile: &Profile, cwd: &Path) -> Self {
        let first_capture = profile.home().join("http-capture.internal.trogonai.md");
        let capture = if first_capture.exists() {
            profile.home().join("http-capture-resumed.internal.trogonai.md")
        } else {
            first_capture
        };
        let mut child = Command::new(agent_binary::path())
            .args(["acp", "--model", "pty/model"])
            .env_clear()
            .env("HOME", profile.home())
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .env("TROGONAI_AGENT_HTTP_CAPTURE", capture)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the real trogonai binary starts");
        let input = child.stdin.take();
        let output = child.stdout.take().expect("piped stdout");
        let (sender, frames) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                if let Ok(frame) = serde_json::from_str::<Value>(&line)
                    && sender.send(frame).is_err()
                {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            input,
            frames,
            next_id: 0,
        };
        let initialized = client.call(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"context-assembly","version":"1"}}),
        );
        assert!(initialized.get("error").is_none(), "{initialized}");
        client
    }

    fn send(&mut self, frame: &Value) {
        let input = self.input.as_mut().expect("stdin is open");
        writeln!(input, "{frame}").expect("frame is written");
        input.flush().expect("frame is flushed");
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let deadline = Instant::now() + FRAME_WAIT;
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no response to {method} before the deadline"));
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
            if frame.get("id").is_some() && frame["method"] == "session/request_permission" {
                let option = frame["params"]["options"]
                    .as_array()
                    .and_then(|options| options.iter().find(|option| option["kind"] == "allow_once"))
                    .and_then(|option| option["optionId"].as_str())
                    .expect("an allow_once option is offered")
                    .to_owned();
                self.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}));
            } else if frame.get("id").is_some() && frame.get("method").is_some() {
                self.send(&json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32601,"message":"unsupported"}}));
            }
        }
    }

    fn new_session(&mut self, cwd: &Path) -> String {
        let response = self.call(
            "session/new",
            json!({"cwd": cwd.to_str().expect("UTF-8 cwd"), "mcpServers": []}),
        );
        response["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new failed: {response}"))
            .to_owned()
    }

    fn prompt(&mut self, session: &str, text: &str) -> Value {
        let response = self.call(
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
        );
        assert!(response.get("error").is_none(), "{response}");
        response
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        self.input = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[test]
fn scoped_rule_discovery_preserves_the_initial_serialized_instruction_prefix() {
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: "read-src",
            name: "read_file",
            arguments: json!({"path":"src/lib.rs"}),
        },
        Reply::Text("done"),
    ]);
    let profile = Profile::new("prompt-cache-wire", Some(provider.url()), false);
    profile.enable_project_context();
    provider.retain_requests(&profile);
    let workspace = profile.workspace();
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(workspace.join("src/lib.rs"), "pub fn unit() {}\n").unwrap();
    std::fs::write(workspace.join("AGENTS.md"), "ROOT_POLICY: keep changes focused.\n").unwrap();
    std::fs::write(
        workspace.join("src/AGENTS.md"),
        "SCOPED_POLICY: use checked arithmetic.\n",
    )
    .unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "Read src/lib.rs.");
    drop(client);
    let requests: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let recording = std::fs::read_to_string(profile.home().join("http-capture.internal.trogonai.md"))
        .expect("the public HTTP recorder retained serializer bytes");
    let captured: Vec<Value> = recording
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["kind"] == "request")
        .map(|record| {
            let bytes = match record["payload"]["encoding"].as_str().unwrap() {
                "utf8" => record["payload"]["text"].as_str().unwrap().as_bytes().to_vec(),
                "json" => serde_json::to_vec(&record["payload"]["event"]).unwrap(),
                encoding => panic!("unexpected textual provider payload encoding: {encoding}"),
            };
            assert_eq!(record["payload_bytes"].as_u64().unwrap(), bytes.len() as u64);
            serde_json::from_slice::<Value>(&bytes).unwrap()
        })
        .filter(|request| request["tools"].is_array())
        .collect();
    assert_eq!(
        captured, requests,
        "the provider received the serializer payloads recorded at the host seam"
    );
    let initial = requests[0]["messages"].as_array().unwrap();
    let next = requests[1]["messages"].as_array().unwrap();
    let prefix = |messages: &[Value]| {
        messages
            .iter()
            .take_while(|message| matches!(message["role"].as_str(), Some("system" | "developer")))
            .cloned()
            .collect::<Vec<_>>()
    };
    let initial_prefix = prefix(initial);
    let next_prefix = prefix(next);
    assert!(!initial_prefix.is_empty());
    assert!(
        initial_prefix
            .iter()
            .any(|message| message.to_string().contains("ROOT_POLICY"))
    );
    assert!(
        !initial_prefix
            .iter()
            .any(|message| message.to_string().contains("SCOPED_POLICY"))
    );
    assert!(
        next.iter().any(|message| message.to_string().contains("SCOPED_POLICY")),
        "real scoped-rule discovery must occur before prefix stability is assessed"
    );
    let result = next
        .iter()
        .find(|message| message["tool_call_id"] == "read-src")
        .expect("the real dispatcher delivered the read result");
    assert_eq!(result["role"], "tool");
    assert!(
        result["content"].as_str().unwrap().contains("pub fn unit() {}"),
        "{result}"
    );
    eprintln!("captured requests retained at {}", profile.home().display());
    eprintln!(
        "instruction counts before={} after={}",
        initial_prefix.len(),
        next_prefix.len()
    );
    assert!(
        serde_json::to_vec(&initial_prefix).unwrap() == serde_json::to_vec(&next_prefix).unwrap(),
        "scoped-rule discovery changed the serialized leading instruction prefix: {} instructions became {}",
        initial_prefix.len(),
        next_prefix.len()
    );
    assert!(
        result["content"].as_str().unwrap().contains("SCOPED_POLICY"),
        "the final all-provider contract carries scoped-rule notes on the qualifying tool result"
    );
}

#[test]
fn a_later_runtime_context_change_keeps_the_first_instruction_bytes() {
    let provider = Provider::with_titles_apart(vec![Reply::Text("first"), Reply::Text("second")]);
    let profile = Profile::new("prompt-cache-context", Some(provider.url()), false);
    profile.enable_project_context();
    provider.retain_requests(&profile);
    let workspace = profile.workspace();
    std::fs::write(workspace.join("AGENTS.md"), "ROOT_ORIGINAL: keep changes focused.\n").unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "First request.");
    drop(client);
    std::fs::write(workspace.join("AGENTS.md"), "ROOT_CHANGED: use checked arithmetic.\n").unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let loaded = client.call(
        "session/load",
        json!({"sessionId":session,"cwd":workspace,"mcpServers":[]}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    client.prompt(&session, "Second request.");
    drop(client);
    let requests: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect();
    assert_eq!(requests.len(), 2);
    let prefix = |request: &Value| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .take_while(|message| message["role"] == "system")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(
        serde_json::to_vec(&prefix(&requests[0])).unwrap() == serde_json::to_vec(&prefix(&requests[1])).unwrap(),
        "a changed context source rewrote the initial instruction bytes"
    );
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "user" && message.to_string().contains("ROOT_CHANGED")),
        "the current admitted context must arrive on a conversation carrier"
    );
}

#[test]
fn a_named_skill_body_is_sent_on_the_naming_turn_and_replayed_unchanged_after_it() {
    let provider = Provider::with_titles_apart(vec![Reply::Text("first"), Reply::Text("second")]);
    let profile = Profile::new("prompt-cache-skill", Some(provider.url()), false);
    profile.enable_project_context();
    provider.retain_requests(&profile);
    let workspace = profile.workspace();
    let skill = workspace.join(".agents/skills/cache-proof");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: cache-proof\ndescription: Check cache behavior.\n---\nSKILL_BODY_UNIQUE: inspect the actual source before answering.\n").unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "$cache-proof inspect this request.");
    client.prompt(&session, "Continue without naming the skill again.");
    drop(client);
    let requests: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect();
    assert_eq!(requests.len(), 2);
    let first = requests[0]["messages"].as_array().unwrap();
    assert!(
        first
            .iter()
            .any(|message| message["role"] == "user" && message.to_string().contains("SKILL_BODY_UNIQUE"))
    );
    assert!(
        !first
            .iter()
            .any(|message| message["role"] == "system" && message.to_string().contains("SKILL_BODY_UNIQUE"))
    );
    let second = requests[1]["messages"].as_array().unwrap();
    // The naming turn's prompt is replayed as it was sent, so the provider's
    // cached prefix still matches; the new turn does not carry it again.
    assert_eq!(second[..first.len()], first[..]);
    assert_eq!(
        1,
        second
            .iter()
            .filter(|message| message.to_string().contains("SKILL_BODY_UNIQUE"))
            .count()
    );
    assert!(second.iter().any(|message| {
        message
            .to_string()
            .contains("Named skills used in this turn: cache-proof")
    }));
}

#[test]
fn scoped_rules_are_not_duplicated_within_a_turn_and_have_a_source_qualified_later_reminder() {
    let read = |id| Reply::Tool {
        id,
        name: "read_file",
        arguments: json!({"path":"src/lib.rs"}),
    };
    let provider = Provider::with_titles_apart(vec![
        read("read-one"),
        read("read-two"),
        Reply::Text("first"),
        read("read-three"),
        Reply::Text("second"),
    ]);
    let profile = Profile::new("prompt-cache-reminder", Some(provider.url()), false);
    profile.enable_project_context();
    provider.retain_requests(&profile);
    let workspace = profile.workspace();
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(workspace.join("src/lib.rs"), "pub fn unit() {}\n").unwrap();
    std::fs::write(
        workspace.join("src/AGENTS.md"),
        "SCOPED_REVISION_POLICY: use checked arithmetic.\n",
    )
    .unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "Read src/lib.rs twice.");
    client.prompt(&session, "Read src/lib.rs once more.");
    drop(client);
    let requests: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[2].to_string().matches("kind=\\\"scoped-rules\\\"").count(), 1);
    let result = requests[4]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_call_id"] == "read-three")
        .unwrap();
    let text = result["content"].as_str().unwrap();
    assert!(text.contains("kind=\"scoped-rule-reminder\""), "{text}");
    assert!(text.contains("src/AGENTS.md") && text.contains("revision="));
    assert!(
        !text.contains("SCOPED_REVISION_POLICY"),
        "the matching rule body already exists in retained history"
    );
}

#[test]
fn a_removed_scoped_source_is_withdrawn_on_the_next_qualifying_tool_carrier() {
    let read = |id| Reply::Tool {
        id,
        name: "read_file",
        arguments: json!({"path":"src/lib.rs"}),
    };
    let provider = Provider::with_titles_apart(vec![
        read("before-removal"),
        Reply::Text("first"),
        read("after-removal"),
        Reply::Text("second"),
    ]);
    let profile = Profile::new("prompt-cache-withdrawal", Some(provider.url()), false);
    profile.enable_project_context();
    provider.retain_requests(&profile);
    let workspace = profile.workspace();
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(workspace.join("src/lib.rs"), "pub fn unit() {}\n").unwrap();
    std::fs::write(
        workspace.join("src/AGENTS.md"),
        "REMOVED_SOURCE_POLICY: use checked arithmetic.\n",
    )
    .unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "Read src/lib.rs.");
    std::fs::remove_file(workspace.join("src/AGENTS.md")).unwrap();
    client.prompt(&session, "Read src/lib.rs again.");
    drop(client);
    let requests: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect();
    assert_eq!(requests.len(), 4);
    let result = requests[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_call_id"] == "after-removal")
        .unwrap();
    let text = result["content"].as_str().unwrap();
    assert!(
        text.contains("scoped-rules-unavailable"),
        "removed instructions were not explicitly withdrawn: {text}"
    );
    assert!(
        text.contains("src/AGENTS.md"),
        "withdrawal must retain the source actually checked"
    );
    assert!(
        !text.contains("REMOVED_SOURCE_POLICY"),
        "withdrawal cannot repeat the removed rule body"
    );
}

fn saved_native_skill_checkpoint() -> (Provider, Profile, String) {
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: "skill-read",
            name: "read_file",
            arguments: json!({"path":"lib.rs"}),
        },
        Reply::RateLimited("retry this request"),
        Reply::PendingStream("SKILL_PARTIAL_READY"),
        Reply::Text("recovered"),
        Reply::Text("later"),
    ]);
    let profile = Profile::new("prompt-cache-recovered-skill", Some(provider.url()), false);
    profile.enable_project_context();
    provider.retain_requests(&profile);
    let workspace = profile.workspace();
    std::fs::write(workspace.join("lib.rs"), "pub fn unit() {}\n").unwrap();
    let skill = workspace.join(".agents/skills/cache-proof");
    std::fs::create_dir_all(&skill).unwrap();
    let instructions = |body| format!("---\nname: cache-proof\ndescription: Check cache behavior.\n---\n{body}\n");
    std::fs::write(skill.join("SKILL.md"), instructions("ORIGINAL_RECOVERED_SKILL_BODY")).unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.next_id += 1;
    client.send(&json!({"jsonrpc":"2.0","id":client.next_id,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"$cache-proof read lib.rs then answer."}]}}));
    let deadline = Instant::now() + FRAME_WAIT;
    loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("partial skill reply arrives");
        assert!(
            frame.get("error").is_none(),
            "prompt failed before its saved boundary: {frame}"
        );
        if frame.to_string().contains("SKILL_PARTIAL_READY") {
            break;
        }
    }

    let session_directory = profile.home().join(".trogonai-agent/sessions").join(&session);
    let checkpoint = terminal_acceptance_tests::saved_session_state(&session_directory)
        .recovery_checkpoint
        .expect("the failed provider turn must save a canonical checkpoint");
    assert!(format!("{checkpoint:?}").contains("ORIGINAL_RECOVERED_SKILL_BODY"));
    let events = std::fs::read_to_string(session_directory.join("events.jsonl")).unwrap();
    std::fs::write(
        profile
            .home()
            .join("checkpoint-events-before-resume.internal.trogonai.md"),
        &events,
    )
    .unwrap();
    for name in ["session.json", "checkpoint.json", "recovery.json"] {
        let path = profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(&session)
            .join(name);
        if path.exists() {
            std::fs::copy(
                path,
                profile
                    .home()
                    .join(format!("checkpoint-{name}-before-resume.internal.trogonai.md")),
            )
            .unwrap();
        }
    }
    client.child.kill().unwrap();
    client.child.wait().unwrap();
    drop(client);
    std::fs::write(skill.join("SKILL.md"), instructions("REPLACEMENT_RECOVERED_SKILL_BODY")).unwrap();
    eprintln!("saved checkpoint fixture retained at {}", profile.home().display());
    (provider, profile, session)
}

#[test]
fn a_saved_named_skill_resumes_its_original_body_then_replays_it_unchanged() {
    let (provider, profile, session) = saved_native_skill_checkpoint();
    let workspace = profile.workspace();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let loaded = client.call(
        "session/load",
        json!({"sessionId":session,"cwd":workspace,"mcpServers":[]}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let resumed = client.call("session/prompt", json!({"sessionId":session,"prompt":[{"type":"text","text":"Continue the interrupted turn."}],"_meta":{"trogonai":{"continueRecovery":true}}}));
    assert!(resumed.get("error").is_none(), "{resumed}");
    client.prompt(&session, "Continue without naming a skill.");
    drop(client);
    let requests: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect();
    assert_eq!(requests.len(), 5);
    let prefix = |request: &Value| {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .take_while(|message| message["role"] == "system")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        serde_json::to_vec(&prefix(&requests[0])).unwrap(),
        serde_json::to_vec(&prefix(&requests[3])).unwrap()
    );
    assert_eq!(
        serde_json::to_vec(&prefix(&requests[3])).unwrap(),
        serde_json::to_vec(&prefix(&requests[4])).unwrap()
    );
    let recovered = requests[3].to_string();
    assert_eq!(
        recovered.matches("ORIGINAL_RECOVERED_SKILL_BODY").count(),
        1,
        "{recovered}"
    );
    assert!(!recovered.contains("REPLACEMENT_RECOVERED_SKILL_BODY"));
    let later = requests[4].to_string();
    assert_eq!(later.matches("ORIGINAL_RECOVERED_SKILL_BODY").count(), 1, "{later}");
    assert!(!later.contains("REPLACEMENT_RECOVERED_SKILL_BODY"));
    assert!(later.contains("Named skills used in this turn: cache-proof"));
}

#[test]
fn a_history_only_native_checkpoint_is_refused_before_provider_work() {
    let (provider, profile, session) = saved_native_skill_checkpoint();
    let clock: std::sync::Arc<dyn trogonai_harness_host::Clock> =
        std::sync::Arc::new(trogonai_harness_host_native::clock::SystemClock::new());
    let timer = trogonai_harness_host_native::clock::BlockingTimer;
    let entropy = trogonai_harness_host_native::entropy::SystemEntropy::open().unwrap();
    let cancel = trogonai_harness_host::CancelToken::new();
    let tracer = std::sync::Arc::new(trogonai_harness_host::trace::Tracer::disabled());
    let host = SessionHost {
        clock: &clock,
        timer: &timer,
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let sessions = profile.home().join(".trogonai-agent/sessions");
    let root = SessionsRoot::over(
        PrivateStore::new(trogonai_harness_host_native::private_state::open_private_dir(&sessions).unwrap()),
        &sessions,
        OpenMode::Writable,
    );
    let options = Options::default();
    let mut writable = futures_executor::block_on(root.resume_conversation_for_write(
        &trogonai_harness_types::SessionId::new(session.clone()).unwrap(),
        &options,
        &host,
    ))
    .unwrap();
    let mut checkpoint = writable
        .state()
        .recovery_checkpoint
        .clone()
        .expect("the real failed turn's checkpoint");
    checkpoint.disposition = trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly;
    futures_executor::block_on(
        writable.append_event(
            SessionUpdate::RecoveryCheckpointSet(RecoveryCheckpointSet { checkpoint }),
            trogonai_harness_types::UnixMillis::from_system_time(std::time::SystemTime::now())
                .unwrap()
                .as_millis(),
            &tracer,
        ),
    )
    .unwrap();
    drop(writable);
    assert_native_continuation_refused(&provider, &profile, &session, true);
}

#[test]
fn a_changed_configured_binding_is_refused_before_native_provider_work() {
    let (provider, profile, session) = saved_native_skill_checkpoint();
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let replacement = Provider::with_titles_apart(vec![Reply::Text("must remain unused")]);
    settings["providers"]["pty"]["base_url"] = json!(replacement.url());
    std::fs::write(path, serde_json::to_vec(&settings).unwrap()).unwrap();
    assert_native_continuation_refused(&provider, &profile, &session, false);
    assert!(
        replacement.requests().is_empty(),
        "changed binding must not receive the saved turn"
    );
}

fn assert_native_continuation_refused(provider: &Provider, profile: &Profile, session: &str, must_load: bool) {
    let workspace = profile.workspace();
    let mut client = AcpClient::spawn(profile, &workspace);
    let loaded = client.call(
        "session/load",
        json!({"sessionId":session,"cwd":workspace,"mcpServers":[]}),
    );
    if must_load {
        assert!(loaded.get("error").is_none(), "HistoryOnly remains readable: {loaded}");
    }
    if loaded.get("error").is_none() {
        let response = client.call("session/prompt", json!({"sessionId":session,"prompt":[{"type":"text","text":"Continue the saved turn."}],"_meta":{"trogonai":{"continueRecovery":true}}}));
        assert!(
            response["error"]["message"].as_str().is_some_and(
                |text| text.contains("captured") || (must_load && text == "there is no saved turn to continue")
            ),
            "invalid recovery was admitted or failed for another reason: {response}"
        );
    }
    drop(client);
    assert_eq!(
        provider
            .requests()
            .iter()
            .filter(|request| request["tools"].is_array())
            .count(),
        3,
        "refused recovery must not reach the provider"
    );
}
