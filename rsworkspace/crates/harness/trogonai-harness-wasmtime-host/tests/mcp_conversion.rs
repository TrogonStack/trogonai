//! Serializer-backed MCP conversion fixtures.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_mcp::call_result::{InputRequired, LegacyUrlPhase};
use trogonai_harness_mcp::elicitation::Wire;
use trogonai_harness_mcp::features::{common, prompts, resources, tools};
use trogonai_harness_mcp::runtime::ToolSchemaResult;
use trogonai_harness_mcp::selected_schema;
use trogonai_harness_mcp::server_runtime::catalog::McpTool;
use trogonai_harness_mcp::server_runtime::tool_rendering::ContextBound;
use trogonai_harness_types::{ContentHash, McpToolBinding};
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::{
    client as wit_client, types as wit,
};
use trogonai_harness_wasmtime_host::mcp_conversion::{
    McpConversionError, continuation_from_native, prompt_page_to_wit, prompt_result_to_wit, resource_contents_to_wit,
    resource_page_to_wit, selected_tool_to_wit, tool_page_to_wit, tool_result_to_wit,
};

fn bound(bytes: usize) -> ContextBound<'static> {
    ContextBound {
        effective_bytes: bytes,
        source: "test",
    }
}

fn conversion_error<T>(result: Result<T, McpConversionError>) -> McpConversionError {
    match result {
        Ok(_) => panic!("conversion unexpectedly succeeded"),
        Err(error) => error,
    }
}

fn native_tool() -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: "search".to_owned(),
        prefixed_name: "mcp_docs_search".to_owned(),
        title: Some("Search docs".to_owned()),
        description: "Find documentation".to_owned(),
        input_schema_json: r#"{"type":"object"}"#.to_owned(),
        output_schema_json: Some(r#"{"type":"object"}"#.to_owned()),
        icons_json: Some(r#"[{"src":"data:image/png;base64,aQ=="}]"#.to_owned()),
        annotations_json: Some(r#"{"readOnlyHint":true}"#.to_owned()),
        metadata_json: Some(r#"{"origin":"fixture"}"#.to_owned()),
        tags: vec!["docs".to_owned()],
        search_text: "search docs".to_owned(),
        server_instructions: Some("Use the selected documentation scope.".to_owned()),
    }
}

fn binding(connection_generation: u64) -> McpToolBinding {
    McpToolBinding {
        runtime_generation: 2,
        connection_generation,
        catalog_generation: connection_generation + 1,
        auth_generation: connection_generation + 2,
        authority_id: 7,
        definition_digest: ContentHash::of(b"docs/search plus instructions"),
    }
}

#[test]
fn selected_advertisement_preserves_alias_definition_instructions_limits_and_binding() {
    let projected = selected_tool_to_wit(
        &native_tool(),
        binding(3),
        selected_schema::Limits {
            server_instructions: bound(12),
            selected_schema: bound(16 * 1024),
        },
    );

    assert_eq!(projected.info.advertised_name, "mcp_docs_search");
    assert_eq!(projected.info.definition.name, "search");
    assert_eq!(projected.info.server.value, "docs");
    assert_eq!(projected.info.runtime_generation, 2);
    assert_eq!(projected.info.connection_generation, 3);
    assert_eq!(projected.info.authority_id, 7);
    assert_eq!(
        projected.info.definition_digest,
        binding(3).definition_digest.as_bytes()
    );
    let wit_client::Advertisement::Selected(payload) = projected.advertisement else {
        panic!("bounded advertisement should fit")
    };
    assert!(payload.model_output.contains("mcp_docs_search"));
    assert!(payload.model_output.contains("context_limit"));
    assert!(payload.notice.is_some());

    let reconnected = binding(9);
    assert!(binding(3).same_definition(reconnected));
    let renewed = selected_tool_to_wit(
        &native_tool(),
        reconnected,
        selected_schema::Limits {
            server_instructions: bound(12),
            selected_schema: bound(16 * 1024),
        },
    );
    assert_eq!(renewed.info.connection_generation, 9);
    assert_eq!(renewed.info.definition_digest, projected.info.definition_digest);

    let rejected = selected_tool_to_wit(
        &native_tool(),
        binding(3),
        selected_schema::Limits {
            server_instructions: bound(1024),
            selected_schema: bound(8),
        },
    );
    let wit_client::Advertisement::Rejected(payload) = rejected.advertisement else {
        panic!("tiny selected-schema bound should reject")
    };
    assert!(payload.model_output.contains("context_limit_rejection"));
    assert!(payload.notice.is_some());
}

#[test]
fn native_catalog_codecs_preserve_collection_metadata_in_generated_bindings() {
    let tool_page = tools::parse_list_page(
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"search","description":"Find","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true},"_meta":{"source":"fixture"}}],"nextCursor":"tools-next"}}"#,
        tools::Protocol::Modern,
        &tools::Limits::default(),
    )
    .expect("tool page fixture");
    let wire_tools = tool_page_to_wit(&tool_page);
    assert_eq!(wire_tools.next_cursor.as_deref(), Some("tools-next"));
    assert_eq!(
        wire_tools.tools[0].annotations_json.as_deref(),
        Some(r#"{"readOnlyHint":true}"#)
    );
    assert_eq!(
        wire_tools.tools[0].metadata_json.as_deref(),
        Some(r#"{"source":"fixture"}"#)
    );

    let resource_page = resources::parse_resource_page(
        r#"{"jsonrpc":"2.0","id":2,"result":{"resources":[{"uri":"resource://guide","name":"Guide","annotations":{"audience":["user"]},"_meta":{"source":"fixture"}}],"nextCursor":"resources-next"}}"#,
        common::Protocol::Modern,
        &resources::Limits::default(),
    )
    .expect("resource page fixture");
    let wire_resources = resource_page_to_wit(&resource_page);
    assert_eq!(
        wire_resources.items[0].annotations_json.as_deref(),
        Some(r#"{"audience":["user"]}"#)
    );
    assert_eq!(
        wire_resources.items[0].metadata_json.as_deref(),
        Some(r#"{"source":"fixture"}"#)
    );

    let prompt_page = prompts::parse_list_page(
        r#"{"jsonrpc":"2.0","id":3,"result":{"prompts":[{"name":"review","description":"Review","arguments":[{"name":"topic","required":true}],"_meta":{"source":"fixture"}}]}}"#,
        common::Protocol::Modern,
        &prompts::Limits::default(),
    )
    .expect("prompt page fixture");
    let wire_prompts = prompt_page_to_wit(&prompt_page);
    assert_eq!(wire_prompts.prompts[0].arguments[0].name, "topic");
    assert!(wire_prompts.prompts[0].arguments[0].required);
    assert_eq!(
        wire_prompts.prompts[0].metadata_json.as_deref(),
        Some(r#"{"source":"fixture"}"#)
    );
}

#[test]
fn prompt_and_resource_codecs_preserve_every_supported_rich_content_shape() {
    let response = r#"{"jsonrpc":"2.0","id":4,"result":{"description":"Rich","messages":[
        {"role":"user","content":{"type":"text","text":"hello","annotations":{"audience":["user"]},"_meta":{"one":1}}},
        {"role":"assistant","content":{"type":"image","mimeType":"image/png","data":"aW1hZ2U="}},
        {"role":"assistant","content":{"type":"audio","mimeType":"audio/wav","data":"YXVkaW8="}},
        {"role":"user","content":{"type":"resource_link","uri":"resource://guide","name":"Guide","title":"Read","description":"Details","mimeType":"text/plain","size":5,"icons":[{"src":"data:image/png;base64,aQ=="}]}},
        {"role":"user","content":{"type":"resource","resource":{"uri":"resource://inline","mimeType":"application/octet-stream","blob":"YmxvYg==","annotations":{"priority":0.5},"_meta":{"nested":true}},"_meta":{"outer":true}}}
    ]}}"#;
    let prompts::GetOutcome::Complete(native) =
        prompts::parse_get_outcome(response, common::Protocol::Modern, &prompts::Limits::default())
            .expect("prompt fixture")
    else {
        panic!("complete prompt fixture")
    };
    let wire = prompt_result_to_wit(&native).expect("prompt converts");
    assert_eq!(wire.messages.len(), 5);
    assert!(matches!(
        &wire.messages[0].content[0].value,
        wit::ContentValue::Text(text) if text == "hello"
    ));
    assert!(matches!(
        &wire.messages[1].content[0].value,
        wit::ContentValue::Image(image) if image.data == b"image"
    ));
    assert!(matches!(
        &wire.messages[2].content[0].value,
        wit::ContentValue::Audio(audio) if audio.data == b"audio"
    ));
    assert!(matches!(
        &wire.messages[3].content[0].value,
        wit::ContentValue::ResourceLink(link) if link.uri == "resource://guide" && link.size == Some(5)
    ));
    let wit::ContentValue::Embedded(embedded) = &wire.messages[4].content[0].value else {
        panic!("embedded resource")
    };
    assert!(matches!(&embedded.data, wit::ResourceData::Blob(data) if data == b"blob"));
    assert_eq!(embedded.annotations_json.as_deref(), Some(r#"{"priority":0.5}"#));
    assert_eq!(embedded.metadata_json.as_deref(), Some(r#"{"nested":true}"#));
    assert_eq!(
        wire.messages[4].content[0].metadata_json.as_deref(),
        Some(r#"{"outer":true}"#)
    );

    let resources::ReadOutcome::Complete(native_resources) = resources::parse_read_outcome(
        r#"{"jsonrpc":"2.0","id":5,"result":{"contents":[{"uri":"resource://text","text":"guide","annotations":{"audience":["assistant"]},"_meta":{"kind":"text"}},{"uri":"resource://blob","blob":"YmxvYg==","_meta":{"kind":"blob"}}]}}"#,
        common::Protocol::Modern,
        &resources::Limits::default(),
    )
    .expect("resource fixture")
    else {
        panic!("complete resource fixture")
    };
    let wire_resources = resource_contents_to_wit(&native_resources.contents).expect("resource contents convert");
    assert!(matches!(&wire_resources[0].data, wit::ResourceData::Text(text) if text == "guide"));
    assert!(matches!(&wire_resources[1].data, wit::ResourceData::Blob(data) if data == b"blob"));
    assert_eq!(
        wire_resources[0].annotations_json.as_deref(),
        Some(r#"{"audience":["assistant"]}"#)
    );
}

#[test]
fn tool_result_codec_preserves_rich_content_structured_json_metadata_and_failure() {
    let tools::CallOutcome::Complete(native) = tools::parse_call_outcome(
        r#"{"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"failed"},{"type":"image","mimeType":"image/png","data":"aW1hZ2U="},{"type":"resource","resource":{"uri":"resource://error","text":"details","annotations":{"priority":1.0},"_meta":{"nested":true}}}],"structuredContent":{"code":"E_FIXTURE"},"_meta":{"trace":"abc"},"isError":true}}"#,
        tools::Protocol::Modern,
        None,
        8 * 1024 * 1024,
        &tools::Limits::default(),
    )
    .expect("tool result fixture")
    else {
        panic!("complete tool fixture")
    };
    let wire = tool_result_to_wit(&native).expect("tool result converts");
    assert!(wire.is_error);
    assert!(matches!(wire.status, wit::CallStatus::ToolFailure));
    assert_eq!(wire.structured_json.as_deref(), Some(r#"{"code":"E_FIXTURE"}"#));
    assert_eq!(wire.metadata_json.as_deref(), Some(r#"{"trace":"abc"}"#));
    assert_eq!(wire.content.len(), 3);
}

#[test]
fn continuation_conversion_retains_opaque_state_and_rejects_unrepresented_requests() {
    let native = InputRequired {
        input_requests_json: r#"{"confirm":{"method":"elicitation/create","params":{"message":"Continue?","requestedSchema":{"type":"object","properties":{"confirmed":{"type":"boolean"}}}}}}"#.to_owned(),
        request_state_json: Some(r#"{"opaque":[1,2,3]}"#.to_owned()),
        legacy_retry_without_responses: true,
        legacy_url_phase: LegacyUrlPhase::AwaitCompletion,
        legacy_url_completion_signal: None,
    };
    let continuation = continuation_from_native(&native, Wire::ModernMcp, &Default::default())
        .expect("elicitation continuation converts");
    assert_eq!(continuation.requests[0].id, "confirm");
    assert!(matches!(
        &continuation.requests[0].input,
        wit::ElicitationInput::Form(schema)
            if schema == r#"{"type":"object","properties":{"confirmed":{"type":"boolean"}}}"#
    ));
    assert_eq!(
        continuation.request_state_json.as_deref(),
        Some(r#"{"opaque":[1,2,3]}"#)
    );
    assert!(continuation.legacy_retry_without_responses);
    assert_eq!(continuation.legacy_url_phase, LegacyUrlPhase::AwaitCompletion);

    let unsupported = InputRequired {
        input_requests_json: r#"{"roots":{"method":"roots/list"}}"#.to_owned(),
        ..InputRequired::default()
    };
    assert_eq!(
        conversion_error(continuation_from_native(
            &unsupported,
            Wire::ModernMcp,
            &Default::default(),
        )),
        McpConversionError::UnsupportedInputRequest("roots/list")
    );

    let form_without_schema = InputRequired {
        input_requests_json:
            r#"{"confirm":{"method":"elicitation/create","params":{"mode":"form","message":"Continue?"}}}"#.to_owned(),
        ..InputRequired::default()
    };
    assert_eq!(
        conversion_error(continuation_from_native(
            &form_without_schema,
            Wire::ModernMcp,
            &Default::default(),
        )),
        McpConversionError::InvalidJson("input-requests")
    );

    let url_without_url = InputRequired {
        input_requests_json:
            r#"{"confirm":{"method":"elicitation/create","params":{"mode":"url","message":"Open this"}}}"#.to_owned(),
        ..InputRequired::default()
    };
    assert_eq!(
        conversion_error(continuation_from_native(
            &url_without_url,
            Wire::ModernMcp,
            &Default::default(),
        )),
        McpConversionError::InvalidJson("input-requests")
    );
}

#[test]
fn malformed_serializer_state_is_rejected_instead_of_flattened() {
    let mismatched = prompts::GetResult {
        description: None,
        messages: vec![prompts::Message {
            role: prompts::Role::User,
            content_kind: prompts::ContentKind::Image,
            content_json: r#"{"type":"text","text":"not an image"}"#.to_owned(),
        }],
        cache: Default::default(),
    };
    assert_eq!(
        conversion_error(prompt_result_to_wit(&mismatched)),
        McpConversionError::InvalidContent
    );

    let malformed = tools::CompleteResult {
        result_json: "not-json".to_owned(),
        is_error: false,
    };
    assert_eq!(
        conversion_error(tool_result_to_wit(&malformed)),
        McpConversionError::InvalidJson("tool-result")
    );

    let rejected = selected_schema::project(
        &native_tool(),
        None,
        selected_schema::Limits {
            server_instructions: bound(1024),
            selected_schema: bound(1),
        },
    );
    assert!(matches!(rejected, ToolSchemaResult::Rejected(_)));
}
