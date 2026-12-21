//! Explicit host authorization for terminal usage without guest credentials.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::FutureExt;
use http_body_util::{BodyExt, Empty};
use std::sync::atomic::{AtomicBool, Ordering};
use trogonai_harness_auth::SelectedCredential;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::{CancelToken, HttpError};
use trogonai_harness_types::{Credential, CredentialSource};
use trogonai_harness_wasmtime_host::usage_http::{UsageAuthority, UsageHttpGrant};
use wasmtime_wasi_http::{Error, WasiHttpHooks};

struct Authority;

#[async_trait]
impl UsageAuthority for Authority {
    async fn resolve(&self, _: &CancelToken) -> Result<SelectedCredential, HttpError> {
        Ok(SelectedCredential::new(
            Credential::new("fixture-private-key").unwrap(),
            CredentialSource::AiGatewayApiKey,
        ))
    }
}

#[tokio::test]
async fn an_explicit_usage_grant_fetches_with_host_authority_and_scrubs_the_reply() {
    let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).body(
        br#"{"results":[{"model":"fixture-private-key\u001b[31m","request_count":1,"input_tokens":2,"output_tokens":3,"total_cost":1.25}],"secret":"fixture-private-key"}"#,
    )));
    let mut grant = UsageHttpGrant::new(
        Arc::new(Authority),
        transport.clone(),
        Arc::new(FixedTimer::on(FixedClock::new())),
    );
    let request = http::Request::builder()
        .uri("https://ai-gateway.vercel.sh/v1/report?start_date=2026-10-30&end_date=2026-10-30&group_by=model&api_key_id=self")
        .body(Empty::<bytes::Bytes>::new().map_err(|never| match never {}).boxed_unsync())
        .unwrap();
    let (response, _) = Box::into_pin(grant.send_request(request, None, Box::new(async { Ok(()) })))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(!body.contains("fixture-private-key"), "{body}");
    assert!(!body.contains("secret"), "{body}");
    assert!(body.contains("1.25"), "{body}");
    let seen = transport.sent();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].headers["authorization"], "Bearer fixture-private-key");
}

#[tokio::test]
async fn a_usage_grant_never_authorizes_another_method_host_path_or_identity() {
    let transport = Arc::new(ScriptedTransport::new());
    let mut grant = UsageHttpGrant::new(
        Arc::new(Authority),
        transport.clone(),
        Arc::new(FixedTimer::on(FixedClock::new())),
    );
    for (method, url) in [
        ("POST", "https://ai-gateway.vercel.sh/v1/report"),
        ("GET", "https://evil.example/v1/report"),
        ("GET", "https://ai-gateway.vercel.sh:444/v1/report"),
        ("GET", "https://ai-gateway.vercel.sh/v1/models"),
        ("GET", "https://ai-gateway.vercel.sh/v1/report?teamId=someone-else"),
    ] {
        let request = http::Request::builder()
            .method(method)
            .uri(url)
            .body(
                Empty::<bytes::Bytes>::new()
                    .map_err(|never| match never {})
                    .boxed_unsync(),
            )
            .unwrap();
        assert!(matches!(
            Box::into_pin(grant.send_request(request, None, Box::new(async { Ok(()) }))).await,
            Err(Error::HttpRequestDenied)
        ));
    }
    assert!(transport.sent().is_empty());
}

struct Member;

#[async_trait]
impl UsageAuthority for Member {
    async fn resolve(&self, _: &CancelToken) -> Result<SelectedCredential, HttpError> {
        let mut credential = SelectedCredential::new(
            Credential::new("fixture-private-key").unwrap(),
            CredentialSource::TrogonaiLogin,
        );
        credential.team_id = Some("team_host".into());
        credential.account_id = Some("account_host".into());
        Ok(credential)
    }
}

fn report_request() -> http::Request<http_body_util::combinators::UnsyncBoxBody<bytes::Bytes, Error>> {
    http::Request::builder().uri("https://ai-gateway.vercel.sh/v1/report?start_date=2026-10-30&end_date=2026-10-30&group_by=model&api_key_id=self")
        .body(Empty::<bytes::Bytes>::new().map_err(|never| match never {}).boxed_unsync()).unwrap()
}

#[tokio::test]
async fn the_host_selects_member_scope_and_team_and_never_returns_raw_errors() {
    let transport = Arc::new(ScriptedTransport::new().refusing(HttpError::Transport {
        message: "upstream echoed fixture-private-key".into(),
        possibly_delivered: false,
    }));
    let mut grant = UsageHttpGrant::new(
        Arc::new(Member),
        transport.clone(),
        Arc::new(FixedTimer::on(FixedClock::new())),
    );
    let (response, _) = Box::into_pin(grant.send_request(report_request(), None, Box::new(async { Ok(()) })))
        .await
        .unwrap();
    assert_eq!(response.status(), 504);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(body.is_empty());
    let seen = transport.sent();
    assert_eq!(seen[0].headers["x-vercel-ai-gateway-team"], "team_host");
    assert!(seen[0].url.ends_with("group_by=model&metered_scope=user"));
    assert!(!seen[0].url.contains("api_key_id"));
}

struct NeverTimer;

#[async_trait]
impl trogonai_harness_host::Timer for NeverTimer {
    async fn sleep(&self, _: std::time::Duration) {
        std::future::pending().await
    }
}

struct HeldBody(Arc<std::sync::atomic::AtomicBool>);

impl futures_util::Stream for HeldBody {
    type Item = Result<bytes::Bytes, HttpError>;
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Pending
    }
}

impl Drop for HeldBody {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

struct HeldTransport(Arc<std::sync::atomic::AtomicBool>);

#[async_trait]
impl trogonai_harness_host::HttpTransport for HeldTransport {
    async fn send(
        &self,
        _: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, HttpError> {
        Ok(trogonai_harness_host::HttpResponse {
            status: 200,
            headers: Default::default(),
            body: Box::pin(HeldBody(self.0.clone())),
        })
    }
}

#[tokio::test]
async fn dropping_a_pending_host_read_releases_the_upstream_body() {
    let dropped = Arc::new(AtomicBool::new(false));
    let mut grant = UsageHttpGrant::new(
        Arc::new(Authority),
        Arc::new(HeldTransport(dropped.clone())),
        Arc::new(NeverTimer),
    );
    let mut pending = Box::into_pin(grant.send_request(report_request(), None, Box::new(async { Ok(()) })));
    assert!(pending.as_mut().now_or_never().is_none());
    assert!(!dropped.load(Ordering::SeqCst));
    drop(pending);
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cancellation_ends_a_pending_read_without_exposing_a_response() {
    let dropped = Arc::new(AtomicBool::new(false));
    let cancel = CancelToken::new();
    let mut grant = UsageHttpGrant::new(
        Arc::new(Authority),
        Arc::new(HeldTransport(dropped.clone())),
        Arc::new(NeverTimer),
    )
    .with_cancellation(cancel.clone());
    let mut pending = Box::into_pin(grant.send_request(report_request(), None, Box::new(async { Ok(()) })));
    assert!(pending.as_mut().now_or_never().is_none());
    cancel.cancel();
    assert!(matches!(pending.await, Err(Error::HttpRequestDenied)));
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_host_without_explicit_usage_authority_denies_the_report() {
    let mut denied = trogonai_harness_wasmtime_host::http_service::HttpService::denied();
    assert!(matches!(
        Box::into_pin(denied.send_request(report_request(), None, Box::new(async { Ok(()) }))).await,
        Err(Error::HttpRequestDenied)
    ));
}

struct ChangingAuthority(std::sync::atomic::AtomicUsize);

#[async_trait]
impl UsageAuthority for ChangingAuthority {
    async fn resolve(&self, cancel: &CancelToken) -> Result<SelectedCredential, HttpError> {
        let mut selected = Member.resolve(cancel).await?;
        let call = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        selected.account_id = Some(format!("account_{call}"));
        Ok(selected)
    }
}

#[tokio::test]
async fn a_usage_capability_refuses_to_mix_cached_account_identities() {
    let transport = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).body(br#"{"results":[]}"#)));
    let mut grant = UsageHttpGrant::new(
        Arc::new(ChangingAuthority(std::sync::atomic::AtomicUsize::new(0))),
        transport.clone(),
        Arc::new(NeverTimer),
    );
    let (_response, _connection) =
        Box::into_pin(grant.send_request(report_request(), None, Box::new(async { Ok(()) })))
            .await
            .unwrap();
    assert!(matches!(
        Box::into_pin(grant.send_request(report_request(), None, Box::new(async { Ok(()) }))).await,
        Err(Error::HttpRequestDenied)
    ));
    assert_eq!(transport.sent().len(), 1);
}

struct RenewingAuthority(std::sync::atomic::AtomicUsize);

#[async_trait]
impl UsageAuthority for RenewingAuthority {
    async fn resolve(&self, cancel: &CancelToken) -> Result<SelectedCredential, HttpError> {
        let mut selected = Member.resolve(cancel).await?;
        if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
            selected.token = Credential::new("renewed-private-key").unwrap();
        }
        Ok(selected)
    }
}

#[tokio::test]
async fn refreshed_authority_scrubs_both_current_and_previously_leased_keys() {
    let transport = Arc::new(ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(br#"{"results":[]}"#))
        .answering(ScriptedReply::new(200).body(br#"{"results":[{"model":"fixture-private-key/renewed-private-key","request_count":1,"total_cost":1}]}"#)));
    let mut grant = UsageHttpGrant::new(
        Arc::new(RenewingAuthority(std::sync::atomic::AtomicUsize::new(0))),
        transport,
        Arc::new(NeverTimer),
    );
    let (_response, _connection) =
        Box::into_pin(grant.send_request(report_request(), None, Box::new(async { Ok(()) })))
            .await
            .unwrap();
    let (response, _connection) = Box::into_pin(grant.send_request(report_request(), None, Box::new(async { Ok(()) })))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(!text.contains("fixture-private-key"), "{text}");
    assert!(!text.contains("renewed-private-key"), "{text}");
    assert!(text.contains("[redacted]/[redacted]"), "{text}");
}

#[tokio::test]
async fn usage_authorization_cannot_fall_back_to_an_absent_native_credential_provider() {
    let result =
        trogonai_harness_wasmtime_host::native_host_state(trogonai_harness_wasmtime_host::NativeBootstrapOptions {
            oauth_store: trogonai_harness_wasmtime_host::StoreSelection::None,
            usage_reports: true,
            ..Default::default()
        })
        .await;
    assert!(result.is_err());
}
