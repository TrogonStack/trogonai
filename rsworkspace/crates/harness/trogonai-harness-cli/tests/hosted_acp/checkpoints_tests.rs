use super::*;

fn tracking(steps: usize) -> Value {
    let mut init = initialize(&["send"], steps);
    let hosted = &mut init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"];
    hosted["trackCorrections"] = json!(true);
    hosted["callUsage"] = json!(true);
    hosted["exportHistory"] = json!(true);
    hosted["reconcileTools"] = json!(true);
    init
}

#[test]
fn acknowledged_input_is_not_repeated_and_late_input_stays_pending() {
    let provider = Provider::hosted(vec![tool("stale", "send", json!({})), Reply::Text("Revised.")]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, tracking(2));
    let correction = json!({"id":"new","text":CORRECTION});
    let mut checkpoints = 0;
    let response = run(&mut client, &id, |method, params| match method {
        "_libtrogonai/before_model_call" => json!({"messages":[correction]}),
        "_libtrogonai/after_model_call" => {
            checkpoints += 1;
            assert_eq!(params["sessionId"], id);
            assert_eq!(params["step"], checkpoints);
            assert_eq!(params["call"], checkpoints);
            if checkpoints == 1 {
                assert_eq!(params["toolCallIds"], json!(["stale"]));
                assert_eq!(params["receivedMessageIds"], json!(["new"]));
                json!({"messages":[{"id":"stop", "text":"Stop."}]})
            } else {
                assert_eq!(params["receivedMessageIds"], json!(["stop"]));
                assert_eq!(params["endedOnText"], true);
                json!({"messages":[{"id":"follow","text":"Is it done?"}]})
            }
        }
        other => panic!("unexpected {other}"),
    });
    let hosted = &response["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(checkpoints, 2, "{response}");
    assert_eq!(hosted["receivedMessageIds"], json!(["new", "stop"]));
    assert_eq!(hosted["pendingMessageIds"], json!(["follow"]));
    assert_eq!(hosted["calls"].as_array().expect("calls").len(), 2);
    let second = &hosted["calls"][1];
    assert_eq!(second["call"], 2);
    assert_eq!(second["step"], 2);
    assert_eq!(second["attempt"], 1);
    assert!(second["elapsedMs"].is_u64());
    assert!(second["usage"].is_object());
    assert_eq!(
        hosted["history"].to_string().matches(CORRECTION).count(),
        1,
        "{response}"
    );
    assert!(!hosted["history"].to_string().contains("Is it done?"));
    assert_eq!(provider.request_count(), 2);
}

#[test]
fn correction_after_the_last_permission_survives_the_step_limit() {
    let provider = Provider::hosted(vec![tool("stale", "send", json!({}))]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, tracking(1));
    let response = run(&mut client, &id, |method, params| match method {
        "_libtrogonai/before_model_call" | "_libtrogonai/after_model_call" => json!({"messages":[]}),
        "session/request_permission" => allow(params),
        "_libtrogonai/before_tool_call" => json!({"messages":[{"id":"cancel","text":"Stop."}]}),
        other => panic!("unexpected {other}"),
    });
    assert_eq!(response["result"]["stopReason"], "max_turn_requests", "{response}");
    let meta = &response["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(meta["receivedMessageIds"], json!([]));
    assert_eq!(meta["pendingMessageIds"], json!(["cancel"]));
    assert_eq!(meta["history"][4]["toolCallId"], "stale", "{response}");
    assert_eq!(meta["history"][4]["isError"], true);
    assert_eq!(provider.request_count(), 1);
}

#[test]
fn conflicting_message_identity_cannot_authorize_a_request() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, tracking(1));
    let response = run(&mut client, &id, |method, _| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        json!({"messages":[{"id":"id","text":"one"},{"id":"id","text":"two"}]})
    });
    assert_eq!(response["result"]["stopReason"], "refusal", "{response}");
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn missing_after_call_approval_does_not_dispatch_or_retry() {
    let provider = Provider::hosted(vec![tool("stale", "send", json!({}))]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut client, tracking(2));
    let response = run(&mut client, &id, |method, _| match method {
        "_libtrogonai/before_model_call" => json!({"messages":[]}),
        "_libtrogonai/after_model_call" => json!({}),
        other => panic!("unexpected {other}"),
    });
    assert_eq!(response["result"]["stopReason"], "refusal", "{response}");
    assert_eq!(provider.request_count(), 1);
}
