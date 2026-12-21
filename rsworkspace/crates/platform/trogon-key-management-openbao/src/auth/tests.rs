use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

fn client() -> OpenBaoLoginClient<reqwest::Client> {
    OpenBaoLoginClient::new(reqwest::Client::new(), Duration::from_secs(1))
}

#[tokio::test]
async fn jwt_login_posts_the_registration_role_and_assertion() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .and(body_json(
            json!({"role": "key-custody", "jwt": "header.payload.signature"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "token", "lease_duration": 300, "renewable": true}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let url = Url::parse(&server.uri()).expect("url");
    let token = client()
        .jwt_login(&url, "key-custody", "header.payload.signature")
        .await
        .expect("login");
    assert_eq!(token.token(), "token");
    assert_eq!(token.lease(), Duration::from_secs(300));
    assert!(token.renewable());
}

#[tokio::test]
async fn login_sends_the_registration_namespace() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .and(header("X-Vault-Namespace", "team-a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "token", "lease_duration": 60, "renewable": false}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let url = Url::parse(&server.uri()).expect("url");
    let client = OpenBaoLoginClient::new(reqwest::Client::new(), Duration::from_secs(1))
        .with_namespace(Some(reqwest::header::HeaderValue::from_static("team-a")));
    let token = client
        .jwt_login(&url, "key-custody", "header.payload.signature")
        .await
        .expect("login");
    assert_eq!(token.token(), "token");
}

#[tokio::test]
async fn certificate_login_posts_the_certificate_role_name() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/cert/login"))
        .and(body_json(json!({"name": "key-custody"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "auth": {"client_token": "certificate-token", "lease_duration": 60, "renewable": false}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let url = Url::parse(&server.uri()).expect("url");
    let token = client().certificate_login(&url, "key-custody").await.expect("login");
    assert_eq!(token.token(), "certificate-token");
    assert_eq!(token.lease(), Duration::from_secs(60));
    assert!(!token.renewable());
}

#[tokio::test]
async fn login_refuses_invalid_assertions_and_provider_rejections() {
    let server = MockServer::start().await;
    let url = Url::parse(&server.uri()).expect("url");
    assert!(matches!(
        client().jwt_login(&url, "key-custody", "not a jwt").await,
        Err(OpenBaoLoginError::InvalidAssertion)
    ));

    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        client()
            .jwt_login(&url, "key-custody", "header.payload.signature")
            .await,
        Err(OpenBaoLoginError::Rejected(StatusCode::FORBIDDEN))
    ));
}

#[tokio::test]
async fn login_requires_a_token_and_bounds_the_response() {
    let server = MockServer::start().await;
    let url = Url::parse(&server.uri()).expect("url");

    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"auth": {}})))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        client()
            .jwt_login(&url, "key-custody", "header.payload.signature")
            .await,
        Err(OpenBaoLoginError::MissingToken)
    ));

    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/jwt/login"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; MAX_LOGIN_RESPONSE_BYTES + 1]))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        client()
            .jwt_login(&url, "key-custody", "header.payload.signature")
            .await,
        Err(OpenBaoLoginError::ResponseTooLarge)
    ));
}

#[tokio::test]
async fn static_identity_sources_return_their_material() {
    let jwt = StaticJwtAssertion::new("header.payload.signature");
    assert_eq!(
        jwt.assertion().await.expect("assertion").as_str(),
        "header.payload.signature"
    );
}
