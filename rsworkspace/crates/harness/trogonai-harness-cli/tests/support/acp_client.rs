//! Drives the real `trogonai-agent acp` binary over its standard streams.
//!
//! Included by `#[path]` into more than one test binary, each of which only
//! uses the part of the client its own scenarios need.
#![allow(dead_code)]
#![allow(clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::terminal_acceptance_tests::{Profile, Provider};

#[path = "agent_binary.rs"]
pub(super) mod agent_binary;

pub const FRAME_WAIT: Duration = Duration::from_secs(30);

pub struct AcpClient {
    pub child: Child,
    pub input: Option<ChildStdin>,
    pub frames: mpsc::Receiver<Value>,
    next_id: u64,
}

impl AcpClient {
    pub fn spawn(profile: &Profile, cwd: &Path) -> Self {
        Self::spawn_version(profile, cwd, 1)
    }

    /// The binary, with nothing of the real environment but the search path.
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    pub fn command(profile: &Profile, cwd: &Path) -> Command {
        let mut command = Command::new(agent_binary::path());
        command
            .env_clear()
            .env("HOME", profile.home())
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .current_dir(cwd);
        command
    }

    pub fn spawn_version(profile: &Profile, cwd: &Path, version: u16) -> Self {
        Self::spawn_with(profile, cwd, version, |_| {})
    }

    /// The binary, with `configure` adding to its command before it starts.
    pub fn spawn_with(profile: &Profile, cwd: &Path, version: u16, configure: impl FnOnce(&mut Command)) -> Self {
        let mut command = Self::command(profile, cwd);
        configure(&mut command);
        command.args(["acp", "--model", "pty/model"]);
        let mut client = Self::start(command);
        let initialized = client.call(
            "initialize",
            match version {
                1 => {
                    json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"context-assembly","version":"1"}})
                }
                _ => json!({"protocolVersion":version,"capabilities":{},"info":{"name":"context-assembly","version":"1"}}),
            },
        );
        assert!(initialized.get("error").is_none(), "{initialized}");
        client
    }

    pub fn start(mut command: Command) -> Self {
        let mut child = command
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
        Self {
            child,
            input,
            frames,
            next_id: 0,
        }
    }

    pub fn send(&mut self, frame: &Value) {
        let input = self.input.as_mut().expect("stdin is open");
        writeln!(input, "{frame}").expect("frame is written");
        input.flush().expect("frame is flushed");
    }

    pub fn call(&mut self, method: &str, params: Value) -> Value {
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

    pub fn allow_once(&mut self, frame: &Value) {
        self.answer_permission(frame, "allow_once");
    }

    /// Answers a `session/request_permission` frame with its option of `kind`.
    pub fn answer_permission(&mut self, frame: &Value, kind: &str) {
        let option = frame["params"]["options"]
            .as_array()
            .and_then(|options| options.iter().find(|option| option["kind"] == kind))
            .and_then(|option| option["optionId"].as_str())
            .unwrap_or_else(|| panic!("a {kind} option is offered"))
            .to_owned();
        self.send(
            &json!({"jsonrpc":"2.0","id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}),
        );
    }

    /// Allows whatever the running turn asks until `path` exists.
    pub fn allow_until_written(&mut self, path: &Path) {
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

    /// Reads until a version 2 turn reports it ended.
    pub fn wait_until_idle(&mut self) {
        let deadline = Instant::now() + FRAME_WAIT;
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("the turn ends before the deadline");
            if frame["method"] == "session/request_permission" {
                self.allow_once(&frame);
            }
            let update = &frame["params"]["update"];
            if update["sessionUpdate"] == "state_update" && update["state"] == "idle" {
                return;
            }
        }
    }

    pub fn new_session(&mut self, cwd: &Path) -> String {
        let response = self.call(
            "session/new",
            json!({"cwd": cwd.to_str().expect("UTF-8 cwd"), "mcpServers": []}),
        );
        response["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new failed: {response}"))
            .to_owned()
    }

    pub fn begin_prompt(&mut self, session: &str, text: &str) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":text}]}}));
        id
    }

    pub fn finish_prompt(&mut self, id: u64) -> Value {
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

    /// Loads `session` into `cwd` and asserts the agent accepted it.
    pub fn load_session(&mut self, session: &str, cwd: &Path) {
        let loaded = self.call(
            "session/load",
            json!({"sessionId": session, "cwd": cwd, "mcpServers": []}),
        );
        assert!(loaded.get("error").is_none(), "{loaded}");
    }

    /// Stops the agent the way a lost host does, with no chance to write
    /// anything more.
    pub fn kill(mut self) {
        self.child.kill().expect("the agent is killed");
        self.child.wait().expect("the agent exits");
    }

    pub fn prompt(&mut self, session: &str, text: &str) -> Value {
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

pub fn model_turns(provider: &Provider) -> Vec<Value> {
    provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect()
}

/// What `request` tells the model the call `id` returned, once per answer.
pub fn tool_answers(request: &Value, id: &str) -> Vec<String> {
    request["messages"]
        .as_array()
        .expect("chat messages")
        .iter()
        .filter(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .map(|message| message["content"].to_string())
        .collect()
}

pub fn user_texts(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .expect("chat messages")
        .iter()
        .filter(|message| message["role"] == "user")
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .collect()
}
