//! Drives the real `trogonai-agent acp` binary: a correction steered into a running turn
//! is replayed to the model in every later request in the envelope it first
//! arrived in.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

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
        let mut child = Command::new(env!("CARGO_BIN_EXE_trogonai-agent"))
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
                self.allow_once(&frame);
            } else if frame.get("id").is_some() && frame.get("method").is_some() {
                self.send(&json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32601,"message":"unsupported"}}));
            }
        }
    }

    fn allow_once(&mut self, frame: &Value) {
        let option = frame["params"]["options"]
            .as_array()
            .and_then(|options| options.iter().find(|option| option["kind"] == "allow_once"))
            .and_then(|option| option["optionId"].as_str())
            .expect("an allow_once option is offered")
            .to_owned();
        self.send(
            &json!({"jsonrpc":"2.0","id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}),
        );
    }

    /// Allows whatever the running turn asks until `path` exists.
    fn allow_until_written(&mut self, path: &Path) {
        let deadline = Instant::now() + FRAME_WAIT;
        while !path.exists() {
            assert!(Instant::now() < deadline, "the tool never started");
            let Ok(frame) = self.frames.recv_timeout(Duration::from_millis(50)) else {
                continue;
            };
            if frame["method"] == "session/request_permission" {
                self.allow_once(&frame);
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

    fn begin_prompt(&mut self, session: &str, text: &str) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":text}]}}));
        id
    }

    fn finish_prompt(&mut self, id: u64) -> Value {
        let deadline = Instant::now() + FRAME_WAIT;
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("the prompt finishes before the deadline");
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
        }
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

#[test]
fn acp_a_later_turn_replays_an_earlier_steer_in_the_envelope_it_first_arrived_in() {
    let provider = Provider::with_titles_apart(vec![
        Reply::HeldText("FIRST_REPLY"),
        Reply::Text("SECOND_REPLY"),
        Reply::Text("THIRD_REPLY"),
    ]);
    let profile = Profile::new("steer-replay", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let session = client.new_session(&profile.workspace());

    let first = client.begin_prompt(&session, "first request");
    let deadline = Instant::now() + FRAME_WAIT;
    while model_turns(&provider).is_empty() {
        assert!(Instant::now() < deadline, "the first model request never arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
    let steered = client.call(
        "_libtrogonai/steer",
        json!({"sessionId": session, "operationId": "r-turn", "messageId": "steer-1", "prompt": "use tabs"}),
    );
    assert!(steered.get("error").is_none(), "{steered}");
    provider.finish_held_request(provider.request_count());
    client.finish_prompt(first);
    client.prompt(&session, "third request");

    let enveloped = trogonai_harness_agent::runtime_execution_memory::steering_message("use tabs");
    let turns = model_turns(&provider);
    assert_eq!(turns.len(), 3, "{turns:?}");
    let live = user_texts(&turns[1]);
    assert!(live.contains(&enveloped), "{live:?}");
    let replayed = user_texts(&turns[2]);
    assert_eq!(
        replayed
            .iter()
            .filter(|text| text.contains("use tabs"))
            .collect::<Vec<_>>(),
        vec![&enveloped],
        "{replayed:?}"
    );
}

/// Runs a turn up to a shell call, steers it there, ends the agent with
/// `end`, and returns the user messages a fresh agent's next prompt sends.
fn user_texts_after_ending_a_steered_tool(label: &str, end: fn(&mut AcpClient)) -> Vec<String> {
    let provider = Provider::with_titles_apart(vec![
        // `Reply::Shell` yields after a second, which two saved steers can
        // outlast on a slow disk: the turn would reach the model before `end`.
        Reply::Tool {
            id: "call_held",
            name: "shell",
            arguments: json!({
                "action": "run", "command": "echo started > started.log; sleep 30",
                "profile": "clean", "yield_time_ms": 30_000,
            }),
        },
        Reply::Text("SECOND_REPLY"),
    ]);
    let profile = Profile::new(label, Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let session = client.new_session(&profile.workspace());
    client.begin_prompt(&session, "first request");
    client.allow_until_written(&profile.workspace().join("started.log"));
    for (id, text) in [("steer-1", "use tabs"), ("steer-2", "and no semicolons")] {
        let steered = client.call(
            "_libtrogonai/steer",
            json!({"sessionId": session, "operationId": "r-turn", "messageId": id, "prompt": text}),
        );
        assert_eq!(steered["result"]["delivery"], "queued", "{steered}");
    }
    end(&mut client);
    drop(client);

    let mut restarted = AcpClient::spawn(&profile, &profile.workspace());
    let loaded = restarted.call(
        "session/load",
        json!({"sessionId": session, "cwd": profile.workspace(), "mcpServers": []}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    restarted.prompt(&session, "second request");
    user_texts(
        model_turns(&provider)
            .last()
            .expect("the second request reached the model"),
    )
}

fn assert_each_steer_is_shown_once_in_order(texts: &[String]) {
    let at = |text: &str| {
        let found: Vec<_> = (0..texts.len()).filter(|index| texts[*index].contains(text)).collect();
        assert_eq!(found.len(), 1, "{text}: {texts:#?}");
        found[0]
    };
    assert!(at("first request") < at("use tabs"), "{texts:#?}");
    assert!(at("use tabs") < at("and no semicolons"), "{texts:#?}");
    assert!(at("and no semicolons") < at("second request"), "{texts:#?}");
}

#[test]
fn acp_a_steer_answered_queued_while_a_tool_runs_survives_a_kill() {
    let texts = user_texts_after_ending_a_steered_tool("steer-kill", |client| {
        client.child.kill().expect("the agent is killed");
    });
    assert_each_steer_is_shown_once_in_order(&texts);
}

#[test]
fn acp_a_steer_answered_queued_while_a_tool_runs_survives_the_client_disconnecting() {
    let texts = user_texts_after_ending_a_steered_tool("steer-eof", |client| {
        client.input = None;
    });
    assert_each_steer_is_shown_once_in_order(&texts);
}
