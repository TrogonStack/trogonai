#![allow(clippy::expect_used)]
//! Optional Grok metadata must not erase authoritative subscription models.

use async_trait::async_trait;
use std::time::Duration;
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_gateway::model_catalog::{
    CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource, CatalogView, FailureCategory,
};
use trogonai_harness_gateway::xai_grok_models::{GrokModelCatalog, GrokModelCatalogOverrides};
use trogonai_harness_host::Tracer;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::http::HttpError;
use trogonai_harness_host::memory::{ScriptedReply, ScriptedTransport};

struct NeverTimer;

#[async_trait]
impl Timer for NeverTimer {
    async fn sleep(&self, _duration: Duration) {
        std::future::pending::<()>().await;
    }
}

fn inventory() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"data":[{"id":"current-a","model":"current-a","api_backend":"responses","context_window":500123,"max_completion_tokens":32768,"supports_reasoning_effort":true,"reasoning_efforts":[{"value":"medium"}]}]}"#,
    )
}

fn fetch(
    transport: &ScriptedTransport,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
    let tracer = Tracer::disabled();
    let source =
        GrokModelCatalog::new(transport, timer, cancel, None, 0, &tracer).with_overrides(GrokModelCatalogOverrides {
            models_url: Some("http://127.0.0.1:8123/models"),
            modalities_url: Some("http://127.0.0.1:8123/modalities"),
            client_version: None,
        });
    futures_executor::block_on(source.fetch(&CatalogRequest {
        access: CatalogAccess::HostManaged,
        endpoint: "http://127.0.0.1:8123/models",
        view: CatalogView::Full,
    }))
}

fn assert_authoritative_model(catalog: &[CatalogEntry]) {
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].id.as_str(), "current-a");
    assert_eq!(catalog[0].context_window, 500123);
    assert_eq!(catalog[0].max_tokens, 32768);
    assert!(catalog[0].has_reasoning);
    assert_eq!(catalog[0].reasoning_efforts[0].label(), "medium");
    assert!(catalog[0].has_tool_use);
}

fn assert_text_only_catalog(transport: &ScriptedTransport) {
    let result = fetch(transport, &NeverTimer, &CancelToken::new());
    transport.assert_consumed();
    assert_eq!(transport.sent().len(), 2);
    let catalog = result.expect("valid subscription inventory should survive unavailable optional enrichment");
    assert_authoritative_model(&catalog);
    assert!(!catalog[0].has_vision);
    assert!(!catalog[0].has_file_input);
}

fn fetch_with(enrichment: ScriptedReply) {
    let transport = ScriptedTransport::new().answering(inventory()).answering(enrichment);
    assert_text_only_catalog(&transport);
}

#[test]
fn authoritative_inventory_survives_optional_modalities_unavailable() {
    fetch_with(ScriptedReply::new(503));
}

#[test]
fn authoritative_inventory_survives_optional_modalities_malformed() {
    fetch_with(ScriptedReply::json("{"));
}

#[test]
fn optional_modality_auth_and_rate_limit_failures_keep_subscription_inventory() {
    for status in [401, 403, 429] {
        fetch_with(ScriptedReply::new(status));
    }
}

#[test]
fn optional_transport_failures_keep_subscription_inventory() {
    for error in [
        HttpError::Transport {
            message: "optional metadata unavailable".to_owned(),
            possibly_delivered: false,
        },
        HttpError::Timeout,
        HttpError::StreamStalled,
        HttpError::InvalidRequest("optional endpoint rejected".to_owned()),
    ] {
        let transport = ScriptedTransport::new().answering(inventory()).refusing(error);
        assert_text_only_catalog(&transport);
    }
}

#[test]
fn optional_body_failures_keep_subscription_inventory() {
    fetch_with(ScriptedReply::json("{").cut_off());
    fetch_with(ScriptedReply::json("{").disconnected());
}

#[test]
fn optional_oversized_responses_keep_subscription_inventory_without_vision() {
    for excess in [1, 2] {
        fetch_with(ScriptedReply::new(200).body(&vec![b' '; 1024 * 1024 + excess]));
    }
    let models = std::iter::repeat_n(
        r#"{"id":"current-a","input_modalities":["image"],"output_modalities":["text"]}"#,
        129,
    )
    .collect::<Vec<_>>()
    .join(",");
    fetch_with(ScriptedReply::json(&format!("{{\"models\":[{models}]}}")));
}

#[test]
fn missing_optional_models_keep_authoritative_entries_without_vision() {
    for body in [
        r#"{"models":[]}"#,
        r#"{"models":[{"id":"unrelated","input_modalities":["image"],"output_modalities":["text"]}]}"#,
        r#"{}"#,
        r#"{"models":null}"#,
    ] {
        fetch_with(ScriptedReply::json(body));
    }
}

#[test]
fn malformed_optional_model_capabilities_do_not_grant_vision() {
    for body in [
        r#"{"models":[{"id":"current-a","input_modalities":["image"]}]}"#,
        r#"{"models":[{"id":"current-a","input_modalities":null,"output_modalities":["text"]}]}"#,
        r#"{"models":[{"id":"current-a","input_modalities":["image",123],"output_modalities":["text"]}]}"#,
        r#"{"models":[{"id":"current-a","input_modalities":["image"],"output_modalities":["text",123]}]}"#,
        r#"{"models":[123]}"#,
    ] {
        fetch_with(ScriptedReply::json(body));
    }
}

#[test]
fn valid_enrichment_grants_vision_without_replacing_subscription_capabilities() {
    let transport = ScriptedTransport::new()
        .answering(inventory())
        .answering(ScriptedReply::json(
            r#"{"models":[{"id":"current-a","input_modalities":["text","image"],"output_modalities":["text"]}]}"#,
        ));
    let catalog = fetch(&transport, &NeverTimer, &CancelToken::new()).expect("enriched inventory");
    transport.assert_consumed();
    assert_authoritative_model(&catalog);
    assert!(catalog[0].has_vision);
    assert!(catalog[0].has_file_input);
}

#[test]
fn valid_non_text_output_metadata_still_excludes_incompatible_models() {
    let transport = ScriptedTransport::new()
        .answering(inventory())
        .answering(ScriptedReply::json(
            r#"{"models":[{"id":"current-a","input_modalities":["text"],"output_modalities":["image"]}]}"#,
        ));
    let catalog = fetch(&transport, &NeverTimer, &CancelToken::new()).expect("valid inventory");
    transport.assert_consumed();
    assert!(catalog.is_empty());
}

enum EnrichmentEnd {
    Timeout,
    Cancellation,
}

struct EnrichmentTimer<'a> {
    transport: &'a ScriptedTransport,
    cancel: &'a CancelToken,
    end: EnrichmentEnd,
}

#[async_trait]
impl Timer for EnrichmentTimer<'_> {
    async fn sleep(&self, duration: Duration) {
        futures_util::future::poll_fn(|cx| {
            if self.transport.sent().len() == 2 {
                match self.end {
                    EnrichmentEnd::Timeout if duration > Duration::from_millis(5) => {
                        return std::task::Poll::Ready(());
                    }
                    EnrichmentEnd::Cancellation if duration == Duration::from_millis(5) => {
                        self.cancel.cancel();
                        return std::task::Poll::Ready(());
                    }
                    _ => {}
                }
            }
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        })
        .await;
    }
}

#[test]
fn an_optional_body_deadline_preserves_the_authoritative_catalog() {
    let transport = ScriptedTransport::new()
        .answering(inventory())
        .answering(ScriptedReply::new(200).pending_body());
    let cancel = CancelToken::new();
    let timer = EnrichmentTimer {
        transport: &transport,
        cancel: &cancel,
        end: EnrichmentEnd::Timeout,
    };
    let catalog = fetch(&transport, &timer, &cancel).expect("optional timeout is recoverable");
    transport.assert_consumed();
    assert_authoritative_model(&catalog);
    assert!(!catalog[0].has_vision);
}

#[test]
fn cancellation_during_optional_enrichment_is_not_swallowed() {
    let transport = ScriptedTransport::new()
        .answering(inventory())
        .answering(ScriptedReply::new(200).pending_body());
    let cancel = CancelToken::new();
    let timer = EnrichmentTimer {
        transport: &transport,
        cancel: &cancel,
        end: EnrichmentEnd::Cancellation,
    };
    let failure = fetch(&transport, &timer, &cancel).expect_err("cancellation must propagate");
    transport.assert_consumed();
    assert_eq!(failure.category, FailureCategory::Cancellation);
}

#[test]
fn host_reported_optional_cancellation_is_not_swallowed() {
    let transports = [
        ScriptedTransport::new()
            .answering(inventory())
            .refusing(HttpError::Cancelled),
        ScriptedTransport::new()
            .answering(inventory())
            .answering(ScriptedReply::new(200).failing_body(HttpError::Cancelled)),
    ];
    for transport in transports {
        let failure = fetch(&transport, &NeverTimer, &CancelToken::new()).expect_err("cancelled host");
        transport.assert_consumed();
        assert_eq!(failure.category, FailureCategory::Cancellation);
    }
}

#[test]
fn authoritative_inventory_http_failures_remain_fatal() {
    let transport = ScriptedTransport::new().answering(ScriptedReply::new(503));
    let failure = fetch(&transport, &NeverTimer, &CancelToken::new()).expect_err("inventory unavailable");
    transport.assert_consumed();
    assert_eq!(transport.sent().len(), 1);
    assert_eq!(failure.category, FailureCategory::GatewayUnavailable);
}

#[test]
fn authoritative_inventory_transport_failures_remain_fatal() {
    for error in [HttpError::Timeout, HttpError::StreamStalled] {
        let transport = ScriptedTransport::new().refusing(error);
        let failure = fetch(&transport, &NeverTimer, &CancelToken::new()).expect_err("authoritative transport failure");
        transport.assert_consumed();
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(failure.category, FailureCategory::Transport);
    }
}

#[test]
fn oversized_authoritative_inventory_remains_fatal() {
    for excess in [1, 2] {
        let transport =
            ScriptedTransport::new().answering(ScriptedReply::new(200).body(&vec![b' '; 1024 * 1024 + excess]));
        fetch(&transport, &NeverTimer, &CancelToken::new()).expect_err("oversized authoritative inventory");
        transport.assert_consumed();
        assert_eq!(transport.sent().len(), 1);
    }
}

#[test]
fn cancelled_inventory_fetch_never_sends_a_request() {
    let transport = ScriptedTransport::new();
    let cancel = CancelToken::new();
    cancel.cancel();
    let failure = fetch(&transport, &NeverTimer, &cancel).expect_err("already cancelled");
    assert!(transport.sent().is_empty());
    assert_eq!(failure.category, FailureCategory::Cancellation);
}

#[test]
fn malformed_authoritative_inventory_remains_fatal_before_optional_fetch() {
    let bodies = [
        "{",
        r#"{"data":null}"#,
        r#"{"data":[{"model":"current-a","api_backend":"responses","supports_reasoning_effort":false,"reasoning_efforts":[]}]}"#,
        r#"{"data":[{"model":"current-a","api_backend":"responses","context_window":500000,"supports_reasoning_effort":true,"reasoning_efforts":[]}]}"#,
    ];
    for body in bodies {
        let transport = ScriptedTransport::new().answering(ScriptedReply::json(body));
        let failure =
            fetch(&transport, &NeverTimer, &CancelToken::new()).expect_err("malformed authoritative inventory");
        transport.assert_consumed();
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(failure.category, FailureCategory::MalformedResponse);
    }
}
