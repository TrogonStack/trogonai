//! The OpenAI Responses protocol for configured providers, driven through the
//! real binary against a loopback server.
#![allow(clippy::panic, clippy::unwrap_used)]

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
#[path = "support/cache_prefix.rs"]
mod cache_prefix;
#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const KEY: &str = "sk-proj-loopback-only";
const MODEL: &str = "gpt-loopback-6";

/// What the loopback server answers `GET /v1/models` with: the OpenAI
/// listing, ids only.
const MODEL_LIST: &str =
    r#"{"object":"list","data":[{"id":"gpt-loopback-6","object":"model"},{"id":"gpt-listed-only","object":"model"}]}"#;

/// One request as the server saw it.
struct Seen {
    head: String,
    body: Value,
}

/// A Responses endpoint that asks for one file read, then answers.
struct Responses {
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

fn reply_for(body: &Value) -> String {
    let answered = body["input"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| item["type"] == "function_call_output");
    let completed = |output_tokens: u64| {
        json!({"type": "response.completed",
               "response": {"id": "resp_loopback", "status": "completed",
                            "usage": {"input_tokens": 9, "output_tokens": output_tokens}}})
    };
    if answered {
        return sse(&[
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": {"id": "msg_loopback", "type": "message", "role": "assistant",
                            "content": []}}),
            json!({"type": "response.output_text.delta", "output_index": 0,
                   "content_index": 0, "item_id": "msg_loopback",
                   "delta": "The flag is on."}),
            completed(5),
        ]);
    }
    sse(&[
        json!({"type": "response.created",
               "response": {"id": "resp_loopback", "status": "in_progress"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"id": "rs_loopback", "type": "reasoning", "summary": []}}),
        json!({"type": "response.reasoning_summary_text.delta", "output_index": 0,
               "item_id": "rs_loopback", "summary_index": 0, "delta": "Read the file first."}),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"id": "rs_loopback", "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "Read the file first."}],
                        "encrypted_content": "loopback-encrypted"}}),
        json!({"type": "response.output_item.added", "output_index": 1,
               "item": {"id": "fc_loopback", "type": "function_call",
                        "call_id": "call_loopback", "name": "read_file", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 1,
               "item_id": "fc_loopback", "delta": "{\"path\":\"flag.txt\"}"}),
        json!({"type": "response.output_item.done", "output_index": 1,
               "item": {"id": "fc_loopback", "type": "function_call",
                        "call_id": "call_loopback", "name": "read_file",
                        "arguments": "{\"path\":\"flag.txt\"}", "status": "completed"}}),
        completed(12),
    ])
}

impl Responses {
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
                let (status, content_type, reply) = if head.starts_with("get /v1/models ") {
                    ("200 OK", "application/json", MODEL_LIST.to_owned())
                } else if head.starts_with("post /v1/responses ") {
                    ("200 OK", "text/event-stream", reply_for(&body))
                } else {
                    ("404 Not Found", "application/json", "{}".to_owned())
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

impl Drop for Responses {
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
            "trogonai-responses-wire-{}-{stamp}-{}",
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
    fn run(&self, args: &[&str], keys: &[(&str, &str)]) -> Output {
        Command::new(agent_binary::path())
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .envs(keys.iter().copied())
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .args(args)
            .output()
            .unwrap()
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

fn profile(server: &Responses, extra: Value) -> Profile {
    let mut provider = json!({
        "protocol": "openai-responses",
        "base_url": format!("{}/v1", server.origin),
        "auth": {"type": "bearer", "env": "LOOPBACK_OPENAI_KEY"},
        "model_metadata": {MODEL: {
            "context_window": 400_000,
            "max_output_tokens": 64_000,
            "supports_tool_use": true,
            "reasoning_efforts": ["low", "medium", "high"],
        }},
    });
    for (key, value) in extra.as_object().unwrap() {
        provider[key] = value.clone();
    }
    Profile::new(json!({
        "provider": "openai",
        "models": {"openai": MODEL},
        "session_titles": false,
        "context": false,
        "providers": {"openai": provider},
    }))
}

#[test]
fn a_responses_provider_runs_a_tool_turn_with_reasoning_and_sends_it_back() {
    let server = Responses::start();
    let profile = profile(&server, json!({}));

    let output = profile.run(
        &[
            "ask",
            "--timeout",
            "8000",
            "--effort",
            "high",
            "What does flag.txt say?",
        ],
        &[("LOOPBACK_OPENAI_KEY", KEY)],
    );

    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        text(&output.stdout),
        text(&output.stderr)
    );
    assert!(text(&output.stdout).contains("The flag is on."));

    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one request per model step");
    for request in seen.iter() {
        assert!(request.head.starts_with("post /v1/responses "), "{}", request.head);
        assert!(
            request
                .head
                .contains(&format!("authorization: bearer {}", KEY.to_ascii_lowercase()))
        );
        let body = &request.body;
        assert_eq!(body["model"], MODEL);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        // The chosen effort and the function tools travel together.
        assert_eq!(body["reasoning"], json!({"effort": "high", "summary": "auto"}));
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        let tools = body["tools"].as_array().unwrap();
        assert!(
            tools
                .iter()
                .any(|tool| tool["type"] == "function" && tool["name"] == "read_file"),
            "{tools:?}"
        );
        assert!(body.get("instructions").is_none(), "{body}");
        assert_eq!(body["input"][0]["role"], "developer");
        assert!(
            body["input"][0]["content"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
        );
    }

    let input = seen[1].body["input"].as_array().unwrap();
    let kinds: Vec<&str> = input
        .iter()
        .map(|item| item["type"].as_str().unwrap_or("message"))
        .collect();
    let reasoning = kinds.iter().position(|kind| *kind == "reasoning").unwrap();
    assert_eq!(
        &kinds[reasoning..],
        ["reasoning", "function_call", "function_call_output"],
        "{input:?}"
    );
    assert_eq!(input[reasoning]["encrypted_content"], "loopback-encrypted");
    assert_eq!(input[reasoning + 1]["call_id"], "call_loopback");
    let output = &input[reasoning + 2];
    assert_eq!(output["call_id"], "call_loopback");
    assert!(
        output["output"].as_str().unwrap().contains("enabled = true"),
        "{output}"
    );
}

#[test]
fn a_turn_with_no_effort_chosen_asks_for_no_reasoning() {
    let server = Responses::start();
    // Without declared efforts the model offers none, so none is chosen.
    let profile = profile(&server, json!({"model_metadata": {MODEL: {"supports_tool_use": true}}}));

    let output = profile.run(
        &["ask", "--timeout", "8000", "What does flag.txt say?"],
        &[("LOOPBACK_OPENAI_KEY", KEY)],
    );

    assert!(output.status.success(), "{}", text(&output.stderr));
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for request in seen.iter() {
        assert!(request.body.get("reasoning").is_none(), "{}", request.body);
        assert!(request.body.get("include").is_none(), "{}", request.body);
        assert!(request.body["tools"].is_array());
    }
}

#[test]
fn models_asks_a_listing_responses_provider_and_keeps_what_the_settings_declare() {
    let server = Responses::start();
    let profile = profile(
        &server,
        json!({"list_models": true, "model_metadata": {"gpt-declared-1": {}}}),
    );

    let listed = profile.run(&["models"], &[("LOOPBACK_OPENAI_KEY", KEY)]);

    assert!(listed.status.success(), "{}", text(&listed.stderr));
    let out = text(&listed.stdout);
    assert!(out.contains("gpt-listed-only"), "{out}");
    assert!(out.contains("gpt-declared-1"), "{out}");
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].head.starts_with("get /v1/models "), "{}", seen[0].head);
}

#[test]
fn a_responses_provider_without_list_models_asks_nobody_for_its_models() {
    let server = Responses::start();
    let profile = profile(&server, json!({}));

    let listed = profile.run(&["models"], &[("LOOPBACK_OPENAI_KEY", KEY)]);

    assert!(listed.status.success(), "{}", text(&listed.stderr));
    assert!(text(&listed.stdout).contains(MODEL));
    assert!(server.seen.lock().unwrap().is_empty());
}

#[test]
fn each_resumed_ask_repeats_the_requests_before_it() {
    let server = Responses::start();
    let profile = profile(&server, json!({}));
    let key = [("LOOPBACK_OPENAI_KEY", KEY)];
    for (index, question) in ["What does flag.txt say?", "Is it still on?", "And now?"]
        .into_iter()
        .enumerate()
    {
        let mut args = vec!["ask", "--timeout", "8000", "--effort", "high"];
        if index > 0 {
            args.extend(["--resume", "last"]);
        }
        args.push(question);
        let output = profile.run(&args, &key);
        assert!(output.status.success(), "turn {index}: {}", text(&output.stderr));
    }

    let requests: Vec<Value> = server
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.head.starts_with("post /v1/responses "))
        .map(|request| request.body.clone())
        .collect();
    assert_eq!(4, requests.len(), "a tool turn, then two resumed turns");
    for (index, pair) in requests.windows(2).enumerate() {
        cache_prefix::assert_prefix_kept(
            &pair[0],
            &pair[1],
            "input",
            &["tools", "model", "reasoning", "include", "instructions"],
            &format!("request {}", index + 1),
        );
    }
}
