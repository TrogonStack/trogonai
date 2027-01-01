use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use trogon_std::SecretString;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::access_expiry::Evidence;
use trogonai_connections_proto::catalog::v1alpha1::ConnectorDefinition;

use super::*;

const NOW_SECONDS: u64 = 1_700_000_000;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW_SECONDS)
}

fn secret(value: &str) -> SecretString {
    SecretString::new(value).expect("secret")
}

fn endpoint() -> TokenEndpoint {
    TokenEndpoint::parse("https://provider.example/token").expect("endpoint")
}

fn spec() -> OAuthResponseSpec {
    OAuthResponseSpec::rfc6749(ScopeNormalization::Exact, ScopeSeparator::Space)
}

fn intent(operation: ProviderOperation) -> VerifiedWriteAheadIntent {
    VerifiedWriteAheadIntent::from_custody("operation-1", operation)
}

fn response(status: u16, body: &str) -> ProviderHttpResponse {
    ProviderHttpResponse {
        status,
        retry_after: None,
        body: body.as_bytes().to_vec(),
    }
}

#[derive(Clone)]
struct FakeHttp {
    requests: Arc<Mutex<Vec<ProviderHttpRequest>>>,
    replies: Arc<Mutex<Vec<Result<ProviderHttpResponse, FakeFailure>>>>,
}

#[derive(Clone, Copy, Debug)]
enum FakeFailure {
    Unreachable,
    NoResponse,
    TooLarge,
}

impl FakeHttp {
    fn new(replies: Vec<Result<ProviderHttpResponse, FakeFailure>>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            replies: Arc::new(Mutex::new(replies)),
        }
    }

    fn requests(&self) -> Vec<ProviderHttpRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

#[async_trait]
impl ProviderHttp for FakeHttp {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        self.requests.lock().expect("requests").push(request);
        match self.replies.lock().expect("replies").pop().expect("reply") {
            Ok(response) => Ok(response),
            Err(FakeFailure::Unreachable) => Err(ProviderHttpError::Unreachable),
            Err(FakeFailure::NoResponse) => Err(ProviderHttpError::NoResponse),
            Err(FakeFailure::TooLarge) => Err(ProviderHttpError::ResponseTooLarge),
        }
    }
}

fn effects(http: FakeHttp) -> ProviderGrantEffects<FakeHttp> {
    ProviderGrantEffects::new(http, now)
}

fn form(request: &ProviderHttpRequest) -> &[(String, String)] {
    match &request.body {
        ProviderRequestBody::Form(form) => form,
        ProviderRequestBody::Json(_) => panic!("expected a form body"),
    }
}

fn value<'a>(form: &'a [(String, String)], key: &str) -> Option<&'a str> {
    form.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn values<'a>(form: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    form.iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
        .collect()
}

fn reported_expiry(tokens: &ProviderTokens) -> SystemTime {
    match tokens.access_expiry.evidence.as_ref().expect("expiry") {
        Evidence::ReportedExpiresAt(timestamp) => {
            UNIX_EPOCH
                + Duration::from_secs(u64::try_from(timestamp.seconds).expect("seconds"))
                + Duration::from_nanos(u64::from(u32::try_from(timestamp.nanos).expect("nanos")))
        }
        other => panic!("expected reported expiry, got {other:?}"),
    }
}

#[tokio::test]
async fn stored_refresh_sends_the_reviewed_form_once_and_parses_the_bundle() {
    let http = FakeHttp::new(vec![Ok(response(
        200,
        r#"{"access_token":"access-2","token_type":"Bearer","refresh_token":"refresh-2","expires_in":3600,"scope":"read write"}"#,
    ))]);
    let tokens = effects(http.clone())
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::ClientSecretBasic {
                client_id: "client-1".to_owned(),
                client_secret: secret("client-secret"),
            },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: Some("https://mcp.example/resource".to_owned()),
            fixed_parameters: vec![("tenant".to_owned(), "acme".to_owned())],
            response: spec(),
        })
        .await;
    let tokens = match tokens {
        Ok(tokens) => tokens,
        Err(_) => panic!("refresh should succeed"),
    };
    assert_eq!(tokens.access_token.as_str(), "access-2");
    assert_eq!(
        tokens.refresh_token.as_ref().map(SecretString::as_str),
        Some("refresh-2")
    );
    assert_eq!(tokens.granted_scope, Some(vec!["read".to_owned(), "write".to_owned()]));
    assert_eq!(reported_expiry(&tokens), now() + Duration::from_secs(3600));

    let requests = http.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(matches!(request.authorization, ProviderAuthorization::Basic { .. }));
    let form = form(request);
    assert_eq!(value(form, "grant_type"), Some("refresh_token"));
    assert_eq!(value(form, "refresh_token"), Some("refresh-1"));
    assert_eq!(value(form, "resource"), Some("https://mcp.example/resource"));
    assert_eq!(value(form, "scope"), None);
    assert_eq!(value(form, "tenant"), Some("acme"));
}

#[tokio::test]
async fn a_refresh_fixed_parameter_cannot_override_protocol_fields() {
    let http = FakeHttp::new(vec![Ok(response(200, r#"{"access_token":"a","token_type":"Bearer"}"#))]);
    let result = effects(http)
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: vec![("grant_type".to_owned(), "client_credentials".to_owned())],
            response: spec(),
        })
        .await;
    assert!(matches!(result, Err(ProviderGrantError::InvalidRequest(_))));
}

#[tokio::test]
async fn refresh_invalid_grant_is_a_typed_refusal() {
    let http = FakeHttp::new(vec![Ok(response(400, r#"{"error":"invalid_grant"}"#))]);
    let result = effects(http)
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ProviderGrantError::Refused(ProviderRefusal::InvalidGrant))
    ));
}

#[tokio::test]
async fn refresh_rate_limit_carries_retry_after() {
    let http = FakeHttp::new(vec![Ok(ProviderHttpResponse {
        status: 429,
        retry_after: Some(Duration::from_secs(7)),
        body: br#"{"error":"temporarily_unavailable"}"#.to_vec(),
    })]);
    let result = effects(http)
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ProviderGrantError::Refused(ProviderRefusal::RateLimited {
            retry_after: Some(delay)
        })) if delay == Duration::from_secs(7)
    ));
}

#[tokio::test]
async fn refresh_server_error_is_uncertain_and_not_replayed() {
    let http = FakeHttp::new(vec![Ok(response(500, ""))]);
    let result = effects(http.clone())
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
            reason: UncertaintyReason::ServerError(500),
            replay_safe: false
        }))
    ));
    assert_eq!(http.requests().len(), 1, "the effect must not retry");
}

#[tokio::test]
async fn refresh_malformed_success_is_uncertain_after_possible_rotation() {
    for body in [
        r#"{"access_token":"a","token_type":"Bearer","access_token":"b"}"#,
        r#"{"access_token":"a","token_type":"Bearer","expires_in":1.5}"#,
        r#"{"access_token":"a","token_type":"MAC"}"#,
        r#"{"access_token":"a","token_type":"Bearer","expires_in":null}"#,
    ] {
        let http = FakeHttp::new(vec![Ok(response(200, body))]);
        let result = effects(http)
            .refresh(RefreshRequest {
                intent: intent(ProviderOperation::Refresh),
                token_endpoint: endpoint(),
                client_authentication: ClientAuthentication::None { client_id: None },
                refresh_token: secret("refresh-1"),
                scope: None,
                resource: None,
                fixed_parameters: Vec::new(),
                response: spec(),
            })
            .await;
        assert!(
            matches!(
                result,
                Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
                    reason: UncertaintyReason::MalformedSuccess,
                    replay_safe: false
                }))
            ),
            "{body}"
        );
    }
}

#[tokio::test]
async fn refresh_timeout_is_uncertain_and_not_replayed() {
    let http = FakeHttp::new(vec![Err(FakeFailure::NoResponse)]);
    let result = effects(http.clone())
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
            reason: UncertaintyReason::NoResponse,
            replay_safe: false
        }))
    ));
    assert_eq!(http.requests().len(), 1);
}

#[tokio::test]
async fn refresh_unreachable_is_a_pre_send_failure() {
    let http = FakeHttp::new(vec![Err(FakeFailure::Unreachable)]);
    let result = effects(http.clone())
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(result, Err(ProviderGrantError::Unreachable(_))));
    assert_eq!(http.requests().len(), 1);
}

#[tokio::test]
async fn refresh_oversized_response_is_uncertain() {
    let http = FakeHttp::new(vec![Err(FakeFailure::TooLarge)]);
    let result = effects(http)
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
            reason: UncertaintyReason::ResponseTooLarge,
            replay_safe: false
        }))
    ));
}

#[tokio::test]
async fn a_mapped_response_uses_exact_pointers_and_encodings() {
    let mapping = OAuthResponseMapping {
        access_pointer: "/data/access".to_owned(),
        bearer_type: BearerTypeSource::DocumentedBearer,
        refresh_pointer: Some("/data/refresh".to_owned()),
        access_lifetime: Some(LifetimeField {
            pointer: "/data/expires".to_owned(),
            encoding: LifetimeEncoding::DecimalString,
        }),
        refresh_lifetime: None,
        scopes: Some(ScopeField {
            pointer: "/data/scopes".to_owned(),
            encoding: ScopeEncoding::StringArray,
        }),
    };
    let http = FakeHttp::new(vec![Ok(response(
        200,
        r#"{"data":{"access":"nested-access","refresh":"nested-refresh","expires":"60","scopes":["read","write"]}}"#,
    ))]);
    let tokens = effects(http)
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            refresh_token: secret("refresh-1"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: OAuthResponseSpec {
                mapping: Some(mapping),
                read_earliest_refresh_at: false,
                omitted_access_expiry: AccessExpiryPolicy::Unknown,
                scope_normalization: ScopeNormalization::Exact,
                scope_separator: ScopeSeparator::Space,
            },
        })
        .await;
    let tokens = match tokens {
        Ok(tokens) => tokens,
        Err(_) => panic!("mapped response should parse"),
    };
    assert_eq!(tokens.access_token.as_str(), "nested-access");
    assert_eq!(
        tokens.refresh_token.as_ref().map(SecretString::as_str),
        Some("nested-refresh")
    );
    assert_eq!(tokens.granted_scope, Some(vec!["read".to_owned(), "write".to_owned()]));
    assert_eq!(reported_expiry(&tokens), now() + Duration::from_secs(60));
}

#[tokio::test]
async fn omitted_access_lifetime_uses_the_reviewed_policy() {
    for (policy, expected) in [
        (AccessExpiryPolicy::Unknown, "unknown"),
        (AccessExpiryPolicy::NonExpiring, "non_expiring"),
        (AccessExpiryPolicy::Documented(Duration::from_secs(120)), "documented"),
    ] {
        let http = FakeHttp::new(vec![Ok(response(200, r#"{"access_token":"a","token_type":"Bearer"}"#))]);
        let tokens = effects(http)
            .refresh(RefreshRequest {
                intent: intent(ProviderOperation::Refresh),
                token_endpoint: endpoint(),
                client_authentication: ClientAuthentication::None { client_id: None },
                refresh_token: secret("refresh-1"),
                scope: None,
                resource: None,
                fixed_parameters: Vec::new(),
                response: OAuthResponseSpec {
                    mapping: None,
                    read_earliest_refresh_at: false,
                    omitted_access_expiry: policy,
                    scope_normalization: ScopeNormalization::Exact,
                    scope_separator: ScopeSeparator::Space,
                },
            })
            .await;
        let tokens = match tokens {
            Ok(tokens) => tokens,
            Err(_) => panic!("omitted lifetime should follow policy"),
        };
        match (expected, tokens.access_expiry.evidence.as_ref().expect("expiry")) {
            ("unknown", Evidence::Unknown(_)) => {}
            ("non_expiring", Evidence::NonExpiring(_)) => {}
            ("documented", Evidence::DocumentedExpiresAt(timestamp)) => {
                assert_eq!(timestamp.seconds, i64::try_from(NOW_SECONDS + 120).expect("seconds"));
            }
            (_, other) => panic!("unexpected expiry {other:?}"),
        }
    }
}

#[tokio::test]
async fn client_credentials_send_repeated_targets_and_accept_no_refresh_token() {
    let http = FakeHttp::new(vec![Ok(response(
        200,
        r#"{"access_token":"machine","token_type":"Bearer","expires_in":60}"#,
    ))]);
    let tokens = effects(http.clone())
        .client_credentials(ClientCredentialsRequest {
            intent: intent(ProviderOperation::ClientCredentials),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::ClientSecretPost {
                client_id: "machine-client".to_owned(),
                client_secret: secret("machine-secret"),
            },
            scope: vec!["read".to_owned(), "write".to_owned()],
            resources: vec!["https://api.example/a".to_owned(), "https://api.example/b".to_owned()],
            audiences: vec!["https://api.example".to_owned()],
            fixed_parameters: vec![("tenant".to_owned(), "acme".to_owned())],
            response: spec(),
        })
        .await;
    let tokens = match tokens {
        Ok(tokens) => tokens,
        Err(_) => panic!("client credentials should succeed"),
    };
    assert_eq!(tokens.access_token.as_str(), "machine");
    assert!(tokens.refresh_token.is_none());
    let requests = http.requests();
    let form = form(&requests[0]);
    assert_eq!(value(form, "grant_type"), Some("client_credentials"));
    assert_eq!(value(form, "client_id"), Some("machine-client"));
    assert_eq!(value(form, "client_secret"), Some("machine-secret"));
    assert_eq!(value(form, "scope"), Some("read write"));
    assert_eq!(
        values(form, "resource"),
        ["https://api.example/a", "https://api.example/b"]
    );
    assert_eq!(values(form, "audience"), ["https://api.example"]);
    assert_eq!(value(form, "tenant"), Some("acme"));
}

#[tokio::test]
async fn client_credentials_malformed_success_is_a_definite_refusal() {
    let http = FakeHttp::new(vec![Ok(response(200, r#"{"access_token":"","token_type":"Bearer"}"#))]);
    let result = effects(http)
        .client_credentials(ClientCredentialsRequest {
            intent: intent(ProviderOperation::ClientCredentials),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::ClientSecretPost {
                client_id: "machine-client".to_owned(),
                client_secret: secret("machine-secret"),
            },
            scope: Vec::new(),
            resources: Vec::new(),
            audiences: Vec::new(),
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ProviderGrantError::Refused(ProviderRefusal::InvalidResponse))
    ));
}

#[tokio::test]
async fn client_credentials_without_a_confidential_client_are_refused_before_any_request() {
    let http = FakeHttp::new(Vec::new());
    let result = effects(http.clone())
        .client_credentials(ClientCredentialsRequest {
            intent: intent(ProviderOperation::ClientCredentials),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            scope: Vec::new(),
            resources: Vec::new(),
            audiences: Vec::new(),
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(result, Err(ProviderGrantError::UnsupportedMethod(_))));
    assert!(http.requests().is_empty());
}

#[tokio::test]
async fn token_exchange_sends_subject_actor_and_requested_type() {
    let http = FakeHttp::new(vec![Ok(response(
        200,
        r#"{"access_token":"exchanged","issued_token_type":"urn:ietf:params:oauth:token-type:access_token","token_type":"Bearer","expires_in":60}"#,
    ))]);
    let tokens = effects(http.clone())
        .token_exchange(TokenExchangeRequest {
            intent: intent(ProviderOperation::TokenExchange),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::PrivateKeyJwt {
                client_id: "requester".to_owned(),
                assertion: secret("signed-assertion"),
            },
            subject_token: secret("subject-token"),
            subject_kind: ExchangeAssertionKind::Access,
            actor: Some(ActorToken {
                token: secret("actor-token"),
                kind: ExchangeAssertionKind::Jwt,
            }),
            scope: vec!["read".to_owned()],
            resources: Vec::new(),
            audiences: vec!["downstream".to_owned()],
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    let tokens = match tokens {
        Ok(tokens) => tokens,
        Err(_) => panic!("exchange should succeed"),
    };
    assert_eq!(tokens.access_token.as_str(), "exchanged");
    assert_eq!(
        tokens.issued_token_type.as_deref(),
        Some("urn:ietf:params:oauth:token-type:access_token")
    );
    let requests = http.requests();
    let form = form(&requests[0]);
    assert_eq!(
        value(form, "grant_type"),
        Some("urn:ietf:params:oauth:grant-type:token-exchange")
    );
    assert_eq!(value(form, "subject_token"), Some("subject-token"));
    assert_eq!(
        value(form, "subject_token_type"),
        Some("urn:ietf:params:oauth:token-type:access_token")
    );
    assert_eq!(value(form, "actor_token"), Some("actor-token"));
    assert_eq!(
        value(form, "actor_token_type"),
        Some("urn:ietf:params:oauth:token-type:jwt")
    );
    assert_eq!(
        value(form, "requested_token_type"),
        Some("urn:ietf:params:oauth:token-type:access_token")
    );
    assert_eq!(
        value(form, "client_assertion_type"),
        Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
    );
    assert_eq!(value(form, "client_assertion"), Some("signed-assertion"));
}

#[tokio::test]
async fn token_exchange_requires_the_reviewed_issued_token_type() {
    let http = FakeHttp::new(vec![Ok(response(
        200,
        r#"{"access_token":"exchanged","token_type":"Bearer","expires_in":60}"#,
    ))]);
    let result = effects(http)
        .token_exchange(TokenExchangeRequest {
            intent: intent(ProviderOperation::TokenExchange),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            subject_token: secret("subject-token"),
            subject_kind: ExchangeAssertionKind::Jwt,
            actor: None,
            scope: Vec::new(),
            resources: Vec::new(),
            audiences: Vec::new(),
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
            reason: UncertaintyReason::MalformedSuccess,
            replay_safe: false
        }))
    ));
}

#[tokio::test]
async fn jwt_bearer_sends_the_custody_signed_assertion() {
    let http = FakeHttp::new(vec![Ok(response(
        200,
        r#"{"access_token":"jwt-access","token_type":"Bearer","expires_in":60}"#,
    ))]);
    let tokens = effects(http.clone())
        .jwt_bearer(JwtBearerRequest {
            intent: intent(ProviderOperation::JwtBearer),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            assertion: secret("jwt-assertion"),
            scope: Vec::new(),
            resources: Vec::new(),
            audiences: Vec::new(),
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(tokens.is_ok());
    let requests = http.requests();
    let form = form(&requests[0]);
    assert_eq!(
        value(form, "grant_type"),
        Some("urn:ietf:params:oauth:grant-type:jwt-bearer")
    );
    assert_eq!(value(form, "assertion"), Some("jwt-assertion"));
}

#[tokio::test]
async fn an_intent_for_another_operation_is_refused_before_any_request() {
    let http = FakeHttp::new(Vec::new());
    let result = effects(http.clone())
        .client_credentials(ClientCredentialsRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: endpoint(),
            client_authentication: ClientAuthentication::None { client_id: None },
            scope: Vec::new(),
            resources: Vec::new(),
            audiences: Vec::new(),
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    assert!(matches!(result, Err(ProviderGrantError::IntentMismatch { .. })));
    assert!(http.requests().is_empty());
}

#[tokio::test]
async fn app_installation_mints_from_the_explicit_profile() {
    let http = FakeHttp::new(vec![Ok(response(
        200,
        r#"{"token":"installation-token","expires_at":"2026-01-02T03:04:05Z"}"#,
    ))]);
    let profile = InstallationMintProfile::new(
        TokenEndpoint::parse("https://provider.example/app/installations/42/access_tokens").expect("endpoint"),
        "application/vnd.github+json",
        vec![("x-github-api-version".to_owned(), "2022-11-28".to_owned())],
    )
    .expect("profile");
    let token = effects(http.clone())
        .app_installation(AppInstallationRequest {
            intent: intent(ProviderOperation::AppInstallation),
            profile,
            app_jwt: secret("app-jwt"),
            repositories: vec!["repo-one".to_owned()],
            permissions: vec![("contents".to_owned(), "read".to_owned())],
        })
        .await;
    let token = match token {
        Ok(token) => token,
        Err(_) => panic!("installation mint should succeed"),
    };
    assert_eq!(token.token.as_str(), "installation-token");
    assert_eq!(
        token.expires_at,
        time::OffsetDateTime::parse("2026-01-02T03:04:05Z", &time::format_description::well_known::Rfc3339)
            .map(SystemTime::from)
            .expect("timestamp")
    );
    let requests = http.requests();
    let request = &requests[0];
    assert!(matches!(request.authorization, ProviderAuthorization::Bearer(_)));
    assert_eq!(request.accept, "application/vnd.github+json");
    assert_eq!(request.extra_headers[0].0, "x-github-api-version");
    match &request.body {
        ProviderRequestBody::Json(body) => {
            let body: serde_json::Value = serde_json::from_slice(body).expect("json");
            assert_eq!(body["repositories"], serde_json::json!(["repo-one"]));
            assert_eq!(body["permissions"], serde_json::json!({"contents": "read"}));
        }
        ProviderRequestBody::Form(_) => panic!("expected a JSON body"),
    }
}

#[test]
fn app_installation_is_refused_until_a_release_pins_a_mint_profile() {
    let release = ConnectorDefinition::default();
    assert!(matches!(
        installation_mint_profile_from_release(&release),
        Err(ProviderGrantError::UnsupportedMethod(_))
    ));
}

#[tokio::test]
async fn the_reviewed_transport_posts_a_form_to_a_bounded_local_fixture() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&seen);
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        let header_end = loop {
            let read = stream.read(&mut chunk).await.expect("read");
            if read == 0 {
                return;
            }
            request.extend_from_slice(&chunk[..read]);
            if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
        };
        let headers = String::from_utf8_lossy(&request[..header_end]).into_owned();
        let length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while request.len() < header_end + length {
            let read = stream.read(&mut chunk).await.expect("read body");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
        }
        *captured.lock().expect("captured") = request;
        let body = r#"{"access_token":"fixture-access","token_type":"Bearer","expires_in":60}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.expect("write");
        stream.shutdown().await.expect("shutdown");
    });

    let http = ReqwestProviderHttp::with_policy(EgressPolicy::fixture()).expect("client");
    let tokens = ProviderGrantEffects::new(http, now)
        .client_credentials(ClientCredentialsRequest {
            intent: intent(ProviderOperation::ClientCredentials),
            token_endpoint: TokenEndpoint::parse_fixture(&format!("http://127.0.0.1:{port}/token")).expect("endpoint"),
            client_authentication: ClientAuthentication::ClientSecretBasic {
                client_id: "fixture-client".to_owned(),
                client_secret: secret("fixture-secret"),
            },
            scope: vec!["read".to_owned()],
            resources: Vec::new(),
            audiences: Vec::new(),
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await;
    server.await.expect("server");
    let tokens = match tokens {
        Ok(tokens) => tokens,
        Err(_) => panic!("fixture request should succeed"),
    };
    assert_eq!(tokens.access_token.as_str(), "fixture-access");
    let request = String::from_utf8(seen.lock().expect("seen").clone()).expect("utf8");
    assert!(request.starts_with("POST /token HTTP/1.1\r\n"));
    assert!(request.contains("authorization: Basic "));
    assert!(request.contains("content-type: application/x-www-form-urlencoded"));
    assert!(request.contains("grant_type=client_credentials"));
    assert!(request.contains("scope=read"));
}

#[tokio::test]
async fn a_loopback_oauth_provider_rotates_refresh_tokens_and_rejects_reuse() {
    let fixture = test_support_tests::LoopbackRefreshProvider::start().await;
    let client = ReqwestProviderHttp::with_policy(EgressPolicy::fixture()).expect("fixture client");
    let provider = ProviderGrantEffects::new(client, now);
    let refresh = |operation, refresh_token| RefreshRequest {
        intent: VerifiedWriteAheadIntent::from_custody(operation, ProviderOperation::Refresh),
        token_endpoint: fixture.endpoint.clone(),
        client_authentication: ClientAuthentication::None { client_id: None },
        refresh_token,
        scope: None,
        resource: None,
        fixed_parameters: Vec::new(),
        response: spec(),
    };

    let first = provider
        .refresh(refresh("first-refresh", secret("fixture-refresh-1")))
        .await
        .expect("refresh the initial token");
    assert_eq!(reported_expiry(&first), now() + Duration::from_secs(60));
    assert!(first.access_token.as_str() == "fixture-access-2");

    let replay = provider
        .refresh(refresh("replayed-refresh", secret("fixture-refresh-1")))
        .await;
    assert!(matches!(
        replay,
        Err(ProviderGrantError::Refused(ProviderRefusal::InvalidGrant))
    ));

    let successor = provider
        .refresh(refresh(
            "successor-refresh",
            first.refresh_token.expect("rotated token"),
        ))
        .await
        .expect("refresh with the replacement token");
    assert!(successor.access_token.as_str() == "fixture-access-3");
    assert!(successor.refresh_token.expect("next rotated token").as_str() == "fixture-refresh-3");
    assert_eq!(fixture.requests(), 3);
}

#[tokio::test]
async fn loopback_oauth_consent_exchanges_one_code_and_refreshes_the_new_grant() {
    let redirect = url::Url::parse("http://127.0.0.1:18206/callback").expect("registered callback");
    let fixture = test_support_tests::LoopbackRefreshProvider::start_unconnected(redirect.clone()).await;
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("HTTP client");
    let verifier = "abcdefghijklmnopqrstuvwxyz0123456789-ABCDE";
    let code = fixture.request_code(&browser, &redirect, verifier).await;
    let provider = ProviderGrantEffects::new(
        ReqwestProviderHttp::with_policy(EgressPolicy::fixture()).expect("fixture client"),
        now,
    );
    let authentication = ClientAuthentication::None {
        client_id: Some(test_support_tests::FIXTURE_CLIENT_ID.to_owned()),
    };
    let exchange = |verifier| AuthorizationCodeRequest {
        intent: intent(ProviderOperation::AuthorizationCode),
        token_endpoint: fixture.endpoint.clone(),
        client_authentication: authentication.clone(),
        code: code.clone(),
        code_verifier: secret(verifier),
        redirect_uri: redirect.to_string(),
        resource: None,
        fixed_parameters: Vec::new(),
        response: spec(),
    };
    assert!(matches!(
        provider.authorization_code(exchange("wrong-verifier")).await,
        Err(ProviderGrantError::Refused(ProviderRefusal::InvalidGrant))
    ));
    let tokens = provider
        .authorization_code(exchange(verifier))
        .await
        .expect("exchange code once");
    assert!(matches!(
        provider.authorization_code(exchange(verifier)).await,
        Err(ProviderGrantError::Refused(ProviderRefusal::InvalidGrant))
    ));
    let successor = provider
        .refresh(RefreshRequest {
            intent: intent(ProviderOperation::Refresh),
            token_endpoint: fixture.endpoint.clone(),
            client_authentication: authentication,
            refresh_token: tokens.refresh_token.expect("refresh token from the code exchange"),
            scope: None,
            resource: None,
            fixed_parameters: Vec::new(),
            response: spec(),
        })
        .await
        .expect("refresh the new grant");
    let resource = browser
        .get(fixture.resource_url())
        .bearer_auth(successor.access_token.as_str())
        .send()
        .await
        .expect("read provider resource");
    assert_eq!(resource.status(), reqwest::StatusCode::OK);
    assert_eq!(fixture.requests(), 1);
}

#[test]
fn non_public_ip_literals_fail_before_transport() {
    for endpoint in ["https://127.0.0.1/token", "https://[::1]/token"] {
        assert!(matches!(
            TokenEndpoint::parse(endpoint),
            Err(EgressError::NonPublicAddress)
        ));
    }
}

#[test]
fn provider_http_debug_omits_request_and_response_material() {
    let marker = "private-fixture-marker";
    let request = ProviderHttpRequest {
        endpoint: endpoint(),
        authorization: ProviderAuthorization::None,
        body: ProviderRequestBody::Form(vec![("refresh_token".to_owned(), marker.to_owned())]),
        accept: "application/json".to_owned(),
        extra_headers: Vec::new(),
        timeout: Duration::from_secs(1),
    };
    let response = response(200, marker);
    assert!(!format!("{request:?}").contains(marker));
    assert!(!format!("{response:?}").contains(marker));
}

#[tokio::test]
async fn response_timeout_after_provider_receives_request_is_uncertain() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let (received, mut received_by_provider) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut byte = [0];
        stream.read_exact(&mut byte).await.expect("request reached provider");
        let _ = received.send(());
        std::future::pending::<()>().await;
    });
    let http = ReqwestProviderHttp::with_policy(EgressPolicy::fixture()).expect("client");
    let result = http
        .post(ProviderHttpRequest {
            endpoint: TokenEndpoint::parse_fixture(&format!("http://127.0.0.1:{port}/token")).expect("endpoint"),
            authorization: ProviderAuthorization::None,
            body: ProviderRequestBody::Form(Vec::new()),
            accept: "application/json".to_owned(),
            extra_headers: Vec::new(),
            timeout: Duration::from_millis(200),
        })
        .await;
    server.abort();
    assert_eq!(received_by_provider.try_recv(), Ok(()));
    assert!(matches!(result, Err(ProviderHttpError::NoResponse)), "{result:?}");
}
