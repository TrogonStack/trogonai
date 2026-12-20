//! A client that declares host tools under `_meta` gets them from the real
//! `trogonai-agent acp`.
#![allow(clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};

const FRAME_WAIT: Duration = Duration::from_secs(30);

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn a_version_one_client_that_declares_host_tools_under_meta_runs_them_under_the_extension_name() {
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: "host-call",
            name: "lookup",
            arguments: json!({"query": "fixture"}),
        },
        Reply::Text("done"),
    ]);
    let profile = Profile::new("acp-host-tools", Some(provider.url()), false);
    let workspace = profile.workspace();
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
        .current_dir(&workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the real trogonai binary starts");
    let mut input = child.stdin.take().expect("piped stdin");
    let output = child.stdout.take().expect("piped stdout");
    let (sender, frames) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if let Ok(frame) = serde_json::from_str(&line)
                && sender.send(frame).is_err()
            {
                break;
            }
        }
    });
    let mut send = move |frame: Value| {
        writeln!(input, "{frame}").expect("frame is written");
        input.flush().expect("frame is flushed");
    };
    // Answers each request the agent sends until the response to `id`
    // arrives, returning it and the methods of every request it answered.
    let await_response = |send: &mut dyn FnMut(Value), id: u64| {
        let deadline = Instant::now() + FRAME_WAIT;
        let mut asked = Vec::new();
        loop {
            let frame = frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no response to request {id} before the deadline"));
            let Some(method) = frame["method"].as_str() else {
                if frame["id"] == id {
                    return (frame, asked);
                }
                continue;
            };
            if frame.get("id").is_none() {
                continue;
            }
            asked.push(method.to_owned());
            let mut reply = match method {
                "_libtrogonai/tool_call" => json!({"result": {
                    "toolCallId": frame["params"]["toolCallId"],
                    "content": "host answer"
                }}),
                "session/request_permission" => {
                    let option = frame["params"]["options"]
                        .as_array()
                        .and_then(|options| options.iter().find(|option| option["kind"] == "allow_once"))
                        .expect("an allow_once option is offered")["optionId"]
                        .clone();
                    json!({"result": {"outcome": {"outcome": "selected", "optionId": option}}})
                }
                _ => json!({"error": {"code": -32601, "message": "unsupported"}}),
            };
            reply["jsonrpc"] = json!("2.0");
            reply["id"] = frame["id"].clone();
            send(reply);
        }
    };

    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": 1,
        "clientCapabilities": {"_meta": {"libtrogonai": {"tools": [{
            "name": "lookup",
            "description": "Looks something up on the client.",
            "inputSchema": {"type": "object", "properties": {"query": {"type": "string"}}}
        }]}}}
    }}));
    let (initialized, _) = await_response(&mut send, 1);
    assert!(initialized.get("error").is_none(), "{initialized}");
    send(json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {
        "cwd": workspace.to_str().expect("UTF-8 cwd"), "mcpServers": []
    }}));
    let (session, _) = await_response(&mut send, 2);
    let session = session["result"]["sessionId"].clone();
    send(
        json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {
            "sessionId": session, "prompt": [{"type": "text", "text": "Look it up."}]
        }}),
    );
    let (prompted, asked) = await_response(&mut send, 3);
    assert_eq!(prompted["result"]["stopReason"], "end_turn", "{prompted}");
    assert!(asked.contains(&"_libtrogonai/tool_call".to_owned()), "{asked:?}");

    let turns: Vec<Value> = provider
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect();
    let offered: Vec<&str> = turns[0]["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert_eq!(offered, ["lookup"], "host tools replace the native set");
    let result = turns[1]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["tool_call_id"] == "host-call")
        .expect("the host tool result reached the model");
    assert!(result.to_string().contains("host answer"), "{result}");

    drop(send);
    let _ = child.kill();
    let _ = child.wait();
}
