use std::sync::Arc;

use a2a_nats::client::A2aClient;
use a2a_nats::error::{EXTENSION_SUPPORT_REQUIRED, VERSION_NOT_SUPPORTED};
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;
use trogon_nats::AdvancedMockNatsClient;
use trogon_nats::jetstream::mocks::MockJetStreamConsumerFactory;

use crate::headers::{A2A_EXTENSIONS_HEADER, A2A_MEDIA_TYPE, A2A_VERSION_HEADER, SpecNegotiationConfig};
use crate::router;

use super::{send_message_response_bytes, test_agent_id, test_caller, test_config};

fn build_app_with_negotiation(config: SpecNegotiationConfig) -> axum::Router {
    let nats = AdvancedMockNatsClient::new();
    let (headers, body) = send_message_response_bytes("t1");
    nats.set_response_wire("a2a.v1.agents.test-agent.person.alice.message.send", headers, body);
    let js = MockJetStreamConsumerFactory::new();
    let client = A2aClient::new(test_config(), test_agent_id(), test_caller(), nats, js);
    router::build_with_negotiation(client, Arc::new(config))
}

fn send_message(version: Option<&str>) -> axum::http::request::Builder {
    let builder = Request::builder()
        .method("POST")
        .uri("/")
        .header("content-type", "application/json");
    match version {
        Some(version) => builder.header(&A2A_VERSION_HEADER, version),
        None => builder,
    }
}

fn message_send_body() -> Body {
    Body::from(
        r#"{"jsonrpc":"2.0","id":1,"method":"SendMessage","params":{"message":{"role":"ROLE_USER","messageId":"m1","parts":[{"text":"hi"}]}}}"#,
    )
}

async fn send(app: axum::Router, request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn v1_request_is_served_and_the_version_echoed() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default());
    let (status, headers, body) = send(app, send_message(Some("1.0")).body(message_send_body()).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers.get(&A2A_VERSION_HEADER).unwrap(), "1.0");
    let content_type = headers.get("content-type").unwrap().to_str().unwrap();
    assert!(
        content_type.starts_with(A2A_MEDIA_TYPE),
        "content-type was {content_type}"
    );
}

#[tokio::test]
async fn patch_version_negotiates_on_major_minor() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default());
    let (status, headers, _) = send(app, send_message(Some("1.0.1")).body(message_send_body()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(&A2A_VERSION_HEADER).unwrap(), "1.0");
}

#[tokio::test]
async fn version_query_parameter_stands_in_for_the_header() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default());
    let request = Request::builder()
        .method("POST")
        .uri("/?A2A-Version=1.0")
        .header("content-type", "application/json")
        .body(message_send_body())
        .unwrap();
    let (status, _, body) = send(app, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn request_without_a_version_is_read_as_0_3_and_refused() {
    // §3.6.2: an empty A2A-Version means 0.3, which a v1.0-only agent does not serve.
    let app = build_app_with_negotiation(SpecNegotiationConfig::default());
    let (status, _, body) = send(app, send_message(None).body(message_send_body()).unwrap()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], VERSION_NOT_SUPPORTED);
    assert_eq!(body["error"]["data"][0]["reason"], "VERSION_NOT_SUPPORTED");
    assert!(body["error"]["message"].as_str().unwrap().contains("0.3"), "{body}");
}

#[tokio::test]
async fn agent_serving_0_3_too_accepts_an_unversioned_request() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default().with_version("0.3"));
    let (status, headers, _) = send(app, send_message(None).body(message_send_body()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(&A2A_VERSION_HEADER).unwrap(), "0.3");
}

#[tokio::test]
async fn unknown_version_rejected_with_jsonrpc_error() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default());
    let (status, _, body) = send(app, send_message(Some("9.9")).body(message_send_body()).unwrap()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["error"]["code"], VERSION_NOT_SUPPORTED);
}

#[tokio::test]
async fn unknown_version_on_a_rest_route_answers_google_rpc_status() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default());
    let request = Request::builder()
        .method("GET")
        .uri("/tasks/t1")
        .header(&A2A_VERSION_HEADER, "0.3")
        .body(Body::empty())
        .unwrap();
    let (status, headers, body) = send(app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        headers
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(A2A_MEDIA_TYPE)
    );
    assert_eq!(body["error"]["code"], 400);
    assert_eq!(body["error"]["status"], "FAILED_PRECONDITION");
    assert_eq!(body["error"]["details"][0]["reason"], "VERSION_NOT_SUPPORTED");
    assert!(body.get("jsonrpc").is_none());
}

#[tokio::test]
async fn agent_card_discovery_needs_no_version() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default().with_required_extension("https://x/"));
    let request = Request::builder()
        .method("GET")
        .uri("/.well-known/agent-card.json")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    // The mock agent answers no card request, so the call itself fails, but
    // not with a negotiation error.
    assert_ne!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn missing_required_extension_rejected() {
    let config = SpecNegotiationConfig::default().with_required_extension("https://example.com/required-ext");
    let app = build_app_with_negotiation(config);
    let request = send_message(Some("1.0"))
        .header(&A2A_EXTENSIONS_HEADER, "https://example.com/other")
        .body(message_send_body())
        .unwrap();
    let (status, _, body) = send(app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], EXTENSION_SUPPORT_REQUIRED);
    assert_eq!(body["error"]["data"][0]["reason"], "EXTENSION_SUPPORT_REQUIRED");
}

#[tokio::test]
async fn required_extension_requested_is_activated() {
    let config = SpecNegotiationConfig::default().with_required_extension("https://example.com/required-ext");
    let app = build_app_with_negotiation(config);
    let request = send_message(Some("1.0"))
        .header(&A2A_EXTENSIONS_HEADER, "https://example.com/required-ext")
        .body(message_send_body())
        .unwrap();
    let (status, headers, _) = send(app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(&A2A_EXTENSIONS_HEADER).unwrap(),
        "https://example.com/required-ext"
    );
}

#[tokio::test]
async fn unsupported_requested_extension_is_ignored() {
    let app = build_app_with_negotiation(SpecNegotiationConfig::default());
    let request = send_message(Some("1.0"))
        .header(&A2A_EXTENSIONS_HEADER, "https://example.com/unknown-ext")
        .body(message_send_body())
        .unwrap();
    let (status, headers, _) = send(app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get(&A2A_EXTENSIONS_HEADER).is_none());
}

#[tokio::test]
async fn supported_extensions_echoed_on_response() {
    let config = SpecNegotiationConfig::default()
        .with_extension("https://example.com/a")
        .with_extension("https://example.com/b");
    let app = build_app_with_negotiation(config);
    let request = send_message(Some("1.0"))
        .header(
            &A2A_EXTENSIONS_HEADER,
            "https://example.com/b, https://example.com/unknown,https://example.com/a",
        )
        .body(message_send_body())
        .unwrap();
    let (status, headers, _) = send(app, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(&A2A_EXTENSIONS_HEADER).unwrap(),
        "https://example.com/a,https://example.com/b"
    );
}
