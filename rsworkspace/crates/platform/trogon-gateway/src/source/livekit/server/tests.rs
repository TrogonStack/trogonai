use super::*;
use crate::source::livekit::test_support::{
    TEST_API_KEY, TEST_NOW, sign, sign_with, test_secret, valid_claims, valid_token,
};
use axum::body::Body;
use axum::http::Request;
use jsonwebtoken::Algorithm;
use serde_json::json;
use tower::ServiceExt;
use tracing_subscriber::util::SubscriberInitExt;
use trogon_nats::NatsToken;
use trogon_nats::jetstream::StreamMaxAge;
use trogon_nats::jetstream::{ClaimBucket, ClaimBucketBinding};
use trogon_nats::jetstream::{
    ClaimCheckPublisher, MaxPayload, MockJetStreamContext, MockJetStreamPublisher, MockObjectStore,
};
use trogon_std::time::FixedEpochClock;

const ROOM_STARTED: &[u8] =
    br#"{"event":"room_started","id":"EV_abc123","createdAt":"1692985556","room":{"name":"standup"}}"#;

fn wrap_publisher(publisher: MockJetStreamPublisher) -> ClaimCheckPublisher<MockJetStreamPublisher, MockObjectStore> {
    ClaimCheckPublisher::new(
        publisher,
        ClaimBucketBinding::for_test(MockObjectStore::new(), ClaimBucket::default()),
        MaxPayload::from_server_limit(usize::MAX),
    )
}

fn test_config() -> LiveKitConfig {
    LiveKitConfig {
        api_key: LiveKitApiKey::new(TEST_API_KEY).unwrap(),
        api_secret: LiveKitApiSecret::new(test_secret()).unwrap(),
        subject_prefix: DottedNatsToken::new("livekit").unwrap(),
        stream_name: NatsToken::new("LIVEKIT").unwrap(),
        stream_max_age: StreamMaxAge::from_secs(3600).unwrap(),
        nats_ack_timeout: NonZeroDuration::from_secs(10).unwrap(),
        token_leeway: NonZeroDuration::from_secs(60).unwrap(),
    }
}

fn tracing_guard() -> tracing::subscriber::DefaultGuard {
    tracing_subscriber::fmt().with_test_writer().set_default()
}

fn mock_app(publisher: MockJetStreamPublisher) -> Router {
    router_with_clock(
        wrap_publisher(publisher),
        &test_config(),
        FixedEpochClock::from_secs(TEST_NOW),
    )
}

fn webhook_request(body: &[u8], authorization: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/webhook")
        .header("content-type", "application/webhook+json")
        .header("user-agent", "LiveKit");
    if let Some(authorization) = authorization {
        builder = builder.header(HEADER_AUTHORIZATION, authorization);
    }
    builder.body(Body::from(body.to_vec())).unwrap()
}

fn signed_request(body: &[u8]) -> Request<Body> {
    webhook_request(body, Some(&valid_token(body)))
}

fn assert_unroutable(publisher: &MockJetStreamPublisher, expected_reason: &str) {
    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 1, "expected exactly one unroutable publish");
    assert_eq!(messages[0].subject, "livekit.unroutable");
    assert_eq!(
        messages[0].headers.get(NATS_HEADER_REJECT_REASON).map(|v| v.as_str()),
        Some(expected_reason),
    );
}

#[tokio::test]
async fn provision_creates_stream() {
    let _guard = tracing_guard();
    let js = MockJetStreamContext::new();

    provision(&js, &test_config()).await.unwrap();

    let streams = js.created_streams();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].name, "LIVEKIT");
    assert_eq!(streams[0].subjects, vec!["livekit.>"]);
    assert_eq!(streams[0].max_age, Duration::from_secs(3600));
}

#[tokio::test]
async fn valid_event_publishes_raw_body_with_headers() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let app = mock_app(publisher.clone());

    let resp = app.oneshot(signed_request(ROOM_STARTED)).await.unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].subject, "livekit.room_started");
    assert_eq!(messages[0].payload.as_ref(), ROOM_STARTED);
    let header = |name: &str| messages[0].headers.get(name).map(|v| v.as_str());
    assert_eq!(header(NATS_HEADER_EVENT_TYPE), Some("room_started"));
    assert_eq!(header(NATS_HEADER_EVENT_ID), Some("EV_abc123"));
    assert_eq!(header(NATS_HEADER_CREATED_AT), Some("1692985556"));
    assert_eq!(header("Nats-Msg-Id"), Some("EV_abc123"));
}

#[tokio::test]
async fn numeric_created_at_is_forwarded() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = br#"{"event":"room_finished","createdAt":1692985556}"#;

    let resp = mock_app(publisher.clone()).oneshot(signed_request(body)).await.unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let messages = publisher.published_messages();
    assert_eq!(
        messages[0].headers.get(NATS_HEADER_CREATED_AT).map(|v| v.as_str()),
        Some("1692985556"),
    );
}

#[tokio::test]
async fn event_without_id_or_created_at_omits_those_headers() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = br#"{"event":"participant_joined"}"#;

    let resp = mock_app(publisher.clone()).oneshot(signed_request(body)).await.unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let messages = publisher.published_messages();
    assert_eq!(messages[0].subject, "livekit.participant_joined");
    assert!(messages[0].headers.get(NATS_HEADER_EVENT_ID).is_none());
    assert!(messages[0].headers.get(NATS_HEADER_CREATED_AT).is_none());
    assert!(messages[0].headers.get(async_nats::header::NATS_MESSAGE_ID).is_none());
}

#[tokio::test]
async fn unsafe_id_is_not_forwarded_as_a_header() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = br#"{"event":"room_started","id":"EV_a\r\nX-Evil: 1","createdAt":"1 2"}"#;

    let resp = mock_app(publisher.clone()).oneshot(signed_request(body)).await.unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let messages = publisher.published_messages();
    assert!(messages[0].headers.get(NATS_HEADER_EVENT_ID).is_none());
    assert!(messages[0].headers.get(async_nats::header::NATS_MESSAGE_ID).is_none());
    assert!(messages[0].headers.get(NATS_HEADER_CREATED_AT).is_none());
}

#[tokio::test]
async fn other_events_publish_on_their_own_subjects() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();

    for event in ["room_finished", "egress_ended", "agent_job_pending"] {
        let body = format!(r#"{{"event":"{event}"}}"#);
        let resp = mock_app(publisher.clone())
            .oneshot(signed_request(body.as_bytes()))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    assert_eq!(
        publisher.published_subjects(),
        vec![
            "livekit.room_finished",
            "livekit.egress_ended",
            "livekit.agent_job_pending"
        ]
    );
}

#[tokio::test]
async fn missing_authorization_returns_401_and_publishes_nothing() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();

    let resp = mock_app(publisher.clone())
        .oneshot(webhook_request(ROOM_STARTED, None))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn garbage_authorization_returns_401_and_publishes_nothing() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();

    let resp = mock_app(publisher.clone())
        .oneshot(webhook_request(ROOM_STARTED, Some("not-a-jwt")))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn bearer_prefixed_authorization_returns_401() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let header = format!("Bearer {}", valid_token(ROOM_STARTED));

    let resp = mock_app(publisher.clone())
        .oneshot(webhook_request(ROOM_STARTED, Some(&header)))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn wrong_secret_returns_401() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let token = sign_with(
        Algorithm::HS256,
        "another-secret-0123456789",
        &valid_claims(ROOM_STARTED),
    );

    let resp = mock_app(publisher.clone())
        .oneshot(webhook_request(ROOM_STARTED, Some(&token)))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn token_for_a_different_body_returns_401() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let token = valid_token(br#"{"event":"room_started"}"#);

    let resp = mock_app(publisher.clone())
        .oneshot(webhook_request(br#"{"event":"room_finished"}"#, Some(&token)))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn expired_token_returns_401() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let mut claims = valid_claims(ROOM_STARTED);
    claims["exp"] = json!(TEST_NOW - 61);
    claims["nbf"] = json!(TEST_NOW - 400);

    let resp = mock_app(publisher.clone())
        .oneshot(webhook_request(ROOM_STARTED, Some(&sign(&claims))))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn token_expired_within_leeway_is_accepted() {
    let _guard = tracing_guard();
    let mut claims = valid_claims(ROOM_STARTED);
    claims["exp"] = json!(TEST_NOW - 60);
    claims["nbf"] = json!(TEST_NOW - 400);

    let resp = mock_app(MockJetStreamPublisher::new())
        .oneshot(webhook_request(ROOM_STARTED, Some(&sign(&claims))))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn token_not_yet_valid_returns_401() {
    let _guard = tracing_guard();
    let mut claims = valid_claims(ROOM_STARTED);
    claims["nbf"] = json!(TEST_NOW + 61);
    claims["exp"] = json!(TEST_NOW + 400);

    let resp = mock_app(MockJetStreamPublisher::new())
        .oneshot(webhook_request(ROOM_STARTED, Some(&sign(&claims))))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn invalid_json_publishes_unroutable_and_returns_ok() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();

    let resp = mock_app(publisher.clone()).oneshot(signed_request(b"{")).await.unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_unroutable(&publisher, "invalid_json");
}

#[tokio::test]
async fn missing_event_publishes_unroutable_and_returns_ok() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();

    let resp = mock_app(publisher.clone())
        .oneshot(signed_request(br#"{"room":{}}"#))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_unroutable(&publisher, "missing_event_type");
}

#[tokio::test]
async fn non_string_event_publishes_unroutable_and_returns_ok() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();

    let resp = mock_app(publisher.clone())
        .oneshot(signed_request(br#"{"event":7}"#))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_unroutable(&publisher, "missing_event_type");
}

#[tokio::test]
async fn invalid_event_publishes_unroutable_and_returns_ok() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();

    let resp = mock_app(publisher.clone())
        .oneshot(signed_request(br#"{"event":"room started"}"#))
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_unroutable(&publisher, "invalid_event_type");
}

#[tokio::test]
async fn publish_failure_returns_500() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    publisher.fail_next_js_publish();

    let resp = mock_app(publisher).oneshot(signed_request(ROOM_STARTED)).await.unwrap();

    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn unroutable_publish_failure_returns_500() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    publisher.fail_next_js_publish();

    let resp = mock_app(publisher).oneshot(signed_request(b"{")).await.unwrap();

    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
}
