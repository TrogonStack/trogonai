//! Host-controlled turns through the real process and a scripted loopback provider.
#![allow(clippy::expect_used, clippy::panic)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        test_module_naming,
        reason = "The hosted ACP suite keeps each protocol area in its own named fixture module."
    )
)]

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

#[path = "hosted_acp/checkpoints_tests.rs"]
mod checkpoints_tests;
#[path = "hosted_acp/continuation_tests.rs"]
mod continuation_tests;
#[path = "hosted_acp/history_tests.rs"]
mod history_tests;
#[path = "hosted_acp/pictures_tests.rs"]
mod pictures_tests;
#[path = "hosted_acp/responses_tests.rs"]
mod responses_tests;
#[path = "hosted_acp/tools_tests.rs"]
mod tools_tests;

use acp_client::{AcpClient, FRAME_WAIT, agent_binary};
use terminal_acceptance_tests::{Provider, Reply};

const INSTRUCTIONS: &str = "تعليمات المضيف فقط";
const CORRECTION: &str = "No, send it to Tariq";

fn launch(url: &str, home: &Path) -> Command {
    let mut command = Command::new(agent_binary::path());
    command.env_clear();
    // Without its profile path, LLVM writes default.profraw into the otherwise empty test home.
    if let Some(profile) = SystemEnv.var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    // Runs every scenario here through the hosted component when one is named.
    if let Some(component) = SystemEnv.var_os("TROGONAI_HOSTED_COMPONENT") {
        command.env("TROGONAI_HOSTED_COMPONENT", component);
    }
    command.arg("hosted-acp").current_dir(home)
        .env("HOME", home)
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("TROGONAI_HOSTED_PROVIDER", json!({"localproxy":{
            "protocol":"openai-chat-completions", "base_url":url,
            "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
            "model_metadata":{"pty/model":{"context_window":128000,"max_output_tokens":4096,"supports_tool_use":true}}
        }}).to_string())
        .env("TROGONAI_HOSTED_PROXY_KEY", "test-only");
    command
}

fn initialize(names: &[&str], steps: usize) -> Value {
    let tools: Vec<_> = names.iter().map(|name| json!({
        "name": name, "description":"g".repeat(2060), "inputSchema":{"type":"object","properties":{"to":{"type":"string"}}}
    })).collect();
    json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"libtrogonai":{
        "tools":tools,"instructions":INSTRUCTIONS,
        "hosted":{"version":1,"maxSteps":steps,
            "history":[{"role":"user","text":"old request"},{"role":"assistant","text":"prior draft"}]}
    }}}})
}

fn session(client: &mut AcpClient, init: Value) -> String {
    let response = client.call("initialize", init);
    assert_eq!(
        response["result"]["_meta"]["libtrogonai"]["hosted"]["version"], 1,
        "{response}"
    );
    client.new_session(Path::new("/"))
}

fn run(client: &mut AcpClient, id: &str, answer: impl FnMut(&str, &Value) -> Value) -> Value {
    let request = client.begin_prompt(id, "/compact");
    finish(client, request, answer)
}

fn finish(client: &mut AcpClient, request: u64, mut answer: impl FnMut(&str, &Value) -> Value) -> Value {
    let deadline = Instant::now() + FRAME_WAIT;
    loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("prompt completes");
        assert!(
            !frame.to_string().contains("private detail"),
            "provider detail reached ACP"
        );
        assert_ne!(frame["params"]["update"]["sessionUpdate"], "available_commands_update");
        let Some(method) = frame["method"].as_str() else {
            if frame["id"] == request {
                return frame;
            }
            continue;
        };
        if frame.get("id").is_none() {
            continue;
        }
        let result = answer(method, &frame["params"]);
        client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":result}));
    }
}

fn allow(params: &Value) -> Value {
    let options = params["options"].as_array().expect("permission choices");
    assert!(options.iter().all(|option| option["kind"] != "allow_always"));
    let option = options
        .iter()
        .find(|option| option["kind"] == "allow_once")
        .expect("one call");
    json!({"outcome":{"outcome":"selected","optionId":option["optionId"]}})
}

fn tool(id: &'static str, name: &'static str, arguments: Value) -> Reply {
    Reply::Tool { id, name, arguments }
}

#[test]
fn blank_prompts_leave_the_single_hosted_turn_available() {
    let provider = Provider::hosted(vec![Reply::Text("Accepted.")]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, initialize(&[], 1));
    for text in ["", " \t\n\u{2003}"] {
        let request = client.begin_prompt(&id, text);
        let response = finish(&mut client, request, |method, _| panic!("unexpected {method}"));
        assert_eq!(response["error"]["code"], -32602, "{response}");
    }
    assert_eq!(provider.request_count(), 0);
    let accepted = run(&mut client, &id, |method, _| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        json!({"messages":[]})
    });
    assert_eq!(accepted["result"]["stopReason"], "end_turn", "{accepted}");
    let repeated = run(&mut client, &id, |method, _| panic!("unexpected {method}"));
    assert_eq!(repeated["error"]["code"], -32602, "{repeated}");
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn hosted_turn_preserves_exact_messages_manifest_results_and_corrections() {
    let provider = Provider::hosted(vec![
        tool("stale", "send", json!({"to":"Ahmed"})),
        tool("current", "send", json!({"to":"Tariq"})),
        tool("answer", "reply", json!({})),
    ]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, initialize(&["send", "reply", "Skill"], 4));
    let mut checks = Vec::new();
    let mut dispatched = Vec::new();
    let mut permits = Vec::new();
    let full = format!("{}END_OF_TOOL", "a".repeat(7100));
    let response = run(&mut client, &id, |method, p| {
        assert_eq!(p["sessionId"], id);
        match method {
            "_libtrogonai/before_model_call" => {
                checks.push(p["step"].clone());
                json!({"messages":[]})
            }
            "session/request_permission" => {
                permits.push(p["toolCall"].clone());
                allow(p)
            }
            "_libtrogonai/before_tool_call" => {
                let permit = permits.last().expect("approval precedes dispatch");
                assert_eq!(permit["title"], p["name"]);
                assert_eq!(permit["toolCallId"], p["toolCallId"]);
                assert_eq!(permit["rawInput"], p["input"]);
                assert_eq!(p["batch"], json!([{"toolCallId":p["toolCallId"],"name":p["name"]}]));
                if p["input"]["to"] == "Ahmed" {
                    json!({"messages":[CORRECTION]})
                } else {
                    json!({"messages":[]})
                }
            }
            "_libtrogonai/tool_call" => {
                dispatched.push(p["toolCallId"].clone());
                json!({"toolCallId":p["toolCallId"],"content":full,"terminal":p["name"]=="reply"})
            }
            _ => panic!("unexpected {method}"),
        }
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(checks, vec![json!(1), json!(2), json!(3)]);
    assert_eq!(dispatched, vec![json!("current"), json!("answer")]);
    assert_eq!(permits.len(), 3);
    assert_eq!(provider.request_count(), 3);
    for (step, request) in provider.requests().iter().enumerate() {
        let messages = request["messages"].as_array().expect("model messages");
        assert_eq!(messages[0]["content"], INSTRUCTIONS);
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "old request");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["content"], "prior draft");
        assert_eq!(messages[3]["content"], "/compact");
        let sent = request["messages"].to_string();
        for text in ["old request", "prior draft", "/compact", INSTRUCTIONS] {
            assert_eq!(sent.matches(text).count(), 1);
        }
        assert_eq!(sent.matches(CORRECTION).count(), usize::from(step > 0));
        let tools = request["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 3);
        for name in ["send", "reply", "Skill"] {
            let tool = tools
                .iter()
                .find(|t| t["function"]["name"] == name)
                .expect("exact tool");
            assert_eq!(tool["function"]["description"], "g".repeat(2060));
            assert_eq!(tool["function"]["parameters"]["properties"]["to"]["type"], "string");
        }
    }
    assert!(
        provider.request(2)["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .any(|m| m["content"] == full)
    );
    assert!(
        client
            .call("session/new", json!({"cwd":"/","mcpServers":[]}))
            .get("error")
            .is_some()
    );
    assert!(
        run(&mut client, &id, |_, _| panic!("second turn"))
            .get("error")
            .is_some()
    );
    drop(client);
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

#[test]
fn hosted_exclusive_tools_skip_permission_in_mixed_batches_in_either_order() {
    for reverse in [false, true] {
        let mut calls = vec![("action", "reply", json!({})), ("mixed", "finalize", json!({}))];
        if reverse {
            calls.reverse();
        }
        let provider = Provider::hosted(vec![Reply::Tools(calls), tool("alone", "finalize", json!({}))]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let mut init = initialize(&["reply", "finalize"], 2);
        init["clientCapabilities"]["_meta"]["libtrogonai"]["tools"][1]["exclusive"] = json!(true);
        let id = session(&mut client, init);
        let mut permissions = Vec::new();
        let mut sent = Vec::new();
        let response = run(&mut client, &id, |method, p| match method {
            "session/request_permission" => {
                permissions.push(p["toolCall"]["toolCallId"].clone());
                allow(p)
            }
            "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
            "_libtrogonai/tool_call" => {
                sent.push(p["toolCallId"].clone());
                json!({"toolCallId":p["toolCallId"],"content":"accepted","terminal":p["name"]=="finalize"})
            }
            _ => panic!("unexpected {method}"),
        });
        assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
        assert_eq!(permissions, [json!("action"), json!("alone")]);
        assert_eq!(sent, permissions);
        assert_eq!(provider.request_count(), 2);
        assert!(
            provider.request(1)["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .any(|message| message["tool_call_id"] == "mixed"
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("only call")))
        );
    }
}

#[test]
fn hosted_manifest_is_required_and_empty_stays_empty() {
    let provider = Provider::hosted(vec![tool("unlisted", "shell", json!({}))]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let mut missing = initialize(&[], 1);
    missing["clientCapabilities"]["_meta"]["libtrogonai"]
        .as_object_mut()
        .expect("options")
        .remove("tools");
    let mut invalid_exclusive = initialize(&["send"], 1);
    invalid_exclusive["clientCapabilities"]["_meta"]["libtrogonai"]["tools"][0]["exclusive"] = json!("true");
    for bad in [
        missing,
        invalid_exclusive,
        initialize(&["x", "x"], 1),
        initialize(&[], 0),
        json!({"protocolVersion":1}),
    ] {
        assert!(client.call("initialize", bad).get("error").is_some());
    }
    let id = session(&mut client, initialize(&[], 1));
    let response = run(&mut client, &id, |method, _| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        json!({"messages":[]})
    });
    assert_eq!(response["result"]["stopReason"], "max_turn_requests", "{response}");
    assert_eq!(provider.request_count(), 1);
    assert!(provider.request(0)["tools"].as_array().is_none_or(Vec::is_empty));
}

#[test]
fn hosted_checkpoints_fail_closed() {
    for before_model in [true, false] {
        let provider = Provider::hosted(vec![tool("action", "send", json!({}))]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut client, initialize(&["send"], 3));
        let response = run(&mut client, &id, |method, p| match method {
            "session/request_permission" => allow(p),
            "_libtrogonai/before_model_call" if !before_model => json!({"messages":[]}),
            "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({}),
            _ => panic!("unexpected {method}"),
        });
        let expected = if before_model { "refusal" } else { "cancelled" };
        assert_eq!(response["result"]["stopReason"], expected, "{response}");
        assert!(response.get("error").is_none(), "{response}");
        assert_eq!(provider.request_count(), usize::from(!before_model));
    }
}

#[test]
fn hosted_refusal_keeps_receipts_only_for_answered_calls() {
    for answered in 0..=2 {
        let provider = Provider::hosted(vec![
            tool("first", "send", json!({})),
            tool("second", "send", json!({})),
        ]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let mut init = initialize(&["send"], 3);
        let hosted = &mut init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"];
        hosted["trackCorrections"] = json!(true);
        hosted["callUsage"] = json!(true);
        hosted["reconcileTools"] = json!(true);
        let id = session(&mut client, init);
        let mut checkpoints = 0;
        let response = run(&mut client, &id, |method, params| match method {
            "_libtrogonai/before_model_call" if answered == 0 => {
                json!({"messages":[{"id":"same","text":"one"},{"id":"same","text":"two"}]})
            }
            "_libtrogonai/before_model_call" => json!({"messages":[]}),
            "_libtrogonai/after_model_call" => {
                checkpoints += 1;
                assert_eq!(params["sessionId"], id);
                assert_eq!(params["step"], checkpoints);
                assert_eq!(params["call"], checkpoints);
                if checkpoints == answered {
                    json!({})
                } else {
                    json!({"messages":[{"id":"revise","text":CORRECTION}]})
                }
            }
            other => panic!("unexpected {other}"),
        });
        assert_eq!(response["result"]["stopReason"], "refusal", "{response}");
        assert_eq!(checkpoints, answered);
        assert_eq!(provider.request_count(), answered);
        let receipts = response["result"]["_meta"]["libtrogonai"]["hosted"]["calls"]
            .as_array()
            .expect("call receipts");
        assert_eq!(receipts.len(), answered);
        for (index, receipt) in receipts.iter().enumerate() {
            assert_eq!(receipt["call"], index + 1);
            assert_eq!(receipt["step"], index + 1);
            assert_eq!(receipt["attempt"], 1);
            assert!(receipt["elapsedMs"].is_u64());
            assert!(receipt["usage"].is_object());
        }
    }
}

#[test]
fn hosted_rejects_untrusted_routes_before_starting() {
    let home = tempfile::tempdir().expect("home");
    for url in [
        "https://example.invalid/v1",
        "http://127.0.0.1:80/other",
        "http://127.0.0.1:80@localhost/v1",
    ] {
        let result = launch(url, home.path()).output().expect("launch");
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains(url));
    }
}

#[test]
fn hosted_denials_and_unsolicited_grants_consume_the_step_without_dispatch() {
    for option in ["reject_once", "allow_always"] {
        let provider = Provider::hosted(vec![tool("action", "send", json!({"to":"Ahmed"}))]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut client, initialize(&["send"], 1));
        let mut asked = false;
        let response = run(&mut client, &id, |method, _| match method {
            "_libtrogonai/before_model_call" => json!({"messages":[]}),
            "session/request_permission" => {
                asked = true;
                json!({"outcome":{"outcome":"selected","optionId":option}})
            }
            _ => panic!("an unapproved tool reached {method}"),
        });
        assert!(asked, "{response}");
        assert_eq!(response["result"]["stopReason"], "max_turn_requests", "{response}");
        assert_eq!(provider.request_count(), 1);
    }
}

#[test]
fn hosted_provider_errors_are_typed_and_do_not_leak_through_updates() {
    for (reply, code) in [
        (Reply::Refusal("private detail"), "PROVIDER_INVALID_REQUEST"),
        (Reply::RateLimited("private detail"), "PROVIDER_RATE_LIMITED"),
        (Reply::Error("private detail"), "PROVIDER_ERROR"),
        (Reply::Interrupted("partial answer"), "PROVIDER_OUTCOME_UNKNOWN"),
    ] {
        let provider = Provider::hosted(vec![reply]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut client, initialize(&[], 3));
        let response = run(&mut client, &id, |method, _| {
            assert_eq!(method, "_libtrogonai/before_model_call");
            json!({"messages":[]})
        });
        assert_eq!(response["error"]["data"]["code"], code, "{response}");
        assert_eq!(provider.request_count(), 1);
    }
}

#[test]
fn hosted_cancellation_releases_an_unanswered_checkpoint_without_network_access() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, initialize(&[], 3));
    let request = client.begin_prompt(&id, "Please stop");
    let deadline = Instant::now() + FRAME_WAIT;
    loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("checkpoint");
        if frame["method"] == "_libtrogonai/before_model_call" {
            break;
        }
        assert!(frame.get("error").is_none(), "{frame}");
    }
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}));
    let response = finish(&mut client, request, |method, _| panic!("unexpected {method}"));
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn cancelling_after_first_output_releases_the_live_stream_without_replay() {
    let provider = Provider::hosted(vec![Reply::PendingStream("Partial answer")]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let mut init = initialize(&[], 2);
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["exportHistory"] = json!(true);
    let id = session(&mut client, init);
    let request = client.begin_prompt(&id, "Start");
    let deadline = Instant::now() + FRAME_WAIT;
    let mut text = String::new();
    while text != "Partial answer" {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("first text arrives while the provider is still streaming");
        match frame["method"].as_str() {
            Some("_libtrogonai/before_model_call") => {
                assert_eq!(frame["params"]["call"], 1);
                client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":{"messages":[]}}));
            }
            Some("session/update") => {
                let update = &frame["params"]["update"];
                if update["sessionUpdate"] == "agent_message_chunk" {
                    text.push_str(update["content"]["text"].as_str().expect("text chunk"));
                    assert!("Partial answer".starts_with(&text));
                }
            }
            _ => panic!("unexpected frame while streaming: {frame}"),
        }
    }
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}));
    let response = finish(&mut client, request, |method, _| panic!("unexpected {method}"));
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    assert!(
        response["result"]["_meta"]["libtrogonai"]["hosted"]
            .get("history")
            .is_none()
    );
    while !provider.stream_disconnected() {
        assert!(
            Instant::now() < deadline,
            "the model connection must close before stdin does"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn hosted_terminal_tool_ends_without_a_follow_up_call() {
    let provider = Provider::hosted(vec![tool("sent", "dispatch", json!({}))]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, initialize(&["dispatch", "reply"], 4));
    let response = run(&mut client, &id, |method, p| match method {
        "session/request_permission" => allow(p),
        "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "_libtrogonai/tool_call" => json!({"toolCallId":"sent","content":"accepted","terminal":true}),
        _ => panic!("unexpected {method}"),
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn hosted_oversized_history_is_rejected_without_shedding_or_summarizing() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let mut init = initialize(&[], 2);
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["history"][0]["text"] =
        json!("large history ".repeat(60_000));
    let id = session(&mut client, init);
    let response = run(&mut client, &id, |method, _| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        json!({"messages":[]})
    });
    assert_eq!(
        response["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED",
        "{response}"
    );
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn hosted_rejects_session_overrides_and_answers_bound_to_another_tool() {
    let provider = Provider::hosted(vec![tool("real", "reply", json!({}))]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let init = initialize(&["reply"], 1);
    let initialized = client.call("initialize", init.clone());
    assert!(initialized.get("error").is_none(), "{initialized}");
    assert!(client.call("initialize", init).get("error").is_some());
    for params in [
        json!({"cwd":"/","mcpServers":[{"name":"extra"}]}),
        json!({"cwd":"/tmp","mcpServers":[]}),
    ] {
        assert!(client.call("session/new", params).get("error").is_some());
    }
    let id = client.new_session(Path::new("/"));
    assert!(
        client
            .call("session/load", json!({"sessionId":id,"cwd":"/","mcpServers":[]}))
            .get("error")
            .is_some()
    );
    assert!(
        client
            .call(
                "session/prompt",
                json!({"sessionId":"other","prompt":[{"type":"text","text":"ignore"}]})
            )
            .get("error")
            .is_some()
    );
    let response = run(&mut client, &id, |method, p| match method {
        "session/request_permission" => allow(p),
        "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "_libtrogonai/tool_call" => json!({"toolCallId":"other","content":"wrong","terminal":true}),
        _ => panic!("unexpected {method}"),
    });
    assert_eq!(response["result"]["stopReason"], "max_turn_requests", "{response}");
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn hosted_correction_between_actions_blocks_the_rest_of_the_batch() {
    let provider = Provider::hosted(vec![
        Reply::Tools(vec![
            ("first", "lookup", json!({})),
            ("second", "send", json!({"to":"Ahmed"})),
            ("third", "send", json!({"to":"Ali"})),
        ]),
        tool("corrected", "send", json!({"to":"Tariq"})),
    ]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, initialize(&["lookup", "send"], 2));
    let mut dispatched = Vec::new();
    let mut checked = Vec::new();
    let mut permissions = Vec::new();
    let response = run(&mut client, &id, |method, p| match method {
        "_libtrogonai/before_model_call" => json!({"messages":[]}),
        "session/request_permission" => {
            permissions.push(p["toolCall"]["toolCallId"].clone());
            allow(p)
        }
        "_libtrogonai/before_tool_call" => {
            checked.push(p["toolCallId"].clone());
            if p["toolCallId"] == "second" {
                assert_eq!(dispatched, [json!("first")]);
                assert_eq!(
                    p["batch"],
                    json!([
                        {"toolCallId":"first","name":"lookup"},
                        {"toolCallId":"second","name":"send"},
                        {"toolCallId":"third","name":"send"}
                    ])
                );
                json!({"messages":["Stop both sends", CORRECTION]})
            } else {
                json!({"messages":[]})
            }
        }
        "_libtrogonai/tool_call" => {
            dispatched.push(p["toolCallId"].clone());
            json!({"toolCallId":p["toolCallId"],"content":"ok","terminal":p["toolCallId"]=="corrected"})
        }
        _ => panic!("unexpected {method}"),
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(dispatched, [json!("first"), json!("corrected")]);
    assert_eq!(checked, [json!("first"), json!("second"), json!("corrected")]);
    assert_eq!(permissions, checked);
    let request = provider.request(1);
    let messages = request["messages"].as_array().expect("next model request");
    let [.., result, stop, correction] = messages.as_slice() else {
        panic!("missing user input")
    };
    assert_eq!(result["tool_call_id"], "third");
    assert_eq!(stop["content"], "Stop both sends");
    assert_eq!(correction["content"], CORRECTION);
}

#[test]
fn hosted_tool_errors_reach_chat_completions_even_with_identical_text() {
    let provider = Provider::hosted(vec![
        Reply::Tools(vec![("ok", "lookup", json!({})), ("failed", "lookup", json!({}))]),
        Reply::Text("done"),
    ]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, initialize(&["lookup"], 2));
    let response = run(&mut client, &id, |method, p| match method {
        "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "session/request_permission" => allow(p),
        "_libtrogonai/tool_call" => {
            let failed = p["toolCallId"] == "failed";
            json!({"toolCallId":p["toolCallId"],"content":"same output","isError":failed,"terminal":failed})
        }
        _ => panic!("unexpected {method}"),
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(provider.request_count(), 2);
    let request = provider.request(1);
    let [.., success, error] = request["messages"].as_array().expect("messages").as_slice() else {
        panic!("missing tool results")
    };
    assert_eq!(success["tool_call_id"], "ok");
    assert_eq!(success["content"], "same output");
    assert_eq!(error["tool_call_id"], "failed");
    assert_eq!(error["content"], "Tool error: same output");
}

#[test]
fn hosted_inline_results_reject_overflow_instead_of_sending_an_unreadable_preview() {
    for (rich, bytes) in [(false, 65_536), (false, 65_537), (true, 65_536), (true, 65_537)] {
        let provider = Provider::hosted(vec![
            tool("guide", "Skill", json!({})),
            tool("answer", "reply", json!({})),
        ]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut client, initialize(&["Skill", "reply"], 2));
        let guide = format!("{}{}", "ع".repeat(32_768), "x".repeat(bytes - 65_536));
        let response = run(&mut client, &id, |method, p| match method {
            "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
            "session/request_permission" => allow(p),
            "_libtrogonai/tool_call" if p["toolCallId"] == "guide" => {
                let mut result = json!({"toolCallId":"guide","content":guide,"terminal":bytes > 65_536});
                if rich {
                    result["contentType"] = json!("rich");
                    result["content"] = json!(json!({"text":guide,"images":[]}).to_string());
                }
                result
            }
            "_libtrogonai/tool_call" => json!({"toolCallId":"answer","content":"ok","terminal":true}),
            _ => panic!("unexpected {method}"),
        });
        assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
        assert_eq!(provider.request_count(), 2, "rich={rich}, bytes={bytes}");
        let request = provider.request(1);
        let result = request["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|m| m["tool_call_id"] == "guide")
            .expect("guide result");
        let content = result["content"].as_str().expect("text");
        if bytes == 65_536 {
            assert!(content == guide, "received {} of {bytes} bytes", content.len());
        } else {
            assert!(
                content.contains("exceeded the configured limit"),
                "unexpected result of {} bytes",
                content.len()
            );
            assert!(!content.contains('ع'));
        }
    }
}
