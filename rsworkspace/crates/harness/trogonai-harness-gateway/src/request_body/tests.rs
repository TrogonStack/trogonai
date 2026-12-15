use serde_json::json;

use trogonai_harness_contracts::provider::{RequestOptions, VerifiedImages};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::{EffortName, ModelId, ToolCallId, ToolName, ToolStatus, ToolStructuredContent};

use super::*;
use sha2::{Digest as _, Sha256};

fn caching(messages: Vec<Message>) -> ProviderRequest {
    let mut turn = request(messages);
    turn.options.provider.prompt_caching = true;
    turn
}

fn system(content: &str) -> Message {
    Message::system(content)
}

fn user(content: &str) -> Message {
    Message::user(content)
}

fn assistant(content: &str) -> Message {
    Message::assistant(Some(content.to_owned()), Vec::new())
}

fn request(messages: Vec<Message>) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("anthropic/claude-sonnet-4").expect("a model"),
        messages,
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn advertising(spec: ToolSpec) -> ProviderRequest {
    ProviderRequest {
        tools: vec![spec],
        selected_dynamic: Vec::new(),
        ..request(Vec::new())
    }
}

fn parsed(request: &ProviderRequest) -> Value {
    serde_json::from_str(&request_body(request).expect("a body")).expect("json")
}

#[test]
fn a_selected_mcp_tool_is_declared_beside_what_the_registry_offered() {
    let request = ProviderRequest {
        selected_dynamic: vec![DynamicFunctionTool {
            name: trogonai_harness_types::ToolName::new("mcp_livecheck_add").expect("a name"),
            description: "Add two integers.".to_owned(),
            input_schema: serde_json::json!({"type":"object"}),
            mcp_binding: None,
        }],
        ..request(vec![Message::user("hi")])
    };

    let tools = parsed(&request)["tools"].clone();

    assert_eq!(tools.as_array().map(Vec::len), Some(1));
    assert_eq!(tools[0]["name"].as_str(), Some("mcp_livecheck_add"));
    assert_eq!(tools[0]["type"].as_str(), Some("function"));
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";

fn attachment(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/shot-{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(format!("/tmp/snapshots/image-{id}.bin")),
        snapshot_sha256: Some(Sha256::digest(PNG).iter().map(|byte| format!("{byte:02x}")).collect()),
    }
}

fn snapshot() -> VerifiedSnapshot {
    VerifiedSnapshot::verify(&attachment(1), PNG.to_vec()).expect("bytes that match their record")
}

fn sending(messages: Vec<Message>, images: VerifiedImages) -> ProviderRequest {
    ProviderRequest {
        images,
        ..request(messages)
    }
}

fn showing(content: &str, attachments: Vec<ImageAttachment>) -> Message {
    Message::User {
        content: content.to_owned(),
        images: attachments,
    }
}

#[test]
fn a_prompt_sends_its_text_first_and_then_the_images_it_carries() {
    let body = parsed(&sending(
        vec![showing("look at this", vec![attachment(1)])],
        VerifiedImages::attached_to(0, vec![snapshot()]),
    ));

    assert_eq!(body["prompt"][0]["content"][0]["type"], "text");
    assert_eq!(body["prompt"][0]["content"][1]["type"], "file");
    assert_eq!(body["prompt"][0]["content"][1]["mediaType"], "image/png");
    assert_eq!(body["prompt"][0]["content"][1]["data"]["type"], "data");
    assert_eq!(
        body["prompt"][0]["content"][1]["data"]["data"],
        Value::String(base64::encode(PNG))
    );
}

#[test]
fn a_prompt_that_is_nothing_but_images_sends_no_empty_text_part() {
    let body = parsed(&sending(
        vec![showing("", Vec::new())],
        VerifiedImages::attached_to(0, vec![snapshot()]),
    ));

    assert_eq!(body["prompt"][0]["content"].as_array().expect("parts").len(), 1);
    assert_eq!(body["prompt"][0]["content"][0]["type"], "file");
}

#[test]
fn attachments_nobody_resolved_are_refused_rather_than_dropped() {
    let turn = request(vec![showing("look at this", vec![attachment(1)])]);

    assert_eq!(
        request_body(&turn),
        Err(MalformedRequestError::UnresolvedImages {
            message_index: 0,
            count: 1,
        })
    );
}

#[test]
fn image_bytes_offered_for_something_that_is_not_a_prompt_are_refused() {
    let conversation = vec![system("be helpful"), user("hi")];

    assert_eq!(
        request_body(&sending(
            conversation.clone(),
            VerifiedImages::attached_to(0, vec![snapshot()])
        )),
        Err(MalformedRequestError::ImagesOffTheirMessage { message_index: 0 })
    );
    assert_eq!(
        request_body(&sending(conversation, VerifiedImages::attached_to(7, vec![snapshot()]))),
        Err(MalformedRequestError::ImagesOffTheirMessage { message_index: 7 })
    );
}

#[test]
fn resolved_bytes_stand_for_whatever_the_prompt_carries() {
    let body = parsed(&sending(
        vec![showing("two attached", vec![attachment(1), attachment(2)])],
        VerifiedImages::attached_to(0, vec![snapshot()]),
    ));

    assert_eq!(
        body["prompt"][0]["content"].as_array().expect("parts").len(),
        2,
        "the bytes say what is sent, not the catalog they were resolved from"
    );
}

#[test]
fn a_turn_offering_no_bytes_for_anything_sends_no_images() {
    assert!(VerifiedImages::none().is_empty());
    assert!(VerifiedImages::attached_to(0, Vec::new()).is_empty());
    assert!(!VerifiedImages::attached_to(0, vec![snapshot()]).is_empty());
}

#[test]
fn a_turn_carries_its_prompt_its_tools_and_the_choice_it_leaves_the_model() {
    let body = parsed(&request(vec![Message::User {
        content: "hello".to_owned(),
        images: Vec::new(),
    }]));

    assert_eq!(body["prompt"][0]["role"], "user");
    assert_eq!(body["prompt"][0]["content"][0]["text"], "hello");
    assert_eq!(body["tools"], json!([]));
    assert_eq!(body["toolChoice"], json!({ "type": "auto" }));
    assert!(
        body.get("maxOutputTokens").is_none(),
        "a limit nobody set is not a limit of zero"
    );
}

#[test]
fn permission_feedback_reaches_the_provider_as_something_the_person_said() {
    let body = parsed(&request(vec![Message::PermissionFeedback {
        content: "not that directory".to_owned(),
        tool_call_id: Some(ToolCallId::new("q-call").expect("an id")),
    }]));

    assert_eq!(body["prompt"][0]["role"], "user");
    assert_eq!(body["prompt"][0]["content"][0]["text"], "not that directory");
    assert!(
        body["prompt"][0].get("toolCallId").is_none(),
        "the call it was about is trogonai's distinction, not the provider's"
    );
}

#[test]
fn an_answer_that_only_called_a_tool_carries_no_empty_text_block() {
    let body = parsed(&request(vec![Message::assistant(
        None,
        vec![ToolCall::local(
            ToolCallId::new("q-call").expect("an id"),
            ToolName::new("read_file").expect("a name"),
            "{\"path\":\"a.txt\"}".to_owned(),
        )],
    )]));

    let parts = body["prompt"][0]["content"].as_array().expect("parts");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["type"], "tool-call");
    assert_eq!(parts[0]["input"]["path"], "a.txt");
}

#[test]
fn a_result_names_the_call_and_the_tool_that_answered_it() {
    let body = parsed(&request(vec![Message::ToolResult {
        tool_call_id: ToolCallId::new("q-call").expect("an id"),
        tool_name: ToolName::new("read_file").expect("a name"),
        content: "contents".to_owned(),
        status: ToolStatus::Success,
        memory: None,
        created_at: None,
    }]));

    let part = &body["prompt"][0]["content"][0];
    assert_eq!(part["type"], "tool-result");
    assert_eq!(part["toolCallId"], "q-call");
    assert_eq!(part["toolName"], "read_file");
    assert_eq!(part["output"], json!({ "type": "text", "value": "contents" }));
}

fn png(data: &str) -> ToolImage {
    ToolImage {
        data: data.to_owned(),
        mime_type: "image/png".to_owned(),
    }
}

fn imaged_result(id: &str, content: &str, status: ToolStatus, images: Vec<ToolImage>) -> Message {
    Message::ToolResult {
        tool_call_id: ToolCallId::new(id).expect("an id"),
        tool_name: ToolName::new("read_image").expect("a name"),
        content: content.to_owned(),
        status,
        memory: Some(ToolResultMemory::inline(7, 7, false).carrying(images)),
        created_at: None,
    }
}

fn file_data(entry: &Value) -> Vec<&str> {
    entry["content"]
        .as_array()
        .expect("parts")
        .iter()
        .filter(|part| part["type"] == "file")
        .map(|part| part["data"]["data"].as_str().expect("base64"))
        .collect()
}

#[test]
fn a_tool_result_acknowledges_in_text_and_its_images_follow_as_user_files() {
    let body = parsed(&request(vec![imaged_result(
        "q-call",
        "preview",
        ToolStatus::Success,
        vec![png("iVBORw0KGgo=")],
    )]));

    let prompt = body["prompt"].as_array().expect("a prompt");
    assert_eq!(prompt.len(), 2);
    assert_eq!(
        prompt[0]["content"][0]["output"],
        json!({ "type": "content", "value": [{ "type": "text", "text": "preview" }] })
    );
    assert_eq!(
        prompt[1],
        json!({
            "role": "user",
            "content": [
                { "type": "text", "text": TOOL_IMAGE_FOLLOWUP_TEXT },
                {
                    "type": "file",
                    "mediaType": "image/png",
                    "data": { "type": "data", "data": "iVBORw0KGgo=" },
                },
            ],
        })
    );
}

#[test]
fn an_image_only_tool_result_still_acknowledges_with_one_text_part() {
    let body = parsed(&request(vec![imaged_result(
        "q-call",
        "",
        ToolStatus::Success,
        vec![png("aW1hZ2U=")],
    )]));

    assert_eq!(
        body["prompt"][0]["content"][0]["output"],
        json!({ "type": "content", "value": [{ "type": "text", "text": "" }] })
    );
    assert_eq!(file_data(&body["prompt"][1]), ["aW1hZ2U="]);
}

#[test]
fn a_failed_tool_result_keeps_its_images_but_a_denied_one_sends_none() {
    let denied = trogonai_harness_contracts::failure::PermissionDenied::new(
        ToolName::new("read_image").expect("a name"),
        trogonai_harness_contracts::permission::DenialReason::PolicyDenied,
    )
    .to_json();
    let body = parsed(&request(vec![
        imaged_result("failed", "capture", ToolStatus::Error, vec![png("ZmFpbGVk")]),
        imaged_result("denied", &denied, ToolStatus::Error, vec![png("ZGVuaWVk")]),
    ]));

    let prompt = body["prompt"].as_array().expect("a prompt");
    assert_eq!(prompt.len(), 2);
    assert_eq!(
        prompt[0]["content"][0]["output"]["value"][0]["text"],
        "Tool error: capture"
    );
    assert_eq!(prompt[0]["content"][1]["output"]["type"], "execution-denied");
    assert_eq!(file_data(&prompt[1]), ["ZmFpbGVk"]);
}

#[test]
fn a_run_whose_only_images_were_denied_sends_no_image_message() {
    let denied = trogonai_harness_contracts::failure::PermissionDenied::new(
        ToolName::new("read_image").expect("a name"),
        trogonai_harness_contracts::permission::DenialReason::UserDenied,
    )
    .to_json();
    let body = parsed(&request(vec![
        imaged_result("denied", &denied, ToolStatus::Error, vec![png("ZGVuaWVk")]),
        user("next"),
    ]));

    let prompt = body["prompt"].as_array().expect("a prompt");
    assert_eq!(prompt.len(), 2);
    assert_eq!(prompt[1]["content"][0]["text"], "next");
    assert!(!body.to_string().contains("ZGVuaWVk"));
}

#[test]
fn every_acknowledgement_in_a_run_stays_together_before_its_images() {
    let body = parsed(&request(vec![
        imaged_result("one", "a", ToolStatus::Success, vec![png("b25l"), png("dHdv")]),
        imaged_result("two", "b", ToolStatus::Success, Vec::new()),
        imaged_result("three", "c", ToolStatus::Success, vec![png("dGhyZWU=")]),
        user("next"),
    ]));

    let prompt = body["prompt"].as_array().expect("a prompt");
    assert_eq!(prompt.len(), 3);
    assert_eq!(prompt[0]["role"], "tool");
    assert_eq!(prompt[0]["content"].as_array().expect("results").len(), 3);
    assert_eq!(file_data(&prompt[1]), ["b25l", "dHdv", "dGhyZWU="]);
    assert_eq!(prompt[2]["content"][0]["text"], "next");
}

#[test]
fn a_structured_tool_result_uses_the_gateway_json_contract() {
    let memory = ToolResultMemory::inline(12, 12, false).carrying_output_fragments(vec![ToolOutputFragment::Json(
        ToolStructuredContent::parse(r#"{"rows":[1,2]}"#).expect("a complete JSON value"),
    )]);
    let body = parsed(&request(vec![Message::ToolResult {
        tool_call_id: ToolCallId::new("q-call").expect("an id"),
        tool_name: ToolName::new("query").expect("a name"),
        content: r#"{"rows":[1,2]}"#.to_owned(),
        status: ToolStatus::Success,
        memory: Some(memory),
        created_at: None,
    }]));

    assert_eq!(
        body["prompt"][0]["content"][0]["output"],
        json!({ "type": "json", "value": { "rows": [1, 2] } })
    );
}

#[test]
fn a_call_whose_arguments_are_not_json_is_named_rather_than_sent() {
    let outcome = request_body(&request(vec![Message::assistant(
        None,
        vec![ToolCall::local(
            ToolCallId::new("q-call").expect("an id"),
            ToolName::new("read_file").expect("a name"),
            "{\"path\":".to_owned(),
        )],
    )]));

    assert_eq!(
        outcome,
        Err(MalformedRequestError::ToolCallArguments {
            id: "q-call".to_owned(),
            name: "read_file".to_owned(),
        })
    );
}

#[test]
fn an_effort_level_is_asked_for_by_the_name_the_provider_published() {
    let mut turn = request(Vec::new());
    assert!(
        parsed(&turn).get("reasoning").is_none(),
        "a turn that asked for no effort level asks for nothing"
    );

    turn.options.provider.reasoning = Some(EffortName::new("future-tier").expect("a name"));
    assert_eq!(parsed(&turn)["reasoning"], "future-tier");

    turn.options.provider.reasoning = Some(EffortName::new("max").expect("a name"));
    assert_eq!(parsed(&turn)["reasoning"], "xhigh");
}

#[test]
fn a_turn_that_negotiated_nothing_sends_no_empty_negotiation() {
    assert!(parsed(&request(Vec::new())).get("providerOptions").is_none());
}

#[test]
fn asking_for_speed_and_asking_for_parallel_calls_reach_different_providers() {
    let mut turn = request(Vec::new());
    turn.options.provider.fast = true;
    turn.options.provider.parallel_tool_calls = Some(false);

    assert_eq!(
        parsed(&turn)["providerOptions"],
        json!({
            "gateway": { "speed": "fast" },
            "xai": { "parallelToolCalls": false },
        })
    );
}

#[test]
fn a_provider_order_is_a_preference_unless_it_is_strict() {
    let order = trogonai_harness_types::ProviderOrder::from_slugs(["azure", "anthropic"]).expect("valid");
    let mut preferred = request(Vec::new());
    preferred.options.provider.routing = trogonai_harness_types::ProviderRouting::new(order.clone(), false);
    assert_eq!(
        parsed(&preferred)["providerOptions"],
        json!({ "gateway": { "order": ["azure", "anthropic"] } })
    );

    let mut strict = request(Vec::new());
    strict.options.provider.fast = true;
    strict.options.provider.routing = trogonai_harness_types::ProviderRouting::new(order, true);
    assert_eq!(
        parsed(&strict)["providerOptions"],
        json!({ "gateway": { "speed": "fast", "only": ["azure", "anthropic"] } })
    );
}

#[test]
fn caching_is_asked_for_once_for_the_request_and_never_marked_on_a_message() {
    let conversation = vec![system("be helpful"), user("first"), assistant("answer"), user("second")];
    let body = parsed(&caching(conversation.clone()));

    assert_eq!(body["providerOptions"]["gateway"]["caching"], json!("auto"));
    for entry in body["prompt"].as_array().expect("a prompt") {
        assert!(
            entry.get("providerOptions").is_none(),
            "where a prompt is worth caching is the gateway's to work out"
        );
    }

    let mut unasked = caching(conversation);
    unasked.options.provider.prompt_caching = false;
    assert_eq!(parsed(&unasked).get("providerOptions"), None);
}

#[test]
fn the_program_that_is_asking_is_named_inside_the_body_the_gateway_reads() {
    let body = with_request_user_agent(r#"{"prompt":[]}"#, "trogonai/1.0").expect("a body");

    assert_eq!(body, r#"{"prompt":[],"headers":{"user-agent":"trogonai/1.0"}}"#);
    let parsed: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(parsed["headers"]["user-agent"], "trogonai/1.0");
}

#[test]
fn a_body_that_was_never_finished_is_not_given_headers_it_cannot_hold() {
    assert_eq!(with_request_user_agent("", "trogonai/1.0"), Err(NotAnObjectBodyError));
    assert_eq!(
        with_request_user_agent(r#"{"prompt":["#, "trogonai/1.0"),
        Err(NotAnObjectBodyError)
    );
}

#[test]
fn a_named_tool_choice_names_it_where_the_gateway_looks() {
    let mut turn = request(Vec::new());
    turn.tool_choice = ToolChoice::Named(ToolName::new("read_file").expect("a name"));
    assert_eq!(
        parsed(&turn)["toolChoice"],
        json!({ "type": "tool", "toolName": "read_file" })
    );
}

#[test]
fn a_tool_that_says_more_than_a_provider_is_sent_is_cut_short_with_the_rest() {
    let body = parsed(&advertising(ToolSpec {
        name: ToolName::new("read_file").expect("a name"),
        description: "x".repeat(trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES + 1),
        input_schema: json!({ "type": "object" }),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    }));

    let described = body["tools"][0]["description"].as_str().expect("a description");
    assert_eq!(
        described.len(),
        trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES
    );
    assert!(described.ends_with(trogonai_harness_contracts::schema::TRUNCATION_MARKER));
}

#[test]
fn an_argument_that_says_more_than_a_provider_is_sent_is_cut_short_too() {
    let body = parsed(&advertising(ToolSpec {
        name: ToolName::new("read_file").expect("a name"),
        description: "Read a file.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "x".repeat(trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES + 1) }
            },
            "required": ["path"]
        }),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    }));

    let schema = &body["tools"][0]["inputSchema"];
    let described = schema["properties"]["path"]["description"]
        .as_str()
        .expect("the argument is still described");
    assert_eq!(
        described.len(),
        trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES
    );
    assert!(described.ends_with(trogonai_harness_contracts::schema::TRUNCATION_MARKER));
    assert_eq!(schema["required"], json!(["path"]));
}

#[test]
fn a_selected_mcp_tool_that_says_too_much_is_cut_short_like_a_registered_one() {
    let request = ProviderRequest {
        selected_dynamic: vec![DynamicFunctionTool {
            name: trogonai_harness_types::ToolName::new("mcp_livecheck_add").expect("a name"),
            description: "x".repeat(trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES + 1),
            input_schema: json!({ "type": "object" }),
            mcp_binding: None,
        }],
        ..request(vec![Message::user("hi")])
    };

    let body = parsed(&request);
    let described = body["tools"][0]["description"].as_str().expect("a description");
    assert_eq!(
        described.len(),
        trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES
    );
    assert!(described.ends_with(trogonai_harness_contracts::schema::TRUNCATION_MARKER));
}

#[test]
fn a_selected_mcp_tool_that_fits_is_described_as_its_server_wrote_it() {
    let request = ProviderRequest {
        selected_dynamic: vec![DynamicFunctionTool {
            name: trogonai_harness_types::ToolName::new("mcp_livecheck_add").expect("a name"),
            description: "Add two integers.".to_owned(),
            input_schema: json!({ "type": "object" }),
            mcp_binding: None,
        }],
        ..request(vec![Message::user("hi")])
    };

    assert_eq!(parsed(&request)["tools"][0]["description"], "Add two integers.");
}

#[test]
fn a_selected_mcp_tools_argument_is_cut_short_the_same_way() {
    let request = ProviderRequest {
        selected_dynamic: vec![DynamicFunctionTool {
            name: trogonai_harness_types::ToolName::new("mcp_livecheck_add").expect("a name"),
            description: "Add two integers.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "a": { "type": "integer", "description": "x".repeat(trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES + 1) }
                }
            }),
            mcp_binding: None,
        }],
        ..request(vec![Message::user("hi")])
    };

    let body = parsed(&request);
    let described = body["tools"][0]["inputSchema"]["properties"]["a"]["description"]
        .as_str()
        .expect("the argument is still described");
    assert_eq!(
        described.len(),
        trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES
    );
    assert!(described.ends_with(trogonai_harness_contracts::schema::TRUNCATION_MARKER));
}

#[test]
fn ultrafast_replaces_fast_and_requires_the_openai_routing_lane() {
    let mut turn = request(Vec::new());
    turn.options.provider.service_tier = trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast;
    turn.options.provider.fast = true;
    assert_eq!(
        parsed(&turn)["providerOptions"],
        json!({"gateway":{"only":["openai"]}, "openai":{"serviceTier":"ultrafast"}})
    );
    turn.options.provider.routing = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["azure"]).unwrap(),
        true,
    );
    assert_eq!(request_body(&turn), Err(MalformedRequestError::PremiumRouting));
}

fn replaying(content: &str, parts_json: &str) -> Result<String, MalformedRequestError> {
    request_body(&request(vec![Message::Assistant {
        content: Some(content.to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(ProviderReplay {
            source: trogonai_harness_types::provider::ProviderSelection {
                provider: ProviderId::Gateway,
                model: ModelId::new("test").expect("a model"),
            },
            parts_json: parts_json.to_owned(),
        }),
        standalone_response: false,
    }]))
}

fn replayed_assistant(content: &str, parts_json: &str) -> Vec<Value> {
    let body: Value = serde_json::from_str(&replaying(content, parts_json).expect("a body")).expect("json");
    let assistants: Vec<&Value> = body["prompt"]
        .as_array()
        .expect("a prompt")
        .iter()
        .filter(|entry| entry["role"] == "assistant")
        .collect();
    assert_eq!(assistants.len(), 1);
    assistants[0]["content"].as_array().expect("content").clone()
}

#[test]
fn separated_messages_replay_as_their_own_text() {
    let parts = replayed_assistant(
        "Checking.\n\nDone.",
        concat!(
            r#"[{"type":"text","offset":0,"length":9,"providerOptions":{"openai":{"itemId":"A","phase":"commentary"}}},"#,
            r#"{"type":"text","offset":11,"length":5,"providerOptions":{"openai":{"itemId":"B","phase":"final_answer"}}}]"#,
        ),
    );

    assert_eq!(
        parts,
        vec![
            json!({"type": "text", "text": "Checking.", "providerOptions": {"openai": {"itemId": "A", "phase": "commentary"}}}),
            json!({"type": "text", "text": "Done.", "providerOptions": {"openai": {"itemId": "B", "phase": "final_answer"}}}),
        ]
    );
}

#[test]
fn only_the_message_separator_may_sit_between_replayed_spans() {
    for (content, parts_json) in [
        (
            "Checking.\nDone.",
            r#"[{"type":"text","offset":0,"length":9},{"type":"text","offset":10,"length":5}]"#,
        ),
        (
            "Checking.xxDone.",
            r#"[{"type":"text","offset":0,"length":9},{"type":"text","offset":11,"length":5}]"#,
        ),
        ("\n\nDone.", r#"[{"type":"text","offset":2,"length":5}]"#),
    ] {
        assert_eq!(
            replaying(content, parts_json),
            Err(MalformedRequestError::InvalidProviderReplay),
            "{content:?} must not replay"
        );
    }
}

#[test]
fn adjacent_spans_from_saved_sessions_still_replay() {
    let parts = replayed_assistant(
        "Paris is the capital.",
        r#"[{"type":"text","offset":0,"length":9},{"type":"text","offset":9,"length":12}]"#,
    );

    assert_eq!(
        parts,
        vec![
            json!({"type": "text", "text": "Paris is "}),
            json!({"type": "text", "text": "the capital."}),
        ]
    );
}
