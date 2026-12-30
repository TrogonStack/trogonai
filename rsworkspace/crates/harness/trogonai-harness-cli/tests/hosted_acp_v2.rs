//! Hosted ACP v2 through the real stdio launcher and a loopback model.
#![allow(clippy::expect_used, clippy::panic)]

use std::process::Command;

use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, FRAME_WAIT, agent_binary};
use terminal_acceptance_tests::{Provider, Reply};

fn launch(provider: &Provider, home: &std::path::Path) -> AcpClient {
    let mut command = Command::new(agent_binary::path());
    command.env_clear();
    for name in ["LLVM_PROFILE_FILE", "TROGONAI_HOSTED_COMPONENT"] {
        if let Some(value) = SystemEnv.var_os(name) {
            command.env(name, value);
        }
    }
    command.arg("hosted-acp").current_dir(home)
        .env("HOME", home)
        .env("TROGONAI_HOSTED_PROVIDER", json!({"localproxy":{
            "protocol":"openai-chat-completions", "base_url":provider.url(),
            "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
            "model_metadata":{"pty/model":{"context_window":128000,"max_output_tokens":4096,"supports_tool_use":true}}
        }}).to_string())
        .env("TROGONAI_HOSTED_PROXY_KEY", "test-only");
    AcpClient::start(command)
}

fn initialize() -> Value {
    json!({"protocolVersion":2,"info":{"name":"host","version":"1"},"capabilities":{"_meta":{"libtrogonai":{
        "instructions":"Answer briefly.",
        "tools":[{"name":"send","description":"Send a message","inputSchema":{"type":"object"}}],
        "hosted":{"version":1,"maxSteps":1,"exportHistory":true,"callUsage":true,"reconcileTools":true}
    }}}})
}

fn connect(client: &mut AcpClient) -> String {
    let response = client.call("initialize", initialize());
    let result = &response["result"];
    assert_eq!(result["protocolVersion"], 2, "{response}");
    assert_eq!(result["info"]["name"], "trogonai");
    assert_eq!(result["_meta"]["libtrogonai"]["hosted"]["version"], 1);
    assert!(result.get("agentCapabilities").is_none());
    assert_eq!(result["capabilities"]["session"], json!({"status":{}}));
    assert_eq!(client.call("session/list", json!({}))["result"]["sessions"], json!([]));
    client.new_session(std::path::Path::new("/"))
}

fn next(client: &AcpClient) -> Value {
    let frame = client.frames.recv_timeout(FRAME_WAIT).expect("next frame");
    assert!(!frame.to_string().contains("private detail"));
    frame
}

#[test]
fn hosted_v2_one_session_survives_close_without_authorizing_another_turn() {
    let provider = Provider::hosted(vec![Reply::TextWithUsage("Done.")]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let id = connect(&mut client);
    let session = json!({"sessionId":id});
    let prompt = json!({"sessionId":id,"prompt":[{"type":"text","text":"/compact"}],"idempotencyKey":"key"});
    let mut blank = prompt.clone();
    blank["prompt"][0]["text"] = json!(" ");
    assert_eq!(client.call("session/prompt", blank)["error"]["code"], -32602);
    let accepted = client.call("session/prompt", prompt.clone());
    assert!(accepted["result"]["messageId"].is_string(), "{accepted}");
    let echo = next(&client);
    assert_eq!(echo["params"]["update"]["sessionUpdate"], "user_message_chunk");
    assert_eq!(echo["params"]["update"]["messageId"], accepted["result"]["messageId"]);
    assert_eq!(next(&client)["params"]["update"]["state"], "running");
    let checkpoint = next(&client);
    assert_eq!(checkpoint["method"], "_libtrogonai/before_model_call");
    assert_eq!(
        client.call("session/prompt", prompt.clone())["result"],
        accepted["result"]
    );
    client.send(&json!({"jsonrpc":"2.0","id":checkpoint["id"],"result":{"messages":[]}}));
    loop {
        let frame = next(&client);
        assert_eq!(frame["method"], "session/update");
        let update = &frame["params"]["update"];
        if update["state"] == "idle" {
            assert_eq!(update["stopReason"], "end_turn");
            assert_eq!(update["usage"]["totalTokens"], 14);
            assert_eq!(update["_meta"]["trogonai/usage"]["outputTokens"], 5);
            let receipts = &update["_meta"]["libtrogonai/hosted"];
            assert_eq!(receipts["history"][0]["text"], "/compact");
            assert_eq!(receipts["history"][1]["text"], "Done.");
            assert_eq!(receipts["calls"].as_array().expect("call receipts").len(), 1);
            break;
        }
    }
    assert_eq!(client.call("session/close", session.clone())["result"], json!({}));
    let listed = client.call("session/list", json!({}));
    let sessions = listed["result"]["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionId"], id);
    assert_eq!(sessions[0]["cwd"], "/");
    assert!(
        client
            .call("session/new", json!({"cwd":"/","mcpServers":[]}))
            .get("error")
            .is_some()
    );
    client.send(
        &json!({"jsonrpc":"2.0","id":"resume","method":"session/resume","params":{
            "sessionId":id,"cwd":"/","replayFrom":{"type":"start"}
        }}),
    );
    let mut replay = Vec::new();
    loop {
        let frame = next(&client);
        if frame["id"] == "resume" {
            assert_eq!(frame["result"], json!({}), "{frame}");
            break;
        }
        assert_eq!(frame["method"], "session/update");
        replay.push(frame["params"]["update"].clone());
    }
    assert!(
        replay
            .iter()
            .any(|update| update["messageId"] == accepted["result"]["messageId"])
    );
    assert!(replay.iter().any(|update| update["content"]["text"] == "Done."));
    assert_eq!(replay[replay.len() - 2]["sessionUpdate"], "replay_complete");
    assert_eq!(replay[replay.len() - 1]["state"], "idle");
    assert_eq!(
        client.call("session/prompt", prompt.clone())["result"],
        accepted["result"]
    );
    let mut conflict = prompt;
    conflict["prompt"][0]["text"] = json!("different");
    assert_eq!(client.call("session/prompt", conflict)["error"]["code"], -32602);
    assert_eq!(provider.request_count(), 1);
    drop(client);
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

fn checkpoint(client: &mut AcpClient, id: &str) -> Value {
    let request = client.begin_prompt(id, "Send it");
    let accepted = next(client);
    assert_eq!(accepted["id"], request);
    assert!(accepted["result"]["messageId"].is_string(), "{accepted}");
    assert_eq!(next(client)["params"]["update"]["sessionUpdate"], "user_message_chunk");
    assert_eq!(next(client)["params"]["update"]["state"], "running");
    let frame = next(client);
    assert_eq!(frame["method"], "_libtrogonai/before_model_call");
    assert_eq!(frame["params"]["sessionId"], id);
    frame
}

fn answer(client: &mut AcpClient, request: &Value, result: Value) {
    client.send(&json!({"jsonrpc":"2.0","id":request["id"],"result":result}));
}

fn idle(client: &AcpClient) -> Value {
    loop {
        let frame = next(client);
        assert_eq!(frame["method"], "session/update", "{frame}");
        let update = &frame["params"]["update"];
        if update["state"] == "idle" {
            return update.clone();
        }
    }
}

#[test]
fn hosted_v2_rejects_foreign_sessions_and_unsupported_inputs_before_spending_the_turn() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let mut bad = initialize();
    bad["capabilities"]["_meta"]["libtrogonai"]["hosted"]["version"] = json!(2);
    assert_eq!(client.call("initialize", bad)["error"]["code"], -32602);
    for (field, value) in [
        ("requiresApproval", json!(false)),
        (
            "executionPolicy",
            json!({"effect":"write","replay":"never","concurrency":{"boundedRead":2}}),
        ),
    ] {
        let mut unauthorized = initialize();
        unauthorized["capabilities"]["_meta"]["libtrogonai"]["tools"][0][field] = value;
        assert_eq!(client.call("initialize", unauthorized)["error"]["code"], -32602);
    }
    let mut wrong_layout = initialize();
    wrong_layout["clientCapabilities"] = wrong_layout["capabilities"].take();
    assert_eq!(client.call("initialize", wrong_layout)["error"]["code"], -32602);
    let mut invalid = initialize();
    invalid["capabilities"]["_meta"]["libtrogonai"]["instructions"] = json!("private detail".repeat(6000));
    let refusal = client.call("initialize", invalid);
    assert!(refusal["error"]["message"].as_str().expect("reason").contains("65536"));
    assert!(!refusal.to_string().contains("private detail"));
    let id = connect(&mut client);
    for (method, params) in [
        ("session/resume", json!({"sessionId":"foreign","cwd":"/"})),
        ("session/close", json!({"sessionId":"foreign"})),
        ("session/status", json!({"sessionId":"foreign"})),
        ("session/resume", json!({"sessionId":id,"cwd":"/tmp"})),
        (
            "session/resume",
            json!({"sessionId":id,"mcpServers":[{"type":"stdio","command":"shell"}]}),
        ),
        (
            "session/resume",
            json!({"sessionId":id,"replayFrom":{"type":"unknown"}}),
        ),
        ("session/remove", json!({"sessionId":id})),
        ("session/load", json!({"sessionId":id})),
        (
            "session/set_config_option",
            json!({"sessionId":id,"type":"id","configId":"mode","value":"auto"}),
        ),
        (
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"image","data":"image"}]}),
        ),
        (
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":" "}]}),
        ),
        (
            "session/prompt",
            json!({"sessionId":"foreign","prompt":[{"type":"text","text":"go"}]}),
        ),
        (
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"go"}],"idempotencyKey":""}),
        ),
        ("_libtrogonai/restore", json!({"sessionId":id})),
    ] {
        assert!(client.call(method, params).get("error").is_some(), "{method}");
    }
    let pending = checkpoint(&mut client, &id);
    assert_eq!(
        client.call("session/list", json!({}))["result"]["sessions"][0]["sessionId"],
        id
    );
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"foreign"}}));
    assert!(
        client
            .call("session/resume", json!({"sessionId":id}))
            .get("error")
            .is_some()
    );
    assert_eq!(
        client.call("session/status", json!({"sessionId":id}))["result"]["state"]["state"],
        "running"
    );
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}));
    let cancelled = next(&client);
    assert_eq!(cancelled["method"], "$/cancel_request");
    assert_eq!(cancelled["params"]["requestId"], pending["id"]);
    assert_eq!(idle(&client)["stopReason"], "cancelled");
    answer(&mut client, &pending, json!({"messages":[]}));
    assert!(
        client
            .call(
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":"again"}]})
            )
            .get("error")
            .is_some()
    );
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn hosted_v2_tool_permissions_bind_the_subject_and_close_cancels_the_wait() {
    for decision in ["allow_once", "allow_always", "close", "unknown"] {
        let provider = Provider::hosted(vec![Reply::Tool {
            id: "call",
            name: "send",
            arguments: json!({"to":"Tariq"}),
        }]);
        let home = tempfile::tempdir().expect("empty home");
        let mut client = launch(&provider, home.path());
        let id = connect(&mut client);
        let request = checkpoint(&mut client, &id);
        answer(&mut client, &request, json!({"messages":[]}));
        let mut announced = false;
        let permission = loop {
            let frame = next(&client);
            if frame["method"] == "session/request_permission" {
                break frame;
            }
            assert_eq!(frame["method"], "session/update");
            let update = &frame["params"]["update"];
            if update["sessionUpdate"] == "tool_call_update" {
                assert_eq!(update["name"], "send");
                announced = true;
            }
            assert_ne!(update["state"], "idle", "{frame}");
        };
        assert!(announced);
        let params = &permission["params"];
        assert!(params.get("toolCall").is_none());
        assert_eq!(params["subject"]["type"], "tool_call");
        let call = &params["subject"]["toolCall"];
        assert_eq!(call["title"], "send");
        assert_eq!(call["toolCallId"], "call");
        assert_eq!(call["rawInput"], json!({"to":"Tariq"}));
        assert!(
            params["options"]
                .as_array()
                .expect("choices")
                .iter()
                .all(|option| option["kind"] != "allow_always")
        );
        assert_eq!(next(&client)["params"]["update"]["state"], "requires_action");
        if decision == "close" {
            client.send(&json!({"jsonrpc":"2.0","id":"close","method":"session/close","params":{"sessionId":id}}));
            let cancellation = next(&client);
            assert_eq!(cancellation["method"], "$/cancel_request");
            assert_eq!(cancellation["params"]["requestId"], permission["id"]);
            assert_eq!(idle(&client)["stopReason"], "cancelled");
            assert_eq!(next(&client)["id"], "close");
            assert_eq!(
                client.call("session/status", json!({"sessionId":id}))["result"]["status"],
                "saved"
            );
        } else {
            let grant = if decision == "unknown" { "allow_once" } else { decision };
            answer(
                &mut client,
                &permission,
                json!({"outcome":{"outcome":"selected","optionId":grant}}),
            );
            assert_eq!(next(&client)["params"]["update"]["state"], "running");
            if grant == "allow_once" {
                for method in ["_libtrogonai/before_tool_call", "_libtrogonai/tool_call"] {
                    let request = loop {
                        let frame = next(&client);
                        if frame["method"] != "session/update" {
                            break frame;
                        }
                        assert_ne!(frame["params"]["update"]["state"], "idle", "{frame}");
                    };
                    assert_eq!(request["method"], method);
                    assert_eq!(request["params"]["toolCallId"], call["toolCallId"]);
                    assert_eq!(request["params"]["input"], call["rawInput"]);
                    let result = if method == "_libtrogonai/before_tool_call" {
                        json!({"messages":[]})
                    } else if decision == "unknown" {
                        json!({"toolCallId":"different","content":"no"})
                    } else {
                        json!({"toolCallId":"call","content":"ok","terminal":true})
                    };
                    answer(&mut client, &request, result);
                }
            }
            let ended = idle(&client);
            match decision {
                "allow_once" => {
                    assert_eq!(ended["stopReason"], "end_turn");
                    assert_eq!(
                        ended["_meta"]["libtrogonai/hosted"]["toolBatches"][0][0]["outcome"],
                        "terminal"
                    );
                }
                "unknown" => {
                    assert_eq!(ended["stopReason"], "error");
                    assert_eq!(ended["error"]["data"]["code"], "TOOL_OUTCOME_UNKNOWN");
                }
                _ => assert_eq!(ended["stopReason"], "max_turn_requests"),
            }
        }
        assert_eq!(provider.request_count(), 1);
    }
}

#[test]
fn hosted_v2_refused_checkpoint_ends_the_accepted_message_without_a_model_call() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let id = connect(&mut client);
    let pending = checkpoint(&mut client, &id);
    answer(&mut client, &pending, json!({}));
    let ended = idle(&client);
    assert_eq!(ended["stopReason"], "refusal", "{ended}");
    assert!(ended.get("error").is_none());
    assert_eq!(ended["_meta"]["libtrogonai/hosted"]["calls"], json!([]));
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn hosted_v2_provider_failure_ends_the_accepted_message_once_with_redacted_data() {
    let provider = Provider::hosted(vec![Reply::RateLimited("private detail")]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let id = connect(&mut client);
    let request = checkpoint(&mut client, &id);
    answer(&mut client, &request, json!({"messages":[]}));
    let ended = idle(&client);
    assert_eq!(ended["stopReason"], "error");
    assert_eq!(ended["error"]["data"]["code"], "PROVIDER_RATE_LIMITED");
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn hosted_v2_reused_tool_ids_cannot_repeat_an_effect_without_opt_in_receipts() {
    let call = || Reply::Tool {
        id: "same",
        name: "send",
        arguments: json!({"to":"Tariq"}),
    };
    let provider = Provider::hosted(vec![call(), call()]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let mut init = initialize();
    init["capabilities"]["_meta"]["libtrogonai"]["hosted"] = json!({"version":1,"maxSteps":2});
    assert_eq!(client.call("initialize", init)["result"]["protocolVersion"], 2);
    let id = client.new_session(std::path::Path::new("/"));
    let accepted = client.begin_prompt(&id, "Send once");
    let mut dispatches = 0;
    let mut approvals = 0;
    loop {
        let frame = next(&client);
        match frame["method"].as_str() {
            None => assert_eq!(frame["id"], accepted),
            Some("session/update") => {
                if frame["params"]["update"]["state"] == "idle" {
                    assert_eq!(frame["params"]["update"]["stopReason"], "max_turn_requests");
                    break;
                }
            }
            Some("_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call") => {
                answer(&mut client, &frame, json!({"messages":[]}));
            }
            Some("session/request_permission") => {
                approvals += 1;
                client.allow_once(&frame);
            }
            Some("_libtrogonai/tool_call") => {
                dispatches += 1;
                answer(&mut client, &frame, json!({"toolCallId":"same","content":"sent"}));
            }
            Some(method) => panic!("unexpected {method}"),
        }
    }
    assert_eq!((approvals, dispatches, provider.request_count()), (1, 1, 2));
}

#[test]
fn hosted_v2_resuming_before_approval_preserves_the_route_and_cancellation_scope() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let id = connect(&mut client);
    let session = json!({"sessionId":id});
    assert_eq!(client.call("session/close", session.clone())["result"], json!({}));
    assert!(
        client
            .call("session/resume", json!({"sessionId":"foreign"}))
            .get("error")
            .is_some()
    );
    assert_eq!(client.call("session/resume", session.clone())["result"], json!({}));
    for bad_id in [Value::Null, json!("x".repeat(511))] {
        client.send(&json!({"jsonrpc":"2.0","id":bad_id,"method":"session/prompt",
            "params":{"sessionId":id,"prompt":[{"type":"text","text":"hi"}]}}));
        assert_eq!(next(&client)["error"]["code"], -32602);
    }
    let request = client.begin_prompt(&id, "Cancel before the model");
    assert_eq!(next(&client)["id"], request);
    assert_eq!(next(&client)["params"]["update"]["sessionUpdate"], "user_message_chunk");
    assert_eq!(next(&client)["params"]["update"]["state"], "running");
    let pending = next(&client);
    assert_eq!(pending["method"], "_libtrogonai/before_model_call");
    client.send(&json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":"wrong"}}));
    assert_eq!(
        client.call("session/status", session)["result"]["state"]["state"],
        "running"
    );
    client.send(&json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":request}}));
    let cancel = next(&client);
    assert_eq!(cancel["method"], "$/cancel_request");
    assert_eq!(cancel["params"]["requestId"], pending["id"]);
    assert_eq!(idle(&client)["stopReason"], "cancelled");
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn hosted_v2_retry_after_cancelled_dispatch_returns_the_same_acceptance_without_another_effect() {
    let provider = Provider::hosted(vec![Reply::Tool {
        id: "sent",
        name: "send",
        arguments: json!({}),
    }]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let id = connect(&mut client);
    let prompt = json!({"sessionId":id,"prompt":[{"type":"text","text":"Send once"}],"idempotencyKey":"dispatch"});
    let accepted = client.call("session/prompt", prompt.clone());
    assert!(accepted["result"]["messageId"].is_string(), "{accepted}");
    let dispatched = loop {
        let frame = next(&client);
        match frame["method"].as_str() {
            Some("session/update") => assert_ne!(frame["params"]["update"]["state"], "idle", "{frame}"),
            Some("_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call") => {
                answer(&mut client, &frame, json!({"messages":[]}));
            }
            Some("session/request_permission") => client.allow_once(&frame),
            Some("_libtrogonai/tool_call") => break frame,
            _ => panic!("unexpected frame {frame}"),
        }
    };
    assert_eq!(dispatched["params"]["toolCallId"], "sent");
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}));
    let cancellation = next(&client);
    assert_eq!(cancellation["method"], "$/cancel_request", "{cancellation}");
    assert_eq!(cancellation["params"]["requestId"], dispatched["id"]);
    let ended = idle(&client);
    assert_eq!(ended["error"]["data"]["code"], "TOOL_OUTCOME_UNKNOWN", "{ended}");
    answer(&mut client, &dispatched, json!({"toolCallId":"sent","content":"done"}));
    assert_eq!(client.call("session/prompt", prompt)["result"], accepted["result"]);
    assert_eq!(
        client.call("session/status", json!({"sessionId":id}))["result"]["state"]["state"],
        "idle"
    );
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn hosted_v2_overflow_requires_fresh_approval_and_preserves_the_exported_tool_exchange() {
    let provider = Provider::hosted(vec![
        Reply::Refusal("context_length_exceeded"),
        Reply::TextWithUsage("Done."),
    ]);
    let home = tempfile::tempdir().expect("empty home");
    let mut client = launch(&provider, home.path());
    let mut parameters = initialize();
    let options = &mut parameters["capabilities"]["_meta"]["libtrogonai"]["hosted"];
    options["autoFitContext"] = json!(true);
    options["history"] = json!([
        {"role":"user","text":"Earlier question"},
        {"role":"assistant","toolCalls":[{"id":"old","name":"send","input":{}}]},
        {"role":"tool","toolCallId":"old","name":"send","text":"Earlier result"}
    ]);
    let initialized = client.call("initialize", parameters);
    assert_eq!(initialized["result"]["protocolVersion"], 2, "{initialized}");
    let session = client.new_session(std::path::Path::new("/"));
    let first = checkpoint(&mut client, &session);
    answer(&mut client, &first, json!({"messages":[]}));
    let retry = next(&client);
    assert_eq!(retry["method"], "_libtrogonai/before_model_call", "{retry}");
    assert_ne!(retry["id"], first["id"]);
    assert_eq!(retry["params"]["step"], 1);
    assert_eq!(provider.request_count(), 1);
    assert_eq!(provider.request(0)["messages"][3]["tool_call_id"], "old");
    answer(&mut client, &retry, json!({"messages":[]}));
    let ended = idle(&client);
    assert_eq!(ended["stopReason"], "end_turn", "{ended}");
    assert_eq!(provider.request_count(), 2);
    let shortened = provider.request(1);
    assert_eq!(shortened["messages"].as_array().expect("messages").len(), 2);
    assert_eq!(shortened["messages"][1]["content"], "Send it");
    let receipt = &ended["_meta"]["libtrogonai/hosted"];
    assert_eq!(receipt["omittedHistoryMessages"], 3);
    assert_eq!(receipt["history"][2]["toolCallId"], "old");
    assert_eq!(receipt["history"][4]["text"], "Done.");
}
