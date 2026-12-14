use serde_json::json;

use trogonai_harness_types::chat::{Message, ToolCall};
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};
use trogonai_harness_types::{ToolCallId, ToolImage, ToolName, ToolResultMemory, ToolStatus};

use super::*;

fn write_input(messages: &[Message], limits: ReplayLimits) -> Result<Value, ResponsesInputError> {
    write_input_with_options(
        messages,
        limits,
        ToolErrorPresentation::default(),
        &VerifiedImages::none(),
    )
}

#[test]
fn unresolved_attachments_and_misplaced_snapshots_stop_the_request() {
    use trogonai_harness_images::VerifiedSnapshot;
    use trogonai_harness_types::chat::ImageAttachment;

    let prompt = Message::User {
        content: "check".to_owned(),
        images: vec![ImageAttachment {
            id: 1,
            path: "photo.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        }],
    };
    assert_eq!(
        write_input(&[prompt], ReplayLimits::default()),
        Err(ResponsesInputError::UnsupportedMessage { index: 0 })
    );
    let messages = [
        Message::user("check"),
        Message::assistant(Some("ok".to_owned()), vec![]),
    ];
    for index in [1, 2] {
        let snapshot = VerifiedSnapshot::from_admitted(b"png".to_vec(), "image/png");
        let images = VerifiedImages::attached_to(index, vec![snapshot]);
        assert_eq!(
            write_input_with_options(
                &messages,
                ReplayLimits::default(),
                ToolErrorPresentation::default(),
                &images
            ),
            Err(ResponsesInputError::UnsupportedMessage { index })
        );
    }
}

#[test]
fn verbatim_errors_only_change_the_wire_text_of_failed_tools() {
    let id = ToolCallId::new("read-call").expect("valid fixture");
    let name = ToolName::new("read").expect("valid fixture");
    let messages = [
        Message::assistant(None, vec![ToolCall::local(id.clone(), name.clone(), "{}".into())]),
        Message::tool_result(id, name, "missing file", ToolStatus::Error),
    ];
    let ordinary = write_input(&messages, ReplayLimits::default()).expect("valid fixture");
    let verbatim = write_input_with_options(
        &messages,
        ReplayLimits::default(),
        ToolErrorPresentation::Verbatim,
        &Default::default(),
    )
    .expect("valid fixture");
    assert_eq!(ordinary[1]["output"], "Tool error: missing file");
    assert_eq!(verbatim[1]["output"], "missing file");
    assert!(matches!(
        messages[1],
        Message::ToolResult {
            status: ToolStatus::Error,
            ..
        }
    ));
}

#[test]
fn malformed_tool_arguments_are_rejected_before_encoding() {
    let messages = [Message::assistant(
        None,
        vec![ToolCall::local(
            ToolCallId::new("call").expect("id"),
            ToolName::new("read_file").expect("name"),
            "not-json".to_owned(),
        )],
    )];
    assert_eq!(
        write_input(&messages, ReplayLimits::default()),
        Err(ResponsesInputError::InvalidToolArguments)
    );
}

#[test]
fn a_tool_result_is_written_as_function_call_output() {
    let messages = vec![
        Message::User {
            content: "go".to_owned(),
            images: Vec::new(),
        },
        Message::assistant(
            None,
            vec![ToolCall::local(
                ToolCallId::new("q-call-view").expect("id"),
                ToolName::new("write_file").expect("name"),
                "{\"path\":\"a.txt\"}".to_owned(),
            )],
        ),
        Message::ToolResult {
            tool_call_id: ToolCallId::new("q-call-view").expect("id"),
            tool_name: ToolName::new("write_file").expect("name"),
            content: crate::PENDING_TOOL_REVIEW_RESULT.to_owned(),
            status: ToolStatus::Cancelled,
            memory: None,
            created_at: None,
        },
    ];
    let input = write_input(&messages, ReplayLimits::default()).expect("input");
    let encoded = input.to_string();
    assert!(encoded.contains("\"type\":\"function_call_output\""));
    assert!(encoded.contains("\"call_id\":\"q-call-view\""));
}

/// Every executed tool carries result memory, even when it produced no image. Treating the
/// presence of that metadata as an unsupported message made the first follow-up after any
/// Codex or Grok tool call fail before a request reached the provider.
#[test]
fn ordinary_tool_result_memory_does_not_make_text_unencodable() {
    let messages = vec![
        Message::assistant(
            None,
            vec![ToolCall::local(
                ToolCallId::new("call_shell").expect("id"),
                ToolName::new("shell").expect("name"),
                r#"{"command":"date +%Y"}"#.to_owned(),
            )],
        ),
        Message::ToolResult {
            tool_call_id: ToolCallId::new("call_shell").expect("id"),
            tool_name: ToolName::new("shell").expect("name"),
            content: "2026".to_owned(),
            status: ToolStatus::Success,
            memory: Some(ToolResultMemory::inline(4, 4, false)),
            created_at: None,
        },
    ];

    let input = write_input(&messages, ReplayLimits::default()).expect("input");
    assert_eq!(input[1]["type"], "function_call_output");
    assert_eq!(input[1]["call_id"], "call_shell");
    assert_eq!(input[1]["output"], "2026");
}

/// Images stay in the function output beside its text, as data URLs, rather than being
/// dropped or making the whole follow-up unencodable.
#[test]
fn tool_result_images_are_written_beside_the_text() {
    let memory = ToolResultMemory::inline(6, 6, false).carrying(vec![ToolImage {
        data: "cG5n".to_owned(),
        mime_type: "image/png".to_owned(),
    }]);
    let messages = vec![
        Message::assistant(
            None,
            vec![ToolCall::local(
                ToolCallId::new("call_image").expect("id"),
                ToolName::new("read_image").expect("name"),
                "{}".to_owned(),
            )],
        ),
        Message::ToolResult {
            tool_call_id: ToolCallId::new("call_image").expect("id"),
            tool_name: ToolName::new("read_image").expect("name"),
            content: "result".to_owned(),
            status: ToolStatus::Success,
            memory: Some(memory),
            created_at: None,
        },
    ];

    let input = write_input(&messages, ReplayLimits::default()).expect("input");
    assert_eq!(input[1]["output"][0]["type"], "input_text");
    assert_eq!(input[1]["output"][0]["text"], "result");
    assert_eq!(input[1]["output"][1]["type"], "input_image");
    assert_eq!(input[1]["output"][1]["detail"], "auto");
    assert_eq!(input[1]["output"][1]["image_url"], "data:image/png;base64,cG5n");
}

#[test]
fn responses_replay_projection_keeps_text_or_reasoning_only() {
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Codex,
            model: ModelId::new("test").expect("model"),
        },
        parts_json: concat!(
            "[{\"type\":\"reasoning\",\"encrypted_content\":\"cipher\"},",
            "{\"type\":\"message\",\"phase\":\"commentary\"}]"
        )
        .to_owned(),
    };
    let reasoning_only = select_replay_parts(Some(&replay), false, true)
        .expect("reasoning")
        .expect("some");
    assert!(reasoning_only.parts_json.contains("cipher"));
    assert!(!reasoning_only.parts_json.contains("commentary"));

    let text_only = select_replay_parts(Some(&replay), true, false)
        .expect("text")
        .expect("some");
    assert!(text_only.parts_json.contains("commentary"));
    assert!(!text_only.parts_json.contains("cipher"));
}

#[test]
fn responses_replay_projection_borrows_when_nothing_is_filtered() {
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Codex,
            model: ModelId::new("rust-fixture-model").expect("model"),
        },
        parts_json: "[{\"type\":\"reasoning\",\"encrypted_content\":\"kept\"}]".to_owned(),
    };
    let selected = select_replay_parts(Some(&replay), false, true)
        .expect("selected")
        .expect("some");
    assert_eq!(selected.parts_json, replay.parts_json);
}

#[test]
fn subscription_billing_clamps_counters_to_parent_totals() {
    let billing = build_subscription_billing(
        ProviderId::Codex,
        "gpt-test",
        42,
        &ProviderUsage {
            input_tokens: Some(17),
            output_tokens: Some(7),
            cache_read_tokens: Some(5),
            cache_write_tokens: Some(2),
            reasoning_tokens: Some(3),
            charged_micros: None,
        },
    )
    .expect("billing");
    assert_eq!(billing.model.as_str(), "codex/gpt-test");
    assert_eq!(billing.cache_read_tokens, 5);
    assert_eq!(billing.cache_write_tokens, 2);
    assert_eq!(billing.reasoning_tokens, Some(3));

    let bounded = build_subscription_billing(
        ProviderId::Grok,
        "grok-test",
        43,
        &ProviderUsage {
            input_tokens: Some(10),
            output_tokens: Some(4),
            cache_read_tokens: Some(11),
            cache_write_tokens: Some(12),
            reasoning_tokens: Some(5),
            charged_micros: None,
        },
    )
    .expect("bounded");
    assert_eq!(bounded.cache_read_tokens, 0);
    assert_eq!(bounded.cache_write_tokens, 0);
    assert!(bounded.reasoning_tokens.is_none());

    assert!(
        build_subscription_billing(
            ProviderId::Codex,
            "gpt-test",
            44,
            &ProviderUsage {
                input_tokens: Some(10),
                ..ProviderUsage::default()
            },
        )
        .is_none()
    );
}

#[test]
fn assistant_replay_preserves_reasoning_and_commentary_phase() {
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Codex,
            model: ModelId::new("test").expect("model"),
        },
        parts_json: concat!(
            "[{\"type\":\"reasoning\",\"encrypted_content\":\"cipher\"},",
            "{\"type\":\"message\",\"phase\":\"commentary\"}]"
        )
        .to_owned(),
    };
    let messages = [Message::Assistant {
        content: Some("original".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(replay),
        standalone_response: false,
    }];
    let input = write_input(&messages, ReplayLimits::default()).expect("input");
    let items = input.as_array().expect("array");
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0].get("encrypted_content").and_then(Value::as_str),
        Some("cipher")
    );
    assert_eq!(items[1].get("phase").and_then(Value::as_str), Some("commentary"));
    assert_eq!(items[1]["content"][0]["text"].as_str(), Some("original"));
}

#[test]
fn responses_tools_use_the_flat_function_shape() {
    let tools = [ToolSpec {
        name: ToolName::new("read_file").expect("name"),
        description: "Read".to_owned(),
        input_schema: json!({"type":"object","properties":{}}),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    }];
    let (encoded, count) = write_tools(&tools, &[]);
    assert_eq!(count, 1);
    let wire = encoded.to_string();
    assert!(wire.contains("\"type\":\"function\""));
    assert!(wire.contains("\"name\":\"read_file\""));
    assert!(wire.contains("\"strict\":false"));
    assert!(!wire.contains("\"function\":{"));
}

#[test]
fn an_argument_that_says_more_than_a_provider_is_sent_is_cut_short() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a": { "type": "integer", "description": "x".repeat(trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES + 1) }
        }
    });
    let tools = [ToolSpec {
        name: ToolName::new("read_file").expect("name"),
        description: "Read".to_owned(),
        input_schema: schema.clone(),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    }];
    let dynamic = [DynamicFunctionTool {
        name: ToolName::new("mcp_livecheck_add").expect("name"),
        description: "Add two integers.".to_owned(),
        input_schema: schema,
        mcp_binding: None,
    }];

    let (encoded, count) = write_tools(&tools, &dynamic);

    assert_eq!(count, 2);
    for written in encoded.as_array().expect("the tools are a list") {
        let described = written["parameters"]["properties"]["a"]["description"]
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
fn a_selected_mcp_tool_is_written_beside_the_registered_ones() {
    let tools = [ToolSpec {
        name: ToolName::new("read_file").expect("name"),
        description: "Read".to_owned(),
        input_schema: json!({"type":"object","properties":{}}),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    }];
    let dynamic = [DynamicFunctionTool {
        name: ToolName::new("mcp_livecheck_add").expect("name"),
        description: "Add two integers.".to_owned(),
        input_schema: json!({"type":"object","properties":{"a":{"type":"integer"}}}),
        mcp_binding: None,
    }];

    let (encoded, count) = write_tools(&tools, &dynamic);

    assert_eq!(count, 2);
    assert_eq!(encoded[1]["name"].as_str(), Some("mcp_livecheck_add"));
    assert_eq!(encoded[1]["description"].as_str(), Some("Add two integers."));
    assert_eq!(encoded[1]["parameters"]["properties"]["a"]["type"], "integer");
    assert_eq!(encoded[1]["strict"], false);
}

/// A dynamic tool the turn already advertises outright is one tool, not
/// two, the way `containsName` decides it.
#[test]
fn a_selected_tool_already_advertised_is_not_written_twice() {
    let tools = [ToolSpec {
        name: ToolName::new("mcp_livecheck_add").expect("name"),
        description: "Add".to_owned(),
        input_schema: json!({"type":"object"}),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::tool::PermissionTarget::default(),
        permission_category: None,
    }];
    let dynamic = [DynamicFunctionTool {
        name: ToolName::new("mcp_livecheck_add").expect("name"),
        description: "Add two integers.".to_owned(),
        input_schema: json!({"type":"object"}),
        mcp_binding: None,
    }];

    let (_, count) = write_tools(&tools, &dynamic);

    assert_eq!(count, 1);
}

/// The harness sends a recovery note as its own user message after the tool
/// result, so the note is never written into the tool's output.
#[test]
fn a_note_after_a_tool_result_is_its_own_message_not_part_of_the_output() {
    let id = ToolCallId::new("call_list").expect("id");
    let name = ToolName::new("list_files").expect("name");
    let note = "<context-note kind=\"runtime-guidance\">\nContinue.\n</context-note>";
    let messages = vec![
        Message::user("go"),
        Message::assistant(None, vec![ToolCall::local(id.clone(), name.clone(), "{}".to_owned())]),
        Message::tool_result(id, name, "a.txt b.txt", ToolStatus::Success),
        Message::user(note),
    ];

    let input = write_input(&messages, ReplayLimits::default()).expect("input");
    assert_eq!(input[2]["type"], "function_call_output");
    assert_eq!(input[2]["output"], "a.txt b.txt");
    assert_eq!(input[3]["role"], "user");
    assert_eq!(input[3]["content"][0]["text"], note);
}
