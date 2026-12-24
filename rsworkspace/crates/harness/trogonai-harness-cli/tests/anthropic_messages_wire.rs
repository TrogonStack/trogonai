//! The Anthropic Messages protocol and the built-in `anthropic` provider,
//! driven through the real binary against a loopback server.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const KEY: &str = "sk-ant-loopback-only";

/// What the loopback server answers `GET /v1/models` with: one model no
/// built-in list knows.
const MODEL_LIST: &str = r#"{"data":[{"id":"claude-loopback-9","display_name":"Loopback 9","max_input_tokens":300000,"max_tokens":20000,"capabilities":{"image_input":{"supported":true}}}],"has_more":false,"last_id":"claude-loopback-9"}"#;

/// What the loopback server says about one model: a small window and
/// output limit no default would produce, and one effort level.
fn model_row(id: &str) -> String {
    json!({"id": id, "display_name": "Loopback", "max_input_tokens": 300_000,
        "max_tokens": 20_000,
        "capabilities": {"image_input": {"supported": true},
            "thinking": {"types": {"adaptive": {"supported": true}}},
            "effort": {"high": {"supported": true}}}})
    .to_string()
}

/// One request as the server saw it.
struct Seen {
    head: String,
    body: Value,
}

/// A Messages endpoint that asks for one file read, then answers.
struct Messages {
    origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
        .collect()
}

/// Whether any message in `body` holds `needle` in a text block or as its
/// whole content.
fn says(body: &Value, needle: &str) -> bool {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|message| match &message["content"] {
            Value::String(text) => text.contains(needle),
            Value::Array(blocks) => blocks
                .iter()
                .any(|block| block["text"].as_str().is_some_and(|text| text.contains(needle))),
            _ => false,
        })
}

/// A chat-completions answer, for the provider that speaks that protocol.
fn chat_completion_reply() -> String {
    concat!(
        "data: {\"id\":\"wire\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"CHAT_REPLY\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"wire\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    )
    .to_owned()
}

/// The status and body the Messages endpoint answers `body` with.
fn messages_reply(body: &Value) -> (&'static str, &'static str, String) {
    let carries_thinking = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .any(|block| block["type"] == "thinking");
    // A provider that can no longer verify the thinking it is sent back.
    if says(body, "REJECT_SIGNATURE") && carries_thinking {
        return (
            "400 Bad Request",
            "application/json",
            json!({"type": "error", "error": {"type": "invalid_request_error",
                "message": "messages.1.content.0: Invalid `signature` in `thinking` block"}})
            .to_string(),
        );
    }
    if says(body, "REFUSE_THIS") {
        return (
            "200 OK",
            "text/event-stream",
            sse(&[
                json!({"type": "message_start", "message": {"id": "msg_refused",
                    "content": [], "usage": {"input_tokens": 9, "output_tokens": 0}}}),
                json!({"type": "message_delta",
                    "delta": {"stop_reason": "refusal",
                        "stop_details": {"type": "refusal", "category": "cyber",
                            "explanation": "This request was declined."}},
                    "usage": {"output_tokens": 0}}),
                json!({"type": "message_stop"}),
            ]),
        );
    }
    ("200 OK", "text/event-stream", reply_for(body))
}

fn reply_for(body: &Value) -> String {
    let answered = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .any(|block| block["type"] == "tool_result");
    let start = json!({"type": "message_start", "message": {"id": "msg_loopback",
        "content": [], "usage": {"input_tokens": 9, "output_tokens": 1}}});
    let stop = json!({"type": "message_stop"});
    if answered {
        return sse(&[
            start,
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "The flag is on."}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                   "usage": {"output_tokens": 5}}),
            stop,
        ]);
    }
    sse(&[
        start,
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "thinking_delta", "thinking": "Read the file first."}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "signature_delta", "signature": "loopback-signature"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "tool_use", "id": "toolu_loopback",
                                 "name": "read_file", "input": {}}}),
        json!({"type": "content_block_delta", "index": 1,
               "delta": {"type": "input_json_delta", "partial_json": "{\"path\":\"flag.txt\"}"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
               "usage": {"output_tokens": 12}}),
        stop,
    ])
}

impl Messages {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&seen);
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let (mut socket, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(WAIT)).unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let head = String::from_utf8(request).unwrap().to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        (name == "content-length").then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut payload = vec![0; length];
                socket.read_exact(&mut payload).unwrap();
                let body: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
                let (status, content_type, reply) = if let Some(rest) = head.strip_prefix("get /v1/models/") {
                    // One model, described: `GET /v1/models/{id}`.
                    let id = rest.split(' ').next().unwrap().to_owned();
                    if id.contains("broken") {
                        ("500 Internal Server Error", "application/json", "{}".to_owned())
                    } else {
                        ("200 OK", "application/json", model_row(&id))
                    }
                } else if head.starts_with("get /v1/models") {
                    ("200 OK", "application/json", MODEL_LIST.to_owned())
                } else if head.starts_with("post /v1/chat/completions ") {
                    ("200 OK", "text/event-stream", chat_completion_reply())
                } else {
                    messages_reply(&body)
                };
                captured.lock().unwrap().push(Seen { head, body });
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        Self {
            origin,
            seen,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for Messages {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

struct Profile(PathBuf);

impl Profile {
    fn new(settings: Value) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-anthropic-wire-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        private_modes::write_private(path.join(".trogonai-agent/settings.json"), settings.to_string()).unwrap();
        std::fs::write(path.join("flag.txt"), "enabled = true\n").unwrap();
        Self(path)
    }

    /// The agent, with nothing of the test runner's environment and every
    /// variable in `keys` set.
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn command(&self, keys: &[(&str, &str)]) -> Command {
        let mut command = Command::new(agent_binary::path());
        command
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .envs(keys.iter().copied())
            .current_dir(&self.0);
        command
    }

    fn run(&self, args: &[&str], key: Option<(&str, &str)>) -> Output {
        self.run_with(args, key.as_slice())
    }

    /// Like [`Self::run`], with every variable in `keys` set.
    fn run_with(&self, args: &[&str], keys: &[(&str, &str)]) -> Output {
        self.command(keys).stdin(Stdio::null()).args(args).output().unwrap()
    }
}

impl Profile {
    /// Runs `trogonai-agent acp`, sends `requests` one per line, and returns
    /// every JSON-RPC message the agent wrote before its input closed.
    fn acp(&self, key: (&str, &str), requests: &[Value]) -> Vec<Value> {
        let mut requests = requests.iter();
        self.acp_with(&[key], |_| requests.next().cloned())
    }

    /// Like [`Self::acp`], with each request built from the messages so far,
    /// so one can name the session an earlier answer opened.
    fn acp_with(&self, keys: &[(&str, &str)], mut next: impl FnMut(&[Value]) -> Option<Value>) -> Vec<Value> {
        let mut child = self
            .command(keys)
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut messages = Vec::new();
        while let Some(request) = next(&messages) {
            writeln!(stdin, "{request}").unwrap();
            // Each request is answered before the next is sent.
            loop {
                let mut line = String::new();
                if std::io::BufRead::read_line(&mut reader, &mut line).unwrap() == 0 {
                    break;
                }
                let message: Value = serde_json::from_str(&line).unwrap();
                let answered = message.get("id") == request.get("id")
                    && (message.get("result").is_some() || message.get("error").is_some());
                messages.push(message);
                if answered {
                    break;
                }
            }
        }
        drop(stdin);
        let _ = child.wait();
        messages
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn block_kinds(message: &Value) -> Vec<&str> {
    message["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect()
}

#[test]
fn an_anthropic_provider_runs_a_tool_turn_and_sends_its_signed_thinking_back() {
    let server = Messages::start();
    let profile = Profile::new(json!({
        "provider": "claude",
        "models": {"claude": "claude-opus-5-5"},
        "session_titles": false,
        "context": false,
        "providers": {"claude": {
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": "LOOPBACK_ANTHROPIC_KEY"},
            // Described here, so the provider is not asked about it.
            "model_metadata": {"claude-opus-5-5": {}},
        }},
    }));

    let output = profile.run(
        &["ask", "--timeout", "8000", "What does flag.txt say?"],
        Some(("LOOPBACK_ANTHROPIC_KEY", KEY)),
    );

    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        text(&output.stdout),
        text(&output.stderr)
    );
    assert!(text(&output.stdout).contains("The flag is on."));

    let seen = server.seen.lock().unwrap();
    assert_eq!(
        seen.len(),
        2,
        "one request per model step, and none to describe a described model"
    );
    for request in seen.iter() {
        assert!(request.head.starts_with("post /v1/messages "), "{}", request.head);
        assert!(request.head.contains(&format!("x-api-key: {KEY}")));
        assert!(request.head.contains("anthropic-version: 2026-10-21"));
        assert!(!request.head.contains("authorization:"));
        assert_eq!(request.body["model"], "claude-opus-5-5");
        assert_eq!(request.body["stream"], true);
    }
    let follow_up = seen[1].body["messages"].as_array().unwrap();
    let assistant = &follow_up[follow_up.len() - 2];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(block_kinds(assistant), ["thinking", "tool_use"]);
    assert_eq!(assistant["content"][0]["signature"], "loopback-signature");
    let results = &follow_up[follow_up.len() - 1];
    assert_eq!(results["role"], "user");
    assert_eq!(results["content"][0]["type"], "tool_result");
    assert_eq!(results["content"][0]["tool_use_id"], "toolu_loopback");
    assert!(
        results["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("enabled = true")
    );
}

#[test]
fn declaring_the_anthropic_id_points_the_built_in_route_somewhere_else() {
    let server = Messages::start();
    let profile = Profile::new(json!({
        "provider": "anthropic",
        "models": {"anthropic": "claude-sonnet-5-5"},
        "session_titles": false,
        "context": false,
        "providers": {"anthropic": {
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "bearer", "env": "PROXY_TOKEN"},
            "anthropic_version": "2023-06-01",
            "thinking_binding": "off",
            "model_metadata": {"claude-sonnet-5-5": {}},
        }},
    }));

    let output = profile.run(
        &["ask", "--timeout", "8000", "What does flag.txt say?"],
        Some(("PROXY_TOKEN", KEY)),
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    let seen = server.seen.lock().unwrap();
    assert!(seen[0].head.contains(&format!("authorization: bearer {KEY}")));
    assert!(seen[0].head.contains("anthropic-version: 2023-06-01"));
    assert!(!seen[0].head.contains("anthropic-beta:"));
    assert!(!seen[0].head.contains("x-api-key:"));
    assert_eq!(seen[0].body["model"], "claude-sonnet-5-5");
}

fn undescribed_profile(server: &Messages, model: &str) -> Profile {
    Profile::new(json!({
        "provider": "claude",
        "models": {"claude": model},
        "session_titles": false,
        "context": false,
        "providers": {"claude": {
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": "LOOPBACK_ANTHROPIC_KEY"},
        }},
    }))
}

#[test]
fn a_turn_on_a_model_the_settings_do_not_describe_asks_the_provider_first() {
    let server = Messages::start();
    let profile = undescribed_profile(&server, "claude-next-1");

    let output = profile.run(
        &[
            "ask",
            "--timeout",
            "8000",
            "--effort",
            "high",
            "What does flag.txt say?",
        ],
        Some(("LOOPBACK_ANTHROPIC_KEY", KEY)),
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("The flag is on."));
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "one lookup, then one request per model step");
    assert!(
        seen[0].head.starts_with("get /v1/models/claude-next-1 "),
        "{}",
        seen[0].head
    );
    assert!(seen[0].head.contains(&format!("x-api-key: {KEY}")));
    assert!(seen[0].head.contains("anthropic-version: 2026-10-21"));
    for request in &seen[1..] {
        assert!(request.head.starts_with("post /v1/messages "));
        // The output limit and the effort level come from what the provider
        // said about the model. Caching comes from the protocol.
        assert_eq!(request.body["max_tokens"], 20_000);
        assert_eq!(request.body["output_config"], json!({"effort": "high"}));
        assert_eq!(request.body["cache_control"], json!({"type": "ephemeral"}));
    }
}

#[test]
fn an_acp_client_is_offered_the_effort_levels_the_provider_described() {
    let server = Messages::start();
    let profile = undescribed_profile(&server, "claude-next-1");

    let messages = profile.acp(
        ("LOOPBACK_ANTHROPIC_KEY", KEY),
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                   "params": {"cwd": profile.0, "mcpServers": []}}),
        ],
    );

    let session = messages
        .iter()
        .find(|message| message["id"] == 2)
        .expect("an answer to session/new");
    let options = session["result"]["configOptions"]
        .as_array()
        .unwrap_or_else(|| panic!("no config options in {session}"));
    let effort = options
        .iter()
        .find(|option| option["id"] == "effort")
        .unwrap_or_else(|| panic!("no effort option in {options:?}"));
    let levels: Vec<&str> = effort["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|level| level["value"].as_str())
        .collect();
    // The settings say nothing about this model. The level comes from the
    // provider's own description of it.
    assert!(levels.contains(&"high"), "{levels:?}");

    // The model option offers what the provider serves, not the gateway's
    // catalog, and still names the model in use.
    let model = options
        .iter()
        .find(|option| option["id"] == "model")
        .unwrap_or_else(|| panic!("no model option in {options:?}"));
    assert_eq!(model["currentValue"], "claude-next-1");
    let offered: Vec<&str> = model["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|choice| choice["value"].as_str())
        .collect();
    assert!(offered.contains(&"claude-loopback-9"), "{offered:?}");
    assert!(offered.contains(&"claude-next-1"), "{offered:?}");
    // Each is shown under the name the provider gave it.
    let name_of = |id: &str| {
        model["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|choice| choice["value"] == id)
            .and_then(|choice| choice["name"].as_str())
            .map(str::to_owned)
    };
    assert_eq!(name_of("claude-loopback-9").as_deref(), Some("Loopback 9"));
    assert_eq!(name_of("claude-next-1").as_deref(), Some("Loopback"));

    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "the list once, then the one model the list left out");
    assert!(seen[0].head.starts_with("get /v1/models?limit=1000 "));
    assert!(seen[1].head.starts_with("get /v1/models/claude-next-1 "));
}

#[test]
fn a_provider_that_cannot_describe_the_model_does_not_stop_the_turn() {
    let server = Messages::start();
    let profile = undescribed_profile(&server, "claude-broken-1");

    let output = profile.run(
        &["ask", "--timeout", "8000", "What does flag.txt say?"],
        Some(("LOOPBACK_ANTHROPIC_KEY", KEY)),
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("The flag is on."));
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen[0].head.starts_with("get /v1/models/claude-broken-1 "));
    // With nothing known about the model, the reply is capped at the bounded default.
    assert_eq!(seen[1].body["max_tokens"], 32_768);
    assert!(seen[1].body.get("output_config").is_none());
}

#[test]
fn a_model_nothing_describes_still_gets_cache_breakpoints() {
    let server = Messages::start();
    let profile = undescribed_profile(&server, "claude-broken-1");

    let output = profile.run(
        &["ask", "--timeout", "8000", "What does flag.txt say?"],
        Some(("LOOPBACK_ANTHROPIC_KEY", KEY)),
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    let turns = posts(&server);
    assert_eq!(turns.len(), 2);
    let cached = json!({"type": "ephemeral"});
    for body in &turns {
        assert_eq!(body["cache_control"], cached);
        assert_eq!(
            body["system"].as_array().unwrap().last().unwrap()["cache_control"],
            cached
        );
        // Deferred tools come after the breakpoint: the API refuses one on them.
        let tools = body["tools"].as_array().unwrap();
        let loaded = tools.iter().take_while(|tool| tool["defer_loading"] != true).count();
        assert!(loaded > 0, "{tools:?}");
        assert_eq!(tools[loaded - 1]["cache_control"], cached);
        assert!(
            tools[loaded..]
                .iter()
                .all(|tool| tool["defer_loading"] == true && tool.get("cache_control").is_none()),
            "{tools:?}"
        );
    }
}

#[test]
fn models_asks_the_provider_what_it_serves_and_keeps_what_the_settings_declare() {
    let server = Messages::start();
    let profile = Profile::new(json!({
        "provider": "claude",
        "models": {"claude": "claude-opus-5-5"},
        "providers": {"claude": {
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": "LOOPBACK_ANTHROPIC_KEY"},
            "model_metadata": {"claude-declared-1": {}},
        }},
    }));

    let listed = profile.run(&["models"], Some(("LOOPBACK_ANTHROPIC_KEY", KEY)));

    assert!(listed.status.success(), "{}", text(&listed.stderr));
    let out = text(&listed.stdout);
    assert!(out.contains("claude-loopback-9"), "{out}");
    assert!(out.contains("claude-declared-1"), "{out}");
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].head.starts_with("get /v1/models?limit=1000 "),
        "{}",
        seen[0].head
    );
    assert!(seen[0].head.contains(&format!("x-api-key: {KEY}")));
}

#[test]
fn models_without_a_key_lists_what_is_declared_and_asks_nobody() {
    let server = Messages::start();
    let profile = Profile::new(json!({
        "provider": "claude",
        "models": {"claude": "claude-opus-5-5"},
        "providers": {"claude": {
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": "LOOPBACK_ANTHROPIC_KEY"},
            "model_metadata": {"claude-declared-1": {}},
        }},
    }));

    let listed = profile.run(&["models"], None);

    assert!(listed.status.success(), "{}", text(&listed.stderr));
    assert!(text(&listed.stdout).contains("claude-declared-1"));
    assert!(server.seen.lock().unwrap().is_empty());
}

#[test]
fn the_built_in_anthropic_provider_is_selectable_with_nothing_declared() {
    let profile = Profile::new(json!({}));

    let selected = profile.run(&["provider", "anthropic"], None);
    assert!(selected.status.success(), "{}", text(&selected.stderr));
    assert!(text(&selected.stdout).contains("Provider set to anthropic."));

    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(profile.0.join(".trogonai-agent/settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved["provider"], "anthropic");
    assert_eq!(saved["models"]["anthropic"], "claude-opus-5-5");

    let models = profile.run(&["models"], None);
    assert!(models.status.success(), "{}", text(&models.stderr));
    let listed = text(&models.stdout);
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"] {
        assert!(listed.contains(model), "{listed}");
    }
    assert!(!listed.contains("Vercel"), "{listed}");
}

#[test]
fn the_built_in_anthropic_provider_reads_its_key_from_the_environment() {
    let profile = Profile::new(json!({"provider": "anthropic"}));

    let without = text(&profile.run(&["doctor"], None).stdout);
    assert!(without.contains("auth=missing"), "{without}");
    assert!(without.contains("ANTHROPIC_API_KEY"), "{without}");

    let with = text(&profile.run(&["doctor"], Some(("ANTHROPIC_API_KEY", KEY))).stdout);
    assert!(with.contains("auth=configured provider"), "{with}");
    assert!(with.contains("model=claude-opus-5-5"), "{with}");
    assert!(!with.contains(KEY), "a key must never be printed");
}

#[test]
fn an_acp_session_switches_to_another_configured_provider_and_runs_on_it() {
    let first = Messages::start();
    let second = Messages::start();
    let provider = |server: &Messages, variable: &str| {
        json!({
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": variable},
        })
    };
    // The switch takes the model the settings save for `second`: it never
    // picks whichever model the provider lists first.
    let profile = Profile::new(json!({
        "provider": "first",
        "models": {"first": "claude-loopback-9", "second": "claude-loopback-9"},
        "session_titles": false,
        "context": false,
        "providers": {
            "first": provider(&first, "FIRST_KEY"),
            "second": provider(&second, "SECOND_KEY"),
        },
    }));

    let mut step = 0;
    let messages = profile.acp_with(&[("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")], |messages| {
        step += 1;
        let session = || {
            messages
                .iter()
                .find(|message| message["id"] == 2)
                .expect("an answer to session/new")["result"]["sessionId"]
                .clone()
        };
        match step {
            1 => Some(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {"protocolVersion": 1, "clientCapabilities": {}}})),
            2 => Some(json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                    "params": {"cwd": profile.0, "mcpServers": []}})),
            3 => Some(json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_config_option",
                    "params": {"sessionId": session(), "configId": "provider",
                        "value": "second"}})),
            4 => Some(json!({"jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                    "params": {"sessionId": session(),
                        "prompt": [{"type": "text", "text": "hello"}]}})),
            _ => None,
        }
    });

    let opened = messages
        .iter()
        .find(|message| message["id"] == 2)
        .expect("an answer to session/new");
    let offered = |answer: &Value| -> (Value, Vec<String>) {
        let option = answer["result"]["configOptions"]
            .as_array()
            .unwrap_or_else(|| panic!("no config options in {answer}"))
            .iter()
            .find(|option| option["id"] == "provider")
            .unwrap_or_else(|| panic!("no provider option in {answer}"))
            .clone();
        let values = option["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|choice| choice["value"].as_str().map(str::to_owned))
            .collect();
        (option["currentValue"].clone(), values)
    };
    let (current, values) = offered(opened);
    assert_eq!(current, "first");
    // Every declared provider is offered, and the built-in one beside them.
    for expected in ["first", "second", "anthropic"] {
        assert!(values.iter().any(|value| value == expected), "{values:?}");
    }

    let switched = messages
        .iter()
        .find(|message| message["id"] == 3)
        .expect("an answer to the switch");
    assert_eq!(offered(switched).0, "second", "{switched}");

    let turn = messages
        .iter()
        .find(|message| message["id"] == 4)
        .expect("an answer to the prompt");
    assert_eq!(turn["result"]["stopReason"], "end_turn", "{turn}");

    // The second provider was asked what it serves, then served the turn,
    // and only ever saw its own key.
    let second_seen = second.seen.lock().unwrap();
    assert!(second_seen[0].head.starts_with("get /v1/models?limit=1000 "));
    assert!(
        second_seen
            .iter()
            .any(|seen| seen.head.starts_with("post /v1/messages "))
    );
    for seen in second_seen.iter() {
        assert!(seen.head.contains("x-api-key: sk-second"), "{}", seen.head);
    }
    let first_seen = first.seen.lock().unwrap();
    for seen in first_seen.iter() {
        assert!(seen.head.starts_with("get /v1/models"), "{}", seen.head);
        assert!(seen.head.contains("x-api-key: sk-first"), "{}", seen.head);
    }
}

#[test]
fn switching_to_a_provider_with_no_model_chosen_leaves_the_session_where_it_was() {
    let first = Messages::start();
    let second = Messages::start();
    let provider = |server: &Messages, variable: &str| {
        json!({
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": variable},
        })
    };
    // `second` lists models, but none is saved for it and it names no
    // default.
    let profile = Profile::new(json!({
        "provider": "first",
        "models": {"first": "claude-loopback-9"},
        "session_titles": false,
        "context": false,
        "providers": {
            "first": provider(&first, "FIRST_KEY"),
            "second": provider(&second, "SECOND_KEY"),
        },
    }));

    let mut requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
               "params": {"cwd": profile.0, "mcpServers": []}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_config_option",
               "params": {"configId": "provider", "value": "second"}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "session/set_config_option",
               "params": {"configId": "provider", "value": "first"}}),
    ]
    .into_iter();
    let messages = profile.acp_with(&[("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")], |_| {
        requests.next()
    });

    let refused = messages
        .iter()
        .find(|message| message["id"] == 3)
        .expect("an answer to the switch");
    assert!(
        refused["error"]["message"].as_str().is_some_and(|message| {
            message.contains("second has no model chosen") && message.contains("trogonai-agent provider second <model>")
        }),
        "{refused}"
    );
    let still = messages
        .iter()
        .find(|message| message["id"] == 4)
        .expect("an answer to the second request");
    let options = still["result"]["configOptions"]
        .as_array()
        .unwrap_or_else(|| panic!("no config options in {still}"));
    let current = |id: &str| {
        options
            .iter()
            .find(|option| option["id"] == id)
            .unwrap_or_else(|| panic!("no {id} option in {still}"))["currentValue"]
            .clone()
    };
    assert_eq!(current("provider"), "first");
    assert_eq!(current("model"), "claude-loopback-9");
    // Nothing was sent to `second` on behalf of a turn.
    assert!(
        second
            .seen
            .lock()
            .unwrap()
            .iter()
            .all(|seen| !seen.head.starts_with("post ")),
    );
}

#[test]
fn switching_to_a_configured_provider_with_no_key_leaves_the_session_where_it_was() {
    let first = Messages::start();
    let profile = Profile::new(json!({
        "provider": "first",
        "models": {"first": "claude-loopback-9"},
        "session_titles": false,
        "context": false,
        "providers": {"first": {
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", first.origin),
            "auth": {"type": "x-api-key", "env": "FIRST_KEY"},
        }},
    }));

    // The built-in provider needs a key of its own, and none is given.
    let messages = profile.acp(
        ("FIRST_KEY", "sk-first"),
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                   "params": {"cwd": profile.0, "mcpServers": []}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_config_option",
                   "params": {"configId": "provider", "value": "anthropic"}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "session/set_config_option",
                   "params": {"configId": "provider", "value": "first"}}),
        ],
    );

    let refused = messages
        .iter()
        .find(|message| message["id"] == 3)
        .expect("an answer to the switch");
    assert_eq!(
        refused["error"]["message"],
        "Provider anthropic has no key. Set ANTHROPIC_API_KEY, or save a key with trogonai-agent setup anthropic."
    );
    let still = messages
        .iter()
        .find(|message| message["id"] == 4)
        .expect("an answer to the second request");
    let provider = still["result"]["configOptions"]
        .as_array()
        .unwrap_or_else(|| panic!("no config options in {still}"))
        .iter()
        .find(|option| option["id"] == "provider")
        .expect("a provider option");
    assert_eq!(provider["currentValue"], "first");
}

/// Two providers on loopback servers, the session starting on `first`.
fn two_provider_profile(first: &Messages, second: &Messages) -> Profile {
    let provider = |server: &Messages, variable: &str| {
        json!({
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": variable},
        })
    };
    // Each provider has a model of its own, so a session can be seen taking
    // the right one.
    Profile::new(json!({
        "provider": "first",
        "models": {"first": "claude-loopback-9", "second": "claude-saved-2"},
        "session_titles": false,
        "context": false,
        "providers": {
            "first": provider(first, "FIRST_KEY"),
            "second": provider(second, "SECOND_KEY"),
        },
    }))
}

/// The model the last turn `server` answered was sent for.
fn last_turn_model(server: &Messages) -> Value {
    server
        .seen
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|seen| seen.head.starts_with("post /v1/messages "))
        .map(|seen| seen.body["model"].clone())
        .expect("a turn reached the server")
}

/// Opens a session, moves it to `second`, and answers with its id.
fn session_switched_to_second(profile: &Profile) -> Value {
    let mut step = 0;
    let messages = profile.acp_with(&[("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")], |messages| {
        step += 1;
        match step {
            1 => Some(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {"protocolVersion": 1, "clientCapabilities": {}}})),
            2 => Some(json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                    "params": {"cwd": profile.0, "mcpServers": []}})),
            3 => Some(json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_config_option",
                    "params": {"configId": "provider", "value": "second"}})),
            4 => {
                let session = messages
                    .iter()
                    .find(|message| message["id"] == 2)
                    .expect("an answer to session/new")["result"]["sessionId"]
                    .clone();
                Some(json!({"jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                        "params": {"sessionId": session,
                            "prompt": [{"type": "text", "text": "hello"}]}}))
            }
            _ => None,
        }
    });
    let turn = messages
        .iter()
        .find(|message| message["id"] == 4)
        .expect("an answer to the prompt");
    assert_eq!(turn["result"]["stopReason"], "end_turn", "{turn}");
    messages
        .iter()
        .find(|message| message["id"] == 2)
        .expect("an answer to session/new")["result"]["sessionId"]
        .clone()
}

/// Loads `session` in a fresh process and answers with the provider it is on.
fn provider_after_loading(profile: &Profile, keys: &[(&str, &str)], session: &Value) -> Value {
    let mut step = 0;
    let messages = profile.acp_with(keys, |_| {
        step += 1;
        match step {
            1 => Some(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": 1, "clientCapabilities": {}}})),
            2 => Some(json!({"jsonrpc": "2.0", "id": 2, "method": "session/load",
                "params": {"sessionId": session, "cwd": profile.0, "mcpServers": []}})),
            3 => Some(json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
                "params": {"sessionId": session,
                    "prompt": [{"type": "text", "text": "again"}]}})),
            _ => None,
        }
    });
    let loaded = messages
        .iter()
        .find(|message| message["id"] == 2)
        .expect("an answer to session/load");
    let turn = messages
        .iter()
        .find(|message| message["id"] == 3)
        .expect("an answer to the prompt");
    assert_eq!(turn["result"]["stopReason"], "end_turn", "{turn}");
    loaded["result"]["configOptions"]
        .as_array()
        .unwrap_or_else(|| panic!("no config options in {loaded}"))
        .iter()
        .find(|option| option["id"] == "provider")
        .unwrap_or_else(|| panic!("no provider option in {loaded}"))["currentValue"]
        .clone()
}

fn turns(server: &Messages) -> usize {
    server
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| seen.head.starts_with("post /v1/messages "))
        .count()
}

#[test]
fn a_session_moved_to_another_provider_is_loaded_back_onto_it() {
    let first = Messages::start();
    let second = Messages::start();
    let profile = two_provider_profile(&first, &second);
    let session = session_switched_to_second(&profile);
    let before = turns(&second);

    // A fresh process starts on `first`, as the settings say.
    let provider = provider_after_loading(
        &profile,
        &[("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")],
        &session,
    );

    assert_eq!(provider, "second");
    assert!(turns(&second) > before, "the turn after loading ran on second");
    assert_eq!(last_turn_model(&second), "claude-saved-2");
    assert_eq!(turns(&first), 0);

    // Loading rewrote the session in the format resumed sessions keep. The
    // choice survives that too.
    let again = provider_after_loading(
        &profile,
        &[("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")],
        &session,
    );
    assert_eq!(again, "second");
    assert_eq!(turns(&first), 0);
}

#[test]
fn a_session_whose_saved_provider_has_no_key_loads_on_the_startup_provider() {
    let first = Messages::start();
    let second = Messages::start();
    let profile = two_provider_profile(&first, &second);
    let session = session_switched_to_second(&profile);
    let before = turns(&second);

    let provider = provider_after_loading(&profile, &[("FIRST_KEY", "sk-first")], &session);

    assert_eq!(provider, "first");
    assert_eq!(turns(&second), before);
    assert!(turns(&first) > 0);
    // The model the session records belongs to the provider it could not go
    // back to. It runs on the model the startup provider was chosen with.
    assert_eq!(last_turn_model(&first), "claude-loopback-9");
}

#[test]
fn a_provider_named_for_the_run_outranks_the_one_a_session_saved() {
    let first = Messages::start();
    let second = Messages::start();
    let profile = two_provider_profile(&first, &second);
    let session = session_switched_to_second(&profile);
    let before = turns(&second);

    let provider = provider_after_loading(
        &profile,
        &[
            ("FIRST_KEY", "sk-first"),
            ("SECOND_KEY", "sk-second"),
            ("TROGONAI_AGENT_PROVIDER", "first"),
        ],
        &session,
    );

    assert_eq!(provider, "first");
    assert_eq!(turns(&second), before);
    assert_eq!(last_turn_model(&first), "claude-loopback-9");
}

#[test]
fn ask_resumes_a_session_on_the_provider_it_was_moved_to() {
    let first = Messages::start();
    let second = Messages::start();
    let profile = two_provider_profile(&first, &second);
    let session = session_switched_to_second(&profile);
    let before = turns(&second);

    let output = profile.run_with(
        &[
            "ask",
            "--timeout",
            "8000",
            "--resume",
            session.as_str().expect("a session id"),
            "again",
        ],
        &[("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")],
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(turns(&second) > before, "the resumed turn ran on second");
    assert_eq!(turns(&first), 0);
}

/// Rewrites the profile so new runs start on `second`.
fn start_on_second(profile: &Profile) {
    let path = profile.0.join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["provider"] = json!("second");
    settings["models"] = json!({"second": "claude-loopback-9"});
    std::fs::write(&path, settings.to_string()).unwrap();
}

#[test]
fn a_session_keeps_the_provider_it_started_on_when_the_settings_change() {
    let first = Messages::start();
    let second = Messages::start();
    let profile = two_provider_profile(&first, &second);
    let keys = [("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")];

    // A session started on `first`, never switched.
    let mut step = 0;
    let messages = profile.acp_with(&keys, |_| {
        step += 1;
        match step {
            1 => Some(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": 1, "clientCapabilities": {}}})),
            2 => Some(json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                "params": {"cwd": profile.0, "mcpServers": []}})),
            _ => None,
        }
    });
    let session = messages
        .iter()
        .find(|message| message["id"] == 2)
        .expect("an answer to session/new")["result"]["sessionId"]
        .clone();

    start_on_second(&profile);
    let provider = provider_after_loading(&profile, &keys, &session);

    assert_eq!(provider, "first");
    assert!(turns(&first) > 0);
    assert_eq!(turns(&second), 0);
}

#[test]
fn ask_resumes_its_own_session_on_the_provider_it_started_on() {
    let first = Messages::start();
    let second = Messages::start();
    let profile = two_provider_profile(&first, &second);
    let keys = [("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")];

    let started = profile.run_with(&["ask", "--timeout", "8000", "hello"], &keys);
    assert!(started.status.success(), "{}", text(&started.stderr));
    let before = turns(&first);
    assert!(before > 0);

    start_on_second(&profile);
    let resumed = profile.run_with(&["ask", "--timeout", "8000", "--resume", "last", "again"], &keys);

    assert!(resumed.status.success(), "{}", text(&resumed.stderr));
    assert!(turns(&first) > before, "the resumed turn ran on first");
    assert_eq!(turns(&second), 0);
}

/// The requests `server` was sent for a turn, on either protocol.
fn posts(server: &Messages) -> Vec<Value> {
    server
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| seen.head.starts_with("post "))
        .map(|seen| seen.body.clone())
        .collect()
}

#[test]
fn a_refusal_ends_the_run_after_one_request() {
    let server = Messages::start();
    let profile = undescribed_profile(&server, "claude-loopback-9");

    let output = profile.run(
        &["ask", "--timeout", "8000", "REFUSE_THIS"],
        Some(("LOOPBACK_ANTHROPIC_KEY", KEY)),
    );

    // The provider's refusal is its answer. Asking again would only be
    // refused again.
    assert_eq!(posts(&server).len(), 1, "{}", text(&output.stderr));
    let said = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(said.contains("cyber"), "{said}");
}

#[test]
fn thinking_the_provider_rejects_is_dropped_and_the_turn_sent_once_more() {
    let server = Messages::start();
    let profile = undescribed_profile(&server, "claude-loopback-9");

    let output = profile.run(
        &["ask", "--timeout", "8000", "REJECT_SIGNATURE What does flag.txt say?"],
        Some(("LOOPBACK_ANTHROPIC_KEY", KEY)),
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("The flag is on."));
    let posts = posts(&server);
    let thinking_in = |body: &Value| {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .any(|block| block["type"] == "thinking")
    };
    // The tool call, the follow-up refused over its thinking, and that same
    // follow-up once more with no thinking in it. Not a fourth.
    assert_eq!(posts.len(), 3, "{posts:?}");
    assert!(!thinking_in(&posts[0]));
    assert!(thinking_in(&posts[1]));
    assert!(!thinking_in(&posts[2]));
}

#[test]
fn a_chat_completions_session_resumes_on_the_provider_it_was_saved_under() {
    let server = Messages::start();
    let profile = Profile::new(json!({
        "provider": "wire",
        "models": {"wire": "wire/model"},
        "session_titles": false,
        "context": false,
        "providers": {"wire": {
            "protocol": "openai-chat-completions",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "bearer", "env": "WIRE_KEY"},
            "tool_choice_mode": "send",
        }},
    }));
    let key = Some(("WIRE_KEY", "loopback-only"));

    let first = profile.run(&["ask", "--timeout", "8000", "hello"], key);
    assert!(first.status.success(), "{}", text(&first.stderr));
    let resumed = profile.run(&["ask", "--timeout", "8000", "--resume", "last", "again"], key);

    // The binding the session was saved under still names this provider, so
    // the session resumes and its earlier answer goes back with the new turn.
    assert!(resumed.status.success(), "{}", text(&resumed.stderr));
    let posts = posts(&server);
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert!(says(&posts[1], "CHAT_REPLY"), "{}", posts[1]);
    assert!(says(&posts[1], "again"), "{}", posts[1]);
    for seen in server.seen.lock().unwrap().iter() {
        assert!(seen.head.starts_with("post /v1/chat/completions "), "{}", seen.head);
    }
}

#[test]
fn an_acp_switch_takes_the_model_the_settings_save_for_that_provider() {
    let first = Messages::start();
    let second = Messages::start();
    let provider = |server: &Messages, variable: &str| {
        json!({
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": variable},
        })
    };
    let profile = Profile::new(json!({
        "provider": "first",
        "models": {"first": "claude-loopback-9", "second": "claude-saved-2"},
        "session_titles": false,
        "context": false,
        "providers": {
            "first": provider(&first, "FIRST_KEY"),
            "second": provider(&second, "SECOND_KEY"),
        },
    }));

    let mut step = 0;
    let messages = profile.acp_with(&[("FIRST_KEY", "sk-first"), ("SECOND_KEY", "sk-second")], |messages| {
        step += 1;
        let session = || {
            messages
                .iter()
                .find(|message| message["id"] == 2)
                .expect("an answer to session/new")["result"]["sessionId"]
                .clone()
        };
        match step {
            1 => Some(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {"protocolVersion": 1, "clientCapabilities": {}}})),
            2 => Some(json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                    "params": {"cwd": profile.0, "mcpServers": []}})),
            3 => Some(json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_config_option",
                    "params": {"configId": "provider", "value": "second"}})),
            4 => Some(json!({"jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                    "params": {"sessionId": session(),
                        "prompt": [{"type": "text", "text": "hello"}]}})),
            _ => None,
        }
    });

    let switched = messages
        .iter()
        .find(|message| message["id"] == 3)
        .expect("an answer to the switch");
    let model = switched["result"]["configOptions"]
        .as_array()
        .unwrap_or_else(|| panic!("no config options in {switched}"))
        .iter()
        .find(|option| option["id"] == "model")
        .expect("a model option");
    // Not the provider's own default, and not the first model it lists.
    assert_eq!(model["currentValue"], "claude-saved-2", "{model}");

    let turn = second
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|seen| seen.head.starts_with("post /v1/messages "))
        .map(|seen| seen.body.clone())
        .expect("the turn reached the second provider");
    assert_eq!(turn["model"], "claude-saved-2");
}

#[test]
fn ask_resumes_on_the_startup_providers_model_when_the_recorded_provider_has_no_key() {
    let first = Messages::start();
    let second = Messages::start();
    let profile = two_provider_profile(&first, &second);
    let session = session_switched_to_second(&profile);

    let output = profile.run_with(
        &[
            "ask",
            "--timeout",
            "8000",
            "--resume",
            session.as_str().expect("a session id"),
            "again",
        ],
        &[("FIRST_KEY", "sk-first")],
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(turns(&first) > 0, "the resumed turn ran on first");
    assert_eq!(last_turn_model(&first), "claude-loopback-9");
}

/// A profile on the loopback Anthropic route, with nothing but model turns
/// posted to it.
fn cached_profile(server: &Messages) -> Profile {
    Profile::new(json!({
        "provider": "claude",
        "models": {"claude": "claude-opus-5-5"},
        "session_titles": false,
        "providers": {"claude": {
            "protocol": "anthropic-messages",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "x-api-key", "env": "LOOPBACK_ANTHROPIC_KEY"},
            "model_metadata": {"claude-opus-5-5": {}},
        }},
    }))
}

fn initialize() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
           "params": {"protocolVersion": 1, "clientCapabilities": {}}})
}

fn prompt(id: u64, session: &str, text: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
           "params": {"sessionId": session, "prompt": [{"type": "text", "text": text}]}})
}

/// One ACP run: opens a new session, or loads `session` when it names one,
/// then sends `texts` as prompts and asserts each was answered. Leaves the
/// session's id in `session`.
fn acp_run(profile: &Profile, session: &mut String, texts: &[&str]) {
    acp_run_with_mcp(profile, session, &json!([]), texts);
}

/// Like [`acp_run`], handing the agent `mcp_servers` when it opens or loads
/// the session, as an ACP client does on every activation.
fn acp_run_with_mcp(profile: &Profile, session: &mut String, mcp_servers: &Value, texts: &[&str]) {
    let load = !session.is_empty();
    let mut step = 0;
    let messages = profile.acp_with(&[("LOOPBACK_ANTHROPIC_KEY", KEY)], |messages| {
        if let Some(id) = messages
            .iter()
            .find(|message| message["id"] == 2)
            .and_then(|opened| opened["result"]["sessionId"].as_str())
        {
            *session = id.to_owned();
        }
        step += 1;
        Some(match step {
            1 => initialize(),
            2 if load => json!({"jsonrpc": "2.0", "id": 2, "method": "session/load",
                                "params": {"sessionId": session, "cwd": profile.0, "mcpServers": mcp_servers}}),
            2 => json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                        "params": {"cwd": profile.0, "mcpServers": mcp_servers}}),
            n => prompt(n as u64, session, texts.get(n - 3)?),
        })
    });
    for id in 3..3 + texts.len() as u64 {
        let answer = messages.iter().find(|message| message["id"] == id).unwrap();
        assert!(answer.get("result").is_some(), "prompt {id}: {answer}");
    }
}

/// The blocks of `system`, without the breakpoint that marks the last one.
fn unmarked(system: &Value) -> Vec<Value> {
    without_breakpoints(system).as_array().unwrap().clone()
}

/// Every content block of a request's messages, with the role it was sent
/// under, in order. The API matches a cached prefix block by block.
fn blocks(request: &Value) -> Vec<(Value, Value)> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| {
            let content = match &message["content"] {
                Value::Array(blocks) => blocks.clone(),
                text => vec![json!({"type": "text", "text": text})],
            };
            content.into_iter().map(|block| (message["role"].clone(), block))
        })
        .collect()
}

/// Asserts `later` repeats every block of `earlier` and adds fewer than the
/// 20 positions the API looks back over for the entry `earlier` wrote. A run
/// of `tool_use` blocks counts once, and so does a run of `tool_result`.
fn assert_prefix_kept(earlier: &Value, later: &Value, label: &str) {
    let (earlier, later) = (blocks(earlier), blocks(later));
    let shared = earlier.iter().zip(&later).take_while(|(a, b)| a == b).count();
    assert_eq!(
        earlier.len(),
        shared,
        "{label} drops the cached prefix at block {shared}:\nbefore: {}\nafter: {}",
        earlier[shared].1,
        later.get(shared).map(|block| block.1.to_string()).unwrap_or_default()
    );
    let added = &later[shared..];
    let positions = added
        .iter()
        .enumerate()
        .filter(|(index, (_, block))| {
            let kind = &block["type"];
            *index == 0 || !(kind == "tool_use" || kind == "tool_result") || added[index - 1].1["type"] != *kind
        })
        .count();
    assert!(positions < 20, "{label} adds {positions} positions");
}

/// `value` without its `cache_control` markers, at any depth: moving a
/// breakpoint edits nothing the API checks.
fn without_breakpoints(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(name, _)| *name != "cache_control")
                .map(|(name, field)| (name.clone(), without_breakpoints(field)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_breakpoints).collect()),
        other => other.clone(),
    }
}

/// Asserts `later` resends everything `earlier` sent, unchanged, once both
/// are [`without_breakpoints`]: the same
/// system blocks, the same tools, and every earlier message byte for byte,
/// with new messages only after them. This is the rule a thinking block is
/// checked against on models that bind it to its prefix: a block stays
/// valid only while nothing sent before it changes. It is stricter than
/// [`assert_prefix_kept`], which lets a new block join an earlier message.
fn assert_appended(earlier: &Value, later: &Value, label: &str) {
    for field in ["system", "tools"] {
        assert_eq!(earlier[field], later[field], "{label} changed `{field}`");
    }
    let (sent, resent) = (
        earlier["messages"].as_array().unwrap(),
        later["messages"].as_array().unwrap(),
    );
    assert!(resent.len() >= sent.len(), "{label} dropped an already-sent message");
    assert_eq!(sent[..], resent[..sent.len()], "{label} edited an already-sent message");
}

#[test]
fn every_request_extends_the_cached_prefix_across_turns_compaction_and_a_restart() {
    let server = Messages::start();
    let profile = cached_profile(&server);
    let mut session = String::new();
    acp_run(
        &profile,
        &mut session,
        &[
            "What does flag.txt say?",
            "And what did you read it with?",
            "/compact",
            "Is it still on?",
        ],
    );
    let before_restart = posts(&server).len();
    acp_run(&profile, &mut session, &["After the restart, is it still on?"]);

    let requests = posts(&server);
    // Each tool turn takes two requests: the first, and the one after the
    // compaction, whose history no longer holds a tool result. The follow-up,
    // the compaction and the turn after the restart take one each.
    assert_eq!((6, 7), (before_restart, requests.len()));
    let system = unmarked(&requests[0]["system"]);
    for (index, request) in requests.iter().enumerate() {
        for field in ["tools", "model", "thinking", "cache_control"] {
            assert_eq!(requests[0][field], request[field], "request {index} changed `{field}`");
        }
        // A compaction summary joins the system blocks after the ones already
        // cached, so only the breakpoint moves.
        assert!(
            unmarked(&request["system"]).starts_with(&system),
            "request {index} changed an earlier system block"
        );
    }
    let compaction = 3;
    for (index, pair) in requests.windows(2).enumerate() {
        // The turn after a compaction starts the summary's own prefix.
        if index != compaction {
            assert_prefix_kept(&pair[0], &pair[1], &format!("request {}", index + 1));
        }
    }
}

#[test]
fn a_resumed_session_resends_its_cached_prefix_unchanged() {
    let server = Messages::start();
    let profile = cached_profile(&server);
    let mut session = String::new();
    acp_run(&profile, &mut session, &["What does flag.txt say?"]);
    acp_run(&profile, &mut session, &["After the restart, is it still on?"]);

    let requests = posts(&server);
    assert_eq!(3, requests.len(), "a tool turn, then one turn after the restart");
    assert_prefix_kept(&requests[1], &requests[2], "the resumed turn");
}

/// An ACP client that stops an idle agent and loads its session into a fresh
/// process hands over its MCP server again and repeats its own instructions
/// on the first prompt. The resumed turn must still extend the cached prefix:
/// same tools, same system blocks, every earlier message block unchanged.
#[test]
fn a_session_loaded_again_with_its_mcp_server_keeps_its_cached_prefix() {
    let server = Messages::start();
    let profile = cached_profile(&server);
    let fixture = fixture::path("mcp_wire_server.py");
    let wire = profile.0.join("mcp-wire.log");
    let mcp_servers = json!([{"name": "client-tools", "command": "/usr/bin/python3",
        "args": ["-I", "-S", fixture, "stdio", wire], "env": []}]);
    let wrapped = |request: &str| {
        format!(
            "<client_instructions>\nUse the client's tools only when asked.\n</client_instructions>\n\n<user_request>\n{request}\n</user_request>"
        )
    };
    let mut session = String::new();
    acp_run_with_mcp(
        &profile,
        &mut session,
        &mcp_servers,
        &[&wrapped("What does flag.txt say?")],
    );
    acp_run_with_mcp(
        &profile,
        &mut session,
        &mcp_servers,
        &[&wrapped("After the restart, is it still on?")],
    );

    let requests = posts(&server);
    assert_eq!(3, requests.len(), "a tool turn, then one turn after the restart");
    assert!(
        std::fs::read_to_string(&wire)
            .unwrap()
            .contains("\"method\": \"initialize\""),
        "the agent must start the client's MCP server"
    );
    let names: Vec<&str> = requests[2]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(
        names.contains(&"mcp_client-tools_echo_0") && !names.contains(&"capability_search"),
        "the client's MCP tools must be offered directly, with no search tool: {names:?}"
    );
    for field in ["tools", "system", "model", "thinking", "cache_control"] {
        assert_eq!(
            requests[1][field], requests[2][field],
            "the resumed turn changed `{field}`"
        );
    }
    assert_prefix_kept(&requests[1], &requests[2], "the resumed turn");
}

/// Two consecutive requests of one conversation, across tool rounds, plain
/// follow-ups and a restart: each resends what the one before it sent, byte
/// for byte, so the cache and every replayed thinking block stay valid.
#[test]
fn each_request_resends_everything_the_one_before_it_sent_unchanged() {
    let server = Messages::start();
    let profile = cached_profile(&server);
    let mut session = String::new();
    acp_run(
        &profile,
        &mut session,
        &[
            "What does flag.txt say?",
            "And what did you read it with?",
            "Thanks. Is it still on?",
        ],
    );
    acp_run(&profile, &mut session, &["After the restart, is it still on?"]);

    let requests = posts(&server);
    assert_eq!(
        5,
        requests.len(),
        "a tool turn, two follow-ups, one turn after the restart"
    );
    assert!(
        requests[1]["messages"].to_string().contains("loopback-signature"),
        "the tool round must send its thinking back"
    );
    let requests: Vec<Value> = requests.iter().map(without_breakpoints).collect();
    for (index, pair) in requests.windows(2).enumerate() {
        assert_appended(&pair[0], &pair[1], &format!("request {}", index + 1));
    }
}
