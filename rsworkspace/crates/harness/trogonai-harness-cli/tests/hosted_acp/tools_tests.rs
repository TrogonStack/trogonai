use std::io::Write;

use super::*;
use Interruption::*;

enum Interruption {
    Cancel,
    RpcError,
    NoResult,
    DuplicateStatus,
    WrongId,
    Oversize,
    Disconnect,
}

fn reconciled(steps: usize) -> Value {
    let mut init = initialize(&["send", "reply"], steps);
    let capabilities = &mut init["clientCapabilities"]["_meta"]["libtrogonai"];
    capabilities["hosted"]["reconcileTools"] = json!(true);
    capabilities["tools"][1]["exclusive"] = json!(true);
    init
}

#[test]
fn final_step_reports_skipped_reply_and_sibling_outcomes_in_model_order() {
    for reverse in [false, true] {
        let mut calls = vec![
            ("mixed", "reply", json!({})),
            ("sent", "send", json!({"to":"one"})),
            ("failed", "send", json!({"to":"two"})),
            ("denied", "send", json!({"to":"three"})),
        ];
        let mut expected = vec![
            json!({"toolCallId":"mixed", "name":"reply", "outcome":"skipped_exclusive"}),
            json!({"toolCallId":"sent", "name":"send", "outcome":"succeeded"}),
            json!({"toolCallId":"failed", "name":"send", "outcome":"failed"}),
            json!({"toolCallId":"denied", "name":"send", "outcome":"denied"}),
        ];
        if reverse {
            calls.reverse();
            expected.reverse();
        }
        let provider = Provider::hosted(vec![Reply::Tools(calls)]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut client, reconciled(1));
        let mut sent = Vec::new();
        let response = run(&mut client, &id, |method, params| match method {
            "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
            "session/request_permission" => {
                assert_eq!(params["toolCall"]["title"], "send");
                if params["toolCall"]["toolCallId"] == "denied" {
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}})
                } else {
                    allow(params)
                }
            }
            "_libtrogonai/tool_call" => {
                sent.push(params["toolCallId"].clone());
                json!({"toolCallId": params["toolCallId"], "content":"details", "isError":params["toolCallId"] == "failed"})
            }
            _ => panic!("unexpected {method}"),
        });
        assert_eq!(response["result"]["stopReason"], "max_turn_requests", "{response}");
        assert_eq!(
            response["result"]["_meta"]["libtrogonai"]["hosted"]["toolBatches"],
            json!([expected]),
            "{response}"
        );
        assert_eq!(sent.len(), 2);
        assert_eq!(provider.request_count(), 1);
    }
}

#[test]
fn invalid_or_unknown_dispatched_result_stops_all_remaining_work() {
    for invalid in [
        json!({}),
        json!({"toolCallId":"wrong","content":"ok"}),
        json!({"toolCallId":"sent","content":"ok","outcome":"unknown"}),
        json!({"toolCallId":"sent","content":"ok","isError":null}),
        json!({"toolCallId":"sent","content":"ok","terminal":true,"isError":true}),
        json!({"toolCallId":"sent","content":"ok","contentType":"unrecognized"}),
        json!({"toolCallId":"sent","content":"x".repeat(65_537),"terminal":true}),
        json!({"toolCallId":"sent","contentType":"rich","content":json!({"text":"x".repeat(65_537),"images":[]}).to_string()}),
        json!({"toolCallId":"sent","contentType":"rich","content":json!({"text":"ok","images":[{}]}).to_string()}),
    ] {
        let provider = Provider::hosted(vec![Reply::Tools(vec![
            ("sent", "send", json!({"to":"one"})),
            ("later", "send", json!({"to":"two"})),
        ])]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut client, reconciled(3));
        let mut dispatched = 0;
        let response = run(&mut client, &id, |method, params| match method {
            "_libtrogonai/before_model_call" => {
                assert_eq!(dispatched, 0);
                json!({"messages":[]})
            }
            "session/request_permission" => {
                assert_eq!(params["toolCall"]["toolCallId"], "sent");
                allow(params)
            }
            "_libtrogonai/before_tool_call" => json!({"messages":[]}),
            "_libtrogonai/tool_call" => {
                dispatched += 1;
                assert_eq!(params["toolCallId"], "sent");
                invalid.clone()
            }
            _ => panic!("unexpected {method}"),
        });
        assert_eq!(dispatched, 1);
        assert_eq!(provider.request_count(), 1);
        assert_eq!(
            response["error"]["data"],
            json!({"code":"TOOL_OUTCOME_UNKNOWN", "toolCallId":"sent", "toolBatches":[[
                {"toolCallId":"sent","name":"send","outcome":"unknown"},
                {"toolCallId":"later","name":"send","outcome":"not_dispatched"}
            ]]}),
            "{response}"
        );
    }
}

#[test]
fn missing_receipt_after_dispatch_is_unknown_even_on_cancel() {
    for interruption in [
        Cancel,
        RpcError,
        NoResult,
        DuplicateStatus,
        WrongId,
        Oversize,
        Disconnect,
    ] {
        let provider = Provider::hosted(vec![tool("sent", "send", json!({}))]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut client, reconciled(3));
        let request = client.begin_prompt(&id, "Send the message");
        let deadline = Instant::now() + FRAME_WAIT;
        loop {
            let frame = client
                .frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("dispatch");
            match frame["method"].as_str() {
                Some("session/request_permission") => client.allow_once(&frame),
                Some("_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call") => {
                    client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":{"messages":[]}}));
                }
                Some("_libtrogonai/tool_call") => {
                    match interruption {
                        Cancel => client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}})),
                        RpcError => client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32603,"message":"unavailable"}})),
                        NoResult => client.send(&json!({"jsonrpc":"2.0","id":frame["id"]})),
                        DuplicateStatus => {
                            let input=client.input.as_mut().expect("open input");
                            writeln!(input, r#"{{"jsonrpc":"2.0","id":{},"result":{{"toolCallId":"sent","content":"ok","isError":true,"isError":false}}}}"#,frame["id"]).expect("ambiguous receipt");
                            input.flush().expect("flush");
                        }
                        WrongId => client.send(&json!({"jsonrpc":"2.0","id":"wrong","result":{"toolCallId":"sent","content":"ok"}})),
                        Oversize => client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":{"toolCallId":"sent","content":"a".repeat(8*1024*1024)}})),
                        Disconnect => drop(client.input.take()),
                    }
                    break;
                }
                _ => assert!(frame.get("id").is_none(), "{frame}"),
            }
        }
        let response = finish(&mut client, request, |method, _| panic!("unexpected {method}"));
        assert_eq!(response["error"]["data"]["code"], "TOOL_OUTCOME_UNKNOWN", "{response}");
        assert_eq!(response["error"]["data"]["toolCallId"], "sent");
        assert_eq!(provider.request_count(), 1);
    }
}

#[test]
fn late_receipt_and_repeated_prompt_cannot_replay_a_cancelled_dispatch() {
    let provider = Provider::hosted(vec![Reply::Tools(vec![
        ("sent", "send", json!({"to":"one"})),
        ("later", "send", json!({"to":"two"})),
    ])]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, reconciled(3));
    let request = client.begin_prompt(&id, "Send the message");
    let deadline = Instant::now() + FRAME_WAIT;
    let dispatched = loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("dispatch");
        match frame["method"].as_str() {
            Some("session/request_permission") => client.allow_once(&frame),
            Some("_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call") => {
                client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":{"messages":[]}}));
            }
            Some("_libtrogonai/tool_call") => {
                assert_eq!(frame["params"]["toolCallId"], "sent");
                break frame["id"].clone();
            }
            _ => assert!(frame.get("id").is_none(), "{frame}"),
        }
    };
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}));
    let outcome = finish(&mut client, request, |method, _| panic!("unexpected {method}"));
    let receipt = &outcome["error"]["data"];
    assert_eq!(receipt["code"], "TOOL_OUTCOME_UNKNOWN", "{outcome}");
    assert_eq!(
        receipt["toolBatches"],
        json!([[
            {"toolCallId":"sent","name":"send","outcome":"unknown"},
            {"toolCallId":"later","name":"send","outcome":"not_dispatched"}
        ]])
    );
    client.send(&json!({"jsonrpc":"2.0","id":dispatched,"result":{"toolCallId":"sent","content":"ok"}}));
    let repeated = client.begin_prompt(&id, "Send the message");
    let rejected = finish(&mut client, repeated, |method, _| panic!("replayed {method}"));
    assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn correction_marks_only_pending_siblings_and_keeps_the_final_receipt() {
    let provider = Provider::hosted(vec![
        Reply::Tools(vec![
            ("sent", "send", json!({"to":"one"})),
            ("old", "send", json!({"to":"two"})),
            ("later", "send", json!({"to":"three"})),
            ("mixed", "reply", json!({})),
        ]),
        tool("final", "reply", json!({})),
    ]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, reconciled(2));
    let mut dispatched = Vec::new();
    let response = run(&mut client, &id, |method, params| match method {
        "_libtrogonai/before_model_call" => json!({"messages":[]}),
        "session/request_permission" => allow(params),
        "_libtrogonai/before_tool_call" if params["toolCallId"] == "old" => {
            json!({"messages":["Stop the remaining sends"]})
        }
        "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "_libtrogonai/tool_call" => {
            dispatched.push(params["toolCallId"].clone());
            json!({"toolCallId":params["toolCallId"], "content":"accepted", "terminal":params["name"] == "reply"})
        }
        _ => panic!("unexpected {method}"),
    });
    assert_eq!(dispatched, [json!("sent"), json!("final")]);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(
        response["result"]["_meta"]["libtrogonai"]["hosted"]["toolBatches"],
        json!([
            [
                {"toolCallId":"sent","name":"send","outcome":"succeeded"},
                {"toolCallId":"old","name":"send","outcome":"superseded"},
                {"toolCallId":"later","name":"send","outcome":"superseded"},
                {"toolCallId":"mixed","name":"reply","outcome":"skipped_exclusive"}
            ],
            [{"toolCallId":"final","name":"reply","outcome":"terminal"}]
        ]),
        "{response}"
    );
    assert_eq!(provider.request_count(), 2);
}

#[test]
fn tool_and_provider_errors_preserve_receipts_and_correction_identity_without_history() {
    for uncertain in [true, false] {
        let mut script = vec![tool("sent", "send", json!({}))];
        if !uncertain {
            script.push(Reply::RateLimited("private detail"));
        }
        let provider = Provider::hosted(script);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let mut init = reconciled(3);
        let settings = &mut init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"];
        settings["trackCorrections"] = json!(true);
        settings["exportHistory"] = json!(true);
        let id = session(&mut client, init);
        let mut sent = 0;
        let response = run(&mut client, &id, |method, params| match method {
            "_libtrogonai/before_model_call" if sent == 0 => {
                json!({"messages":[{"id":"read","text":"Send that one."}]})
            }
            "_libtrogonai/before_model_call" => json!({"messages":[{"id":"later","text":"What happened?"}]}),
            "_libtrogonai/after_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
            "session/request_permission" => allow(params),
            "_libtrogonai/tool_call" => {
                sent += 1;
                if uncertain {
                    json!({"toolCallId":"sent","outcome":"unknown"})
                } else {
                    json!({"toolCallId":"sent","content":"delivered"})
                }
            }
            _ => panic!("unexpected {method}"),
        });
        assert_eq!(sent, 1);
        let data = &response["error"]["data"];
        let hosted = &data["hosted"];
        assert_eq!(hosted["receivedMessageIds"], json!(["read"]), "{response}");
        assert!(hosted.get("history").is_none());
        if uncertain {
            assert_eq!(data["code"], "TOOL_OUTCOME_UNKNOWN");
            assert_eq!(data["toolCallId"], "sent");
            assert_eq!(hosted["pendingMessageIds"], json!([]));
            assert!(hosted.get("toolBatches").is_none());
            assert_eq!(data["toolBatches"][0][0]["outcome"], "unknown");
            assert_eq!(provider.request_count(), 1);
        } else {
            assert_eq!(data["code"], "PROVIDER_RATE_LIMITED");
            assert_eq!(hosted["pendingMessageIds"], json!(["later"]));
            assert_eq!(
                hosted["toolBatches"],
                json!([[{"name":"send","toolCallId":"sent","outcome":"succeeded"}]])
            );
            assert_eq!(provider.request_count(), 2);
        }
    }
}
