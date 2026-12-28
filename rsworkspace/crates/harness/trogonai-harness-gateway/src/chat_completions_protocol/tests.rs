use serde_json::json;

use trogonai_harness_contracts::failure::PermissionDenied;
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_contracts::provider::{RequestData, RequestOptions, ToolErrorPresentation, ToolSelection};
use trogonai_harness_images::VerifiedSnapshot;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::{ModelId, ToolCall, ToolCallId, ToolImage, ToolName, ToolResultMemory, ToolStatus};

use super::*;

fn test_provider() -> ProviderSelection {
    ProviderSelection {
        provider: trogonai_harness_types::provider::ProviderId::parse("local").expect("provider"),
        model: ModelId::new("opaque/local-model:8b").expect("model"),
    }
}

fn test_request() -> RequestData {
    RequestData {
        model: ModelId::new("opaque/local-model:8b").expect("model"),
        instructions: vec![Message::system("first"), Message::system("second")],
        messages: vec![Message::user("hi")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

#[test]
fn an_argument_that_says_more_than_a_provider_is_sent_is_cut_short() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a": { "type": "integer", "description": "x".repeat(trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES + 1) }
        }
    });
    for schema in [FunctionSchema::Builtin(schema.clone()), FunctionSchema::Dynamic(schema)] {
        let function = Function {
            name: "add".to_owned(),
            description: "Add two integers.".to_owned(),
            schema,
        };
        let written = write_tool(&function, ToolDescriptions::Capped);

        let described = written["function"]["parameters"]["properties"]["a"]["description"]
            .as_str()
            .expect("the argument is still described");
        assert_eq!(
            described.len(),
            trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES
        );
        assert!(described.ends_with(trogonai_harness_contracts::schema::TRUNCATION_MARKER));
    }
}

#[test]
fn build_request_preserves_instruction_order_and_opaque_model() {
    let body = build_request(&test_request(), Options::default()).expect("body");
    assert_eq!(
        body,
        r#"{"model":"opaque/local-model:8b","stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"system","content":"first"},{"role":"system","content":"second"},{"role":"user","content":"hi"}]}"#
    );
}

#[test]
fn single_system_messages_sends_every_instruction_in_one_leading_message() {
    let body = build_request(
        &test_request(),
        Options {
            system_messages: SystemMessages::Single,
            ..Options::default()
        },
    )
    .expect("body");
    assert_eq!(
        body,
        r#"{"model":"opaque/local-model:8b","stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"system","content":"first\n\nsecond"},{"role":"user","content":"hi"}]}"#
    );
}

#[test]
fn a_configured_reasoning_effort_is_sent_with_every_request() {
    let body: Value = serde_json::from_str(
        &build_request(
            &test_request(),
            Options {
                reasoning_effort: Some(trogonai_harness_types::EffortName::new("none").expect("effort")),
                ..Options::default()
            },
        )
        .expect("body"),
    )
    .expect("json");
    assert_eq!(body["reasoning_effort"], "none");
}

#[test]
fn no_reasoning_effort_is_sent_unless_one_is_configured() {
    let body: Value =
        serde_json::from_str(&build_request(&test_request(), Options::default()).expect("body")).expect("json");
    assert!(body.get("reasoning_effort").is_none());
}

fn a_request_offering_one_tool(choice: ToolChoice) -> RequestData {
    let mut request = test_request();
    request.tools.advertised.push(ToolSpec {
        name: ToolName::new("read_file").expect("tool"),
        description: "Read a file.".to_owned(),
        input_schema: json!({"type": "object", "properties": {}}),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    });
    request.tool_choice = choice;
    request
}

fn body_for(request: &RequestData, tool_choice_mode: ToolChoiceMode) -> Value {
    serde_json::from_str(
        &build_request(
            request,
            Options {
                tool_choice_mode,
                ..Options::default()
            },
        )
        .expect("body"),
    )
    .expect("json")
}

#[test]
fn choosing_no_tool_keeps_the_tool_list_and_says_none_where_the_route_sends_tool_choice() {
    let working = body_for(&a_request_offering_one_tool(ToolChoice::Auto), ToolChoiceMode::Send);
    let last_word = body_for(&a_request_offering_one_tool(ToolChoice::None), ToolChoiceMode::Send);

    assert_eq!(last_word["tools"], working["tools"]);
    assert_eq!(last_word["tool_choice"], "none");
}

#[test]
fn choosing_no_tool_still_drops_the_tools_where_the_route_cannot_say_none() {
    let last_word = body_for(&a_request_offering_one_tool(ToolChoice::None), ToolChoiceMode::Omit);

    assert!(last_word.get("tools").is_none(), "{last_word}");
    assert!(last_word.get("tool_choice").is_none(), "{last_word}");
}

#[test]
fn single_system_messages_leaves_one_instruction_as_it_is() {
    let mut request = test_request();
    request.instructions = vec![Message::system("only")];
    let single = build_request(
        &request,
        Options {
            system_messages: SystemMessages::Single,
            ..Options::default()
        },
    )
    .expect("body");
    assert_eq!(single, build_request(&request, Options::default()).expect("body"));
}

#[test]
fn single_system_messages_keeps_the_rest_of_the_conversation_in_order() {
    let mut request = test_request();
    request.instructions.push(Message::system("third"));
    request.messages = vec![
        Message::user("one"),
        Message::assistant(Some("two".to_owned()), Vec::new()),
        Message::user("three"),
    ];
    let body: Value = serde_json::from_str(
        &build_request(
            &request,
            Options {
                system_messages: SystemMessages::Single,
                ..Options::default()
            },
        )
        .expect("body"),
    )
    .expect("json");
    let sent: Vec<(&str, &str)> = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| {
            (
                message["role"].as_str().expect("role"),
                message["content"].as_str().expect("content"),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            ("system", "first\n\nsecond\n\nthird"),
            ("user", "one"),
            ("assistant", "two"),
            ("user", "three"),
        ]
    );
}

#[test]
fn a_direct_connection_refuses_gateway_provider_routing() {
    let mut request = test_request();
    request.options.provider.routing = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["bedrock"]).expect("valid"),
        false,
    );
    assert_eq!(
        build_request(&request, Options::default()),
        Err(ChatCompletionsProtocolError::UnsupportedProviderOption)
    );
}

fn tool_result_request(status: ToolStatus, content: &str) -> RequestData {
    let id = ToolCallId::new("call").expect("id");
    let name = ToolName::new("shell").expect("name");
    let mut request = test_request();
    request.instructions.clear();
    request.messages = vec![
        Message::assistant(None, vec![ToolCall::local(id.clone(), name.clone(), "{}".to_owned())]),
        Message::tool_result(id, name, content, status),
    ];
    request
}

#[test]
fn tool_error_presentation_distinguishes_identical_output_unless_verbatim() {
    let success = tool_result_request(ToolStatus::Success, "same output");
    let mut failure = tool_result_request(ToolStatus::Error, "same output");
    let successful = body_for(&success, ToolChoiceMode::Omit);
    let failed = body_for(&failure, ToolChoiceMode::Omit);

    assert_eq!(successful["messages"][1]["content"], "same output");
    assert_eq!(failed["messages"][1]["content"], "Tool error: same output");
    failure.options.provider.tool_errors = ToolErrorPresentation::Verbatim;
    assert_eq!(body_for(&failure, ToolChoiceMode::Omit), successful);
}

#[test]
fn tool_error_presentation_marks_restored_denials_even_in_verbatim_mode() {
    let denial = PermissionDenied::new(ToolName::new("shell").expect("name"), DenialReason::UserDenied).to_json();
    let mut request = tool_result_request(ToolStatus::Error, &denial);
    request.options.provider.tool_errors = ToolErrorPresentation::Verbatim;

    let body = body_for(&request, ToolChoiceMode::Omit);
    assert_eq!(body["messages"][1]["content"], format!("Tool error: {denial}"));
}

#[test]
fn tool_error_presentation_applies_to_text_alongside_images() {
    let encode = |status| {
        let mut request = tool_result_request(status, "same output");
        request
            .images
            .attach(1, vec![VerifiedSnapshot::from_admitted(b"png".to_vec(), "image/png")]);
        let options = Options {
            supports_vision: true,
            ..Options::default()
        };
        let body: Value = serde_json::from_str(&build_request(&request, options).expect("body")).expect("json");
        body["messages"][1]["content"].clone()
    };
    let success = encode(ToolStatus::Success);
    let failure = encode(ToolStatus::Error);
    assert_eq!(success[0]["text"], "same output");
    assert_eq!(failure[0]["text"], "Tool error: same output");
    assert_eq!(success[1]["image_url"]["url"], "data:image/png;base64,cG5n");
    assert_eq!(failure[1], success[1]);
}

#[test]
fn tool_images_follow_a_contiguous_tool_run_without_splitting_it() {
    let first = ToolCallId::new("first").expect("id");
    let second = ToolCallId::new("second").expect("id");
    let mut request = test_request();
    request.instructions.clear();
    request.messages = vec![
        Message::assistant(
            None,
            vec![
                ToolCall::local(
                    first.clone(),
                    ToolName::new("read_file").expect("name"),
                    "{}".to_owned(),
                ),
                ToolCall::local(
                    second.clone(),
                    ToolName::new("read_file").expect("name"),
                    "{}".to_owned(),
                ),
            ],
        ),
        Message::tool_result(
            first,
            ToolName::new("read_file").expect("name"),
            "first image",
            ToolStatus::Success,
        )
        .remembering(ToolResultMemory::inline(1, 1, false).carrying(vec![ToolImage {
            data: "AAAA".to_owned(),
            mime_type: "image/png".to_owned(),
        }])),
        Message::tool_result(
            second,
            ToolName::new("read_file").expect("name"),
            "second image",
            ToolStatus::Success,
        )
        .remembering(ToolResultMemory::inline(1, 1, false).carrying(vec![ToolImage {
            data: "BBBB".to_owned(),
            mime_type: "image/png".to_owned(),
        }])),
        Message::user("continue"),
    ];

    let body = build_request(
        &request,
        Options {
            supports_vision: true,
            ..Options::default()
        },
    )
    .expect("body");
    let body: Value = serde_json::from_str(&body).expect("json");
    let messages = body["messages"].as_array().expect("messages");

    assert_eq!(
        messages
            .iter()
            .map(|message| message["role"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["assistant", "tool", "tool", "user", "user"]
    );
    assert_eq!(messages[3]["content"].as_array().unwrap().len(), 2);
    assert_eq!(messages[4]["content"], "continue");
}

#[test]
fn history_replays_a_call_the_tool_loop_blocked_with_empty_arguments() {
    let id = ToolCallId::new("q-call").expect("id");
    let mut request = test_request();
    request.messages = vec![
        Message::user("hi"),
        Message::assistant(
            None,
            vec![ToolCall::local(
                id.clone(),
                ToolName::new("read_file").expect("name"),
                "{".to_owned(),
            )],
        ),
        Message::tool_result(
            id,
            ToolName::new("read_file").expect("name"),
            "did not run the call",
            ToolStatus::Error,
        ),
    ];
    let body = build_request(&request, Options::default()).expect("body");
    let body: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(body["messages"][3]["tool_calls"][0]["function"]["arguments"], "{}");
}

#[test]
fn redact_error_detail_masks_credentials() {
    let detail = redact_error_detail(
        r#"{"error":{"message":"rejected alpha/beta","code":"alpha/beta"}}"#,
        "alpha/beta",
    );
    assert!(!detail.contains("alpha/beta"));
    assert!(detail.contains("rejected"));
}

#[test]
fn project_replay_keeps_indivisible_reasoning_with_all_calls() {
    let calls = [
        ToolCall::local(
            ToolCallId::new("vision:0").expect("id"),
            ToolName::new("vision").expect("name"),
            "{}".to_owned(),
        ),
        ToolCall::local(
            ToolCallId::new("read:1").expect("id"),
            ToolName::new("read_file").expect("name"),
            "{}".to_owned(),
        ),
    ];
    let replay = ProviderReplay {
        source: test_provider(),
        parts_json: r#"{"reasoning_details":[{"signature":"opaque"}],"_tool_call_ids":["vision:0","read:1"]}"#
            .to_owned(),
    };
    let retained = project_replay(Some(&replay), &calls, false, true)
        .expect("project")
        .expect("retained");
    assert_eq!(retained.parts_json, replay.parts_json);
    assert!(
        project_replay(Some(&replay), &calls[1..], true, true)
            .expect("project")
            .is_none()
    );
}

#[test]
fn hosted_tool_descriptions_leave_dynamic_tools_capped() {
    let description = "x".repeat(trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES + 1);
    let function = Function {
        name: "dynamic".to_owned(),
        schema: FunctionSchema::Dynamic(json!({"type": "object", "description": description})),
        description,
    };
    let capped = write_tool(&function, ToolDescriptions::Capped);
    assert_eq!(write_tool(&function, ToolDescriptions::Complete), capped);
}
