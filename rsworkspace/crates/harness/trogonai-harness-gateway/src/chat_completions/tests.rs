use std::num::NonZeroU32;

use bytes::Bytes;
use futures_util::FutureExt;
use trogonai_harness_contracts::provider::{
    ProviderError, RequestData, RequestOptions, ToolChoice, ToolDescriptions, ToolSelection,
};
use trogonai_harness_contracts::schema::{DESCRIPTION_MAX_BYTES, TRUNCATION_MARKER};
use trogonai_harness_contracts::tool::{PermissionTarget, ToolRisk, ToolSpec};
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::ToolName;
use trogonai_harness_types::chat::Message;

use super::*;
use crate::capabilities::ImageInputSupport;
use crate::refusal::Refusal;
use trogonai_harness_types::HttpStatus;

fn local_spec(base_url: &str) -> ConfiguredProviderSpec {
    local_spec_with_binding(base_url, [1; 32])
}

fn local_spec_with_binding(base_url: &str, binding_identity: [u8; 32]) -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        unknown_outcome: crate::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "local".to_owned(),
        base_url: base_url.to_owned(),
        auth: ConfiguredAuth::None,
        protocol: ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity,
        model_metadata: Vec::new(),
    }
}

struct PendingTimer;

#[async_trait::async_trait]
impl trogonai_harness_host::Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }
}

fn configured_refusal(spec: &ConfiguredProviderSpec, reply: ScriptedReply) -> ChatStreamFailure {
    let transport = ScriptedTransport::new().answering(reply);
    let timing = ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer));
    let input = catalog_request("Look up a value", &serde_json::json!({"type":"object"}));
    let opened = bundle(spec)
        .open(&transport, &timing, &input, None, None, &CancelToken::new(), None)
        .now_or_never()
        .expect("scripted refusal must settle without a wait")
        .expect("configured request");
    let OpenChatStream::Refused(failure) = opened else {
        panic!("a 429 cannot open a stream");
    };
    failure
}

#[test]
fn oversized_configured_refusals_keep_the_status_and_retry_hint_without_trusting_a_quota_prefix() {
    let quota = ProviderError::QUOTA_EXHAUSTED_BODY;
    let mut body = quota.as_bytes().to_vec();
    body.resize(64 * 1024, b' ');
    let prefix = Bytes::from(body);
    let refusal = ScriptedReply::new(429).header("retry-after", "7");
    let mut spec = local_spec("https://provider.example/v1");
    for (identity, protocol) in [
        (101, spec.protocol.clone()),
        (102, ConfiguredProtocol::OpenaiResponses { list_models: false }),
        (
            103,
            ConfiguredProtocol::AnthropicMessages(AnthropicMessagesOptions::default()),
        ),
    ] {
        spec.protocol = protocol;
        spec.binding_identity = [identity; 32];
        let complete = configured_refusal(&spec, refusal.clone().chunks([prefix.clone()]));
        assert_eq!(complete.kind, StreamFailureKind::QuotaExhausted);
        assert_eq!(complete.detail.trim_end(), quota);

        let oversized = configured_refusal(
            &spec,
            refusal.clone().chunks([prefix.clone(), Bytes::from_static(b" ")]),
        );
        assert_eq!(oversized.refused_with, Some(HttpStatus::new(429)));
        assert_eq!(oversized.retry_after_seconds, Some(7));
        assert_eq!(oversized.kind, StreamFailureKind::RateLimited);
        assert!(oversized.detail.is_empty());
    }
}

fn placement_refusal(status: u16) -> Refusal {
    Refusal {
        status: HttpStatus::new(status),
        retry_after_seconds: None,
        raw: r#"{"error":{"message":"System message must be at the beginning.","type":"BadRequestError","code":400}}"#
            .to_owned(),
    }
}

#[test]
fn a_system_message_placement_refusal_names_the_setting_that_avoids_it() {
    let spec = local_spec("http://localhost:1234/v1");
    let detail = with_setting_hint(&spec, &placement_refusal(400), "refused".to_owned());
    assert_eq!(
        detail,
        r#"refused (this server accepts one leading system message: set "system_messages": "single" on provider "local")"#
    );
}

#[test]
fn a_provider_already_sending_one_system_message_is_not_told_to_set_it() {
    let mut spec = local_spec("http://localhost:1234/v1");
    spec.protocol = ConfiguredProtocol::OpenaiChatCompletions {
        system_messages: SystemMessages::Single,
        reasoning_effort: None,
        tool_choice_mode: ToolChoiceMode::Omit,
        fallback_models: Vec::new(),
        list_models: false,
    };
    let detail = with_setting_hint(&spec, &placement_refusal(400), "refused".to_owned());
    assert_eq!(detail, "refused");
}

#[test]
fn only_a_bad_request_naming_system_message_placement_gets_the_hint() {
    let spec = local_spec("http://localhost:1234/v1");
    assert_eq!(
        with_setting_hint(&spec, &placement_refusal(500), "failed".to_owned()),
        "failed"
    );
    let other = Refusal {
        status: HttpStatus::new(400),
        retry_after_seconds: None,
        raw: r#"{"error":{"message":"model not found"}}"#.to_owned(),
    };
    assert_eq!(with_setting_hint(&spec, &other, "refused".to_owned()), "refused");
}

#[test]
fn adapter_binds_replay_to_endpoint_authority_and_wires_projection() {
    let adapter = bundle(&local_spec("http://localhost:1234/v1"));
    let replay = ProviderReplay {
        source: ProviderSelection {
            provider: adapter.provider_id(),
            model: ModelId::new("model").expect("model"),
        },
        parts_json: r#"{"reasoning_details":[{"signature":"signed"}],"_tool_call_ids":[]}"#.to_owned(),
    };
    let selected = adapter
        .project_replay(Some(&replay), &[], false, true)
        .expect("project")
        .expect("selected");
    assert_eq!(selected.parts_json, replay.parts_json);
    assert!(
        adapter
            .project_replay(Some(&replay), &[], true, false)
            .expect("project")
            .is_none()
    );
    let request = RequestData {
        model: ModelId::new("model").expect("model"),
        instructions: vec![Message::system("instructions")],
        messages: vec![Message::Assistant {
            content: Some("answer".to_owned()),
            tool_calls: Vec::new(),
            provider_replay: Some(replay.clone()),
            standalone_response: false,
        }],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    };
    let matching = adapter.build_request(&request).expect("matching body");
    assert!(matching.contains("reasoning_details"));
    let other = bundle(&local_spec_with_binding("http://localhost:5678/v1", [2; 32]));
    let stripped = other.build_request(&request).expect("stripped body");
    assert!(!stripped.contains("reasoning_details"));
}

fn body_for(fallback_models: &[&str], selected: &str) -> serde_json::Value {
    let mut spec = local_spec("https://router.example/api/v1");
    spec.protocol = ConfiguredProtocol::OpenaiChatCompletions {
        system_messages: SystemMessages::Separate,
        reasoning_effort: None,
        tool_choice_mode: ToolChoiceMode::Omit,
        fallback_models: fallback_models
            .iter()
            .map(|model| ModelId::new(*model).expect("model"))
            .collect(),
        list_models: false,
    };
    let request = RequestData {
        model: ModelId::new(selected).expect("model"),
        instructions: vec![Message::system("instructions")],
        messages: vec![Message::user("hello")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    };
    let body = bundle(&spec).build_request(&request).expect("body");
    serde_json::from_str(&body).expect("json body")
}

#[test]
fn fallback_models_follow_the_selected_model_in_the_request() {
    let body = body_for(&["qwen/qwen3-coder:free", "openrouter/free"], "some/model:free");
    assert_eq!(body["model"], "some/model:free");
    assert_eq!(
        body["models"],
        serde_json::json!(["some/model:free", "qwen/qwen3-coder:free", "openrouter/free"])
    );
}

#[test]
fn a_selected_model_listed_as_a_fallback_is_not_tried_twice() {
    let body = body_for(&["qwen/qwen3-coder:free", "openrouter/free"], "qwen/qwen3-coder:free");
    assert_eq!(
        body["models"],
        serde_json::json!(["qwen/qwen3-coder:free", "openrouter/free"])
    );
}

#[test]
fn a_provider_without_fallback_models_sends_no_models_field() {
    let body = body_for(&[], "some/model");
    assert!(body.get("models").is_none(), "{body}");
}

#[test]
fn configured_capability_lookup_matches_catalog_projection() {
    let spec = ConfiguredProviderSpec {
        unknown_outcome: crate::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "local".to_owned(),
        base_url: "http://localhost:1234/v1".to_owned(),
        auth: ConfiguredAuth::None,
        protocol: ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity: [2; 32],
        model_metadata: vec![
            ConfiguredModelMetadata {
                id: "small".to_owned(),
                context_window: Some(8192),
                max_output_tokens: Some(512),
                supports_tool_use: Some(true),
                supports_vision: Some(true),
                ..Default::default()
            },
            ConfiguredModelMetadata {
                id: "large".to_owned(),
                context_window: Some(32768),
                max_output_tokens: Some(1024),
                supports_tool_use: Some(false),
                supports_vision: None,
                ..Default::default()
            },
            ConfiguredModelMetadata {
                id: "partial".to_owned(),
                context_window: None,
                max_output_tokens: Some(128),
                supports_tool_use: None,
                supports_vision: None,
                ..Default::default()
            },
            ConfiguredModelMetadata {
                id: "unknown".to_owned(),
                context_window: None,
                max_output_tokens: None,
                supports_tool_use: None,
                supports_vision: None,
                ..Default::default()
            },
        ],
    };
    let provider = bundle(&spec);
    let catalog = provider
        .fetch_catalog(CatalogRequest {
            endpoint: "unused",
            access: trogonai_harness_auth::CatalogAccess::PublicOnly(
                trogonai_harness_auth::CatalogPublicOnly::NoCredential,
            ),
            view: crate::model_catalog::CatalogView::Full,
        })
        .expect("catalog");
    for entry in &catalog {
        let actual = provider.lookup_capabilities(entry.id.as_str());
        let expected = Capabilities::default().merge(Some(&entry.gateway_metadata()));
        assert_eq!(expected, actual);
        let sighted = entry.id.as_str() == "small";
        assert_eq!(actual.features().vision, sighted);
        assert_eq!(
            actual.image_input_support(),
            if sighted {
                ImageInputSupport::Native
            } else {
                ImageInputSupport::NonNative
            }
        );
    }
    assert_eq!(
        provider.lookup_capabilities("small").max_output_tokens(),
        Some(NonZeroU32::new(512).expect("512"))
    );
    assert_eq!(
        provider.lookup_capabilities("large").max_output_tokens(),
        Some(NonZeroU32::new(1024).expect("1024"))
    );
    assert!(provider.lookup_capabilities("partial").context_window().is_none());
    assert!(provider.lookup_capabilities("unknown").max_output_tokens().is_none());
    assert_eq!(provider.lookup_capabilities("missing-fast"), Capabilities::default());
}

fn catalog_request(description: &str, schema: &serde_json::Value) -> RequestData {
    RequestData {
        model: ModelId::new("model").expect("model"),
        instructions: vec![Message::system("instructions")],
        messages: vec![Message::user("hello")],
        tools: ToolSelection {
            advertised: vec![ToolSpec {
                name: ToolName::new("lookup").expect("tool name"),
                description: description.to_owned(),
                input_schema: schema.clone(),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            }],
            ..ToolSelection::default()
        },
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

#[test]
fn hosted_tool_descriptions_preserve_the_catalog_on_all_configured_protocols() {
    let prefix = "a".repeat(DESCRIPTION_MAX_BYTES - TRUNCATION_MARKER.len() - 1);
    let suffix = "🚀 Confirm before submitting.";
    let full = format!("{prefix}{suffix}{}", "b".repeat(2060 - prefix.len() - suffix.len()));
    let capped = format!("{prefix}{TRUNCATION_MARKER}");
    let schema = serde_json::json!({
        "type": "object",
        "properties": { "query": { "type": "string", "description": full } }
    });
    let mut capped_schema = schema.clone();
    capped_schema["properties"]["query"]["description"] = serde_json::Value::from(capped.as_str());

    let mut spec = local_spec("https://provider.example/v1");
    for (protocol, schema_key, default_schema) in [
        (spec.protocol.clone(), "parameters", &capped_schema),
        (
            ConfiguredProtocol::OpenaiResponses { list_models: false },
            "parameters",
            &capped_schema,
        ),
        (
            ConfiguredProtocol::AnthropicMessages(AnthropicMessagesOptions::default()),
            "input_schema",
            &schema,
        ),
    ] {
        spec.protocol = protocol;
        let adapter = bundle(&spec);
        let mut request = catalog_request(&full, &schema);
        for (description, arguments) in [(&capped, default_schema), (&full, &schema)] {
            let body = adapter.build_request(&request).expect("configured request");
            let body: serde_json::Value = serde_json::from_str(&body).expect("json");
            let tool = &body["tools"][0];
            let declaration = tool.get("function").unwrap_or(tool);
            assert_eq!(declaration["description"].as_str(), Some(description.as_str()));
            assert_eq!(&declaration[schema_key], arguments);
            request.options.provider.tool_descriptions = ToolDescriptions::Complete;
        }
    }
}
