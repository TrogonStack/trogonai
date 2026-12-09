#![allow(clippy::expect_used, clippy::panic)]
//! A configured Chat Completions route reports a throttle as one the turn can wait out, whether it arrived as the
//! response head or inside a stream that had already said 200.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream;
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, RequestOptions, StreamProvider, ToolChoice,
};
use trogonai_harness_gateway::{
    ConfiguredAuth, ConfiguredProviderSpec, ConfiguredStreamProvider, ConfiguredStreamTiming, ToolChoiceMode, bundle,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{Credential, Message, ModelId};

/// Where the clock sits for every test, in epoch seconds.
const NOW: u64 = 1_800_000_000;

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

/// Answers every request with one scripted status, header set and body.
#[derive(Clone)]
struct Scripted {
    status: u16,
    headers: BTreeMap<String, String>,
    body: &'static str,
}

impl Scripted {
    fn answering(status: u16, body: &'static str) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            body,
        }
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.to_owned(), value.to_owned());
        self
    }
}

#[async_trait]
impl HttpTransport for Scripted {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: self.status,
            headers: self.headers.clone(),
            body: Box::pin(stream::iter([Ok(Bytes::from_static(self.body.as_bytes()))])),
        })
    }
}

/// A spec with an identity no other test in this binary uses.
///
/// Requests are paced per provider across the whole process, and a provider
/// that returned 429 is paced until it accepts again. A test sharing an
/// identity with one that was refused would wait its turn on a timer that
/// never fires.
fn spec() -> ConfiguredProviderSpec {
    static NEXT_IDENTITY: AtomicU8 = AtomicU8::new(1);
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "router".to_owned(),
        base_url: "https://router.example/api/v1".to_owned(),
        auth: ConfiguredAuth::Bearer,
        protocol: trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: trogonai_harness_gateway::SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity: [NEXT_IDENTITY.fetch_add(1, Ordering::Relaxed); 32],
        model_metadata: Vec::new(),
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("router/free").expect("model"),
        messages: vec![Message::system("instructions"), Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

/// The first failure the provider reports, whether opening the stream refused
/// or the stream failed after opening.
fn first_failure(transport: Scripted) -> ProviderError {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_secs(NOW));
    let timing = ConfiguredStreamTiming::new(clock, Arc::new(PendingTimer));
    let credential = Credential::new("sk-router-secret").expect("credential");
    let provider = ConfiguredStreamProvider::new(bundle(&spec()), transport, Some(credential), timing);
    futures_executor::block_on(async {
        let mut events = match provider.stream(request()).await {
            Ok(events) => events,
            Err(error) => return error,
        };
        while let Some(event) = events.next().await {
            if let Err(error) = event {
                return error;
            }
        }
        panic!("the stream finished without a failure");
    })
}

/// The wait a rate limit carries; fails the test for any other failure.
fn rate_limit_wait(failure: &ProviderError) -> Option<Duration> {
    match failure {
        ProviderError::RateLimited { retry_after } => *retry_after,
        other => panic!("expected a rate limit, got {other:?}"),
    }
}

const MID_STREAM_THROTTLE: &str = concat!(
    "data: {\"id\":\"gen-1\",\"model\":\"some/model:free\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"gen-1\",\"model\":\"some/model:free\",\"error\":{\"code\":429,\"message\":\"some/model:free is temporarily rate-limited upstream\"},\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\"},\"finish_reason\":\"error\"}]}\n\n",
);

#[test]
fn a_mid_stream_429_reaches_the_agent_as_rate_limited() {
    let failure = first_failure(Scripted::answering(200, MID_STREAM_THROTTLE));
    assert!(matches!(failure, ProviderError::RateLimited { .. }), "{failure:?}");
    assert!(failure.is_retryable());
}

#[test]
fn a_mid_stream_server_error_is_retryable_rather_than_malformed() {
    let failure = first_failure(Scripted::answering(
        200,
        "data: {\"error\":{\"code\":502,\"message\":\"upstream went away\"}}\n\n",
    ));
    assert!(matches!(failure, ProviderError::Upstream { .. }), "{failure:?}");
    assert!(failure.is_retryable());
}

#[test]
fn a_429_without_retry_after_waits_for_the_rate_limit_reset() {
    let reset_millis = (NOW + 42) * 1000;
    let failure = first_failure(
        Scripted::answering(
            429,
            r#"{"error":{"message":"Rate limit exceeded: free-models-per-min"}}"#,
        )
        .with_header("x-ratelimit-reset", &reset_millis.to_string()),
    );
    assert_eq!(rate_limit_wait(&failure), Some(Duration::from_secs(42)));
}

#[test]
fn retry_after_is_read_regardless_of_header_case() {
    let failure =
        first_failure(Scripted::answering(429, r#"{"error":{"message":"slow down"}}"#).with_header("Retry-After", "7"));
    assert_eq!(rate_limit_wait(&failure), Some(Duration::from_secs(7)));
}

#[test]
fn retry_after_wins_over_the_rate_limit_reset() {
    let reset_millis = (NOW + 3600) * 1000;
    let failure = first_failure(
        Scripted::answering(429, r#"{"error":{"message":"slow down"}}"#)
            .with_header("retry-after", "3")
            .with_header("x-ratelimit-reset", &reset_millis.to_string()),
    );
    assert_eq!(rate_limit_wait(&failure), Some(Duration::from_secs(3)));
}

#[test]
fn a_rate_limit_reset_on_a_refusal_that_is_not_a_throttle_is_ignored() {
    let reset_millis = (NOW + 60) * 1000;
    let failure = first_failure(
        Scripted::answering(503, r#"{"error":{"message":"down for maintenance"}}"#)
            .with_header("x-ratelimit-reset", &reset_millis.to_string()),
    );
    assert!(matches!(failure, ProviderError::Upstream { .. }), "{failure:?}");
}

#[test]
fn an_error_chunk_detail_never_carries_the_credential() {
    for body in [
        "data: {\"error\":{\"code\":401,\"message\":\"key sk-router-secret was rejected\"}}\n\n",
        "data: {\"error\":{\"code\":502,\"message\":\"upstream refused Bearer sk-router-secret\"}}\n\n",
    ] {
        let failure = first_failure(Scripted::answering(200, body));
        let said = match &failure {
            ProviderError::Unauthorized(message) | ProviderError::Upstream { message, .. } => message.clone(),
            other => panic!("expected a failure carrying the provider's words, got {other:?}"),
        };
        assert!(!said.contains("sk-router-secret"), "{said}");
        assert!(!format!("{failure:?}").contains("sk-router-secret"), "{failure:?}");
    }
}

#[test]
fn an_unclassified_error_chunk_ends_the_stream_with_the_providers_masked_words() {
    let failure = first_failure(Scripted::answering(
        200,
        "data: {\"error\":{\"message\":\"something went wrong for sk-router-secret\"}}\n\n",
    ));
    let ProviderError::Malformed(said) = &failure else {
        panic!("expected the unclassified failure to stay terminal, got {failure:?}");
    };
    assert!(said.contains("something went wrong"), "{said}");
    assert!(!said.contains("sk-router-secret"), "{said}");
}

#[test]
fn a_credential_cut_off_at_the_detail_limit_leaves_no_fragment_behind() {
    // The detail is bounded before the credential is masked, so a key that
    // straddles the bound arrives only in part.
    let filler = "x".repeat(1024 - 8);
    for error in [
        format!(r#"{{"code":502,"message":"{filler}sk-router-secret"}}"#),
        format!(r#"{{"message":"{filler}sk-router-secret"}}"#),
    ] {
        let body: &'static str = Box::leak(format!("data: {{\"error\":{error}}}\n\n").into_boxed_str());
        let failure = first_failure(Scripted::answering(200, body));
        let said = format!("{failure:?}");
        assert!(!said.contains("sk-route"), "{said}");
        assert!(said.contains(&filler), "{said}");
    }
}
