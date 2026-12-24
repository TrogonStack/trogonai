#![allow(clippy::expect_used)]
//! Provider replay text spans are bounded UTF-8 slices of captured output.

use std::sync::Arc;

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::VerifiedImages;
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, RequestOptions, StreamProvider, ToolChoice,
};
use trogonai_harness_gateway::request_body::{MalformedRequestError, request_body};
use trogonai_harness_gateway::{CodexStreamProvider, project_empty_history_replay, project_replay_for_route};
use trogonai_harness_host::memory::ScriptedTransport;
use trogonai_harness_types::{
    Credential, CredentialSource, IssuedCallId, Message, ModelId, ProviderId, ProviderReplay, ProviderSelection,
    ToolCall, ToolCallId, ToolName, ToolStatus, project_provider_replay,
};

fn replay_message(provider: ProviderId, content: &str, parts: Value) -> Message {
    Message::Assistant {
        content: Some(content.to_owned()),
        tool_calls: Vec::new(),
        provider_replay: Some(ProviderReplay {
            source: ProviderSelection {
                provider,
                model: ModelId::new("rust-fixture-model").expect("a model"),
            },
            parts_json: parts.to_string(),
        }),
        standalone_response: false,
    }
}

fn request(messages: Vec<Message>) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("rust-fixture-model").expect("a model"),
        messages,
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn gateway_body(content: &str, parts: Value) -> Result<String, MalformedRequestError> {
    request_body(&request(vec![replay_message(ProviderId::Gateway, content, parts)]))
}

fn responses_input(message: Message) -> Result<Value, ProviderError> {
    let transport = Arc::new(ScriptedTransport::new());
    let provider = CodexStreamProvider::new(
        transport.clone(),
        Credential::new("fixture").expect("a credential"),
        CredentialSource::HostManaged,
    );
    let result = block_on(provider.stream(request(vec![message])));
    let sent = transport.sent();
    let Some(sent) = sent.first() else {
        return Err(result.err().expect("the request was refused before HTTP"));
    };
    let body: Value =
        serde_json::from_slice(sent.body.as_ref().expect("a request body")).expect("the HTTP request contains JSON");
    Ok(body["input"].clone())
}

#[test]
fn responses_replay_accepts_complete_messages_and_a_capture_cut_inside_the_separator() {
    for tail in ["", "\n", ProviderReplay::MESSAGE_SEPARATOR] {
        let message = replay_message(
            ProviderId::Codex,
            &format!("First.{tail}"),
            json!([{"type":"message", "phase":"commentary", "offset":0, "length":6}]),
        );
        assert_eq!(
            responses_input(message).expect("a complete captured span"),
            json!([{"type":"message", "role":"assistant", "status":"completed", "phase":"commentary", "content":[{"type":"output_text", "text":"First.", "annotations":[]}]}]),
            "tail {tail:?}"
        );
    }

    let message = replay_message(
        ProviderId::Codex,
        "First.\n\nDone.",
        json!([
            {"type":"message", "phase":"commentary", "offset":0, "length":6},
            {"type":"message", "phase":"final_answer", "offset":8, "length":5}
        ]),
    );
    assert_eq!(
        responses_input(message).expect("separate captured messages"),
        json!([
            {"type":"message", "role":"assistant", "status":"completed", "phase":"commentary", "content":[{"type":"output_text", "text":"First.", "annotations":[]}]},
            {"type":"message", "role":"assistant", "status":"completed", "phase":"final_answer", "content":[{"type":"output_text", "text":"Done.", "annotations":[]}]}
        ])
    );
}

#[test]
fn responses_replay_refuses_spans_inside_utf8_without_panicking() {
    for (content, spans) in [
        ("é", vec![(0, 1)]),
        ("a\n\né", vec![(0, 1), (3, 1)]),
        ("a\n\né", vec![(0, 1), (4, 1)]),
    ] {
        let parts: Vec<Value> = spans
            .into_iter()
            .map(|(offset, length)| json!({"type":"message", "offset":offset, "length":length}))
            .collect();
        let message = replay_message(ProviderId::Codex, content, Value::Array(parts));
        assert!(matches!(responses_input(message), Err(ProviderError::BadRequest(_))));
    }
}

#[test]
fn responses_replay_rejects_unaccounted_text_and_non_separator_gaps() {
    for tail in ["x", "\nx", "\n\nx", "\r\n"] {
        let message = replay_message(
            ProviderId::Codex,
            &format!("First.{tail}"),
            json!([{"type":"message", "offset":0, "length":6}]),
        );
        assert!(matches!(responses_input(message), Err(ProviderError::BadRequest(_))));
    }
    for gap in ["", "\n", " ", "\n\n\n"] {
        let message = replay_message(
            ProviderId::Codex,
            &format!("First.{gap}Done."),
            json!([
                {"type":"message", "offset":0, "length":6},
                {"type":"message", "offset":6 + gap.len(), "length":5}
            ]),
        );
        assert!(matches!(responses_input(message), Err(ProviderError::BadRequest(_))));
    }
}

#[test]
fn gateway_replay_refuses_spans_inside_utf8_without_panicking() {
    for (content, spans) in [
        ("é", vec![(0, 1)]),
        ("a\n\né", vec![(0, 1), (3, 1)]),
        ("a\n\né", vec![(0, 1), (4, 1)]),
    ] {
        let parts: Vec<Value> = spans
            .into_iter()
            .map(|(offset, length)| json!({"type":"text", "offset":offset, "length":length}))
            .collect();
        assert_eq!(
            gateway_body(content, Value::Array(parts)),
            Err(MalformedRequestError::InvalidProviderReplay)
        );
    }
}

#[test]
fn configured_reasoning_survives_empty_history_projection_for_compaction() {
    struct Registry;
    impl trogonai_harness_types::provider::ConfiguredProviderRegistry for Registry {
        fn binding_identity(&self, id: &str) -> Option<[u8; 32]> {
            (id == "configured-fixture").then_some([1; 32])
        }
    }
    let source = ProviderSelection {
        provider: ProviderId::parse("configured-fixture")
            .expect("a configured provider")
            .bind(&Registry)
            .expect("a registry-bound authority"),
        model: ModelId::new("rust-fixture-model").expect("a model"),
    };
    let replay = ProviderReplay {
        source: source.clone(),
        parts_json: json!({"reasoning_details":[{"signature":"signed"}], "_tool_call_ids":[]}).to_string(),
    };
    let mut messages = [Message::Assistant {
        content: None,
        tool_calls: Vec::new(),
        provider_replay: Some(replay.clone()),
        standalone_response: false,
    }];
    project_empty_history_replay(&mut messages, &source)
        .expect("compaction must use the configured provider's replay grammar");
    assert_eq!(messages[0].provider_replay(), Some(&replay));
    assert_eq!(
        project_replay_for_route(Some(&replay), &[], false, true).expect("configured reasoning projection"),
        Some(replay)
    );
}

/// Two steps of a provider that numbers its calls per response. The second was renamed, and its
/// replay part still names the id the provider gave it.
#[test]
fn a_renamed_calls_history_is_sent_under_the_providers_own_ids() {
    let source = ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new("rust-fixture-model").expect("a model"),
    };
    let id = |value: &str| ToolCallId::new(value).expect("a call id");
    let name = ToolName::new("read_file").expect("a tool name");
    let mut messages = Vec::new();
    for harness_id in ["call_0", "call_0-r2"] {
        let mut call = ToolCall::local(id(harness_id), name.clone(), "{}".to_owned());
        if harness_id != "call_0" {
            call.issued_as = Some(IssuedCallId {
                id: id("call_0"),
                source: source.clone(),
            });
        }
        let replay = ProviderReplay {
            source: source.clone(),
            parts_json: json!([{"type":"tool-call","toolCallId":"call_0","providerOptions":{"p":{"s":"signed"}}}])
                .to_string(),
        };
        let kept = project_replay_for_route(Some(&replay), std::slice::from_ref(&call), true, true);
        assert_eq!(kept, Ok(Some(replay.clone())));
        messages.push(Message::Assistant {
            content: None,
            tool_calls: vec![call],
            provider_replay: Some(replay),
            standalone_response: false,
        });
        messages.push(Message::tool_result(
            id(harness_id),
            name.clone(),
            "ok",
            ToolStatus::Success,
        ));
    }

    let sent = project_provider_replay(&messages, &source).expect("ids to restore");
    let body = request_body(&request(sent)).expect("the replay parts name the calls beside them");
    assert_eq!(body.matches(r#""toolCallId":"call_0""#).count(), 4, "{body}");
    assert_eq!(body.matches("signed").count(), 2, "{body}");
    assert!(!body.contains("call_0-r2"), "{body}");
}
