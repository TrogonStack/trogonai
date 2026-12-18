use super::*;
use crate::source::enroute::proto::{ObjectId, PostReceiveRequest, PreReceiveRequest, UnsupportedRequest};
use crate::source::enroute::test_support::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;
use tracing_subscriber::util::SubscriberInitExt;
use trogon_nats::NatsToken;
use trogon_nats::jetstream::StreamMaxAge;
use trogon_nats::jetstream::{ClaimBucket, ClaimBucketBinding};
use trogon_nats::jetstream::{
    ClaimCheckPublisher, MaxPayload, MockJetStreamContext, MockJetStreamPublisher, MockObjectStore,
};
use trogon_std::time::FixedEpochClock;

fn wrap_publisher(publisher: MockJetStreamPublisher) -> ClaimCheckPublisher<MockJetStreamPublisher, MockObjectStore> {
    ClaimCheckPublisher::new(
        publisher,
        ClaimBucketBinding::for_test(MockObjectStore::new(), ClaimBucket::default()),
        MaxPayload::from_server_limit(usize::MAX),
    )
}

fn test_config() -> EnrouteConfig {
    EnrouteConfig {
        endpoint: test_endpoint(),
        public_keys: vec![test_key()],
        subject_prefix: DottedNatsToken::new("enroute").unwrap(),
        stream_name: NatsToken::new("ENROUTE").unwrap(),
        stream_max_age: StreamMaxAge::from_secs(3600).unwrap(),
        nats_ack_timeout: NonZeroDuration::from_secs(10).unwrap(),
        timestamp_tolerance: NonZeroDuration::from_secs(300).unwrap(),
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

fn object(hex: &str) -> Option<ObjectId> {
    Some(ObjectId { hex: hex.to_owned() })
}

fn command(refname: &str, old: Option<&str>, new: Option<&str>) -> RefCommand {
    RefCommand {
        refname: refname.to_owned(),
        old_object_id: old.and_then(object),
        new_object_id: new.and_then(object),
        force: false,
    }
}

fn pre_receive(commands: Vec<RefCommand>) -> Vec<u8> {
    HookRequest {
        call: Some(Call::PreReceive(PreReceiveRequest {
            repo: Some(RepoKey {
                key: "acme/widgets".to_owned(),
            }),
            actor: "user-1".to_owned(),
            commands,
            push_options: vec!["ci.skip".to_owned()],
        })),
    }
    .encode_to_vec()
}

fn post_receive(commands: Vec<RefCommand>) -> Vec<u8> {
    HookRequest {
        call: Some(Call::PostReceive(PostReceiveRequest {
            repo: Some(RepoKey {
                key: "acme/widgets".to_owned(),
            }),
            actor: "user-1".to_owned(),
            commands,
            push_options: vec![],
        })),
    }
    .encode_to_vec()
}

fn request_with(body: &[u8], signed: Option<&Signed>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/webhook")
        .header("host", "gateway.internal:8080")
        .header("content-type", "application/x-protobuf");
    if let Some(signed) = signed {
        builder = builder
            .header(HEADER_CONTENT_DIGEST, &signed.content_digest)
            .header(HEADER_SIGNATURE_INPUT, &signed.signature_input)
            .header(HEADER_SIGNATURE, &signed.signature);
    }
    builder.body(Body::from(body.to_vec())).unwrap()
}

fn signed_request(body: &[u8]) -> Request<Body> {
    request_with(body, Some(&valid_signature(body)))
}

async fn decode_response(response: Response) -> HookResponse {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    HookResponse::decode(bytes.as_ref()).unwrap()
}

#[tokio::test]
async fn provision_creates_stream() {
    let _guard = tracing_guard();
    let js = MockJetStreamContext::new();

    provision(&js, &test_config()).await.unwrap();

    let streams = js.created_streams();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].name, "ENROUTE");
    assert_eq!(streams[0].subjects, vec!["enroute.>"]);
    assert_eq!(streams[0].max_age, Duration::from_secs(3600));
}

#[tokio::test]
async fn pre_receive_publishes_each_command_then_allows_every_command() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = pre_receive(vec![
        command("refs/heads/main", Some("aaaa"), Some("bbbb")),
        command("refs/heads/feature", None, Some("cccc")),
        command("refs/heads/old", Some("dddd"), None),
    ]);

    let response = mock_app(publisher.clone())
        .oneshot(signed_request(&body))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get(CONTENT_TYPE).unwrap(), "application/x-protobuf");
    let answer = decode_response(response).await;
    let Some(Answer::PreReceive(answer)) = answer.answer else {
        panic!("expected a pre_receive answer");
    };
    let judged: Vec<(&str, i32)> = answer
        .judgements
        .iter()
        .map(|judgement| (judgement.refname.as_str(), judgement.judgement))
        .collect();
    assert_eq!(
        judged,
        [
            ("refs/heads/main", Judgement::Allow as i32),
            ("refs/heads/feature", Judgement::Allow as i32),
            ("refs/heads/old", Judgement::Allow as i32),
        ]
    );

    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 3);
    assert!(messages.iter().all(|message| message.subject == "enroute.ref.proposed"));
    let first: serde_json::Value = serde_json::from_slice(&messages[0].payload).unwrap();
    assert_eq!(
        first,
        serde_json::json!({
            "call": "pre_receive",
            "repo": "acme/widgets",
            "actor": "user-1",
            "refname": "refs/heads/main",
            "change": "updated",
            "old_object_id": "aaaa",
            "new_object_id": "bbbb",
            "force": false,
            "push_options": ["ci.skip"],
        })
    );
    let created: serde_json::Value = serde_json::from_slice(&messages[1].payload).unwrap();
    assert_eq!(created["change"], "created");
    assert!(created.get("old_object_id").is_none());
    let deleted: serde_json::Value = serde_json::from_slice(&messages[2].payload).unwrap();
    assert_eq!(deleted["change"], "deleted");
    assert!(deleted.get("new_object_id").is_none());

    let header = |index: usize, name: &str| messages[index].headers.get(name).map(|v| v.as_str().to_owned());
    assert_eq!(header(0, NATS_HEADER_CALL).as_deref(), Some("pre_receive"));
    assert_eq!(header(0, NATS_HEADER_REPO).as_deref(), Some("acme/widgets"));
}

#[tokio::test]
async fn the_context_is_never_forwarded() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let mut body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);
    // HookRequest { pre_receive { context = "secret-context" } }, appended as a second occurrence of
    // the pre_receive member, which protobuf merges into the first.
    let context = b"secret-context";
    let mut inner = vec![0x22, context.len() as u8];
    inner.extend_from_slice(context);
    body.extend([0x12, inner.len() as u8]);
    body.extend(inner);

    let response = mock_app(publisher.clone())
        .oneshot(signed_request(&body))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let messages = publisher.published_messages();
    assert!(!String::from_utf8_lossy(&messages[0].payload).contains("secret-context"));
}

fn published_ids(publisher: &MockJetStreamPublisher) -> Vec<String> {
    publisher
        .published_messages()
        .iter()
        .map(|message| message.headers.get("Nats-Msg-Id").unwrap().as_str().to_owned())
        .collect()
}

fn signed_request_created(body: &[u8], created: u64) -> (Request<Body>, String) {
    let signed = sign(body, created, TEST_KEY_ID, REQUIRED_COMPONENTS, &digest_of(body));
    (request_with(body, Some(&signed)), signed.signature)
}

#[tokio::test]
async fn a_replay_of_the_same_signed_delivery_has_the_same_ids() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = pre_receive(vec![
        command("refs/heads/main", Some("aaaa"), Some("bbbb")),
        command("refs/heads/main2", Some("aaaa"), Some("bbbb")),
    ]);
    for _ in 0..2 {
        let response = mock_app(publisher.clone())
            .oneshot(signed_request(&body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    let ids = published_ids(&publisher);
    assert_eq!(ids.len(), 4);
    assert_eq!(ids[0], ids[2]);
    assert_eq!(ids[1], ids[3]);
    // Two commands of one delivery never share an id.
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test]
async fn the_same_change_in_two_deliveries_is_published_with_distinct_ids() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);
    let (first, first_signature) = signed_request_created(&body, TEST_NOW);
    let (second, second_signature) = signed_request_created(&body, TEST_NOW - 5);
    assert_ne!(first_signature, second_signature);

    for request in [first, second] {
        let response = mock_app(publisher.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    let ids = published_ids(&publisher);
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn the_dedup_id_separates_every_field() {
    let id = |signature, kind, repo, refname, old, new| dedup_id(signature, kind, repo, refname, old, new);
    let base = id("s", HookKind::PreReceive, "r", "ref", Some("a"), None);
    assert_eq!(base, id("s", HookKind::PreReceive, "r", "ref", Some("a"), None));
    assert_ne!(base, id("t", HookKind::PreReceive, "r", "ref", Some("a"), None));
    assert_ne!(base, id("s", HookKind::PostReceive, "r", "ref", Some("a"), None));
    assert_ne!(base, id("s", HookKind::PreReceive, "r", "ref", None, Some("a")));
    assert_ne!(
        id("s", HookKind::PreReceive, "ab", "c", None, None),
        id("s", HookKind::PreReceive, "a", "bc", None, None)
    );
}

#[tokio::test]
async fn a_publish_failure_refuses_the_push() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    publisher.fail_next_js_publish();
    let body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);

    let response = mock_app(publisher.clone())
        .oneshot(signed_request(&body))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn a_failure_part_way_stops_the_push_without_an_answer() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = pre_receive(vec![
        command("refs/heads/a", Some("aaaa"), Some("bbbb")),
        command("refs/heads/b", Some("aaaa"), Some("bbbb")),
    ]);
    // The first publish succeeds and the second fails.
    let app = mock_app(publisher.clone());
    let first = app
        .clone()
        .oneshot(signed_request(&pre_receive(vec![command(
            "refs/heads/a",
            Some("aaaa"),
            Some("bbbb"),
        )])))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    publisher.fail_next_js_publish();

    let response = app.oneshot(signed_request(&body)).await.unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn post_receive_publishes_updated_events_and_answers_empty() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = post_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);

    let response = mock_app(publisher.clone())
        .oneshot(signed_request(&body))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let answer = decode_response(response).await;
    assert_eq!(answer.answer, Some(Answer::PostReceive(PostReceiveResponse::default())));
    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].subject, "enroute.ref.updated");
    let payload: serde_json::Value = serde_json::from_slice(&messages[0].payload).unwrap();
    assert_eq!(payload["call"], "post_receive");
    assert_eq!(
        messages[0].headers.get(NATS_HEADER_CALL).map(|v| v.as_str()),
        Some("post_receive")
    );
}

#[tokio::test]
async fn post_receive_publish_failure_returns_500() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    publisher.fail_next_js_publish();
    let body = post_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);

    let response = mock_app(publisher).oneshot(signed_request(&body)).await.unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn unsupported_calls_fail_the_git_request() {
    let _guard = tracing_guard();
    for call in [
        Call::Authorize(UnsupportedRequest {}),
        Call::VisibleRefs(UnsupportedRequest {}),
    ] {
        let publisher = MockJetStreamPublisher::new();
        let body = HookRequest { call: Some(call) }.encode_to_vec();

        let response = mock_app(publisher.clone())
            .oneshot(signed_request(&body))
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        assert!(publisher.published_messages().is_empty());
    }
}

#[tokio::test]
async fn a_body_with_no_call_is_a_bad_request() {
    let _guard = tracing_guard();
    let response = mock_app(MockJetStreamPublisher::new())
        .oneshot(signed_request(&[]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_undecodable_body_is_a_bad_request() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let response = mock_app(publisher.clone())
        .oneshot(signed_request(&[0xff, 0xff, 0xff]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn invalid_commands_are_refused_before_anything_is_published() {
    let _guard = tracing_guard();
    for commands in [
        vec![command("", Some("aaaa"), Some("bbbb"))],
        vec![command("refs/heads/main", None, None)],
        vec![
            command("refs/heads/ok", Some("aaaa"), Some("bbbb")),
            command("refs/heads/bad", None, None),
        ],
    ] {
        let publisher = MockJetStreamPublisher::new();
        let response = mock_app(publisher.clone())
            .oneshot(signed_request(&pre_receive(commands)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(publisher.published_messages().is_empty());
    }
}

#[tokio::test]
async fn a_missing_repository_is_a_bad_request() {
    let _guard = tracing_guard();
    let body = HookRequest {
        call: Some(Call::PreReceive(PreReceiveRequest::default())),
    }
    .encode_to_vec();
    let response = mock_app(MockJetStreamPublisher::new())
        .oneshot(signed_request(&body))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_push_with_no_commands_is_allowed_without_publishing() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let response = mock_app(publisher.clone())
        .oneshot(signed_request(&pre_receive(vec![])))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn missing_signature_headers_return_401() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);

    let response = mock_app(publisher.clone())
        .oneshot(request_with(&body, None))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn a_bad_signature_returns_401() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);
    let mut signed = valid_signature(&body);
    signed.signature = VECTOR_SIGNATURE.to_owned();

    let response = mock_app(publisher.clone())
        .oneshot(request_with(&body, Some(&signed)))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn a_body_that_differs_from_the_signed_digest_returns_401() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let signed_body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);
    let sent_body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("eeee"))]);

    let response = mock_app(publisher.clone())
        .oneshot(request_with(&sent_body, Some(&valid_signature(&signed_body))))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(publisher.published_messages().is_empty());
}

#[tokio::test]
async fn a_stale_signature_returns_401() {
    let _guard = tracing_guard();
    let body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);
    let stale = sign(
        &body,
        TEST_NOW - 301,
        TEST_KEY_ID,
        REQUIRED_COMPONENTS,
        &digest_of(&body),
    );

    let response = mock_app(MockJetStreamPublisher::new())
        .oneshot(request_with(&body, Some(&stale)))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_repeated_signature_header_returns_401() {
    let _guard = tracing_guard();
    let body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);
    let signed = valid_signature(&body);
    let request = Request::builder()
        .method("POST")
        .uri("/webhook")
        .header(HEADER_CONTENT_DIGEST, &signed.content_digest)
        .header(HEADER_SIGNATURE_INPUT, &signed.signature_input)
        .header(HEADER_SIGNATURE, &signed.signature)
        .header(HEADER_SIGNATURE, &signed.signature)
        .body(Body::from(body))
        .unwrap();

    let response = mock_app(MockJetStreamPublisher::new()).oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_delivered_host_does_not_matter() {
    let _guard = tracing_guard();
    let publisher = MockJetStreamPublisher::new();
    let body = pre_receive(vec![command("refs/heads/main", Some("aaaa"), Some("bbbb"))]);
    // `request_with` delivers `Host: gateway.internal:8080`, while the signature covers `example.com`.
    let response = mock_app(publisher).oneshot(signed_request(&body)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn get_is_not_allowed() {
    let _guard = tracing_guard();
    let request = Request::builder()
        .method("GET")
        .uri("/webhook")
        .body(Body::empty())
        .unwrap();
    let response = mock_app(MockJetStreamPublisher::new()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[test]
fn header_safe_rejects_values_that_could_corrupt_the_header_block() {
    assert_eq!(header_safe("acme/widgets"), Some("acme/widgets"));
    assert_eq!(header_safe(""), None);
    assert_eq!(header_safe("a b"), None);
    assert_eq!(header_safe("a\r\nb"), None);
    assert_eq!(header_safe("caf\u{e9}"), None);
}
