use super::*;

fn expiry() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        + 300
}

fn stored_answer() -> Value {
    json!({"id":"resp_initial","status":"completed","store":true,"output":[
        {"type":"message","id":"msg_answer","role":"assistant","content":[{"type":"output_text","text":"The result is ready.","annotations":[]}]}
    ]})
}

fn scoped(names: &[&str]) -> Value {
    let mut init = initialize(names, 2);
    let options = &mut init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"];
    options["jsonResponses"] = json!(true);
    options["responseScope"] = json!("synthetic-thread-route-generation");
    options["exportHistory"] = json!(true);
    init
}

fn store(answer: Value) -> Value {
    let (command, _home, server) = responses_tests::fixture(vec![answer]);
    let mut client = AcpClient::start(command);
    let id = session(&mut client, scoped(&[]));
    let result = run(&mut client, &id, |method, _| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        json!({"messages":[],"responses":{"store":true,"expiresAt":expiry()}})
    });
    let requests = server.join().expect("provider");
    assert_eq!(requests[0]["store"], true);
    assert_eq!(result["result"]["stopReason"], "end_turn", "{result}");
    result["result"]["_meta"]["libtrogonai"]["hosted"].clone()
}

fn start() -> Value {
    let meta = store(stored_answer());
    assert_eq!(meta["responseCheckpoint"]["responseId"], "resp_initial");
    meta
}

#[test]
fn scoped_parent_replaces_only_the_unchanged_history_across_processes() {
    let meta = start();
    let mut init = scoped(&[]);
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["history"] = meta["history"].clone();
    let (command, _home, server) = responses_tests::fixture(vec![stored_answer()]);
    let mut client = AcpClient::start(command);
    let id = session(&mut client, init);
    let result = run(
        &mut client,
        &id,
        |_, _| json!({"messages":[],"responses":{"store":false,"parent":meta["responseCheckpoint"]}}),
    );
    assert_eq!(result["result"]["stopReason"], "end_turn", "{result}");
    assert!(
        result["result"]["_meta"]["libtrogonai"]["hosted"]
            .get("responseCheckpoint")
            .is_none()
    );
    let requests = server.join().expect("provider");
    assert_eq!(requests[0]["store"], false);
    assert_eq!(requests[0]["previous_response_id"], "resp_initial");
    assert_eq!(requests[0]["input"].as_array().expect("suffix").len(), 1);
}

#[test]
fn a_changed_parent_scope_history_or_instructions_cannot_reuse_a_response() {
    let meta = start();
    for variation in 0..6 {
        let mut init = scoped(&[]);
        let config = &mut init["clientCapabilities"]["_meta"]["libtrogonai"];
        config["hosted"]["history"] = meta["history"].clone();
        let mut parent = meta["responseCheckpoint"].clone();
        match variation {
            0 => config["hosted"]["responseScope"] = json!("rotated"),
            1 => config["hosted"]["history"][0]["text"] = json!("changed"),
            2 => config["instructions"] = json!("new policy"),
            3 => parent["expiresAt"] = json!(1),
            4 => parent["expiresAt"] = json!(expiry() + 600),
            _ => parent["responseId"] = json!("resp_changed"),
        }
        let (command, _home, server) = responses_tests::fixture(vec![]);
        let mut client = AcpClient::start(command);
        let id = session(&mut client, init);
        let result = run(
            &mut client,
            &id,
            |_, _| json!({"messages":[],"responses":{"store":false,"parent":parent}}),
        );
        assert_eq!(result["error"]["data"]["code"], "PROVIDER_INVALID_REQUEST", "{result}");
        server.join().expect("provider");
    }
}

#[test]
fn a_tool_result_can_continue_only_with_another_host_approval() {
    let (command, _home, server) = responses_tests::fixture(vec![
        json!({"id":"resp_call","status":"completed","store":true,"output":[
            {"id":"msg_lead","type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Checking."}]},
            {"id":"fc_lookup","type":"function_call","name":"lookup","call_id":"call_lookup","arguments":"{\"to\":\"name\"}"}
        ]}),
        stored_answer(),
    ]);
    let mut client = AcpClient::start(command);
    let id = session(&mut client, scoped(&["lookup"]));
    let result = run(&mut client, &id, |method, params| match method {
        "session/request_permission" => allow(params),
        "_libtrogonai/before_model_call" if params["call"] == 1 => {
            json!({"messages":[],"responses":{"store":true,"expiresAt":expiry()}})
        }
        "_libtrogonai/before_model_call" => {
            assert_eq!(params["responseCheckpoint"]["responseId"], "resp_call");
            json!({"messages":[],"responses":{"store":false,"parent":params["responseCheckpoint"]}})
        }
        "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "_libtrogonai/tool_call" => json!({"toolCallId":params["toolCallId"],"content":"ready"}),
        _ => panic!("unexpected method {method}"),
    });
    assert_eq!(result["result"]["stopReason"], "end_turn", "{result}");
    let history = result["result"]["_meta"]["libtrogonai"]["hosted"]["history"]
        .as_array()
        .expect("history");
    let lead = &history[history.len() - 3];
    assert_eq!(lead["phase"], "commentary");
    assert_eq!(lead["toolCalls"][0]["id"], "call_lookup");
    let requests = server.join().expect("provider");
    assert_eq!(requests[1]["previous_response_id"], "resp_call");
    assert_eq!(
        requests[1]["input"],
        json!([{"type":"function_call_output","call_id":"call_lookup","output":"ready"}])
    );
}

#[test]
fn storage_requires_an_explicit_unexpired_grant_and_provider_confirmation() {
    for grant in [json!({"store":true}), json!({"store":true,"expiresAt":1})] {
        let (command, _home, server) = responses_tests::fixture(vec![]);
        let mut client = AcpClient::start(command);
        let id = session(&mut client, scoped(&[]));
        let result = run(&mut client, &id, |_, _| json!({"messages":[],"responses":grant}));
        assert_eq!(result["error"]["data"]["code"], "PROVIDER_INVALID_REQUEST", "{result}");
        server.join().expect("provider");
    }
    let mut answer = stored_answer();
    answer["store"] = json!(false);
    let (command, _home, server) = responses_tests::fixture(vec![answer]);
    let mut client = AcpClient::start(command);
    let id = session(&mut client, scoped(&[]));
    let result = run(
        &mut client,
        &id,
        |_, _| json!({"messages":[],"responses":{"store":true,"expiresAt":expiry()}}),
    );
    assert_eq!(result["result"]["stopReason"], "end_turn", "{result}");
    assert!(
        result["result"]["_meta"]["libtrogonai"]["hosted"]
            .get("responseCheckpoint")
            .is_none()
    );
    assert_eq!(server.join().expect("provider")[0]["store"], true);
}

#[test]
fn hosted_replay_preserves_phases_with_and_without_a_stored_parent() {
    let mut answer = stored_answer();
    answer["output"][0]["phase"] = json!("final_answer");
    answer["output"][0]["content"][0]["logprobs"] = json!([]);
    answer["output"].as_array_mut().expect("output").insert(
        0,
        json!({
            "type":"message","id":"msg_first","role":"assistant","phase":"commentary",
            "content":[{"type":"output_text","text":"أتحقق."}]
        }),
    );
    let meta = store(answer);
    let history = meta["history"].as_array().expect("exported history");
    let commentary = &history[history.len() - 2];
    assert_eq!(commentary["phase"], "commentary");
    assert_eq!(commentary["text"], "أتحقق.");
    assert_eq!(history.last().expect("answer")["phase"], "final_answer");
    assert_eq!(meta["responseCheckpoint"]["responseId"], "resp_initial");
    for reuse in [false, true] {
        let mut init = scoped(&[]);
        init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["history"] = meta["history"].clone();
        let (command, _home, server) = responses_tests::fixture(vec![stored_answer()]);
        let mut client = AcpClient::start(command);
        let id = session(&mut client, init);
        let result = run(&mut client, &id, |_, _| {
            if reuse {
                json!({"messages":[],"responses":{"store":false,"parent":meta["responseCheckpoint"]}})
            } else {
                json!({"messages":[]})
            }
        });
        assert_eq!(result["result"]["stopReason"], "end_turn", "{result}");
        let request = &server.join().expect("provider")[0];
        let input = request["input"].as_array().expect("input");
        if reuse {
            assert_eq!(request["previous_response_id"], "resp_initial");
            assert_eq!(input.len(), 1);
        } else {
            assert_eq!(input[input.len() - 3]["phase"], "commentary");
            assert_eq!(input[input.len() - 2]["phase"], "final_answer");
            assert_eq!(input[input.len() - 3]["content"][0]["text"], "أتحقق.");
        }
    }
}

#[test]
fn hosted_replay_withholds_parents_for_lossy_messages() {
    let mut multipart = stored_answer();
    multipart["output"][0]["content"]
        .as_array_mut()
        .expect("parts")
        .push(json!({"type":"output_text","text":" Next."}));
    let meta = store(multipart);
    assert!(meta.get("responseCheckpoint").is_none(), "{meta}");
    assert_eq!(
        meta["history"].as_array().expect("history").last().expect("answer")["text"],
        "The result is ready. Next."
    );
    let mut annotated = stored_answer();
    annotated["output"][0]["content"][0]["annotations"] = json!([{"type":"url_citation"}]);
    let meta = store(annotated);
    assert!(meta.get("responseCheckpoint").is_none(), "{meta}");
}
