//! Full request prefixes at the loopback gateway, across fresh hosted processes.
#![allow(clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, FRAME_WAIT, agent_binary};
use terminal_acceptance_tests::{Provider, Reply};

fn initialize(history: &Value) -> Value {
    json!({"protocolVersion":2,"info":{"name":"host","version":"1"},"capabilities":{"_meta":{"libtrogonai":{
        "instructions":"Use only the approved history.",
        "tools":[{"name":"lookup","description":"Look up a record","inputSchema":{"type":"object"}}],
        "hosted":{"version":1,"maxSteps":3,"exportHistory":true,"history":history}
    }}}})
}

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
            json!({"localproxy":{
                "protocol":"openai-chat-completions","base_url":provider.url(),
                "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
                "model_metadata":{"pty/model":{"context_window":8192,"max_output_tokens":1024,"supports_tool_use":true}}
            }})
            .to_string(),
        )
        .env("TROGONAI_HOSTED_PROXY_KEY", "test-only");
    AcpClient::start(command)
}

fn turn(
    provider: &Provider,
    history: &Value,
    prompt: &str,
    mut answer: impl FnMut(&str, &Value) -> Option<Value>,
) -> Value {
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(provider, home.path());
    let initialized = client.call("initialize", initialize(history));
    assert_eq!(initialized["result"]["protocolVersion"], 2, "{initialized}");
    let session = client.new_session(Path::new("/"));
    let request = client.begin_prompt(&session, prompt);
    let deadline = Instant::now() + FRAME_WAIT;
    loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("turn completes");
        if frame.get("method").is_none() {
            assert_eq!(frame["id"], request);
            assert!(frame["result"]["messageId"].is_string(), "{frame}");
            continue;
        }
        if frame["method"] == "session/update" {
            let update = &frame["params"]["update"];
            if update["state"] == "idle" {
                return update.clone();
            }
            continue;
        }
        if frame["method"] == "$/cancel_request" {
            continue;
        }
        if frame["method"] == "session/request_permission" {
            client.allow_once(&frame);
            continue;
        }
        let method = frame["method"].as_str().expect("checkpoint");
        if let Some(result) = answer(method, &frame["params"]) {
            client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":result}));
        } else {
            client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}));
        }
    }
}

fn approved(method: &str, _: &Value) -> Option<Value> {
    assert_eq!(method, "_libtrogonai/before_model_call");
    Some(json!({"messages":[]}))
}

fn exported(update: Value) -> Value {
    assert_eq!(update["stopReason"], "end_turn", "{update}");
    let history = &update["_meta"]["libtrogonai/hosted"]["history"];
    assert!(history.is_array(), "{update}");
    history.clone()
}

// Matching the last item's text up to its old length would accept an edited message.
fn extends_request(earlier: &Value, later: &Value) -> bool {
    let count = earlier["messages"].as_array().expect("messages").len();
    let mut prefix = later.clone();
    let messages = prefix["messages"].as_array_mut().expect("messages");
    if messages.len() < count {
        return false;
    }
    messages.truncate(count);
    serde_json::to_vec(&prefix).expect("prefix") == serde_json::to_vec(earlier).expect("request")
}

#[test]
fn only_complete_approved_requests_repeat_across_tool_steps_edits_and_redaction() {
    let provider = Provider::hosted(vec![
        Reply::Tool {
            id: "read",
            name: "lookup",
            arguments: json!({"record":7}),
        },
        Reply::Text("unheard draft"),
        Reply::Text("delivered"),
        Reply::Text("updated"),
        Reply::Text("redacted"),
        Reply::Text("fresh"),
    ]);
    let mut dispatches = 0;
    let mut history = exported(turn(
        &provider,
        &json!([{"role":"user","text":"expired state"}]),
        "lookup",
        |method, params| {
            Some(match method {
                "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
                "_libtrogonai/tool_call" => {
                    dispatches += 1;
                    assert_eq!(params["toolCallId"], "read");
                    json!({"toolCallId":"read","content":"revoked result"})
                }
                _ => panic!("unexpected {method}"),
            })
        },
    ));
    assert_eq!(dispatches, 1);
    assert_eq!(history[4]["text"], "unheard draft");
    history[4]["text"] = json!("actually delivered");
    history = exported(turn(&provider, &history, "next", approved));
    history[5]["text"] = json!("next with an edit");
    history = exported(turn(&provider, &history, "again", approved));
    history[3]["text"] = json!("[redacted]");
    history = exported(turn(&provider, &history, "check", approved));
    history.as_array_mut().expect("history").remove(0);
    let final_history = exported(turn(&provider, &history, "finish", approved));
    let requests = provider.requests();
    assert_eq!(requests.len(), 6);
    assert!(extends_request(&requests[0], &requests[1]));
    assert!(extends_request(&requests[1], &requests[2]));
    assert_eq!(requests[1]["messages"][3]["tool_calls"][0]["id"], "read");
    assert_eq!(requests[1]["messages"][4]["tool_call_id"], "read");
    assert_eq!(requests[1]["messages"][4]["content"], "revoked result");
    assert_eq!(requests[2]["messages"][5]["content"], "actually delivered");
    assert!(!extends_request(&requests[2], &requests[3]));
    assert!(extends_request(&requests[1], &requests[3]));
    assert_eq!(requests[3]["messages"][6]["content"], "next with an edit");
    assert!(!extends_request(&requests[1], &requests[4]));
    assert!(extends_request(&requests[0], &requests[4]));
    assert_eq!(requests[4]["messages"][4]["content"], "[redacted]");
    assert!(!extends_request(&requests[0], &requests[5]));
    for request in &requests[2..] {
        assert!(!request.to_string().contains("unheard draft"));
    }
    for value in [&requests[4], &requests[5], &final_history] {
        assert!(!value.to_string().contains("revoked result"));
    }
    assert!(!requests[5].to_string().contains("expired state"));
    assert!(!final_history.to_string().contains("expired state"));
}

#[test]
fn cancelled_tool_checkpoint_never_becomes_a_replayable_partial_call() {
    let provider = Provider::hosted(vec![
        Reply::Tool {
            id: "cancelled",
            name: "lookup",
            arguments: json!({}),
        },
        Reply::Text("new answer"),
    ]);
    let stopped = turn(&provider, &json!([]), "abandoned", |method, _| match method {
        "_libtrogonai/before_model_call" => Some(json!({"messages":[]})),
        "_libtrogonai/before_tool_call" => None,
        _ => panic!("unexpected {method}"),
    });
    assert_eq!(stopped["stopReason"], "cancelled", "{stopped}");
    assert!(stopped["_meta"]["libtrogonai/hosted"].get("history").is_none());
    let history = exported(turn(&provider, &json!([]), "new question", approved));
    assert_eq!(provider.request_count(), 2);
    assert!(!extends_request(&provider.request(0), &provider.request(1)));
    for value in [provider.request(1), history] {
        assert!(!value.to_string().contains("abandoned"));
        assert!(!value.to_string().contains("cancelled"));
    }
}

#[test]
fn overflow_requires_a_host_trim_at_a_complete_batch_boundary() {
    let provider = Provider::hosted(vec![
        Reply::Refusal("prompt is too long: 9000 tokens > 8192 maximum"),
        Reply::Text("short answer"),
        Reply::Text("continued"),
    ]);
    let mut history = json!([
        {"role":"user","text":"discarded"},
        {"role":"assistant","toolCalls":[{"id":"first","name":"lookup","input":{}},{"id":"second","name":"lookup","input":{}}]},
        {"role":"tool","toolCallId":"first","name":"lookup","text":"discarded output"},
        {"role":"tool","toolCallId":"second","name":"lookup","text":"stopped","status":"cancelled","isError":true},
        {"role":"user","text":"keep"},
        {"role":"assistant","text":"kept answer"}
    ]);
    let refused = turn(&provider, &history, "continue", approved);
    assert_eq!(refused["stopReason"], "error", "{refused}");
    assert_eq!(refused["error"]["data"]["code"], "PROVIDER_INVALID_REQUEST");
    assert_eq!(provider.request_count(), 1);
    assert_eq!(provider.request(0)["messages"][4]["tool_call_id"], "second");
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let mut partial = history.clone();
    partial.as_array_mut().expect("history").remove(3);
    assert_eq!(client.call("initialize", initialize(&partial))["error"]["code"], -32602);
    assert_eq!(provider.request_count(), 1);
    drop(client);
    history.as_array_mut().expect("history").drain(..4);
    let trimmed = exported(turn(&provider, &history, "continue", approved));
    exported(turn(&provider, &trimmed, "then", approved));
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(!extends_request(&requests[0], &requests[1]));
    assert!(extends_request(&requests[1], &requests[2]));
    assert_eq!(requests[1]["messages"][1]["content"], "keep");
    for request in &requests[1..] {
        assert!(!request.to_string().contains("discarded"));
        assert!(!request.to_string().contains("tool_call_id"));
    }
}

#[test]
fn exact_argument_bytes_survive_replay_but_cannot_override_a_host_edit() {
    let provider = Provider::hosted(vec![Reply::Text("one"), Reply::Text("two"), Reply::Text("three")]);
    let raw = r#"{ "query" : "approved" }"#;
    let history = json!([
        {"role":"user","text":"find it"},
        {"role":"assistant","toolCalls":[{"id":"find","name":"lookup","input":{"query":"approved"},"inputJson":raw}]},
        {"role":"tool","toolCallId":"find","name":"lookup","text":"stopped","status":"cancelled","isError":true}
    ]);
    let first = exported(turn(&provider, &history, "status", approved));
    assert_eq!(first[2]["status"], "cancelled");
    assert_eq!(first[1]["toolCalls"][0]["inputJson"], raw);
    let mut edited = exported(turn(&provider, &first, "retry?", approved));
    assert!(extends_request(&provider.request(0), &provider.request(1)));
    assert_eq!(
        provider.request(1)["messages"][2]["tool_calls"][0]["function"]["arguments"],
        raw
    );

    edited[1]["toolCalls"][0]["input"]["query"] = json!("replacement");
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let rejected = client.call("initialize", initialize(&edited));
    assert_eq!(rejected["error"]["code"], -32602);
    assert!(!rejected.to_string().contains("approved"));
    assert_eq!(provider.request_count(), 2);
    drop(client);
    edited[1]["toolCalls"][0]
        .as_object_mut()
        .expect("call")
        .remove("inputJson");
    exported(turn(&provider, &edited, "continue", approved));
    let request = provider.request(2);
    assert!(!extends_request(&provider.request(0), &request));
    assert_eq!(
        request["messages"][2]["tool_calls"][0]["function"]["arguments"],
        r#"{"query":"replacement"}"#
    );
}

#[test]
fn measured_overflow_does_not_send_an_implicitly_shortened_request() {
    let provider = Provider::hosted(vec![Reply::Text("approved")]);
    let history = json!([{"role":"user","text":"expired ".repeat(10_000)},{"role":"assistant","text":"old"}]);
    let refused = turn(&provider, &history, "next", approved);
    assert_eq!(refused["stopReason"], "error", "{refused}");
    assert_eq!(refused["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
    assert_eq!(provider.request_count(), 0);
    exported(turn(&provider, &json!([]), "next", approved));
    assert_eq!(provider.request_count(), 1);
    assert_eq!(provider.request(0)["messages"].as_array().expect("messages").len(), 2);
    assert_eq!(provider.request(0)["messages"][1]["content"], "next");
}
