use channel_acp_port::BotToken;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{AuthError, identify_bot};

async fn answering(body: serde_json::Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth.test"))
        .and(header("authorization", "Bearer xoxb-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    server
}

async fn identify(server: &MockServer) -> Result<String, AuthError> {
    let token = BotToken::new("xoxb-secret").expect("token");
    identify_bot(&reqwest::Client::new(), &server.uri(), &token)
        .await
        .map(|bot| bot.as_str().to_string())
}

#[tokio::test]
async fn the_bot_is_identified_by_auth_test() {
    let server = answering(serde_json::json!({
        "ok": true, "user_id": "UBOT", "bot_id": "B1", "team": "Acme",
    }))
    .await;
    assert_eq!(identify(&server).await.expect("identified"), "UBOT");
}

#[tokio::test]
async fn a_refused_token_names_slacks_reason() {
    let server = answering(serde_json::json!({ "ok": false, "error": "invalid_auth" })).await;
    let refused = identify(&server).await;
    assert!(
        matches!(&refused, Err(AuthError::Refused(reason)) if reason == "invalid_auth"),
        "{refused:?}"
    );
}
