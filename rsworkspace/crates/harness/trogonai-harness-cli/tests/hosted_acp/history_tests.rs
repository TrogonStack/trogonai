use super::*;

fn with_history(history: Value) -> Value {
    let mut init = initialize(&[], 1);
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["history"] = history;
    init
}

#[test]
fn hosted_history_rejects_invalid_calls_and_out_of_order_results_before_dispatch() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let first = json!({"id":"a","name":"lookup","input":{}});
    let second = json!({"id":"b","name":"lookup","input":{}});
    let batch = json!({"role":"assistant","toolCalls":[first,second]});
    let result = json!({"role":"tool","toolCallId":"a","name":"lookup","text":"A"});
    let other = json!({"role":"tool","toolCallId":"b","name":"lookup","text":"B"});
    for invalid in [
        json!([{"role":"system","text":"smuggled"}]),
        json!([{"role":"assistant"}]),
        json!([{"role":"assistant","toolCalls":[{"id":"a","name":"lookup","input":[]}]}, result]),
        json!([{"role":"assistant","toolCalls":[first,first]},result,result]),
        json!([result]),
        json!([batch, result]),
        json!([batch, other, result]),
        json!([batch, result, result]),
        json!([batch,result,{"role":"user","text":"interrupt"},other]),
        json!([batch,result,{"role":"tool","toolCallId":"b","name":"send","text":"B"}]),
        json!([batch,result,{"role":"tool","toolCallId":"b","name":"lookup","text":"B","isError":true,"status":"success"}]),
        json!([batch,result,{"role":"tool","toolCallId":"b","name":"lookup","text":"B","images":[{"mimeType":"image/png","data":"invalid"}]}]),
    ] {
        let response = client.call("initialize", with_history(invalid.clone()));
        assert_eq!(response["error"]["code"], -32602, "{invalid}: {response}");
    }
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn hosted_history_round_trip_preserves_tool_pairs_without_executing_old_calls() {
    let provider = Provider::hosted(vec![
        Reply::Tools(vec![
            ("a", "lookup", json!({"nested":{"to":["ليلى",true]}})),
            ("b", "lookup", json!({})),
        ]),
        Reply::Text("I checked."),
        Reply::Text("Still waiting."),
    ]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let mut init = initialize(&["lookup"], 2);
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["exportHistory"] = json!(true);
    let id = session(&mut client, init);
    let response = run(&mut client, &id, |method, params| match method {
        "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "session/request_permission" => allow(params),
        "_libtrogonai/tool_call" => json!({
            "toolCallId":params["toolCallId"],"content":"same text","isError":params["toolCallId"]=="b"
        }),
        _ => panic!("unexpected {method}"),
    });
    let history = &response["result"]["_meta"]["libtrogonai"]["hosted"]["history"];
    assert_eq!(
        history[3]["toolCalls"][0]["input"],
        json!({"nested":{"to":["ليلى",true]}}),
        "{response}"
    );
    assert_eq!(history[4]["isError"], false);
    assert_eq!(history[5]["isError"], true);
    assert_eq!(history[6]["text"], "I checked.");
    drop(client);

    let mut resumed = AcpClient::start(launch(provider.url(), home.path()));
    let id = session(&mut resumed, with_history(history.clone()));
    let request = resumed.begin_prompt(&id, "Any news?");
    let response = finish(&mut resumed, request, |method, _| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        json!({"messages":[]})
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert!(
        response["result"]["_meta"]["libtrogonai"]["hosted"]
            .get("history")
            .is_none()
    );
    assert_eq!(provider.request_count(), 3);
    let previous = provider.request(1);
    let replay = provider.request(2);
    let original = previous["messages"].as_array().expect("earlier request");
    let sent = replay["messages"].as_array().expect("replay");
    assert_eq!(&sent[..original.len()], original);
    assert_eq!(sent[original.len()]["content"], "I checked.");
    assert_eq!(sent[original.len() + 1]["content"], "Any news?");
    assert!(replay["tools"].as_array().is_none_or(Vec::is_empty));
}

#[test]
fn hosted_history_replays_ordered_inline_images_even_after_the_tool_is_removed() {
    let provider = Provider::hosted(vec![Reply::Text("I see both images.")]);
    let home = tempfile::tempdir().expect("home");
    let mut command = launch(provider.url(), home.path());
    let definition = command
        .get_envs()
        .find(|(key, _)| *key == "TROGONAI_HOSTED_PROVIDER")
        .and_then(|(_, value)| value?.to_str())
        .expect("fixture provider");
    let mut definition: Value = serde_json::from_str(definition).expect("fixture definition");
    definition["localproxy"]["model_metadata"]["pty/model"]["supports_vision"] = json!(true);
    command.env("TROGONAI_HOSTED_PROVIDER", definition.to_string());
    let mut client = AcpClient::start(command);
    let images = json!([
        {"mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg=="},
        {"mimeType":"image/gif","data":"R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="}
    ]);
    let mut init = with_history(json!([
        {"role":"user","text":"Open both pictures."},
        {"role":"assistant","text":"Checking.","toolCalls":[{"id":"image","name":"read_page","input":{}}]},
        {"role":"tool","toolCallId":"image","name":"read_page","text":"two pictures","images":images},
        {"role":"assistant","text":"I have them."}
    ]));
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["exportHistory"] = json!(true);
    let id = session(&mut client, init);
    let response = run(&mut client, &id, |method, _| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        json!({"messages":[]})
    });
    assert_eq!(
        response["result"]["_meta"]["libtrogonai"]["hosted"]["history"][2]["images"], images,
        "{response}"
    );
    let sent = provider.request(0);
    assert_eq!(sent["messages"][2]["content"], "Checking.");
    assert_eq!(sent["messages"][3]["content"], "two pictures");
    for (index, image) in images.as_array().expect("images").iter().enumerate() {
        let url = format!(
            "data:{};base64,{}",
            image["mimeType"].as_str().expect("mime"),
            image["data"].as_str().expect("data")
        );
        assert_eq!(sent["messages"][4]["content"][index]["image_url"]["url"], url);
    }
}

#[test]
fn hosted_history_larger_live_limit_preserves_arabic_results_across_processes() {
    for rich in [false, true] {
        let provider = Provider::hosted(vec![
            tool("guide", "Skill", json!({})),
            Reply::Text("Read the guide."),
            Reply::Text("The guide is still here."),
        ]);
        let home = tempfile::tempdir().expect("home");
        let mut client = AcpClient::start(launch(provider.url(), home.path()));
        let mut init = initialize(&["Skill"], 2);
        let settings = &mut init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"];
        settings["maxToolResultBytes"] = json!(131_072);
        settings["exportHistory"] = json!(true);
        let id = session(&mut client, init);
        let guide = "ع".repeat(35_000);
        assert_eq!(guide.len(), 70_000);
        let response = run(&mut client, &id, |method, params| match method {
            "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
            "session/request_permission" => allow(params),
            "_libtrogonai/tool_call" if rich => json!({
                "toolCallId":"guide","contentType":"rich","content":json!({"text":guide,"images":[]}).to_string()
            }),
            "_libtrogonai/tool_call" => json!({"toolCallId":"guide","content":guide}),
            _ => panic!("unexpected {method}"),
        });
        assert_eq!(response["result"]["stopReason"], "end_turn");
        let history = &response["result"]["_meta"]["libtrogonai"]["hosted"]["history"];
        assert!(
            history[4]["text"] == guide,
            "expected entire exported guide, rich={rich}"
        );
        drop(client);
        let mut resumed = AcpClient::start(launch(provider.url(), home.path()));
        let id = session(&mut resumed, with_history(history.clone()));
        let request = resumed.begin_prompt(&id, "What is the next step?");
        let response = finish(&mut resumed, request, |method, _| {
            assert_eq!(method, "_libtrogonai/before_model_call");
            json!({"messages":[]})
        });
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert_eq!(provider.request_count(), 3);
        for index in [1, 2] {
            let request = provider.request(index);
            let messages = request["messages"].as_array().expect("request messages");
            let result = messages
                .iter()
                .find(|message| message["tool_call_id"] == "guide")
                .expect("guide");
            assert!(
                result["content"] == guide,
                "missing guide bytes, rich={rich}, request={index}"
            );
        }
    }
}

#[test]
fn hosted_history_refuses_live_limits_over_half_a_mebibyte_before_dispatch() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let mut init = initialize(&["Skill"], 2);
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["maxToolResultBytes"] = json!(524_289);
    assert_eq!(client.call("initialize", init)["error"]["code"], -32602);
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn hosted_history_preflight_identifies_oversized_fields_without_echoing_contents() {
    let provider = Provider::hosted(vec![]);
    let home = tempfile::tempdir().expect("home");
    let mut client = AcpClient::start(launch(provider.url(), home.path()));
    let marker = "PRIVATE-REJECTED-INPUT";
    let long = format!("{marker}{}", "ع".repeat(32_768));
    let incomplete = json!([{"role":"assistant","toolCalls":[{"id":"a","name":"lookup","input":{"to":marker}}]}]);
    let mut oversized = incomplete.clone();
    oversized.as_array_mut().expect("history").push(json!({
        "role":"tool","toolCallId":"a","name":"lookup","text":format!("{marker}{}", "س".repeat(262_144))
    }));
    for (pointer, value, field) in [
        ("/instructions", json!(long), "instructions"),
        ("/tools/0/description", json!(long), "description"),
        ("/tools/0/inputSchema", json!({"description":long}), "inputSchema"),
        ("/hosted/history", oversized, "524288"),
        ("/hosted/history", incomplete, "pair each call"),
        ("/hosted/history", json!([{"role":"system","text":marker}]), "history"),
    ] {
        let mut init = initialize(&["lookup"], 1);
        *init["clientCapabilities"]["_meta"]["libtrogonai"]
            .pointer_mut(pointer)
            .expect("fixture field") = value;
        let response = client.call("initialize", init);
        assert_eq!(response["error"]["code"], -32602);
        assert!(
            response["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains(field)),
            "{pointer}"
        );
        assert!(!response.to_string().contains(marker));
    }
    assert_eq!(provider.request_count(), 0);
}
