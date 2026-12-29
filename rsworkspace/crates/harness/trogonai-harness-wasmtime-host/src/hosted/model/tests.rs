use std::sync::Arc;

use tokio::time::Instant;
use trogonai_harness_config::Registry;
use trogonai_harness_host::http::HttpError;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::Credential;

use super::{Field, HostedModel, MAX_REQUEST_BYTES};

fn model(protocol: &str, auth: &str) -> HostedModel {
    let registry = Registry::parse_json(&format!(
        r#"{{"localproxy":{{"protocol":"{protocol}","base_url":"http://127.0.0.1:9/v1",
            "auth":{{"type":"{auth}","env":"TROGONAI_HOSTED_PROXY_KEY"}},"session_header":"x-conversation",
            "model_metadata":{{"m":{{"context_window":128000}}}}}}}}"#
    ))
    .expect("registry");
    let credential = Credential::new("proxy-key").expect("credential");
    HostedModel::new(&registry.definitions[0], &credential, Arc::new(OfflineTransport)).expect("model")
}

fn header(name: &str) -> Vec<Field> {
    vec![Field {
        name: name.to_owned(),
        value: "guest".to_owned(),
    }]
}

#[test]
fn the_host_supplies_the_destination_and_the_credential() {
    let request = model("openai-chat-completions", "bearer")
        .request(header("user-agent"), b"{}".to_vec())
        .expect("admitted");
    assert_eq!(request.url, "http://127.0.0.1:9/v1/chat/completions");
    assert_eq!(request.headers["authorization"], "Bearer proxy-key");
    assert_eq!(request.headers["user-agent"], "guest");

    let request = model("anthropic-messages", "x-api-key")
        .request(header("x-conversation"), b"{}".to_vec())
        .expect("admitted");
    assert_eq!(request.url, "http://127.0.0.1:9/v1/messages");
    assert_eq!(request.headers["x-api-key"], "proxy-key");
    assert!(!request.headers.contains_key("authorization"));
}

#[test]
fn guest_credentials_routing_headers_and_oversized_bodies_are_refused() {
    let model = model("openai-chat-completions", "bearer");
    for name in [
        "authorization",
        "x-api-key",
        "host",
        "cookie",
        "Accept",
        "x-forwarded-for",
    ] {
        assert!(model.request(header(name), Vec::new()).is_err(), "{name}");
    }
    assert!(model.request(Vec::new(), vec![0; MAX_REQUEST_BYTES + 1]).is_err());
}

#[tokio::test]
async fn a_model_request_cannot_start_after_the_deadline() {
    let model = model("openai-chat-completions", "bearer");
    let result = model.post(Vec::new(), b"{}".to_vec(), Instant::now()).await;
    assert!(matches!(result, Err(HttpError::Timeout)));
}
