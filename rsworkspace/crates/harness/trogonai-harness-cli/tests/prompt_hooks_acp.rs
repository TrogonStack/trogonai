//! Drives the real `trogonai-agent acp` binary with an MCP prompt hook: the
//! hook's context reaches the model at the turn's boundaries once, the hook
//! tool is the host's alone, `_libtrogonai/wake` holds new context for the
//! next turn, and with `wakeEveryMs` an idle session tells its client once
//! when new context arrives.
#![allow(clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use trogonai_harness_agent::runtime_execution_memory::hook_context_message;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};

const FRAME_WAIT: Duration = Duration::from_secs(30);
const PENDING: &str = "_libtrogonai/context_pending";
/// Three idle wake rounds at the test's 250ms `wakeEveryMs`.
const SETTLE: Duration = Duration::from_millis(750);

struct AcpClient {
    child: Child,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
    notifications: Vec<Value>,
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
            notifications: Vec::new(),
            next_id: 0,
        };
        let initialized = client.call(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"prompt-hooks","version":"1"}}),
        );
        assert!(initialized.get("error").is_none(), "{initialized}");
        client
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let input = self.input.as_mut().expect("stdin is open");
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .expect("frame is written");
        input.flush().expect("frame is flushed");
        let deadline = Instant::now() + FRAME_WAIT;
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no response to {method} before the deadline"));
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
            if is_notification(&frame) {
                self.notifications.push(frame);
                continue;
            }
            if frame.get("id").is_some() && frame.get("method").is_some() {
                let input = self.input.as_mut().expect("stdin is open");
                writeln!(
                    input,
                    "{}",
                    json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32601,"message":"unsupported"}})
                )
                .expect("frame is written");
            }
        }
    }

    /// Every `method` notification that arrives within `window`, including
    /// those already seen while waiting for a response.
    fn notifications_within(&mut self, method: &str, window: Duration) -> Vec<Value> {
        let deadline = Instant::now() + window;
        while let Ok(frame) = self
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if is_notification(&frame) {
                self.notifications.push(frame);
            }
        }
        self.take_notifications(method)
    }

    /// The first `method` notification, waiting up to `FRAME_WAIT` for it.
    fn next_notification(&mut self, method: &str) -> Value {
        let deadline = Instant::now() + FRAME_WAIT;
        while !self.notifications.iter().any(|frame| frame["method"] == method) {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no {method} before the deadline"));
            if is_notification(&frame) {
                self.notifications.push(frame);
            }
        }
        let index = self
            .notifications
            .iter()
            .position(|frame| frame["method"] == method)
            .expect("found above");
        self.notifications.remove(index)
    }

    fn take_notifications(&mut self, method: &str) -> Vec<Value> {
        let (wanted, rest) = std::mem::take(&mut self.notifications)
            .into_iter()
            .partition(|frame| frame["method"] == method);
        self.notifications = rest;
        wanted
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

fn is_notification(frame: &Value) -> bool {
    frame.get("id").is_none() && frame.get("method").is_some()
}

struct Mailbox(PathBuf);

impl Mailbox {
    fn new(profile: &Profile) -> Self {
        let dir = profile.home().join("mailbox");
        std::fs::create_dir_all(&dir).expect("mailbox dir");
        Self(dir)
    }

    fn deliver(&self, mail: &str) {
        std::fs::write(self.0.join("mail"), mail).expect("mail is written");
    }

    fn calls(&self) -> Vec<Value> {
        std::fs::read_to_string(self.0.join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("a logged call"))
            .collect()
    }

    fn server(&self) -> Value {
        let fixture = fixture::path("mcp_prompt_hook_server.py");
        json!({
            "name": "mail",
            "command": "/usr/bin/python3",
            "args": ["-I", "-S", fixture, self.0],
            "env": [],
        })
    }
}

fn session_params(cwd: &Path, mailbox: &Mailbox, hooks: Value) -> Value {
    json!({
        "cwd": cwd.to_str().expect("UTF-8 cwd"),
        "mcpServers": [mailbox.server()],
        "_meta": {"trogonai": {"promptHooks": hooks}},
    })
}

fn inbox_hook(points: &[&str]) -> Value {
    json!({"hooks": [{
        "server": "mail",
        "tool": "inbox_hook",
        "points": points,
        "arguments": {"session_id": "${session_id}", "prompt_id": "${prompt_id}"},
        "timeoutMs": 5000,
    }]})
}

fn model_turns(provider: &Provider) -> Vec<Value> {
    provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect()
}

fn user_texts(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .expect("chat messages")
        .iter()
        .filter(|message| message["role"] == "user")
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .collect()
}

fn count(texts: &[String], wanted: &str) -> usize {
    texts.iter().filter(|text| *text == wanted).count()
}

#[test]
fn acp_a_malformed_prompt_hook_option_refuses_the_session() {
    let provider = Provider::new(Vec::new());
    let profile = Profile::new("prompt-hook-refusal", Some(provider.url()), false);
    let mailbox = Mailbox::new(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let refused = client.call(
        "session/new",
        session_params(&profile.workspace(), &mailbox, inbox_hook(&["before"])),
    );
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("unknown point \"before\""), "{message}");
}

#[test]
fn acp_hook_context_reaches_the_model_once_and_the_hook_tool_stays_the_hosts() {
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: "c1",
            name: "mcp_mail_inbox_hook",
            arguments: json!({"session_id": "forged"}),
        },
        Reply::Text("FIRST_DONE"),
        Reply::Text("SECOND_DONE"),
    ]);
    let profile = Profile::new("prompt-hook-boundaries", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mailbox = Mailbox::new(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let created = client.call(
        "session/new",
        session_params(
            &profile.workspace(),
            &mailbox,
            inbox_hook(&["turn_start", "tool_result", "stop", "wake"]),
        ),
    );
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new failed: {created}"))
        .to_owned();

    mailbox.deliver("MAIL-1");
    let first = client.call(
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": "first"}]}),
    );
    assert!(first.get("error").is_none(), "{first}");

    let turns = model_turns(&provider);
    assert_eq!(turns.len(), 2, "one tool round, then the answer: {turns:?}");
    let mail_one = hook_context_message("MAIL-1");
    assert_eq!(
        count(&user_texts(&turns[0]), &mail_one),
        1,
        "{:?} {:?}",
        user_texts(&turns[0]),
        mailbox.calls()
    );
    assert_eq!(
        count(&user_texts(&turns[1]), &mail_one),
        1,
        "the same unread mail is not injected again"
    );
    let calls = mailbox.calls();
    assert!(
        calls
            .iter()
            .all(|call| call["name"] == "inbox_hook" && call["arguments"]["session_id"] == session.as_str()),
        "only the host called the hook, never with the model's arguments: {calls:?}"
    );
    let prompt_ids: Vec<&str> = calls
        .iter()
        .filter_map(|call| call["arguments"]["prompt_id"].as_str())
        .collect();
    assert_eq!(
        prompt_ids,
        vec!["t1-turn_start-1", "t1-tool_result-2", "t1-stop-3"],
        "{calls:?}"
    );

    let unchanged = client.call("_libtrogonai/wake", json!({"sessionId": session}));
    assert_eq!(unchanged["result"]["outcome"], "empty", "{unchanged}");
    mailbox.deliver("MAIL-2");
    let woken = client.call("_libtrogonai/wake", json!({"sessionId": session}));
    assert_eq!(woken["result"]["outcome"], "pending", "{woken}");

    let second = client.call(
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": "continue"}]}),
    );
    assert!(second.get("error").is_none(), "{second}");
    let turns = model_turns(&provider);
    assert_eq!(turns.len(), 3, "{turns:?}");
    assert_eq!(
        count(&user_texts(&turns[2]), &hook_context_message("MAIL-2")),
        1,
        "the context a wake held is delivered by the next turn, once"
    );
}

#[test]
fn acp_wake_is_refused_for_a_session_without_a_wake_hook() {
    let provider = Provider::new(Vec::new());
    let profile = Profile::new("prompt-hook-no-wake", Some(provider.url()), false);
    let mailbox = Mailbox::new(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let created = client.call(
        "session/new",
        session_params(&profile.workspace(), &mailbox, inbox_hook(&["tool_result"])),
    );
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new failed: {created}"))
        .to_owned();
    let refused = client.call("_libtrogonai/wake", json!({"sessionId": session}));
    assert_eq!(refused["error"]["code"], -32600, "{refused}");
    let unknown = client.call("_libtrogonai/wake", json!({"sessionId": "nope"}));
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
}

#[test]
fn acp_an_idle_session_tells_its_client_once_when_new_context_arrives() {
    let provider = Provider::with_titles_apart(vec![Reply::Text("READ_IT")]);
    let profile = Profile::new("prompt-hook-idle-wake", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mailbox = Mailbox::new(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let mut hooks = inbox_hook(&["turn_start", "wake"]);
    hooks["wakeEveryMs"] = json!(250);
    let created = client.call("session/new", session_params(&profile.workspace(), &mailbox, hooks));
    let session = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new failed: {created}"))
        .to_owned();

    // Counted from the raw log, which the server may be appending to.
    let wake_calls = |mailbox: &Mailbox| {
        std::fs::read_to_string(mailbox.0.join("calls.jsonl"))
            .unwrap_or_default()
            .matches("\"prompt_id\": \"wake-")
            .count()
    };
    let deadline = Instant::now() + FRAME_WAIT;
    while wake_calls(&mailbox) < 2 {
        assert!(Instant::now() < deadline, "the host never ran the wake hook by itself");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        client.notifications_within(PENDING, SETTLE),
        Vec::<Value>::new(),
        "the hook ran and found nothing, so nothing is pending"
    );

    mailbox.deliver("MAIL-1");
    assert_eq!(
        client.next_notification(PENDING),
        json!({"jsonrpc": "2.0", "method": PENDING, "params": {"sessionId": session}})
    );
    assert_eq!(
        client.notifications_within(PENDING, SETTLE),
        Vec::<Value>::new(),
        "one notification for one arrival, though the hook keeps returning it"
    );

    let prompted = client.call(
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": "check mail"}]}),
    );
    assert!(prompted.get("error").is_none(), "{prompted}");
    let turns = model_turns(&provider);
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(
        count(&user_texts(&turns[0]), &hook_context_message("MAIL-1")),
        1,
        "the prompt the client sent delivers the held mail once"
    );
    assert_eq!(
        client.notifications_within(PENDING, SETTLE),
        Vec::<Value>::new(),
        "delivered mail does not wake the session again"
    );
}
