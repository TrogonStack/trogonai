use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::constants::HEADER_TRACEPARENT;
use crate::jetstream::mocks::MockJetStreamPublisher;
use crate::jetstream::mocks::MockObjectStore;
use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
use tracing::Instrument;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::prelude::*;

#[derive(Clone)]
struct DynamicMaxPayload {
    server_limit: Arc<AtomicUsize>,
}

impl DynamicMaxPayload {
    fn new(server_limit: usize) -> Self {
        Self {
            server_limit: Arc::new(AtomicUsize::new(server_limit)),
        }
    }

    fn set_server_limit(&self, server_limit: usize) {
        self.server_limit.store(server_limit, Ordering::Relaxed);
    }
}

impl MaxPayloadLimit for DynamicMaxPayload {
    fn max_payload(&self) -> MaxPayload {
        MaxPayload::from_server_limit(self.server_limit.load(Ordering::Relaxed))
    }
}

/// A fake store has no bucket to open, so these tests assert the pair by hand.
/// Production code has no such constructor: it gets a binding from opening the
/// bucket, which is the whole point of the type.
fn test_binding<S>(store: S) -> ClaimBucketBinding<S> {
    ClaimBucketBinding::for_test(store, ClaimBucket::new("test-bucket").expect("valid bucket name"))
}

#[tokio::test]
async fn small_payload_publishes_directly() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store.clone()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            HeaderMap::new(),
            Bytes::from(vec![0u8; 512]),
            Duration::from_secs(5),
        )
        .await;

    assert!(outcome.is_ok());
    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].payload.len(), 512);
    assert!(store.stored_objects().is_empty());
}

#[tokio::test]
async fn large_payload_stores_in_object_store_and_publishes_claim() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store.clone()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            HeaderMap::new(),
            Bytes::from(vec![0u8; 2048]),
            Duration::from_secs(5),
        )
        .await;

    assert!(outcome.is_ok());

    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].payload.is_empty());
    assert_eq!(
        messages[0].headers.get(HEADER_CLAIM_CHECK).unwrap().as_str(),
        CLAIM_CHECK_VERSION
    );
    assert_eq!(
        messages[0].headers.get(HEADER_CLAIM_BUCKET).unwrap().as_str(),
        "test-bucket"
    );
    let key = messages[0].headers.get(HEADER_CLAIM_KEY).unwrap().as_str().to_string();
    assert!(key.starts_with("test.subject/"));

    let stored = store.stored_objects();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, key);
    assert_eq!(stored[0].1.len(), 2048);
}

#[tokio::test]
async fn payload_at_exact_threshold_publishes_directly() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store.clone()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            HeaderMap::new(),
            Bytes::from(vec![0u8; 1024]),
            Duration::from_secs(5),
        )
        .await;

    assert!(outcome.is_ok());
    assert_eq!(publisher.published_messages()[0].payload.len(), 1024);
    assert!(store.stored_objects().is_empty());
}

#[tokio::test]
async fn publish_uses_current_max_payload_limit() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let max_payload = DynamicMaxPayload::new(1024 + PROTOCOL_OVERHEAD);
    let cc = ClaimCheckPublisher::new(publisher.clone(), test_binding(store.clone()), max_payload.clone());

    let direct = cc
        .publish_event(
            "test.subject".to_string(),
            HeaderMap::new(),
            Bytes::from(vec![0u8; 512]),
            Duration::from_secs(5),
        )
        .await;
    assert!(direct.is_ok());

    max_payload.set_server_limit(256 + PROTOCOL_OVERHEAD);
    let claimed = cc
        .publish_event(
            "test.subject".to_string(),
            HeaderMap::new(),
            Bytes::from(vec![0u8; 512]),
            Duration::from_secs(5),
        )
        .await;
    assert!(claimed.is_ok());

    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].payload.len(), 512);
    assert!(messages[1].payload.is_empty());
    assert_eq!(store.stored_objects().len(), 1);
}

#[tokio::test]
async fn object_store_failure_returns_store_failed() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    store.fail_next_put();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            HeaderMap::new(),
            Bytes::from(vec![0u8; 2048]),
            Duration::from_secs(5),
        )
        .await;

    assert!(!outcome.is_ok());
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn large_payload_preserves_original_headers() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    let mut headers = HeaderMap::new();
    headers.insert("X-Custom", "value");

    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            headers,
            Bytes::from(vec![0u8; 2048]),
            Duration::from_secs(5),
        )
        .await;

    assert!(outcome.is_ok());
    let msg = &publisher.published_messages()[0];
    assert_eq!(msg.headers.get("X-Custom").unwrap().as_str(), "value");
    assert!(msg.headers.get(HEADER_CLAIM_CHECK).is_some());
}

#[tokio::test]
async fn resolve_claim_returns_payload_when_not_a_claim() {
    let store = MockObjectStore::new();
    let headers = HeaderMap::new();
    let payload = Bytes::from("raw data");

    let result = resolve_claim(&headers, payload.clone(), &store).await;
    assert_eq!(result.unwrap(), payload);
}

#[tokio::test]
async fn resolve_claim_fetches_from_store() {
    let store = MockObjectStore::new();
    let expected = Bytes::from("large payload data");
    store.seed("test.subject/some-id", expected.clone());

    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);
    headers.insert(HEADER_CLAIM_BUCKET, "test-bucket");
    headers.insert(HEADER_CLAIM_KEY, "test.subject/some-id");

    let result = resolve_claim(&headers, Bytes::new(), &store).await;
    assert_eq!(result.unwrap(), expected);
}

#[tokio::test]
async fn resolve_claim_errors_on_missing_key_header() {
    let store = MockObjectStore::new();
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);

    let result = resolve_claim(&headers, Bytes::new(), &store).await;
    assert!(matches!(result, Err(ClaimResolveError::MissingKey)));
}

#[tokio::test]
async fn small_payload_strips_claim_headers() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store.clone()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    let mut headers = HeaderMap::new();
    headers.insert("X-Custom", "keep");
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);
    headers.insert(HEADER_CLAIM_BUCKET, "rogue-bucket");
    headers.insert(HEADER_CLAIM_KEY, "rogue-key");

    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            headers,
            Bytes::from(vec![0u8; 512]),
            Duration::from_secs(5),
        )
        .await;

    assert!(outcome.is_ok());
    let msg = &publisher.published_messages()[0];
    assert_eq!(msg.headers.get("X-Custom").unwrap().as_str(), "keep");
    assert!(msg.headers.get(HEADER_CLAIM_CHECK).is_none());
    assert!(msg.headers.get(HEADER_CLAIM_BUCKET).is_none());
    assert!(msg.headers.get(HEADER_CLAIM_KEY).is_none());
    assert!(store.stored_objects().is_empty());
}

#[tokio::test]
async fn resolver_returns_payload_when_message_has_no_headers() {
    let resolver = ClaimResolver::new(test_binding(MockObjectStore::new()));
    let payload = Bytes::from("raw data");

    let result = resolver.resolve(None, payload.clone()).await;
    assert_eq!(result.unwrap(), payload);
}

#[tokio::test]
async fn resolver_returns_payload_when_headers_carry_no_claim() {
    let resolver = ClaimResolver::new(test_binding(MockObjectStore::new()));
    let headers = HeaderMap::new();
    let payload = Bytes::from("raw data");

    let result = resolver.resolve(Some(&headers), payload.clone()).await;
    assert_eq!(result.unwrap(), payload);
}

#[tokio::test]
async fn resolver_redeems_a_claim_from_its_bucket() {
    let store = MockObjectStore::new();
    let expected = Bytes::from("offloaded body");
    store.seed("test.subject/some-id", expected.clone());
    let resolver = ClaimResolver::new(test_binding(store));

    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);
    headers.insert(HEADER_CLAIM_BUCKET, "test-bucket");
    headers.insert(HEADER_CLAIM_KEY, "test.subject/some-id");

    let result = resolver.resolve(Some(&headers), Bytes::new()).await;
    assert_eq!(result.unwrap(), expected);
}

#[tokio::test]
async fn resolver_redeems_a_claim_that_names_no_bucket() {
    let store = MockObjectStore::new();
    let expected = Bytes::from("offloaded body");
    store.seed("test.subject/some-id", expected.clone());
    let resolver = ClaimResolver::new(test_binding(store));

    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);
    headers.insert(HEADER_CLAIM_KEY, "test.subject/some-id");

    let result = resolver.resolve(Some(&headers), Bytes::new()).await;
    assert_eq!(result.unwrap(), expected);
}

/// A consumer bound to the wrong bucket would otherwise read a bucket that
/// happens to hold nothing under that key and report a missing object, which
/// reads as a lost payload instead of as a misconfiguration.
#[tokio::test]
async fn resolver_rejects_a_claim_from_another_bucket() {
    let store = MockObjectStore::new();
    store.seed("test.subject/some-id", Bytes::from("offloaded body"));
    let resolver = ClaimResolver::new(test_binding(store));
    assert_eq!(resolver.bucket(), "test-bucket");

    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);
    headers.insert(HEADER_CLAIM_BUCKET, "someone-elses-bucket");
    headers.insert(HEADER_CLAIM_KEY, "test.subject/some-id");

    let error = resolver.resolve(Some(&headers), Bytes::new()).await.unwrap_err();
    assert!(matches!(
        error,
        ClaimResolveError::BucketMismatch { ref expected, ref named }
            if expected == "test-bucket" && named == "someone-elses-bucket"
    ));
}

/// A header nobody could have written by configuring a bucket says something a
/// mismatch does not, so it is reported as what it is rather than folded into
/// "some other bucket". The object is left alone either way: a consumer that
/// cannot trust the header has no business spending the key next to it.
#[tokio::test]
async fn resolver_rejects_a_claim_naming_something_that_is_not_a_bucket() {
    let store = MockObjectStore::new();
    store.seed("test.subject/some-id", Bytes::from("offloaded body"));
    let resolver = ClaimResolver::new(test_binding(store));

    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);
    headers.insert(HEADER_CLAIM_BUCKET, "not a bucket");
    headers.insert(HEADER_CLAIM_KEY, "test.subject/some-id");

    let error = resolver.resolve(Some(&headers), Bytes::new()).await.unwrap_err();
    assert!(
        matches!(
            error,
            ClaimResolveError::UnnamableBucket { ref named, source: ClaimBucketError::InvalidCharacter(' ') }
                if named.as_str() == "not a bucket"
        ),
        "{error}"
    );
}

/// The publisher writes the object and only then publishes the claim, so a
/// consumer that cannot read the object is looking at a transient failure and
/// must not treat the message as consumed.
#[tokio::test]
async fn resolver_surfaces_a_store_failure_rather_than_an_empty_body() {
    let store = MockObjectStore::new();
    store.seed("test.subject/some-id", Bytes::from("offloaded body"));
    store.fail_next_get();
    let resolver = ClaimResolver::new(test_binding(store));

    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CLAIM_CHECK, CLAIM_CHECK_VERSION);
    headers.insert(HEADER_CLAIM_BUCKET, "test-bucket");
    headers.insert(HEADER_CLAIM_KEY, "test.subject/some-id");

    let result = resolver.resolve(Some(&headers), Bytes::new()).await;
    assert!(matches!(result, Err(ClaimResolveError::StoreFailed(_))));
}

#[tokio::test]
async fn published_claim_round_trips_through_a_resolver() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store.clone()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );
    let body = Bytes::from(vec![7u8; 4096]);

    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            HeaderMap::new(),
            body.clone(),
            Duration::from_secs(5),
        )
        .await;
    assert!(outcome.is_ok());

    let msg = &publisher.published_messages()[0];
    assert!(msg.payload.is_empty());

    let resolver = ClaimResolver::new(test_binding(store));
    let resolved = resolver
        .resolve(Some(&msg.headers), msg.payload.clone())
        .await
        .expect("resolve");
    assert_eq!(resolved, body);
}

#[tokio::test]
async fn a_retried_message_id_claims_the_same_object_key() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store.clone()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    for _ in 0..2 {
        let mut headers = HeaderMap::new();
        headers.insert("Nats-Msg-Id", "Ev123");
        let outcome = cc
            .publish_event(
                "test.subject".to_string(),
                headers,
                Bytes::from(vec![0u8; 2048]),
                Duration::from_secs(5),
            )
            .await;
        assert!(outcome.is_ok());
    }

    let messages = publisher.published_messages();
    let keys: Vec<_> = messages
        .iter()
        .map(|m| m.headers.get(HEADER_CLAIM_KEY).unwrap().as_str().to_string())
        .collect();
    assert_eq!(keys[0], keys[1]);
    assert!(keys[0].starts_with("test.subject/"));
    assert_eq!(keys[0].split('/').count(), 3);
    assert_eq!(store.stored_objects().len(), 1);
}

#[tokio::test]
async fn a_retried_message_id_keeps_the_stored_claim_object() {
    let publisher = MockJetStreamPublisher::new();
    let store = MockObjectStore::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(store.clone()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );

    let mut first = HeaderMap::new();
    first.insert("Nats-Msg-Id", "Ev123");
    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            first,
            Bytes::from(vec![0u8; 2048]),
            Duration::from_secs(5),
        )
        .await;
    assert!(outcome.is_ok());

    store.fail_next_put();
    let mut retry = HeaderMap::new();
    retry.insert("Nats-Msg-Id", "Ev123");
    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            retry,
            Bytes::from(vec![0u8; 2048]),
            Duration::from_secs(5),
        )
        .await;
    assert!(outcome.is_ok());
    assert_eq!(store.stored_objects().len(), 1);
    assert_eq!(publisher.published_messages().len(), 2);
}

/// Publishes one small event under a span the OpenTelemetry layer records, and
/// returns that span's trace id beside the headers the event went out with.
async fn publish_under_a_span(headers: HeaderMap) -> (String, HeaderMap) {
    opentelemetry::global::set_text_map_propagator(opentelemetry_sdk::propagation::TraceContextPropagator::new());
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder().build();
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("claim-check-test")));
    let _guard = tracing::subscriber::set_default(subscriber);

    let span = tracing::info_span!("webhook");
    let trace_id = span.context().span().span_context().trace_id().to_string();
    let publisher = MockJetStreamPublisher::new();
    let cc = ClaimCheckPublisher::new(
        publisher.clone(),
        test_binding(MockObjectStore::new()),
        MaxPayload::from_server_limit(1024 + PROTOCOL_OVERHEAD),
    );
    let outcome = cc
        .publish_event(
            "test.subject".to_string(),
            headers,
            Bytes::from_static(b"{}"),
            Duration::from_secs(5),
        )
        .instrument(span)
        .await;
    assert!(outcome.is_ok());
    let mut messages = publisher.published_messages();
    assert_eq!(messages.len(), 1);
    (trace_id, messages.remove(0).headers)
}

#[tokio::test]
async fn an_event_carries_the_trace_it_was_published_under() {
    let (trace_id, headers) = publish_under_a_span(HeaderMap::new()).await;

    let traceparent = headers
        .get(HEADER_TRACEPARENT)
        .expect("the event names the span it was published under")
        .as_str();
    assert_eq!(traceparent.split('-').nth(1), Some(trace_id.as_str()), "{traceparent}");
}

#[tokio::test]
async fn a_trace_the_caller_already_named_is_kept() {
    let upstream = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_TRACEPARENT, upstream);

    let (_, headers) = publish_under_a_span(headers).await;

    assert_eq!(
        headers.get(HEADER_TRACEPARENT).map(|value| value.as_str()),
        Some(upstream)
    );
}
