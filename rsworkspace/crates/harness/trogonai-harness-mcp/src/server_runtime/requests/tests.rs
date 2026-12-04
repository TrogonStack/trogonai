use serde_json::Value;

use super::*;

fn parsed(request: &str) -> Value {
    serde_json::from_str(request).expect("a request is well-formed JSON")
}

#[test]
fn every_modern_request_says_what_trogonai_is_and_what_it_speaks() {
    let metadata = modern_request_metadata("9.9.9", None, Capabilities::default());
    let value: Value = serde_json::from_str(&metadata).expect("well-formed metadata");
    assert_eq!(
        value["io.modelcontextprotocol/protocolVersion"],
        MODERN_PROTOCOL_VERSION
    );
    assert_eq!(value["io.modelcontextprotocol/clientInfo"]["name"], "trogonai");
    assert_eq!(value["io.modelcontextprotocol/clientInfo"]["version"], "9.9.9");
    assert_eq!(
        value["io.modelcontextprotocol/clientCapabilities"],
        serde_json::json!({})
    );
    assert!(value.get("progressToken").is_none());
}

#[test]
fn a_request_announces_only_the_questions_trogonai_can_answer() {
    let both = modern_request_metadata("1", None, Capabilities { form: true, url: true });
    let value: Value = serde_json::from_str(&both).expect("well-formed metadata");
    let elicitation = &value["io.modelcontextprotocol/clientCapabilities"]["elicitation"];
    assert_eq!(elicitation, &serde_json::json!({"form": {}, "url": {}}));

    let url_only = modern_request_metadata("1", None, Capabilities { form: false, url: true });
    let value: Value = serde_json::from_str(&url_only).expect("well-formed metadata");
    assert_eq!(
        value["io.modelcontextprotocol/clientCapabilities"]["elicitation"],
        serde_json::json!({"url": {}})
    );
}

#[test]
fn a_progress_token_rides_along_with_the_metadata() {
    let metadata = modern_request_metadata("1", Some(42), Capabilities::default());
    let value: Value = serde_json::from_str(&metadata).expect("well-formed metadata");
    assert_eq!(value["progressToken"], 42);
}

#[test]
fn discovery_asks_the_server_to_describe_itself() {
    let value = parsed(&build_discover_request(3, "1"));
    assert_eq!(value["method"], "server/discover");
    assert_eq!(value["id"], 3);
    assert!(value["params"]["_meta"].is_object());
}

#[test]
fn a_legacy_listing_carries_no_metadata_and_a_modern_one_does() {
    let legacy = parsed(&build_tools_list_request(1, StdioProtocol::Legacy, None, "1"));
    assert_eq!(legacy["method"], "tools/list");
    assert!(legacy["params"].get("_meta").is_none());

    let modern = parsed(&build_tools_list_request(1, StdioProtocol::Modern, Some("r-page"), "1"));
    assert!(modern["params"]["_meta"].is_object());
    assert_eq!(modern["params"]["cursor"], "r-page");
}

#[test]
fn arguments_a_model_pretty_printed_are_framed_on_one_line() {
    let request = build_tool_call_request(&ToolCallRequest {
        request_id: 5,
        original_name: "search",
        arguments_json: "{\n  \"query\": \"cats\"\n}",
        ..ToolCallRequest::default()
    });
    assert!(!request.contains('\n'));
    let value = parsed(&request);
    assert_eq!(value["params"]["name"], "search");
    assert_eq!(value["params"]["arguments"]["query"], "cats");
    assert!(value["params"].get("_meta").is_none());
}

#[test]
fn a_legacy_call_that_wants_progress_asks_for_it_and_nothing_else() {
    let request = build_tool_call_request(&ToolCallRequest {
        request_id: 5,
        original_name: "search",
        arguments_json: "{}",
        progress_token: Some(9),
        ..ToolCallRequest::default()
    });
    let value = parsed(&request);
    assert_eq!(value["params"]["_meta"], serde_json::json!({"progressToken": 9}));
}

#[test]
fn a_call_that_resumes_carries_what_it_was_answered_with() {
    let request = build_tool_call_request(&ToolCallRequest {
        request_id: 5,
        original_name: "search",
        arguments_json: "{}",
        protocol: StdioProtocol::Modern,
        continuation: Some(Continuation {
            input_responses_json: "[ {\"id\": 1} ]",
            request_state_json: Some("{ \"page\": 2 }"),
        }),
        app_version: "1",
        ..ToolCallRequest::default()
    });
    let value = parsed(&request);
    assert_eq!(value["params"]["inputResponses"][0]["id"], 1);
    assert_eq!(value["params"]["requestState"]["page"], 2);
    assert!(value["params"]["_meta"].is_object());
}

#[test]
fn metadata_for_capabilities_matches_the_four_contract_writers() {
    let form = metadata_for_capabilities("1", Capabilities { form: true, url: false });
    let url = metadata_for_capabilities("1", Capabilities { form: false, url: true });
    let both = metadata_for_capabilities("1", Capabilities { form: true, url: true });
    let none = metadata_for_capabilities("1", Capabilities::default());
    assert_eq!(
        serde_json::from_str::<Value>(&form).expect("well-formed metadata")["io.modelcontextprotocol/clientCapabilities"]
            ["elicitation"],
        serde_json::json!({"form": {}})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&url).expect("well-formed metadata")["io.modelcontextprotocol/clientCapabilities"]
            ["elicitation"],
        serde_json::json!({"url": {}})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&both).expect("well-formed metadata")["io.modelcontextprotocol/clientCapabilities"]
            ["elicitation"],
        serde_json::json!({"form": {}, "url": {}})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&none).expect("well-formed metadata")["io.modelcontextprotocol/clientCapabilities"],
        serde_json::json!({})
    );
}

#[test]
fn nobody_to_ask_means_nothing_can_be_asked() {
    assert_eq!(responder_capabilities(None), Capabilities::default());
    let metadata = metadata_for_responder(None, "1");
    let value: Value = serde_json::from_str(&metadata).expect("well-formed metadata");
    assert_eq!(
        value["io.modelcontextprotocol/clientCapabilities"],
        serde_json::json!({})
    );
}
#[test]
fn a_legacy_handshake_names_the_revision_it_speaks_and_who_is_asking() {
    let value = parsed(&build_legacy_initialize_request(
        7,
        "2025-06-18",
        Some(Wire::LegacyMcp202511),
        Capabilities::default(),
        "9.9.9",
    ));
    assert_eq!(value["method"], "initialize");
    assert_eq!(value["id"], 7);
    assert_eq!(value["params"]["protocolVersion"], "2025-06-18");
    assert_eq!(value["params"]["clientInfo"]["name"], "trogonai");
    assert_eq!(value["params"]["clientInfo"]["version"], "9.9.9");
}

#[test]
fn the_older_revision_has_only_one_way_to_say_it_can_be_asked() {
    let value = parsed(&build_legacy_initialize_request(
        1,
        "2025-06-18",
        Some(Wire::LegacyMcp202506),
        Capabilities { form: true, url: true },
        "1",
    ));
    assert_eq!(value["params"]["capabilities"], serde_json::json!({"elicitation": {}}));
}

#[test]
fn the_newer_revision_is_told_which_kinds_of_question_trogonai_can_answer() {
    let both = parsed(&build_legacy_initialize_request(
        1,
        "2025-11-25",
        Some(Wire::LegacyMcp202511),
        Capabilities { form: true, url: true },
        "1",
    ));
    assert_eq!(
        both["params"]["capabilities"]["elicitation"],
        serde_json::json!({"form": {}, "url": {}})
    );

    let form_only = parsed(&build_legacy_initialize_request(
        1,
        "2025-11-25",
        Some(Wire::LegacyMcp202511),
        Capabilities { form: true, url: false },
        "1",
    ));
    assert_eq!(
        form_only["params"]["capabilities"]["elicitation"],
        serde_json::json!({"form": {}})
    );

    let url_only = parsed(&build_legacy_initialize_request(
        1,
        "2025-11-25",
        Some(Wire::LegacyMcp202511),
        Capabilities { form: false, url: true },
        "1",
    ));
    assert_eq!(
        url_only["params"]["capabilities"]["elicitation"],
        serde_json::json!({"url": {}})
    );
}

#[test]
fn the_older_revision_cannot_be_told_about_a_url_on_its_own() {
    let value = parsed(&build_legacy_initialize_request(
        1,
        "2025-06-18",
        Some(Wire::LegacyMcp202506),
        Capabilities { form: false, url: true },
        "1",
    ));
    assert_eq!(value["params"]["capabilities"], serde_json::json!({}));
}

#[test]
fn a_connection_that_settled_on_no_revision_is_told_nothing() {
    let value = parsed(&build_legacy_initialize_request(
        1,
        "2025-06-18",
        None,
        Capabilities { form: true, url: true },
        "1",
    ));
    assert_eq!(value["params"]["capabilities"], serde_json::json!({}));
}

#[test]
fn a_client_that_cannot_be_asked_anything_says_so_by_saying_nothing() {
    let value = parsed(&build_legacy_initialize_request(
        1,
        "2025-11-25",
        Some(Wire::LegacyMcp202511),
        Capabilities::default(),
        "1",
    ));
    assert_eq!(value["params"]["capabilities"], serde_json::json!({}));
}

#[test]
fn a_version_that_could_close_the_handshake_early_cannot() {
    let value = parsed(&build_legacy_initialize_request(
        1,
        "2025-06-18\",\"x\":\"y",
        None,
        Capabilities::default(),
        "1\",\"z\":\"w",
    ));
    assert_eq!(value["params"]["protocolVersion"], "2025-06-18\",\"x\":\"y");
    assert_eq!(value["params"]["clientInfo"]["version"], "1\",\"z\":\"w");
    assert!(value["params"].get("x").is_none());
}

const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const IDEMPOTENCY_KEY: &str = "4f2a";

fn traced(protocol: StdioProtocol, progress_token: Option<u64>) -> Value {
    parsed(&build_tool_call_request(&ToolCallRequest {
        request_id: 7,
        original_name: "read",
        arguments_json: "{}",
        protocol,
        progress_token,
        app_version: "1",
        meta: crate::runtime::CallMeta {
            traceparent: Some(TRACEPARENT),
            idempotency_key: Some(IDEMPOTENCY_KEY),
        },
        ..ToolCallRequest::default()
    }))
}

#[test]
fn a_traced_call_puts_traceparent_at_the_root_of_meta_beside_the_modern_metadata() {
    let value = traced(StdioProtocol::Modern, Some(3));

    let meta = &value["params"]["_meta"];
    assert_eq!(meta["traceparent"], TRACEPARENT);
    assert_eq!(meta["live.trogon/idempotencyKey"], IDEMPOTENCY_KEY);
    assert_eq!(meta["progressToken"], 3);
    assert!(meta["io.modelcontextprotocol/protocolVersion"].is_string());
}

#[test]
fn a_legacy_server_gets_meta_for_the_call_even_without_a_progress_token() {
    let value = traced(StdioProtocol::Legacy, None);

    assert_eq!(
        value["params"]["_meta"],
        serde_json::json!({ "traceparent": TRACEPARENT, "live.trogon/idempotencyKey": IDEMPOTENCY_KEY })
    );
    assert_eq!(value["params"]["name"], "read");
}

#[test]
fn an_untraced_legacy_call_without_progress_sends_no_meta() {
    let value = parsed(&build_tool_call_request(&ToolCallRequest {
        request_id: 7,
        original_name: "read",
        arguments_json: "{}",
        protocol: StdioProtocol::Legacy,
        ..ToolCallRequest::default()
    }));

    assert!(value["params"].get("_meta").is_none());
}
