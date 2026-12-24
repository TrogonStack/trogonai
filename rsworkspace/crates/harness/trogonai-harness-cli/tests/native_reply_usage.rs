//! Completed reply receipts survive interruption of the real native ACP process.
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
        let mut child = Command::new(
            std::env::var_os("TROGONAI_AGENT_REPLY_USAGE_BINARY").unwrap_or_else(|| agent_binary::path().into()),
        )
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
fn completed_reply_usage_survives_a_killed_process_before_the_turn_finishes() {
    let provider = Provider::with_titles_apart(vec![
        Reply::ToolWithUsage {
            id: "usage-read",
            name: "read_file",
            arguments: json!({"path":"fixture.txt"}),
            usage: json!({"prompt_tokens":9,"completion_tokens":0,"prompt_tokens_details":{"cached_tokens":0},"completion_tokens_details":{"reasoning_tokens":0}}),
        },
        Reply::PendingStream("waiting for another reply"),
    ]);
    let profile = Profile::new("reply-usage-killed", Some(provider.url()), false);
    let workspace = profile.workspace();
    std::fs::write(workspace.join("fixture.txt"), "readable fixture").unwrap();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.next_id += 1;
    client.send(&json!({"jsonrpc":"2.0","id":client.next_id,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"Read fixture.txt then answer."}]}}));
    let deadline = Instant::now() + FRAME_WAIT;
    loop {
        let count = provider
            .requests()
            .iter()
            .filter(|request| request["tools"].is_array())
            .count();
        if count >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the next provider request must prove the preceding completed reply crossed the durability boundary"
        );
        if let Ok(frame) = client.frames.recv_timeout(Duration::from_millis(10))
            && frame.get("id").is_some()
            && frame["method"] == "session/request_permission"
        {
            let option = frame["params"]["options"]
                .as_array()
                .unwrap()
                .iter()
                .find(|option| option["kind"] == "allow_once")
                .unwrap()["optionId"]
                .clone();
            client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}));
        }
    }
    client.child.kill().unwrap();
    client.child.wait().unwrap();
    drop(client);
    let path = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&session)
        .join("events.jsonl");
    let before = std::fs::read_to_string(&path).unwrap();
    let receipts = receipts_from_text(&before);
    assert_eq!(receipts.len(), 1, "{before}");
    let usage = receipts[0].usage;
    assert_eq!(usage.input_tokens, Some(9));
    assert_eq!(usage.output_tokens, Some(0));
    assert_eq!(usage.cache_read_tokens, Some(0));
    assert_eq!(usage.cache_write_tokens, None);
    assert_eq!(usage.reasoning_tokens, Some(0));
    let mut resumed = AcpClient::spawn(&profile, &workspace);
    let loaded = resumed.call(
        "session/load",
        json!({"sessionId":session,"cwd":workspace,"mcpServers":[]}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    drop(resumed);
    let after = std::fs::read_to_string(path).unwrap();
    let restored = receipts_from_text(&after);
    assert_eq!(restored, receipts);
}

#[test]
fn an_empty_completed_reply_keeps_its_reported_usage() {
    let provider = Provider::with_titles_apart(vec![Reply::RichUsageText {
        text: "",
        usage: json!({"prompt_tokens":9,"completion_tokens":0,"prompt_tokens_details":{"cached_tokens":0}}),
    }]);
    let profile = Profile::new("reply-usage-unusable", Some(provider.url()), false);
    let workspace = profile.workspace();
    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    let response = client.call(
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":"Answer now."}]}),
    );
    assert!(
        response.get("error").is_some() || response.get("result").is_some(),
        "{response}"
    );
    drop(client);
    let text = std::fs::read_to_string(
        profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(session)
            .join("events.jsonl"),
    )
    .unwrap();
    let receipts = receipts_from_text(&text);
    assert_eq!(receipts.len(), 1, "a provider completed this empty reply: {text}");
    assert_eq!(receipts[0].usage.cache_read_tokens, Some(0));
    assert_eq!(receipts[0].usage.input_tokens, Some(9));
}

fn receipts_from_text(text: &str) -> Vec<trogonai_harness_session::reply_usage::ReplyUsage> {
    text.split_inclusive('\n')
        .filter_map(|line| {
            if let Ok(frame) = trogonai_harness_session::event_log::decode_frame(line) {
                match frame.event {
                    trogonai_harness_session::event_log::Event::ReplyUsageRecorded(reply) => Some(reply),
                    _ => None,
                }
            } else {
                match trogonai_harness_session::conversation_event::decode_conversation_envelope(line)
                    .unwrap()
                    .event
                {
                    trogonai_harness_session::conversation_event::ConversationEvent::ReplyUsage(reply) => Some(reply),
                    _ => None,
                }
            }
        })
        .collect()
}
