use bytes::Bytes;
use jsonrpc_nats::Direction;
use jsonrpc_nats::{Message, ResponseId, encode, to_json_value};

use a2a::types::{SendMessageResponse, Task, TaskState, TaskStatus};
use trogon_nats::AdvancedMockNatsClient;
use trogon_nats::jetstream::mocks::{MockJetStreamConsumer, MockJetStreamConsumerFactory};

use a2a_identity_types::MintedUserJwt;

use super::*;

fn test_prefix() -> A2aPrefix {
    A2aPrefix::new("a2a".to_string()).unwrap()
}

fn test_req_id() -> ReqId {
    ReqId::from_test("req-stream-1")
}

fn test_caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "alice").unwrap()
}

fn test_task_id() -> A2aTaskId {
    A2aTaskId::new("task-abc").expect("test task id")
}

fn bootstrap_success(task_id: &str) -> (async_nats::HeaderMap, Bytes) {
    let task = Task {
        id: task_id.to_string(),
        context_id: String::new(),
        status: TaskStatus {
            state: TaskState::Working,
            message: None,
            timestamp: None,
        },
        artifacts: None,
        history: None,
        metadata: None,
    };
    let response = SendMessageResponse::Task(task);
    let encoded = encode(&Message::Success {
        id: ResponseId::String("req-stream-1".into()),
        result: serde_json::to_value(response).unwrap(),
    })
    .unwrap();
    (encoded.headers, encoded.body)
}

fn bootstrap_bare_message() -> (async_nats::HeaderMap, Bytes) {
    let response = SendMessageResponse::Message(a2a::types::Message::new(
        a2a::types::Role::Agent,
        vec![a2a::types::Part::text("done")],
    ));
    let encoded = encode(&Message::Success {
        id: ResponseId::String("req-stream-1".into()),
        result: serde_json::to_value(response).unwrap(),
    })
    .unwrap();
    (encoded.headers, encoded.body)
}

fn bootstrap_error(code: i32, msg: &str) -> (async_nats::HeaderMap, Bytes) {
    let encoded = encode(&Message::Error {
        id: ResponseId::String("req-stream-1".into()),
        code,
        message: msg.to_string(),
        data: None,
    })
    .unwrap();
    (encoded.headers, encoded.body)
}

#[derive(serde::Serialize)]
struct TestParams {
    dummy: String,
}

fn make_ctx<'a>(
    nats: &'a AdvancedMockNatsClient,
    js: &'a MockJetStreamConsumerFactory,
    req_id: &'a ReqId,
    prefix: &'a A2aPrefix,
    caller: &'a SubjectPrincipal,
    timeout: std::time::Duration,
) -> StreamingRequest<'a, AdvancedMockNatsClient, MockJetStreamConsumerFactory> {
    StreamingRequest {
        nats,
        js,
        subject: "a2a.v1.agents.bot.person.alice.message.stream",
        method: "SendStreamingMessage",
        req_id,
        prefix,
        caller,
        op_timeout: timeout,
        gateway_caller_jwt: None,
    }
}

#[tokio::test]
async fn bootstrap_success_returns_task_and_stream() {
    let nats = AdvancedMockNatsClient::new();
    let (headers, body) = bootstrap_success("task-abc");
    nats.set_response_wire("a2a.v1.agents.bot.person.alice.message.stream", headers, body);

    let js = MockJetStreamConsumerFactory::new();
    let (consumer, _tx) = MockJetStreamConsumer::new();
    js.add_consumer(consumer);

    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let (envelope, _stream) = send_streaming(
        make_ctx(&nats, &js, &req_id, &prefix, &caller, std::time::Duration::from_secs(5)),
        &TestParams { dummy: "hi".into() },
    )
    .await
    .unwrap();

    assert!(matches!(envelope, SendMessageResponse::Task(_)));
}

#[tokio::test]
async fn bootstrap_task_id_that_is_not_a_nats_token_is_rejected() {
    let nats = AdvancedMockNatsClient::new();
    let (headers, body) = bootstrap_success("task abc.*");
    nats.set_response_wire("a2a.v1.agents.bot.person.alice.message.stream", headers, body);

    let js = MockJetStreamConsumerFactory::new();
    let (consumer, _tx) = MockJetStreamConsumer::new();
    js.add_consumer(consumer);

    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let result = send_streaming(
        make_ctx(&nats, &js, &req_id, &prefix, &caller, std::time::Duration::from_secs(5)),
        &TestParams { dummy: "hi".into() },
    )
    .await;

    assert!(matches!(result, Err(ClientError::ConsumerSetup(_))));
}

#[tokio::test]
async fn bootstrap_error_propagates_as_client_error() {
    let nats = AdvancedMockNatsClient::new();
    let (headers, body) = bootstrap_error(-32001, "not found");
    nats.set_response_wire("a2a.v1.agents.bot.person.alice.message.stream", headers, body);

    let js = MockJetStreamConsumerFactory::new();
    let (consumer, _tx) = MockJetStreamConsumer::new();
    js.add_consumer(consumer);

    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let result = send_streaming(
        make_ctx(&nats, &js, &req_id, &prefix, &caller, std::time::Duration::from_secs(5)),
        &TestParams { dummy: "hi".into() },
    )
    .await;

    assert!(matches!(result, Err(ClientError::TaskNotFound)));
}

#[tokio::test]
async fn nats_transport_failure_returns_transport_error() {
    let nats = AdvancedMockNatsClient::new();
    nats.fail_next_request();

    let js = MockJetStreamConsumerFactory::new();
    let (consumer, _tx) = MockJetStreamConsumer::new();
    js.add_consumer(consumer);

    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let result = send_streaming(
        make_ctx(&nats, &js, &req_id, &prefix, &caller, std::time::Duration::from_secs(5)),
        &TestParams { dummy: "hi".into() },
    )
    .await;

    assert!(matches!(result, Err(ClientError::Transport(_))));
}

#[tokio::test]
async fn get_stream_failure_returns_consumer_setup_error() {
    let nats = AdvancedMockNatsClient::new();
    let (headers, body) = bootstrap_success("t1");
    nats.set_response_wire("a2a.v1.agents.bot.person.alice.message.stream", headers, body);

    let js = MockJetStreamConsumerFactory::new();
    js.fail_get_stream_at(1);

    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let result = send_streaming(
        make_ctx(&nats, &js, &req_id, &prefix, &caller, std::time::Duration::from_secs(5)),
        &TestParams { dummy: "hi".into() },
    )
    .await;

    assert!(matches!(result, Err(ClientError::ConsumerSetup(_))));
}

#[tokio::test]
async fn open_task_stream_returns_typed_event_stream() {
    let js = MockJetStreamConsumerFactory::new();
    let (consumer, _tx) = MockJetStreamConsumer::new();
    js.add_consumer(consumer);

    let stream = open_task_stream(
        &js,
        &test_prefix(),
        &test_task_id(),
        &test_caller(),
        &ReqId::from_test("req-1"),
    )
    .await;
    assert!(stream.is_ok());
}

#[tokio::test]
async fn open_task_stream_get_stream_failure_returns_error() {
    let js = MockJetStreamConsumerFactory::new();
    js.fail_get_stream_at(1);

    let result = open_task_stream(
        &js,
        &test_prefix(),
        &test_task_id(),
        &test_caller(),
        &ReqId::from_test("req-1"),
    )
    .await;
    assert!(matches!(result, Err(ClientError::ConsumerSetup(_))));
}

#[tokio::test]
async fn hang_returns_timeout_error() {
    let nats = AdvancedMockNatsClient::new();
    nats.hang_next_request();

    let js = MockJetStreamConsumerFactory::new();
    let (consumer, _tx) = MockJetStreamConsumer::new();
    js.add_consumer(consumer);

    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let result = send_streaming(
        make_ctx(
            &nats,
            &js,
            &req_id,
            &prefix,
            &caller,
            std::time::Duration::from_millis(10),
        ),
        &TestParams { dummy: "hi".into() },
    )
    .await;

    assert!(matches!(result, Err(ClientError::Timeout { .. })));
}

#[tokio::test]
async fn gateway_jwt_attaches_caller_jwt_to_bootstrap() {
    let nats = AdvancedMockNatsClient::new();
    let (headers, body) = bootstrap_success("task-gw");
    nats.set_response_wire("a2a.v1.gateway.bot.person.alice.message.stream", headers, body);

    let js = MockJetStreamConsumerFactory::new();
    let (consumer, _tx) = MockJetStreamConsumer::new();
    js.add_consumer(consumer);

    let jwt = MintedUserJwt::new("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjk5OTk5OTk5OTl9.signature").unwrap();
    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let ctx = StreamingRequest {
        nats: &nats,
        js: &js,
        subject: "a2a.v1.gateway.bot.person.alice.message.stream",
        method: "SendStreamingMessage",
        req_id: &req_id,
        prefix: &prefix,
        caller: &caller,
        op_timeout: std::time::Duration::from_secs(5),
        gateway_caller_jwt: Some(&jwt),
    };
    let (envelope, _stream) = send_streaming(ctx, &TestParams { dummy: "hi".into() }).await.unwrap();
    assert!(matches!(envelope, SendMessageResponse::Task(_)));
}

#[test]
fn wire_bootstrap_response_decodes_from_headers() {
    let (headers, body) = bootstrap_success("t");
    let message = jsonrpc_nats::decode(Direction::Response, None, &headers, &body).unwrap();
    let value = to_json_value(&message);
    assert_eq!(value["id"], "req-stream-1");
}

#[tokio::test]
async fn bare_message_reply_yields_an_already_finished_stream() {
    // No task id in the reply means no task-scoped subject to consume from, so
    // the caller gets a stream that ends rather than a consumer nobody feeds.
    let nats = AdvancedMockNatsClient::new();
    let (headers, body) = bootstrap_bare_message();
    nats.set_response_wire("a2a.v1.agents.bot.person.alice.message.stream", headers, body);

    let js = MockJetStreamConsumerFactory::new();
    let req_id = test_req_id();
    let prefix = test_prefix();
    let caller = test_caller();
    let (envelope, mut stream) = send_streaming(
        make_ctx(&nats, &js, &req_id, &prefix, &caller, std::time::Duration::from_secs(5)),
        &TestParams { dummy: "hi".into() },
    )
    .await
    .unwrap();

    assert!(matches!(envelope, SendMessageResponse::Message(_)));
    assert!(futures::StreamExt::next(&mut stream).await.is_none());
}
