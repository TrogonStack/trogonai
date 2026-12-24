//! Serializer-backed provider conversion fixtures.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use trogonai_harness_contracts::provider::{
    AttemptOwner, DynamicFunctionTool, ProviderError, ProviderOptions, RequestData, RequestOptions,
    StructuredResponseFormat, ToolChoice, ToolSelection, VerifiedImages, VisionMode,
};
use trogonai_harness_types::service_tier::{ServedServiceTier, ServiceTierPreference};
use trogonai_harness_types::{
    ContentHash, ImageAttachment, McpToolBinding, Message, ModelId, ProviderId, ProviderReplay, ProviderSelection,
    ToolCallId, ToolImage, ToolName, ToolOutputFragment, ToolResultMemory, ToolStatus, ToolStructuredContent,
};
use trogonai_harness_wasmtime_host::host_provider_adapter::{HostProviderAdmission, convert_and_admit};
use trogonai_harness_wasmtime_host::provider_component::trogonstack::trogonai_provider::types as wit;
use trogonai_harness_wasmtime_host::provider_conversion::{
    ProviderConversionError, completion_from_wit, error_from_wit, error_to_wit, event_to_wit, request_from_wit,
    request_to_wit,
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";

fn id(value: &str) -> ToolCallId {
    ToolCallId::new(value).expect("test call id")
}

fn name(value: &str) -> ToolName {
    ToolName::new(value).expect("test tool name")
}

fn round_trip_message(value: Message) -> Message {
    let bytes = serde_json::to_vec(&value).expect("serialize message fixture");
    serde_json::from_slice(&bytes).expect("deserialize message fixture")
}

fn request(messages: Vec<Message>) -> RequestData {
    RequestData {
        model: ModelId::new("rust-model").expect("model"),
        instructions: vec![round_trip_message(Message::system("trusted"))],
        messages,
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

#[test]
fn native_serializer_fixtures_preserve_images_replay_bindings_and_rich_tool_fragments() {
    let encoded_png = trogonai_harness_text::base64::encode(PNG);
    let attachment = ImageAttachment {
        id: 1,
        path: "prompt.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("snapshot.bin".to_owned()),
        snapshot_sha256: Some(ContentHash::of(PNG).to_string()),
    };
    let snapshot =
        trogonai_harness_images::VerifiedSnapshot::verify(&attachment, PNG.to_vec()).expect("verified image fixture");
    let rich_memory = ToolResultMemory::inline(12, 12, false)
        .carrying(vec![ToolImage {
            data: encoded_png.clone(),
            mime_type: "image/png".to_owned(),
        }])
        .carrying_output_fragments(vec![
            ToolOutputFragment::Json(ToolStructuredContent::parse(r#"{"answer":42}"#).expect("structured content")),
            ToolOutputFragment::LinkedResource(
                trogonai_harness_types::ToolLinkedResource::new(
                    "resource://guide",
                    Some("text/plain".to_owned()),
                    Some("guide".to_owned()),
                )
                .expect("linked resource"),
            ),
        ]);
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: ProviderId::Gateway,
            model: ModelId::new("rust-model").expect("model"),
        },
        parts_json: "[]".to_owned(),
    };
    let messages = vec![
        round_trip_message(Message::User {
            content: "inspect".to_owned(),
            images: vec![attachment],
        }),
        round_trip_message(Message::Assistant {
            content: Some("working".to_owned()),
            tool_calls: Vec::new(),
            provider_replay: Some(replay),
            standalone_response: true,
        }),
        round_trip_message(
            Message::tool_result(id("q-call"), name("inspect"), "result", ToolStatus::Success).remembering(rich_memory),
        ),
    ];
    let mut fixture = request(messages);
    fixture.images = VerifiedImages::attached_to(0, vec![snapshot]);
    fixture.tools.selected_dynamic.push(DynamicFunctionTool {
        name: name("server_search"),
        description: "Search".to_owned(),
        input_schema: serde_json::json!({"type":"object"}),
        mcp_binding: Some(McpToolBinding {
            runtime_generation: 2,
            connection_generation: 3,
            catalog_generation: 5,
            auth_generation: 7,
            authority_id: 11,
            definition_digest: ContentHash::of(b"server_search"),
        }),
    });
    fixture.tool_choice = ToolChoice::Named(name("server_search"));
    fixture.options = RequestOptions {
        max_output_tokens: Some(512),
        vision: VisionMode::Required,
        response_format: Some(StructuredResponseFormat {
            name: "answer".to_owned(),
            description: "typed answer".to_owned(),
            schema: serde_json::json!({"type":"object"}),
        }),
        deadline: Some(Duration::from_millis(1_500)),
        retries: AttemptOwner::Agent,
        provider: ProviderOptions::default(),
    };

    let wire = request_to_wit(&fixture).expect("native request converts");
    assert_eq!(wire.instructions.len(), 1);
    assert_eq!(wire.messages.len(), 3);
    assert_eq!(wire.images[0].images[0].data, PNG);
    assert_eq!(
        wire.tools.selected_dynamic[0]
            .mcp_binding
            .as_ref()
            .unwrap()
            .authority_id,
        11
    );
    let wit::Message::Assistant(assistant) = &wire.messages[1] else {
        panic!("assistant fixture")
    };
    assert_eq!(assistant.provider_replay.as_ref().unwrap().parts_json, "[]");
    let wit::Message::ToolResult(result) = &wire.messages[2] else {
        panic!("tool result fixture")
    };
    assert_eq!(result.images[0].data_base64, encoded_png);
    assert!(matches!(
        &result.output_fragments[0],
        wit::ToolOutputFragment::Json(value) if value == r#"{"answer":42}"#
    ));
    assert!(matches!(
        &result.output_fragments[1],
        wit::ToolOutputFragment::LinkedResource(resource)
            if resource.uri == "resource://guide"
    ));

    let restored = request_from_wit(wire).expect("WIT request converts back");
    assert_eq!(restored.images.for_message(0)[0].bytes(), PNG);
    assert_eq!(
        restored.tools.selected_dynamic[0]
            .mcp_binding
            .as_ref()
            .unwrap()
            .authority_id,
        11
    );
    assert_eq!(restored.messages[2].memory().unwrap().images().len(), 1);
    assert_eq!(restored.messages[2].memory().unwrap().output_fragments().len(), 2);
}

#[test]
fn wit_request_round_trip_validates_before_consuming_host_admission() {
    let native = request(vec![Message::user("hello")]);
    let wire = request_to_wit(&native).expect("native request converts");
    let admission = HostProviderAdmission::default();

    let restored = convert_and_admit(wire, &admission).expect("host admits valid request");

    assert_eq!(restored.model.as_str(), "rust-model");
    assert_eq!(restored.instructions.len(), 1);
    assert_eq!(restored.messages.len(), 1);
    assert!(admission.was_admitted());

    let mut malformed = request_to_wit(&native).expect("native request converts");
    malformed.tool_choice = wit::ToolChoice::Named(String::new());
    let untouched = HostProviderAdmission::default();
    assert!(matches!(
        convert_and_admit(malformed, &untouched),
        Err(
            trogonai_harness_wasmtime_host::host_provider_adapter::HostProviderAdapterError::Conversion(
                ProviderConversionError::InvalidValue("tool-choice-name")
            )
        )
    ));
    assert!(!untouched.was_admitted());
}

#[test]
fn gateway_provider_routing_crosses_the_component_boundary_both_ways() {
    let mut native = request(vec![Message::user("hello")]);
    native.options.provider.routing = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["azure", "anthropic"]).expect("valid order"),
        true,
    );
    let wire = request_to_wit(&native).expect("native request converts");
    assert_eq!(wire.options.provider.provider_order, ["azure", "anthropic"]);
    assert!(wire.options.provider.provider_strict);

    let restored = request_from_wit(wire).expect("WIT request converts back");
    assert_eq!(restored.options.provider.routing, native.options.provider.routing);

    let mut malformed = request_to_wit(&native).expect("native request converts");
    malformed.options.provider.provider_order = vec!["Bad Slug".to_owned()];
    assert!(matches!(
        request_from_wit(malformed),
        Err(ProviderConversionError::InvalidValue("provider-order"))
    ));
}

#[test]
fn reverse_stream_conversions_preserve_completion_and_delivery_evidence() {
    let native_outcome = completion_from_wit(outcome()).expect("native completion");
    let event = event_to_wit(trogonai_harness_contracts::provider::StreamEvent::Finished(Box::new(
        native_outcome,
    )))
    .expect("completion event converts");
    let wit::StreamEvent::Finished(finished) = event else {
        panic!("finished event")
    };
    assert_eq!(finished.usage.reasoning_tokens, Some(2));
    assert!(finished.delivery_ambiguous);
    assert_eq!(finished.billing.unwrap().total_cost, 0.25);
    assert_eq!(finished.served_provider.as_deref(), Some("bedrock"));

    let native_error = ProviderError::Transport {
        message: "reset".to_owned(),
        failure: trogonai_harness_contracts::provider::NetworkFailure {
            cause: trogonai_harness_contracts::provider::NetworkFailureCause::ConnectivityLost,
            delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
        },
    };
    let restored = error_from_wit(error_to_wit(native_error));
    let ProviderError::Transport { failure, .. } = restored else {
        panic!("transport error")
    };
    assert!(matches!(
        failure.delivery,
        trogonai_harness_contracts::provider::Delivery::PossiblySent
    ));
}

#[test]
fn malformed_serializer_and_native_values_are_rejected_before_admission() {
    let malformed_id = br#"{
        "role":"tool_result",
        "tool_call_id":"",
        "tool_name":"inspect",
        "content":"x",
        "status":"success"
    }"#;
    assert!(serde_json::from_slice::<Message>(malformed_id).is_err());

    let inconsistent_image = Message::User {
        content: "inspect".to_owned(),
        images: vec![ImageAttachment {
            id: 1,
            path: "prompt.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: Some("snapshot.bin".to_owned()),
            snapshot_sha256: None,
        }],
    };
    assert!(matches!(
        request_to_wit(&request(vec![inconsistent_image])),
        Err(ProviderConversionError::InvalidValue("image-attachment"))
    ));

    let mixed = RequestData {
        instructions: Vec::new(),
        messages: vec![Message::system("not conversation")],
        ..request(Vec::new())
    };
    assert!(matches!(
        request_to_wit(&mixed),
        Err(ProviderConversionError::InvalidPrompt)
    ));

    let invalid_replay = Message::Assistant {
        content: Some("x".to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(ProviderReplay {
            source: ProviderSelection {
                provider: ProviderId::Gateway,
                model: ModelId::new("rust-model").expect("model"),
            },
            parts_json: "{}".to_owned(),
        }),
        standalone_response: true,
    };
    assert!(matches!(
        request_to_wit(&request(vec![invalid_replay])),
        Err(ProviderConversionError::InvalidJson("provider-replay"))
    ));

    let invalid_tool_image =
        Message::tool_result(id("call-invalid-image"), name("inspect"), "result", ToolStatus::Success).remembering(
            ToolResultMemory::inline(6, 6, false).carrying(vec![ToolImage {
                data: "not-an-image".to_owned(),
                mime_type: "image/png".to_owned(),
            }]),
        );
    assert!(matches!(
        request_to_wit(&request(vec![invalid_tool_image])),
        Err(ProviderConversionError::InvalidValue("tool-output-image"))
    ));
}

fn outcome() -> wit::TurnOutcome {
    wit::TurnOutcome {
        served_service_tier: None,
        content: Some("done".to_owned()),
        tool_calls: vec![wit::ToolCall {
            id: "q-call".to_owned(),
            name: "remote".to_owned(),
            arguments_json: "[]".to_owned(),
            provenance: wit::ToolProvenance::ProviderExecuted("ok".to_owned()),
            provisional_id: Some("initial-1".to_owned()),
        }],
        generation_id: None,
        served_provider: Some("bedrock".to_owned()),
        usage: wit::ProviderUsage {
            input_tokens: Some(10),
            output_tokens: Some(4),
            cache_read_tokens: Some(3),
            cache_write_tokens: None,
            reasoning_tokens: Some(2),
        },
        billing: Some(wit::Billing {
            created_at_millis: 1_700_000_000_000,
            model: "rust-model".to_owned(),
            total_cost: 0.25,
            input_tokens: 10,
            output_tokens: 4,
            cache_read_tokens: 3,
            cache_write_tokens: 0,
            reasoning_tokens: Some(2),
            billable_web_search_calls: 1,
        }),
        generation_metadata_invalid: true,
        delivery_ambiguous: true,
        provider_result_fault: Some(wit::ProviderResultFault::IdentityWrongType),
        provider_failure_cause: Some(wit::ProviderFailureCause::NonRetryable),
        provider_failure_detail: Some("bad result".to_owned()),
        provider_state_json: Some(r#"{"cursor":2}"#.to_owned()),
        finish_reason: Some(wit::FinishReason::Stop),
    }
}

#[test]
fn wit_completion_preserves_usage_faults_replay_state_and_tool_provenance() {
    let native = completion_from_wit(outcome()).expect("WIT outcome converts");
    assert_eq!(native.usage.input_tokens, Some(10));
    assert_eq!(native.usage.reasoning_tokens, Some(2));
    assert_eq!(native.billing.as_ref().unwrap().reasoning_tokens, Some(2));
    assert!(native.delivery_ambiguous);
    assert_eq!(native.provider_state_json.as_deref(), Some(r#"{"cursor":2}"#));
    assert_eq!(native.provider_result_fault.unwrap().label(), "wrong_type");
    assert_eq!(native.tool_calls[0].provider_result(), Some("ok"));
    assert_eq!(
        native.tool_calls[0].provisional_id.as_ref().unwrap().as_str(),
        "initial-1"
    );
}

#[test]
fn malformed_wit_values_do_not_enter_native_provider_types() {
    let mut invalid_state = outcome();
    invalid_state.provider_state_json = Some("{".to_owned());
    assert_eq!(
        completion_from_wit(invalid_state),
        Err(ProviderConversionError::InvalidJson("provider-state-json"))
    );

    let mut invalid_cost = outcome();
    invalid_cost.billing.as_mut().unwrap().total_cost = f64::NAN;
    assert_eq!(
        completion_from_wit(invalid_cost),
        Err(ProviderConversionError::InvalidValue("total-cost"))
    );

    let mut invalid_local_arguments = outcome();
    invalid_local_arguments.tool_calls[0].provenance = wit::ToolProvenance::Local;
    assert_eq!(
        completion_from_wit(invalid_local_arguments),
        Err(ProviderConversionError::InvalidJson("tool-arguments"))
    );

    let mut invalid_choice = request_to_wit(&request(Vec::new())).expect("request fixture");
    invalid_choice.tool_choice = wit::ToolChoice::Named(String::new());
    assert!(matches!(
        request_from_wit(invalid_choice),
        Err(ProviderConversionError::InvalidValue("tool-choice-name"))
    ));

    let mut invalid_image = request_to_wit(&request(vec![Message::tool_result(
        id("call-invalid-image"),
        name("inspect"),
        "result",
        ToolStatus::Success,
    )]))
    .expect("request fixture");
    let wit::Message::ToolResult(result) = &mut invalid_image.messages[0] else {
        panic!("tool result fixture")
    };
    result.images.push(wit::ToolOutputImage {
        data_base64: trogonai_harness_text::base64::encode(b"not an image"),
        media_type: "image/png".to_owned(),
    });
    assert!(matches!(
        request_from_wit(invalid_image),
        Err(ProviderConversionError::InvalidValue("tool-output-image"))
    ));
}

#[test]
fn wit_transport_error_preserves_delivery_ambiguity() {
    let native = error_from_wit(wit::ProviderError::Transport(wit::TransportError {
        message: "reset".to_owned(),
        failure: wit::NetworkFailure {
            cause: wit::NetworkFailureCause::StreamStalled,
            delivery: wit::Delivery::PossiblySent,
        },
    }));
    assert!(!native.is_retryable());
    let ProviderError::Transport { failure, .. } = native else {
        panic!("transport error")
    };
    assert!(matches!(
        failure.delivery,
        trogonai_harness_contracts::provider::Delivery::PossiblySent
    ));
}

#[test]
fn unknown_outcome_crosses_wit_without_diagnostics_or_retry_permission() {
    let wire = error_to_wit(ProviderError::OutcomeUnknown("diagnostic for the host only".into()));
    assert!(matches!(
        &wire,
        wit::ProviderError::Malformed(message) if message == ProviderError::WIT_OUTCOME_UNKNOWN
    ));
    let restored = error_from_wit(wire);
    assert!(matches!(restored, ProviderError::OutcomeUnknown(_)));
    assert!(!restored.is_retryable());
}

#[test]
fn malformed_messages_round_trip_even_when_they_resemble_the_unknown_outcome_marker() {
    let marker = ProviderError::WIT_OUTCOME_UNKNOWN;
    for original in [
        String::new(),
        "unexpected response shape".to_owned(),
        marker.to_owned(),
        format!("{marker} "),
        format!(" {marker}"),
        format!("{marker}{marker}"),
    ] {
        let wire = error_to_wit(ProviderError::Malformed(original.clone()));
        assert!(matches!(
            &wire,
            wit::ProviderError::Malformed(message) if message != marker
        ));
        assert!(matches!(error_from_wit(wire), ProviderError::Malformed(message) if message == original));
    }
    // A guest can send a near miss directly, without the native encoder.
    for original in [format!("{marker} "), format!(" {marker}")] {
        let wire = wit::ProviderError::Malformed(original.clone());
        assert!(matches!(error_from_wit(wire), ProviderError::Malformed(message) if message == original));
    }
}

#[test]
fn premium_preference_and_served_confirmation_cross_wit_independently() {
    for preference in [ServiceTierPreference::Off, ServiceTierPreference::Ultrafast] {
        let mut native = request(vec![Message::user("hello")]);
        native.options.provider.service_tier = preference;
        let restored = request_from_wit(request_to_wit(&native).unwrap()).unwrap();
        assert_eq!(restored.options.provider.service_tier, preference);
    }
    for served in [
        None,
        Some(ServedServiceTier::Standard),
        Some(ServedServiceTier::Flex),
        Some(ServedServiceTier::Priority),
        Some(ServedServiceTier::Ultrafast),
    ] {
        let mut completion = completion_from_wit(outcome()).unwrap();
        completion.served_service_tier = served;
        let event = event_to_wit(trogonai_harness_contracts::provider::StreamEvent::Finished(Box::new(
            completion,
        )))
        .unwrap();
        let wit::StreamEvent::Finished(wire) = event else {
            panic!("finished event")
        };
        assert_eq!(completion_from_wit(wire).unwrap().served_service_tier, served);
    }
}

#[test]
fn quota_exhaustion_roundtrips_through_existing_upstream_abi() {
    let wire = error_to_wit(ProviderError::QuotaExhausted);
    let wit::ProviderError::Upstream(ref value) = wire else {
        panic!("existing upstream ABI")
    };
    assert_eq!(value.status, 429);
    assert!(matches!(error_from_wit(wire), ProviderError::QuotaExhausted));
    for (status, message) in [
        (403, ProviderError::QUOTA_EXHAUSTED_BODY),
        (429, "insufficient_quota"),
        (429, "{"),
    ] {
        assert!(matches!(
            error_from_wit(wit::ProviderError::Upstream(wit::UpstreamError {
                status,
                message: message.to_owned(),
            })),
            ProviderError::Upstream { .. }
        ));
    }
}

#[test]
fn legacy_provider_abi_refuses_typed_external_data_without_erasing_or_promoting_it() {
    let observation = trogonai_harness_types::external_observation::ExternalObservation {
        producer: "admitted-producer".into(),
        subscription: "retained-subscription".into(),
        generation: 1,
        delivery: "stable-delivery".into(),
        position: 1,
        text: "untrusted synthetic producer data".into(),
    };
    observation.validate().expect("valid typed external data");
    let fixture = request(vec![
        Message::User {
            content: "before".into(),
            images: Vec::new(),
        },
        round_trip_message(Message::ExternalObservation {
            observation: observation.clone(),
        }),
        Message::User {
            content: "after".into(),
            images: Vec::new(),
        },
    ]);
    fixture
        .validate_prompt()
        .expect("external data is a conversation value, not an invalid instruction lane");
    assert!(matches!(
        request_to_wit(&fixture),
        Err(ProviderConversionError::InvalidValue("unprojected-context"))
    ));
    assert!(
        matches!(&fixture.messages[1], Message::ExternalObservation { observation: retained } if retained == &observation)
    );
}
