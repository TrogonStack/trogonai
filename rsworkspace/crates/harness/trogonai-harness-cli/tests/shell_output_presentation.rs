//! Drives the real `trogonai-agent acp` binary through a shell call and checks what the
//! client is shown for the finished call, live and replayed by `session/load`.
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

use terminal_acceptance_tests::{Profile, Provider, Reply, StoredRead};

const DEADLINE: Duration = Duration::from_secs(40);
const CUT_MARKER: &str = "... output truncated ...";

fn profile_with(label: &str, provider: &Provider) -> Profile {
    let profile = Profile::new(label, Some(provider.url()), false);
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["providers"]["pty"]["model_metadata"] =
        json!({"pty/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}});
    std::fs::write(path, settings.to_string()).unwrap();
    profile
}

/// Lets an `ask` run use every tool without stopping to ask.
fn allow_every_call(profile: &Profile) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission"] = json!({"*": "allow"});
    std::fs::write(path, settings.to_string()).unwrap();
}

fn base_command(profile: &Profile, args: &[&str]) -> Command {
    let mut command = Command::new(agent_binary::path());
    command
        .args(args)
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace());
    command
}

#[derive(Clone, Copy)]
enum Answer {
    AllowOnce,
}

struct AcpClient {
    child: Child,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
    next_id: u64,
    seen: Vec<Value>,
}

impl AcpClient {
    fn spawn(profile: &Profile) -> Self {
        let mut child = base_command(profile, &["acp", "--model", "pty/model"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the actual trogonai binary starts");
        let input = child.stdin.take();
        let output = child.stdout.take().expect("piped stdout");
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
        let mut client = Self {
            child,
            input,
            frames,
            next_id: 0,
            seen: Vec::new(),
        };
        let initialized = client.call(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"policy","version":"1"}}),
            &mut |_, _| {},
        );
        assert!(initialized.get("error").is_none(), "{initialized}");
        client
    }

    fn send(&mut self, frame: &Value) {
        let input = self.input.as_mut().expect("stdin is open");
        writeln!(input, "{frame}").expect("frame is written");
        input.flush().expect("frame is flushed");
    }

    fn call(&mut self, method: &str, params: Value, on_permission: &mut dyn FnMut(&mut Self, &Value)) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let deadline = Instant::now() + DEADLINE;
        loop {
            let frame = self
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no response to {method}; seen={:?}", self.seen));
            self.seen.push(frame.clone());
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
            if frame.get("id").is_some() && frame["method"] == "session/request_permission" {
                on_permission(self, &frame);
            } else if frame.get("id").is_some() && frame.get("method").is_some() {
                self.send(&json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32601,"message":"unsupported"}}));
            }
        }
    }

    fn answer(&mut self, request: &Value, answer: Answer) {
        let wanted = match answer {
            Answer::AllowOnce => "allow_once",
        };
        let option = request["params"]["options"]
            .as_array()
            .and_then(|options| options.iter().find(|option| option["kind"] == wanted))
            .and_then(|option| option["optionId"].as_str())
            .unwrap_or_else(|| panic!("{wanted} is offered: {request}"))
            .to_owned();
        self.send(
            &json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}),
        );
    }

    fn new_session(&mut self, cwd: &Path) -> String {
        let response = self.call(
            "session/new",
            json!({"cwd": cwd.to_str().expect("UTF-8 cwd"), "mcpServers": []}),
            &mut |_, _| {},
        );
        response["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("session/new failed: {response}"))
            .to_owned()
    }

    fn prompt(&mut self, session: &str, text: &str, on_permission: &mut dyn FnMut(&mut Self, &Value)) -> Value {
        self.call(
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
            on_permission,
        )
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

fn finished_shell_texts(frames: &[Value], id: &str) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| frame["method"] == "session/update")
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["toolCallId"] == id)
        .filter(|update| update["status"] == "completed")
        .flat_map(|update| update["content"].as_array().into_iter().flatten())
        .filter_map(|item| item["content"]["text"].as_str())
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_finished_shell_call_shows_what_the_command_printed_live_and_on_session_load() {
    let long = "x".repeat(500);
    let command: &'static str = Box::leak(format!("printf {long}").into_boxed_str());
    let provider = Provider::with_titles_apart(vec![
        Reply::Shell {
            id: "short",
            command: "echo hello-42",
        },
        Reply::Shell { id: "long", command },
        Reply::Text("done"),
    ]);
    let profile = profile_with("shell-presentation", &provider);
    let mut client = AcpClient::spawn(&profile);
    let session = client.new_session(&profile.workspace());
    let response = client.prompt(&session, "Run both.", &mut |client, request| {
        client.answer(request, Answer::AllowOnce);
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");

    let live = client.seen.clone();
    let clipped = format!("{}\n{CUT_MARKER}", "x".repeat(200));
    assert_eq!(finished_shell_texts(&live, "short"), ["hello-42\n"]);
    assert_eq!(finished_shell_texts(&live, "long"), std::slice::from_ref(&clipped));

    let mark = client.seen.len();
    let loaded = client.call(
        "session/load",
        json!({"sessionId": session, "cwd": profile.workspace().to_str().unwrap(), "mcpServers": []}),
        &mut |_, _| {},
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let replay = client.seen[mark..].to_vec();
    assert_eq!(finished_shell_texts(&replay, "short"), ["hello-42\n"]);
    assert_eq!(finished_shell_texts(&replay, "long"), std::slice::from_ref(&clipped));
}

/// The one finished `tool_call_update` for the call `id`, whatever it ended as.
fn finished_shell_update<'frames>(frames: &'frames [Value], id: &str) -> &'frames Value {
    let finished: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame["method"] == "session/update")
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "tool_call_update")
        .filter(|update| update["toolCallId"] == id)
        .filter(|update| update["status"] == "completed" || update["status"] == "failed")
        .collect();
    assert_eq!(finished.len(), 1, "{id}: {finished:#?}");
    finished[0]
}

#[test]
fn a_finished_shell_call_carries_the_commands_structured_record_in_extension_meta() {
    let provider = Provider::with_titles_apart(vec![
        Reply::Shell {
            id: "ok",
            command: "echo record-42",
        },
        Reply::Shell {
            id: "bad",
            command: "exit 3",
        },
        Reply::Text("done"),
    ]);
    let profile = profile_with("shell-command-record", &provider);
    let mut client = AcpClient::spawn(&profile);
    let session = client.new_session(&profile.workspace());
    let response = client.prompt(&session, "Run both.", &mut |client, request| {
        client.answer(request, Answer::AllowOnce);
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");

    let succeeded = finished_shell_update(&client.seen, "ok");
    assert_eq!(succeeded["status"], "completed", "{succeeded:#}");
    // ACP v1 forbids a custom member at the root of a protocol type, so the
    // record rides in `_meta` and nowhere else.
    assert!(succeeded.get("command_result").is_none(), "{succeeded:#}");
    let record = &succeeded["_meta"]["trogonai"]["commandResult"];
    assert_eq!(record["kind"], "command", "{succeeded:#}");
    assert_eq!(record["command"], "echo record-42", "{succeeded:#}");
    assert_eq!(record["exit_code"], 0, "{succeeded:#}");
    assert_eq!(record["timed_out"], false, "{succeeded:#}");
    assert!(record["signal"].is_null(), "{succeeded:#}");

    let failed = finished_shell_update(&client.seen, "bad");
    let record = &failed["_meta"]["trogonai"]["commandResult"];
    assert_eq!(record["kind"], "command", "{failed:#}");
    assert_eq!(record["command"], "exit 3", "{failed:#}");
    assert_eq!(record["exit_code"], 3, "{failed:#}");
}

fn titles_of(frames: &[Value], id: &str) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| frame["method"] == "session/update")
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["toolCallId"] == id)
        .filter_map(|update| update["title"].as_str())
        .map(str::to_owned)
        .collect()
}

/// What the model was handed back for the call `id`, from the last request that carried it.
fn tool_result_text(requests: &[Value], id: &str) -> String {
    requests
        .iter()
        .rev()
        .filter_map(|request| request["messages"].as_array())
        .flatten()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .and_then(|message| message["content"].as_str())
        .unwrap_or_else(|| panic!("no request carried the result of {id}"))
        .to_owned()
}

/// Whether both reads of `seq 1 6000`'s saved output came back with its bytes.
fn assert_saved_output_reads_back(requests: &[Value]) {
    let search = tool_result_text(requests, "search");
    assert!(search.contains("5999"), "{search}");
    let range = tool_result_text(requests, "range");
    assert!(range.contains("5\n6\n7\n"), "{range}");
}

#[test]
fn reads_of_saved_output_name_the_command_they_read_live_and_on_session_load() {
    let provider = Provider::with_titles_apart(vec![
        Reply::Shell {
            id: "source",
            command: "seq 1 6000",
        },
        Reply::ReadStored {
            id: "search",
            source_call_id: "source",
            arguments_for: |handle| json!({"handle": handle, "query": "5999"}),
        },
        Reply::ReadStored {
            id: "range",
            source_call_id: "source",
            arguments_for: |handle| json!({"handle": handle, "start_byte": 9}),
        },
        Reply::Text("done"),
    ]);
    let profile = profile_with("saved-output-titles", &provider);
    let mut client = AcpClient::spawn(&profile);
    let session = client.new_session(&profile.workspace());
    let response = client.prompt(&session, "Page through it.", &mut |client, request| {
        client.answer(request, Answer::AllowOnce);
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");

    let search = "Searching seq 1 6000 output for \"5999\"";
    let range = "Reading more output from seq 1 6000";
    let live = client.seen.clone();
    assert_eq!(
        titles_of(&live, "search").first().map(String::as_str),
        Some(search),
        "{live:?}"
    );
    assert_eq!(titles_of(&live, "range").first().map(String::as_str), Some(range));
    assert_saved_output_reads_back(&provider.requests());

    let mark = client.seen.len();
    let loaded = client.call(
        "session/load",
        json!({"sessionId": session, "cwd": profile.workspace().to_str().unwrap(), "mcpServers": []}),
        &mut |_, _| {},
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let replay = client.seen[mark..].to_vec();
    assert_eq!(titles_of(&replay, "search").first().map(String::as_str), Some(search));
    assert_eq!(titles_of(&replay, "range").first().map(String::as_str), Some(range));
}

#[test]
fn ask_names_the_command_whose_saved_output_a_read_goes_back_for() {
    let provider = Provider::new(vec![
        Reply::Shell {
            id: "source",
            command: "seq 1 6000",
        },
        Reply::ReadStored {
            id: "search",
            source_call_id: "source",
            arguments_for: |handle| json!({"handle": handle, "query": "5999"}),
        },
        Reply::ReadStored {
            id: "range",
            source_call_id: "source",
            arguments_for: |handle| json!({"handle": handle, "start_byte": 9}),
        },
        Reply::Text("done"),
    ]);
    let profile = profile_with("ask-saved-output-rows", &provider);
    allow_every_call(&profile);
    let output = base_command(&profile, &["ask", "Page through it."])
        .stdin(Stdio::null())
        .output()
        .expect("the actual trogonai binary starts");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("Searching seq 1 6000 output for \"5999\""), "{stderr}");
    assert!(stderr.contains("Reading more output from seq 1 6000"), "{stderr}");
    assert_saved_output_reads_back(&provider.requests());
}

#[test]
fn a_clipped_shell_result_in_an_unsaved_ask_run_names_no_saved_output() {
    let provider = Provider::new(vec![
        Reply::Shell {
            id: "source",
            command: "seq 1 6000",
        },
        Reply::Text("done"),
    ]);
    let profile = profile_with("ask-unsaved-output", &provider);
    allow_every_call(&profile);
    let output = base_command(&profile, &["ask", "--no-save", "Count."])
        .stdin(Stdio::null())
        .output()
        .expect("the actual trogonai binary starts");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

    let result: Value = serde_json::from_str(&tool_result_text(&provider.requests(), "source")).unwrap();
    assert!(result["full_output_handle"].is_null(), "{result:#}");
    let shown = result["output_delta"].as_str().expect("the output the model is shown");
    assert!(
        shown.contains("bytes omitted; the full output was not saved"),
        "{shown}"
    );
    assert!(shown.contains("6000"), "{shown}");
}

static PARALLEL_READS: [StoredRead; 2] = [
    StoredRead {
        id: "search_six",
        source_call_id: "source_six",
        arguments_for: |handle| json!({"handle": handle, "query": "5999"}),
    },
    StoredRead {
        id: "range_seven",
        source_call_id: "source_seven",
        arguments_for: |handle| json!({"handle": handle, "start_byte": 9}),
    },
];

#[test]
fn parallel_reads_of_different_saved_outputs_each_name_their_own_command() {
    let provider = Provider::with_titles_apart(vec![
        Reply::Shell {
            id: "source_six",
            command: "seq 1 6000",
        },
        Reply::Shell {
            id: "source_seven",
            command: "seq 1 7000",
        },
        Reply::ReadsStored(&PARALLEL_READS),
        Reply::Text("done"),
    ]);
    let profile = profile_with("parallel-saved-output-titles", &provider);
    let mut client = AcpClient::spawn(&profile);
    let session = client.new_session(&profile.workspace());
    let response = client.prompt(&session, "Page through both.", &mut |client, request| {
        client.answer(request, Answer::AllowOnce);
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");

    let search = "Searching seq 1 6000 output for \"5999\"";
    let range = "Reading more output from seq 1 7000";
    let live = client.seen.clone();
    assert_eq!(
        titles_of(&live, "search_six").first().map(String::as_str),
        Some(search),
        "{live:?}"
    );
    assert_eq!(
        titles_of(&live, "range_seven").first().map(String::as_str),
        Some(range),
        "{live:?}"
    );

    let mark = client.seen.len();
    let loaded = client.call(
        "session/load",
        json!({"sessionId": session, "cwd": profile.workspace().to_str().unwrap(), "mcpServers": []}),
        &mut |_, _| {},
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let replay = client.seen[mark..].to_vec();
    assert_eq!(
        titles_of(&replay, "search_six").first().map(String::as_str),
        Some(search)
    );
    assert_eq!(
        titles_of(&replay, "range_seven").first().map(String::as_str),
        Some(range)
    );
}
