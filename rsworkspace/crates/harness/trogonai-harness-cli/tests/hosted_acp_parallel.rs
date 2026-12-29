//! Real hosted ACP bounded read dispatch through native execution or the named guest component.
#![allow(clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, FRAME_WAIT, agent_binary};
use terminal_acceptance_tests::{Provider, Reply};

fn launch(provider: &Provider, home: &Path) -> AcpClient {
    let mut command = Command::new(agent_binary::path());
    command.env_clear();
    for name in ["LLVM_PROFILE_FILE", "TROGONAI_HOSTED_COMPONENT"] {
        if let Some(value) = SystemEnv.var_os(name) {
            command.env(name, value);
        }
    }
    command
        .arg("hosted-acp")
        .current_dir(home)
        .env("HOME", home)
        .env(
            "TROGONAI_HOSTED_PROVIDER",
            json!({
                "localproxy":{
                    "protocol":"openai-chat-completions",
                    "base_url":provider.url(),
                    "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
                    "model_metadata":{
                        "pty/model":{
                            "context_window":128000,
                            "max_output_tokens":4096,
                            "supports_tool_use":true
                        }
                    }
                }
            })
            .to_string(),
        )
        .env("TROGONAI_HOSTED_PROXY_KEY", "test-only");
    AcpClient::start(command)
}

fn initialize(max_steps: usize) -> Value {
    json!({
        "protocolVersion":2,
        "info":{"name":"host","version":"1"},
        "capabilities":{"_meta":{"libtrogonai":{
            "instructions":"Answer briefly.",
            "tools":[{
                "name":"lookup",
                "description":"Lookup one value.",
                "inputSchema":{
                    "type":"object",
                    "properties":{"key":{"type":"string"}},
                    "required":["key"]
                },
                "executionPolicy":{
                    "effect":"read_only",
                    "replay":"idempotent",
                    "concurrency":{"boundedRead":2}
                }
            }],
            "hosted":{
                "version":1,
                "maxSteps":max_steps,
                "exportHistory":true,
                "callUsage":true,
                "reconcileTools":true
            }
        }}}
    })
}

fn connect(client: &mut AcpClient, max_steps: usize) -> String {
    let response = client.call("initialize", initialize(max_steps));
    let result = &response["result"];
    assert_eq!(result["protocolVersion"], 2, "{response}");
    assert_eq!(result["info"]["name"], "trogonai", "{response}");
    assert_eq!(result["_meta"]["libtrogonai"]["hosted"]["version"], 1, "{response}");
    assert!(
        result["_meta"]["libtrogonai"]["hosted"]["features"]
            .as_array()
            .expect("advertised hosted features")
            .contains(&json!("boundedReads")),
        "{response}"
    );
    client.new_session(Path::new("/"))
}

fn next_frame(client: &AcpClient) -> Value {
    client
        .frames
        .recv_timeout(FRAME_WAIT)
        .expect("the hosted guest sends the next frame")
}

fn answer_request(client: &mut AcpClient, request: &Value, result: Value) {
    client.send(&json!({"jsonrpc":"2.0","id":request["id"],"result":result}));
}

fn answer_tool(client: &mut AcpClient, request: &Value, tool_call_id: &str, content: &str) {
    answer_request(client, request, json!({"toolCallId":tool_call_id,"content":content}));
}

fn start_prompt(client: &mut AcpClient, session_id: &str, text: &str) {
    let request = client.begin_prompt(session_id, text);
    let accepted = next_frame(client);
    assert_eq!(accepted["id"], request, "{accepted}");
    assert!(accepted["result"]["messageId"].is_string(), "{accepted}");
    assert_eq!(
        next_frame(client)["params"]["update"]["sessionUpdate"],
        "user_message_chunk"
    );
    assert_eq!(next_frame(client)["params"]["update"]["state"], "running");
    let model_request = next_frame(client);
    assert_eq!(model_request["method"], "_libtrogonai/before_model_call");
    answer_request(client, &model_request, json!({"messages":[]}));
}

fn check_full_capacity(client: &mut AcpClient, session_id: &str) {
    client.send(&json!({
        "jsonrpc":"2.0", "id":"capacity", "method":"session/status",
        "params":{"sessionId":session_id}
    }));
    loop {
        let frame = next_frame(client);
        if frame["id"] == "capacity" {
            assert_eq!(frame["result"]["state"]["state"], "running", "{frame}");
            return;
        }
        assert_eq!(
            frame["method"], "session/update",
            "work exceeded the two-read limit: {frame}"
        );
        assert_ne!(frame["params"]["update"]["state"], "idle", "{frame}");
    }
}

fn collect_two_live_reads(client: &mut AcpClient, session_id: &str) -> Vec<Value> {
    let mut approvals = Vec::new();
    let mut checkpoints = Vec::new();
    let mut live_reads = Vec::new();
    while live_reads.len() < 2 {
        let frame = next_frame(client);
        let method = frame["method"]
            .as_str()
            .unwrap_or_else(|| panic!("unexpected response before two live reads: {frame}"));
        match method {
            "session/update" => assert_ne!(frame["params"]["update"]["state"], "idle", "{frame}"),
            "_libtrogonai/before_tool_call" => {
                let id = frame["params"]["toolCallId"]
                    .as_str()
                    .expect("checkpoint call id")
                    .to_owned();
                assert!(approvals.contains(&id), "checkpoint without a grant: {frame}");
                assert!(!checkpoints.contains(&id), "duplicate checkpoint: {frame}");
                checkpoints.push(id);
                answer_request(client, &frame, json!({"messages":[]}));
            }
            "session/request_permission" => {
                let tool_call_id = frame["params"]["subject"]["toolCall"]["toolCallId"]
                    .as_str()
                    .expect("a permission names its call");
                approvals.push(tool_call_id.to_owned());
                client.allow_once(&frame);
            }
            "_libtrogonai/tool_call" => {
                let id = frame["params"]["toolCallId"].as_str().expect("live call id");
                assert!(
                    checkpoints.iter().any(|seen| seen == id),
                    "dispatch before checkpoint: {frame}"
                );
                live_reads.push(frame);
            }
            unexpected => panic!("unexpected method while starting the read group: {unexpected:?}"),
        }
    }
    assert_eq!(approvals, ["read-one", "read-two"]);
    let live_ids: Vec<&str> = live_reads
        .iter()
        .map(|request| {
            request["params"]["toolCallId"]
                .as_str()
                .expect("a live read names its call")
        })
        .collect();
    assert_eq!(live_ids, ["read-one", "read-two"]);
    check_full_capacity(client, session_id);
    live_reads
}

fn wait_for_third_read(client: &mut AcpClient) -> Value {
    loop {
        let frame = next_frame(client);
        match frame["method"].as_str() {
            Some("session/update") => assert_ne!(frame["params"]["update"]["state"], "idle", "{frame}"),
            Some("session/request_permission") => {
                assert_eq!(
                    frame["params"]["subject"]["toolCall"]["toolCallId"], "read-three",
                    "{frame}"
                );
                client.allow_once(&frame);
            }
            Some("_libtrogonai/before_tool_call") => {
                answer_request(client, &frame, json!({"messages":[]}));
            }
            Some("_libtrogonai/tool_call") => {
                assert_eq!(frame["params"]["toolCallId"], "read-three", "{frame}");
                return frame;
            }
            unexpected => panic!("unexpected method while admitting the third read: {unexpected:?}"),
        }
    }
}

fn finish_turn(client: &mut AcpClient) -> Value {
    loop {
        let frame = next_frame(client);
        match frame["method"].as_str() {
            Some("session/update") => {
                let update = &frame["params"]["update"];
                if update["state"] == "idle" {
                    return update.clone();
                }
            }
            Some("_libtrogonai/before_model_call") => answer_request(client, &frame, json!({"messages":[]})),
            Some("_libtrogonai/tool_call" | "session/request_permission") => {
                panic!("work remained after the bounded read turn: {frame}")
            }
            unexpected => panic!("unexpected method while finishing the turn: {unexpected:?}"),
        }
    }
}

fn finish_cancelled_turn(client: &mut AcpClient) -> Value {
    loop {
        let frame = next_frame(client);
        match frame["method"].as_str() {
            Some("session/update") => {
                let update = &frame["params"]["update"];
                if update["state"] == "idle" {
                    return update.clone();
                }
            }
            Some("$/cancel_request") => {}
            Some(
                "_libtrogonai/before_model_call"
                | "_libtrogonai/before_tool_call"
                | "_libtrogonai/tool_call"
                | "session/request_permission",
            ) => panic!("pending work was dispatched after cancellation: {frame}"),
            unexpected => panic!("unexpected method while cancelling the turn: {unexpected:?}"),
        }
    }
}

fn three_reads() -> Reply {
    Reply::Tools(vec![
        ("read-one", "lookup", json!({"key":"one"})),
        ("read-two", "lookup", json!({"key":"two"})),
        ("read-three", "lookup", json!({"key":"three"})),
    ])
}

#[test]
fn bounded_reads_overlap_settle_in_reverse_and_keep_provider_order() {
    let provider = Provider::hosted(vec![three_reads(), Reply::Text("Done.")]);
    let home = tempfile::tempdir().expect("home");
    let mut client = launch(&provider, home.path());
    let session_id = connect(&mut client, 2);
    start_prompt(&mut client, &session_id, "Read three values");
    let live_reads = collect_two_live_reads(&mut client, &session_id);

    answer_tool(&mut client, &live_reads[1], "read-two", "second result");
    answer_tool(&mut client, &live_reads[0], "read-one", "first result");
    let third_read = wait_for_third_read(&mut client);
    answer_tool(&mut client, &third_read, "read-three", "third result");
    let ended = finish_turn(&mut client);

    assert_eq!(ended["stopReason"], "end_turn", "{ended}");
    let hosted = &ended["_meta"]["libtrogonai/hosted"];
    let history = hosted["history"].as_array().expect("exported history");
    let assistant = history
        .iter()
        .find(|message| {
            message["role"] == "assistant" && message["toolCalls"].as_array().is_some_and(|calls| !calls.is_empty())
        })
        .expect("the assistant tool-call step");
    let assistant_order: Vec<&str> = assistant["toolCalls"]
        .as_array()
        .expect("tool calls")
        .iter()
        .map(|call| call["id"].as_str().expect("a call id"))
        .collect();
    let result_order: Vec<&str> = history
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["toolCallId"].as_str().expect("a result id"))
        .collect();
    assert_eq!(assistant_order, ["read-one", "read-two", "read-three"]);
    assert_eq!(result_order, ["read-one", "read-two", "read-three"]);
    assert_eq!(history[history.len() - 1]["text"], "Done.");
    assert_eq!(
        hosted["toolBatches"],
        json!([[
            {"toolCallId":"read-one","name":"lookup","outcome":"succeeded"},
            {"toolCallId":"read-two","name":"lookup","outcome":"succeeded"},
            {"toolCallId":"read-three","name":"lookup","outcome":"succeeded"}
        ]])
    );
    assert_eq!(hosted["calls"].as_array().expect("call usage receipts").len(), 2);

    let replay = provider.request(1);
    let replay_order: Vec<&str> = replay["messages"]
        .as_array()
        .expect("model messages")
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["tool_call_id"].as_str().expect("a tool result id"))
        .collect();
    assert_eq!(replay_order, ["read-one", "read-two", "read-three"]);
    assert_eq!(provider.request_count(), 2);
    let listed = client.call("session/list", json!({}));
    let sessions = listed["result"]["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionId"], session_id);
    assert!(
        client
            .call("session/new", json!({"cwd":"/","mcpServers":[]}))
            .get("error")
            .is_some()
    );
    drop(client);
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

#[test]
fn cancelling_two_live_reads_leaves_their_receipts_unknown_and_the_third_undispatched() {
    let provider = Provider::hosted(vec![three_reads()]);
    let home = tempfile::tempdir().expect("home");
    let mut client = launch(&provider, home.path());
    let session_id = connect(&mut client, 2);
    start_prompt(&mut client, &session_id, "Read three values");
    let live_reads = collect_two_live_reads(&mut client, &session_id);
    assert_eq!(live_reads.len(), 2);

    client.send(&json!({
        "jsonrpc":"2.0",
        "method":"session/cancel",
        "params":{"sessionId":session_id}
    }));
    let ended = finish_cancelled_turn(&mut client);

    assert_eq!(ended["stopReason"], "error", "{ended}");
    assert_eq!(ended["error"]["data"]["code"], "TOOL_OUTCOME_UNKNOWN", "{ended}");
    assert_eq!(ended["error"]["data"]["toolCallId"], "read-one", "{ended}");
    let hosted = &ended["error"]["data"];
    assert_eq!(
        hosted["toolBatches"],
        json!([[
            {"toolCallId":"read-one","name":"lookup","outcome":"unknown"},
            {"toolCallId":"read-two","name":"lookup","outcome":"unknown"},
            {"toolCallId":"read-three","name":"lookup","outcome":"not_dispatched"}
        ]])
    );
    assert_eq!(provider.request_count(), 1);
    assert!(
        client
            .call("session/new", json!({"cwd":"/","mcpServers":[]}))
            .get("error")
            .is_some()
    );
    drop(client);
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

#[test]
fn a_denied_read_cannot_use_its_siblings_permission() {
    let provider = Provider::hosted(vec![
        Reply::Tools(vec![
            ("declined", "lookup", json!({"key":"one"})),
            ("granted", "lookup", json!({"key":"two"})),
        ]),
        Reply::Text("Done."),
    ]);
    let home = tempfile::tempdir().expect("home");
    let mut client = launch(&provider, home.path());
    let session_id = connect(&mut client, 2);
    start_prompt(&mut client, &session_id, "Read two values");
    let mut permissions = Vec::new();
    let mut checked = false;
    loop {
        let frame = next_frame(&client);
        match frame["method"].as_str() {
            Some("session/update") => assert_ne!(frame["params"]["update"]["state"], "idle", "{frame}"),
            Some("session/request_permission") => {
                let id = frame["params"]["subject"]["toolCall"]["toolCallId"]
                    .as_str()
                    .expect("call id");
                permissions.push(id.to_owned());
                client.answer_permission(
                    &frame,
                    match id {
                        "granted" => "allow_once",
                        "declined" => "reject_once",
                        _ => panic!("unexpected permission: {frame}"),
                    },
                );
            }
            Some("_libtrogonai/before_tool_call") => {
                assert_eq!(permissions, ["declined", "granted"]);
                assert_eq!(frame["params"]["toolCallId"], "granted");
                assert!(!checked);
                checked = true;
                answer_request(&mut client, &frame, json!({"messages":[]}));
            }
            Some("_libtrogonai/tool_call") => {
                assert!(checked);
                assert_eq!(frame["params"]["toolCallId"], "granted");
                answer_tool(&mut client, &frame, "granted", "second result");
                break;
            }
            _ => panic!("unexpected frame while granting one read: {frame}"),
        }
    }
    let ended = finish_turn(&mut client);
    assert_eq!(ended["stopReason"], "end_turn", "{ended}");
    assert_eq!(
        ended["_meta"]["libtrogonai/hosted"]["toolBatches"],
        json!([[
            {"toolCallId":"declined","name":"lookup","outcome":"denied"},
            {"toolCallId":"granted","name":"lookup","outcome":"succeeded"}
        ]])
    );
    assert_eq!(provider.request_count(), 2);
}

#[test]
fn v1_bounded_reads_report_a_lost_reply_without_reconcile_tools() {
    let provider = Provider::hosted(vec![three_reads()]);
    let home = tempfile::tempdir().expect("home");
    let mut client = launch(&provider, home.path());
    let mut init = initialize(2);
    let mut capabilities = init["capabilities"].take();
    capabilities["_meta"]["libtrogonai"]["hosted"] = json!({"version":1,"maxSteps":2});
    let response = client.call(
        "initialize",
        json!({"protocolVersion":1, "clientCapabilities":capabilities}),
    );
    assert_eq!(response["result"]["protocolVersion"], 1, "{response}");
    let session = client.new_session(Path::new("/"));
    let prompt = client.begin_prompt(&session, "Read three values");
    let mut approvals = Vec::new();
    let mut live = Vec::new();
    while live.len() < 2 {
        let frame = next_frame(&client);
        match frame["method"].as_str() {
            Some("session/update") => {}
            Some("_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call") => {
                answer_request(&mut client, &frame, json!({"messages":[]}));
            }
            Some("session/request_permission") => {
                approvals.push(frame["params"]["toolCall"]["toolCallId"].clone());
                client.allow_once(&frame);
            }
            Some("_libtrogonai/tool_call") => live.push(frame),
            _ => panic!("unexpected v1 frame: {frame}"),
        }
    }
    assert_eq!(approvals, ["read-one", "read-two"]);
    assert_eq!(live[0]["params"]["toolCallId"], "read-one");
    assert_eq!(live[1]["params"]["toolCallId"], "read-two");
    answer_tool(&mut client, &live[1], "read-two", "second result");
    answer_tool(&mut client, &live[0], "unrelated", "mismatched reply");
    let response = loop {
        let frame = next_frame(&client);
        match frame["method"].as_str() {
            Some("session/update" | "$/cancel_request") => {}
            None if frame["id"] == prompt => break frame,
            _ => panic!("work continued after a mismatched reply: {frame}"),
        }
    };
    let data = &response["error"]["data"];
    assert_eq!(data["code"], "TOOL_OUTCOME_UNKNOWN", "{response}");
    assert_eq!(data["toolCallId"], "read-one");
    assert_eq!(
        data["toolBatches"],
        json!([[
            {"toolCallId":"read-one","name":"lookup","outcome":"unknown"},
            {"toolCallId":"read-two","name":"lookup","outcome":"succeeded"},
            {"toolCallId":"read-three","name":"lookup","outcome":"not_dispatched"}
        ]])
    );
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn a_correction_supersedes_approved_reads_before_dispatch() {
    let provider = Provider::hosted(vec![three_reads(), Reply::Text("Stopped.")]);
    let home = tempfile::tempdir().expect("home");
    let mut client = launch(&provider, home.path());
    let session_id = connect(&mut client, 2);
    start_prompt(&mut client, &session_id, "Read three values");
    let mut granted = Vec::new();
    let mut pending = Vec::new();
    while pending.len() < 2 {
        let frame = next_frame(&client);
        match frame["method"].as_str() {
            Some("session/update") => assert_ne!(frame["params"]["update"]["state"], "idle", "{frame}"),
            Some("session/request_permission") => {
                granted.push(frame["params"]["subject"]["toolCall"]["toolCallId"].clone());
                client.allow_once(&frame);
            }
            Some("_libtrogonai/before_tool_call") => pending.push(frame),
            _ => panic!("unexpected work before checkpoint replies: {frame}"),
        }
    }
    assert_eq!(granted, ["read-one", "read-two"]);
    answer_request(&mut client, &pending[0], json!({"messages":["Please stop"]}));
    answer_request(&mut client, &pending[1], json!({"messages":[]}));
    let ended = finish_turn(&mut client);
    assert_eq!(ended["stopReason"], "end_turn", "{ended}");
    let receipts = &ended["_meta"]["libtrogonai/hosted"]["toolBatches"];
    assert_eq!(
        receipts,
        &json!([[
            {"toolCallId":"read-one","name":"lookup","outcome":"superseded"},
            {"toolCallId":"read-two","name":"lookup","outcome":"superseded"},
            {"toolCallId":"read-three","name":"lookup","outcome":"superseded"}
        ]])
    );
    assert_eq!(provider.request_count(), 2);
    let request = provider.request(1);
    let correction = request["messages"]
        .as_array()
        .expect("messages")
        .last()
        .expect("correction");
    assert_eq!(correction["role"], "user");
    assert_eq!(correction["content"], "Please stop");
}
