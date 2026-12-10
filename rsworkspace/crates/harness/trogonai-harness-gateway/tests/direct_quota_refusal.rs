#![allow(clippy::panic)]
//! Provider entry points retain quota evidence before formatting diagnostics.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use futures_executor::block_on;
use trogonai_harness_contracts::{EventStream, ProviderError};
use trogonai_harness_gateway::{openai_codex, xai_grok};
use trogonai_harness_host::{CancelToken, HttpError, HttpRequest, HttpResponse, HttpTransport};

struct Refusal {
    status: u16,
    body: &'static str,
    sends: AtomicUsize,
}

#[async_trait]
impl HttpTransport for Refusal {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.sends.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse {
            status: self.status,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter([Ok(Bytes::from_static(
                self.body.as_bytes(),
            ))])),
        })
    }
}

fn refusal(codex: bool, status: u16, body: &'static str) -> ProviderError {
    let transport = Refusal {
        status,
        body,
        sends: AtomicUsize::new(0),
    };
    let cancel = CancelToken::new();
    let result: Result<EventStream, ProviderError> = block_on(async {
        if codex {
            openai_codex::stream_prepared(
                &transport,
                "{}",
                &openai_codex::CodexRequestAuth::default(),
                None,
                Some("http://127.0.0.1:1/responses"),
                &cancel,
                openai_codex::CodexLimits::default(),
                None,
            )
            .await
        } else {
            xai_grok::stream_prepared(
                &transport,
                "grok-test",
                "{}",
                &xai_grok::GrokRequestAuth::default(),
                None,
                None,
                Some("http://127.0.0.1:1/responses"),
                &cancel,
                None,
            )
            .await
        }
    });
    assert_eq!(transport.sends.load(Ordering::SeqCst), 1);
    match result {
        Err(error) => error,
        Ok(_) => panic!("HTTP refusal cannot open a response stream"),
    }
}

#[test]
fn codex_retains_structured_quota_before_formatting() {
    assert!(matches!(
        refusal(true, 429, ProviderError::QUOTA_EXHAUSTED_BODY),
        ProviderError::QuotaExhausted
    ));
}

#[test]
fn grok_retains_structured_quota_before_formatting() {
    assert!(matches!(
        refusal(false, 429, ProviderError::QUOTA_EXHAUSTED_BODY),
        ProviderError::QuotaExhausted
    ));
}

#[test]
fn direct_refusal_controls_preserve_pacing_and_diagnostics() {
    for codex in [true, false] {
        for body in ["{", "insufficient_quota", r#"{"error":{"code":"rate_limit_exceeded"}}"#] {
            assert!(matches!(refusal(codex, 429, body), ProviderError::RateLimited { .. }));
        }
        assert!(matches!(
            refusal(codex, 403, ProviderError::QUOTA_EXHAUSTED_BODY),
            ProviderError::Unauthorized(_)
        ));
        assert!(matches!(
            refusal(codex, 400, r#"{"error":{"message":"invalid fixture input"}}"#),
            ProviderError::BadRequest(detail) if detail.contains("invalid fixture input")
        ));
    }
}
