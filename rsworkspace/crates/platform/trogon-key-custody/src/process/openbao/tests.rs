use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn access(base_url: &str, namespace: Option<&str>) -> pb::OpenBaoTransitAccess {
    pb::OpenBaoTransitAccess {
        endpoint: buffa::MessageField::some(pb::OpenBaoEndpoint {
            base_url: base_url.to_owned(),
        }),
        namespace: namespace.map_or_else(Default::default, |namespace| {
            buffa::MessageField::some(pb::OpenBaoNamespace {
                value: namespace.to_owned(),
            })
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn validation_tokens_are_scoped_and_bound_to_the_configured_authority() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/approle/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "auth": {"client_token": "login-token", "lease_duration": 300}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/auth/token/create/kms-validation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "auth": {"client_token": "validation-token", "lease_duration": 300}
        })))
        .mount(&server)
        .await;

    let directory = tempfile::tempdir().expect("tempdir");
    let secret_id = directory.path().join("secret-id");
    std::fs::write(&secret_id, "secret").expect("secret id");
    let source = AppRoleOpenBaoTokenSource::new(
        Url::parse(&server.uri()).expect("authority URL"),
        Some("tenant-a".to_owned()),
        "kms-role",
        &secret_id,
        "kms-validation",
        "kms-validation-policy",
        reqwest::Client::new(),
        Arc::new(trogon_std::fs::SystemFs),
        Duration::from_secs(60),
    )
    .expect("token source");

    assert_eq!(source.scope(), OpenBaoTokenScope::Validation);
    let token = source
        .token(&access(&server.uri(), Some("tenant-a")))
        .await
        .expect("validation token");
    assert_eq!(token.as_str(), "validation-token");
    assert!(matches!(
        source.token(&access("https://other.example", Some("tenant-a"))).await,
        Err(AppRoleOpenBaoTokenSourceError::AccessMismatch)
    ));
    assert!(matches!(
        source.token(&access(&server.uri(), Some("tenant-b"))).await,
        Err(AppRoleOpenBaoTokenSourceError::NamespaceMismatch)
    ));
}
