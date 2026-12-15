#![allow(clippy::panic, clippy::unwrap_used)]
//! Credential-owned diagnostic redaction through the public gateway stream.

use bytes::Bytes;
use futures_executor::block_on;
use futures_util::StreamExt;
use serde_json::json;
use trogonai_harness_contracts::provider::{
    Delivery, NetworkFailureCause, ProviderError, ProviderRequest, StreamEvent, StreamProvider, VerifiedImages,
};
use trogonai_harness_gateway::GatewayProvider;
use trogonai_harness_host::http::HttpError;
use trogonai_harness_host::memory::{ScriptedReply, ScriptedTransport};
use trogonai_harness_types::{Credential, FinishReason, Message, ModelId};

const CANARY: &str = "public-synthetic-stream-canary-\"quoted\\value";

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("rust/test1").unwrap(),
        messages: vec![Message::user("hello")],
        tools: vec![],
        selected_dynamic: vec![],
        tool_choice: Default::default(),
        options: Default::default(),
        images: VerifiedImages::none(),
    }
}

fn frame(event: serde_json::Value) -> Bytes {
    Bytes::from(format!("data: {event}\n\n"))
}

fn events(transport: ScriptedTransport) -> Vec<Result<StreamEvent, ProviderError>> {
    block_on(async {
        let provider = GatewayProvider::new(transport, Credential::new(CANARY).unwrap());
        match provider.stream(request()).await {
            Ok(stream) => stream.collect().await,
            Err(error) => vec![Err(error)],
        }
    })
}

fn assert_masked(detail: &str) {
    assert!(!detail.contains(CANARY), "diagnostic exposed its credential");
    let encoded = serde_json::to_string(CANARY).unwrap();
    assert!(
        !detail.contains(&encoded[1..encoded.len() - 1]),
        "diagnostic exposed its JSON-encoded credential"
    );
}

#[test]
fn malformed_finish_diagnostics_mask_credentials_and_preserve_prior_text() {
    for reason in [
        format!("unexpected {CANARY}"),
        format!("unexpected {}", serde_json::to_string(CANARY).unwrap()),
    ] {
        let events = events(ScriptedTransport::new().answering(ScriptedReply::new(200).chunks([
            frame(json!({"type":"text-delta","id":"text","delta":"partial answer"})),
            frame(json!({"type":"finish","finishReason":{"unified":reason}})),
        ])));
        assert!(matches!(&events[0], Ok(StreamEvent::Content(text)) if text == "partial answer"));
        assert_eq!(events.len(), 2);
        let Err(ProviderError::Malformed(detail)) = &events[1] else {
            panic!("expected the original malformed error classification");
        };
        assert!(detail.contains("unknown reason"));
        assert_masked(detail);
    }
}

#[test]
fn structured_provider_failure_details_mask_credentials() {
    let events = events(ScriptedTransport::new().answering(ScriptedReply::new(200).chunks([
        frame(json!({"type":"error","error":{"code":"invalid_request_error","message":format!("request denied {CANARY}")}})),
        frame(json!({"type":"finish","finishReason":{"unified":"error"}})),
    ])));
    let Some(Ok(StreamEvent::Finished(completion))) = events.last() else {
        panic!("expected the original structured provider failure");
    };
    assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError));
    let detail = completion.provider_failure_detail.as_deref().unwrap();
    assert!(detail.contains("request denied"));
    assert_masked(detail);
}

#[test]
fn structured_failure_redaction_happens_before_diagnostic_clipping() {
    let message = format!("{}{CANARY}", "x".repeat(550));
    let events = events(ScriptedTransport::new().answering(ScriptedReply::new(200).chunks([
        frame(json!({"type":"error","error":{"code":"invalid_request_error","message":message}})),
        frame(json!({"type":"finish","finishReason":{"unified":"error"}})),
    ])));
    let Some(Ok(StreamEvent::Finished(completion))) = events.last() else {
        panic!("expected a structured provider failure");
    };
    let detail = completion.provider_failure_detail.as_deref().unwrap();
    assert_eq!(detail.len(), 600);
    assert!(
        !detail.contains("public-synthetic-stream"),
        "diagnostic clipping exposed a credential prefix"
    );
}

#[test]
fn stream_transport_diagnostics_mask_credentials_without_changing_delivery_evidence() {
    let events = events(ScriptedTransport::new().answering(ScriptedReply::new(200).failing_body(
        HttpError::Transport {
            message: format!("body interrupted {CANARY}"),
            possibly_delivered: true,
        },
    )));
    let Err(ProviderError::Transport { message, failure }) = &events[0] else {
        panic!("expected the original transport error classification");
    };
    assert_eq!(failure.delivery, Delivery::PossiblySent);
    assert_eq!(failure.cause, NetworkFailureCause::TransportInterrupted);
    assert!(message.contains("body interrupted"));
    assert_masked(message);
}

#[test]
fn request_transport_diagnostics_mask_credentials_without_changing_delivery_evidence() {
    let events = events(ScriptedTransport::new().refusing(HttpError::Transport {
        message: format!("request rejected {CANARY}"),
        possibly_delivered: false,
    }));
    let Err(ProviderError::Transport { message, failure }) = &events[0] else {
        panic!("expected the original transport error classification");
    };
    assert_eq!(failure.delivery, Delivery::DefinitelyUnsent);
    assert!(message.contains("request rejected"));
    assert_masked(message);
}

#[test]
fn non_secret_diagnostics_and_cancellation_preserve_their_meaning() {
    let events = events(
        ScriptedTransport::new().answering(ScriptedReply::new(200).chunks([frame(
            json!({"type":"finish","finishReason":{"unified":"unrecognized"}}),
        )])),
    );
    assert!(
        matches!(&events[0], Err(ProviderError::Malformed(detail)) if detail == "the stream finished for an unknown reason `unrecognized`")
    );
    let cancelled = events_from_cancelled_body();
    assert!(matches!(cancelled.as_slice(), [Err(ProviderError::Cancelled)]));
}

fn events_from_cancelled_body() -> Vec<Result<StreamEvent, ProviderError>> {
    events(ScriptedTransport::new().answering(ScriptedReply::new(200).failing_body(HttpError::Cancelled)))
}

#[test]
fn successful_content_reasoning_and_exact_usage_remain_unchanged() {
    let events = events(ScriptedTransport::new().answering(ScriptedReply::new(200).chunks([
        frame(json!({"type":"text-delta","id":"text","delta":"answer"})),
        frame(json!({"type":"reasoning-delta","id":"reasoning","delta":"reason"})),
        frame(json!({"type":"finish","finishReason":{"unified":"stop"},"usage":{"inputTokens":{"total":17},"outputTokens":{"total":9}}})),
    ])));
    assert!(matches!(&events[0], Ok(StreamEvent::Content(text)) if text == "answer"));
    assert!(matches!(&events[1], Ok(StreamEvent::Reasoning(text)) if text == "reason"));
    let Ok(StreamEvent::Finished(completion)) = &events[2] else {
        panic!("expected a successful completion");
    };
    assert_eq!(completion.finish_reason, Some(FinishReason::Stop));
    assert_eq!(completion.usage.input_tokens, Some(17));
    assert_eq!(completion.usage.output_tokens, Some(9));
    assert!(completion.provider_failure_detail.is_none());
}
