use crate::AgentHandler;
use crate::agent::test_support::{has_request_metric, mock_bridge, mock_bridge_with_metrics, set_js_response};
use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{CloseSessionRequest, CloseSessionResponse};

/// A session command that gets no answer within the operation timeout fails
/// with the runner-timeout error, through the bridge as a client calls it.
#[tokio::test(start_paused = true)]
async fn close_session_without_an_answer_times_out_waiting_for_the_runner() {
    let (_mock, js, bridge) = mock_bridge();
    let (responses, _responses_tx) = trogon_nats::jetstream::MockJetStreamConsumer::new();
    js.consumer_factory.add_consumer(responses);

    let error = bridge.close_session(CloseSessionRequest::new("s1")).await.unwrap_err();

    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert_eq!(error.message, "request timed out waiting for runner");
}

#[tokio::test]
async fn close_session_forwards_request_and_returns_response() {
    let (_mock, js, bridge) = mock_bridge();
    let expected = CloseSessionResponse::new();
    set_js_response(&js, &expected);

    let request = CloseSessionRequest::new("s1");
    let result = bridge.close_session(request).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn close_session_returns_error_when_js_fails() {
    let (_mock, _js, bridge) = mock_bridge();

    let request = CloseSessionRequest::new("s1");
    let err = bridge.close_session(request).await.unwrap_err();

    assert_eq!(err.code, ErrorCode::INTERNAL_ERROR);
}

#[tokio::test]
async fn close_session_returns_error_when_response_is_invalid_json() {
    let (_mock, js, bridge) = mock_bridge();
    crate::agent::test_support::set_js_raw_response(&js, b"not json");

    let request = CloseSessionRequest::new("s1");
    let err = bridge.close_session(request).await.unwrap_err();

    assert_eq!(err.code, ErrorCode::INTERNAL_ERROR);
}

#[tokio::test]
async fn close_session_validates_session_id() {
    let (_mock, _js, bridge) = mock_bridge();
    let request = CloseSessionRequest::new("invalid.session.id");
    let err = bridge.close_session(request).await.unwrap_err();

    assert!(err.message.contains("Invalid session ID"));
    assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn close_session_records_metrics_on_success() {
    let (_mock, js, bridge, exporter, provider) = mock_bridge_with_metrics();
    set_js_response(&js, &CloseSessionResponse::new());

    let _ = bridge.close_session(CloseSessionRequest::new("s1")).await;

    provider.force_flush().unwrap();
    let finished_metrics = exporter.get_finished_metrics().unwrap();
    assert!(
        has_request_metric(&finished_metrics, "close_session", true),
        "expected acp.requests with method=close_session, success=true"
    );
    provider.shutdown().unwrap();
}

#[tokio::test]
async fn close_session_records_metrics_on_failure() {
    let (_mock, _js, bridge, exporter, provider) = mock_bridge_with_metrics();

    let _ = bridge.close_session(CloseSessionRequest::new("s1")).await;

    provider.force_flush().unwrap();
    let finished_metrics = exporter.get_finished_metrics().unwrap();
    assert!(
        has_request_metric(&finished_metrics, "close_session", false),
        "expected acp.requests with method=close_session, success=false"
    );
    provider.shutdown().unwrap();
}
