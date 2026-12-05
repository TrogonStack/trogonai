//! OAuth authorization-code redemption (ADR#0094 Decision 4).
//!
//! The code and its PKCE verifier are supplied once by custody after the
//! durable exchange claim is acknowledged. This effect cannot construct its
//! own write-ahead intent from an arbitrary exchange request: the adapter maps
//! the custody witness to the authorization-code operation without changing
//! its operation id.

use trogon_std::SecretString;

use crate::authorization_code_custody::{
    AuthorizationCodeEffect, AuthorizationCodeEffectRequest, VerifiedExchangeIntent,
};

use super::oauth_wire::{self, OAuthResponseSpec, RequestBuildError, TOKEN_REQUEST_TIMEOUT, TokenRequestBuilder};
use super::{
    ClientAuthentication, ProviderGrantEffects, ProviderGrantError, ProviderHttp, ProviderOperation, ProviderTokens,
    VerifiedWriteAheadIntent,
    egress::{ProviderAuthorization, ProviderHttpRequest, ProviderRequestBody, TokenEndpoint},
};

/// One provider authorization-code redemption.
#[derive(Debug)]
pub struct AuthorizationCodeRequest {
    pub intent: VerifiedWriteAheadIntent,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub code: SecretString,
    pub code_verifier: SecretString,
    pub redirect_uri: String,
    pub resource: Option<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
}

impl From<VerifiedExchangeIntent> for VerifiedWriteAheadIntent {
    fn from(intent: VerifiedExchangeIntent) -> Self {
        Self::from_custody(intent.operation_id().as_str(), ProviderOperation::AuthorizationCode)
    }
}

impl From<AuthorizationCodeEffectRequest> for AuthorizationCodeRequest {
    fn from(request: AuthorizationCodeEffectRequest) -> Self {
        let AuthorizationCodeEffectRequest {
            intent,
            token_endpoint,
            client_authentication,
            code,
            code_verifier,
            redirect_uri,
            resource,
            fixed_parameters,
            response,
        } = request;
        Self {
            intent: intent.into(),
            token_endpoint,
            client_authentication,
            code,
            code_verifier,
            redirect_uri,
            resource,
            fixed_parameters,
            response,
        }
    }
}

impl<H: ProviderHttp> ProviderGrantEffects<H> {
    /// Redeems the authorization code once. A lost or malformed response is
    /// `OutcomeUnknown` with `replay_safe = false`; custody must never replay
    /// the code or reuse it in a second attempt.
    pub async fn authorization_code(
        &self,
        request: AuthorizationCodeRequest,
    ) -> Result<ProviderTokens, ProviderGrantError> {
        request.intent.require(ProviderOperation::AuthorizationCode)?;
        let AuthorizationCodeRequest {
            token_endpoint,
            client_authentication,
            code,
            code_verifier,
            redirect_uri,
            resource,
            fixed_parameters,
            response,
            ..
        } = request;
        if redirect_uri.is_empty() {
            return Err(ProviderGrantError::InvalidRequest(
                RequestBuildError::InvalidFixedParameter("redirect_uri".to_owned()),
            ));
        }
        let mut form = TokenRequestBuilder::new();
        client_authentication.validate()?;
        form.insert("grant_type", "authorization_code")?;
        form.insert("code", code.as_str().to_owned())?;
        form.insert("redirect_uri", redirect_uri)?;
        form.insert("code_verifier", code_verifier.as_str().to_owned())?;
        if let Some(resource) = resource {
            if resource.is_empty() {
                return Err(ProviderGrantError::InvalidRequest(
                    RequestBuildError::InvalidFixedParameter("resource".to_owned()),
                ));
            }
            form.insert("resource", resource)?;
        }
        form.client_authentication(&client_authentication)?;
        form.fixed(&fixed_parameters)?;
        let authorization = match &client_authentication {
            ClientAuthentication::ClientSecretBasic {
                client_id,
                client_secret,
            } => ProviderAuthorization::Basic {
                username: client_id.clone(),
                password: client_secret.clone(),
            },
            _ => ProviderAuthorization::None,
        };
        let http_request = ProviderHttpRequest {
            endpoint: token_endpoint,
            authorization,
            body: ProviderRequestBody::Form(form.finish()),
            accept: "application/json".to_owned(),
            extra_headers: Vec::new(),
            timeout: TOKEN_REQUEST_TIMEOUT,
        };
        let http_response = oauth_wire::execute(&self.http, http_request, false).await?;
        oauth_wire::parse_token_success(&response, &http_response.body, self.now(), None)
            .map_err(|_| oauth_wire::malformed_success(false))
    }
}

impl<H: ProviderHttp> AuthorizationCodeEffect for ProviderGrantEffects<H> {
    async fn exchange(&self, request: AuthorizationCodeEffectRequest) -> Result<ProviderTokens, ProviderGrantError> {
        self.authorization_code(request.into()).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use async_trait::async_trait;
    use trogon_std::SecretString;
    use trogonai_proto::connections::types::v1alpha1::{
        AuthorizationAttemptId, AuthorizationAttemptRef, ProjectResourceParent, access_expiry::Evidence,
    };
    use trogonai_proto::projects::projects::v1alpha1::ProjectId;

    use crate::authorization_code_custody::{
        AuthorizationCodeEffectRequest, DurableExchangeClaim, ExchangeClaim, ExchangeOperationId,
        VerifiedExchangeIntent,
    };

    use super::*;
    use crate::provider_grants::egress::{
        ProviderAuthorization, ProviderHttpError, ProviderHttpRequest, ProviderHttpResponse, ProviderRequestBody,
    };
    use crate::provider_grants::{
        AccessExpiryPolicy, BearerTypeSource, LifetimeEncoding, LifetimeField, OAuthResponseMapping, ProviderRefusal,
        ProviderUncertainty, ScopeEncoding, ScopeField, ScopeNormalization, ScopeSeparator, UncertaintyReason,
    };

    const NOW_SECONDS: u64 = 1_700_000_000;
    const CODE: &str = "authorization-code-marker";
    const VERIFIER: &str = "pkce-verifier-marker";
    const CLIENT_SECRET: &str = "client-secret-marker";
    const ACCESS_TOKEN: &str = "access-token-marker";

    #[derive(Clone, Debug)]
    enum FakeReply {
        Response {
            status: u16,
            retry_after: Option<Duration>,
            body: &'static str,
        },
        NoResponse,
        TooLarge,
    }

    #[derive(Clone)]
    struct FakeHttp {
        requests: Arc<Mutex<Vec<ProviderHttpRequest>>>,
        replies: Arc<Mutex<Vec<FakeReply>>>,
    }

    impl FakeHttp {
        fn new(replies: Vec<FakeReply>) -> Self {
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
            match self
                .replies
                .lock()
                .expect("replies")
                .pop()
                .unwrap_or(FakeReply::NoResponse)
            {
                FakeReply::Response {
                    status,
                    retry_after,
                    body,
                } => Ok(ProviderHttpResponse {
                    status,
                    retry_after,
                    body: body.as_bytes().to_vec(),
                }),
                FakeReply::NoResponse => Err(ProviderHttpError::NoResponse),
                FakeReply::TooLarge => Err(ProviderHttpError::ResponseTooLarge),
            }
        }
    }

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(NOW_SECONDS)
    }

    fn effects(http: FakeHttp) -> ProviderGrantEffects<FakeHttp> {
        ProviderGrantEffects::new(http, now)
    }

    fn secret(value: &str) -> SecretString {
        SecretString::new(value).expect("secret")
    }

    fn write_ahead(operation: ProviderOperation) -> VerifiedWriteAheadIntent {
        VerifiedWriteAheadIntent::from_custody("operation-1", operation)
    }

    fn linear_response() -> OAuthResponseSpec {
        OAuthResponseSpec {
            mapping: Some(OAuthResponseMapping {
                access_pointer: "/access_token".to_owned(),
                bearer_type: BearerTypeSource::ResponseField("/token_type".to_owned()),
                refresh_pointer: Some("/refresh_token".to_owned()),
                access_lifetime: Some(LifetimeField {
                    pointer: "/expires_in".to_owned(),
                    encoding: LifetimeEncoding::JsonInteger,
                }),
                refresh_lifetime: None,
                scopes: Some(ScopeField {
                    pointer: "/scope".to_owned(),
                    encoding: ScopeEncoding::SpaceDelimitedString,
                }),
            }),
            omitted_access_expiry: AccessExpiryPolicy::Reject,
            scope_normalization: ScopeNormalization::Exact,
            scope_separator: ScopeSeparator::Comma,
        }
    }

    fn request() -> AuthorizationCodeRequest {
        AuthorizationCodeRequest {
            intent: write_ahead(ProviderOperation::AuthorizationCode),
            token_endpoint: TokenEndpoint::parse("https://api.linear.app/oauth/token").expect("endpoint"),
            client_authentication: ClientAuthentication::ClientSecretPost {
                client_id: "linear-client".to_owned(),
                client_secret: secret(CLIENT_SECRET),
            },
            code: secret(CODE),
            code_verifier: secret(VERIFIER),
            redirect_uri: "https://console.example/oauth/callback".to_owned(),
            resource: None,
            fixed_parameters: Vec::new(),
            response: linear_response(),
        }
    }

    fn form(request: &ProviderHttpRequest) -> &[(String, String)] {
        match &request.body {
            ProviderRequestBody::Form(form) => form.as_slice(),
            ProviderRequestBody::Json(_) => panic!("expected a form body"),
        }
    }

    fn attempt_ref() -> AuthorizationAttemptRef {
        AuthorizationAttemptRef {
            attempt_id: AuthorizationAttemptId {
                value: "attempt-7".to_owned(),
            }
            .into(),
            resource_parent: ProjectResourceParent {
                project_id: ProjectId {
                    value: "project-1".to_owned(),
                }
                .into(),
            }
            .into(),
        }
    }

    #[tokio::test]
    async fn linear_profile_sends_the_exact_s256_form_once_and_parses_tokens() {
        let http = FakeHttp::new(vec![FakeReply::Response {
            status: 200,
            retry_after: None,
            body: r#"{"access_token":"access-token-marker","token_type":"Bearer","refresh_token":"refresh-1","expires_in":3600,"scope":"read write"}"#,
        }]);
        let tokens = effects(http.clone())
            .authorization_code(request())
            .await
            .expect("Linear code exchange should succeed");

        assert_eq!(tokens.access_token.as_str(), ACCESS_TOKEN);
        assert_eq!(
            tokens.refresh_token.as_ref().map(SecretString::as_str),
            Some("refresh-1")
        );
        assert_eq!(tokens.granted_scope, Some(vec!["read".to_owned(), "write".to_owned()]));
        assert!(matches!(
            tokens.access_expiry.evidence,
            Some(Evidence::ReportedExpiresAt(_))
        ));

        let requests = http.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.endpoint.as_url().as_str(), "https://api.linear.app/oauth/token");
        assert_eq!(request.accept, "application/json");
        assert_eq!(request.timeout, TOKEN_REQUEST_TIMEOUT);
        assert!(matches!(&request.authorization, ProviderAuthorization::None));
        assert_eq!(
            form(request),
            &[
                ("grant_type".to_owned(), "authorization_code".to_owned()),
                ("code".to_owned(), CODE.to_owned()),
                (
                    "redirect_uri".to_owned(),
                    "https://console.example/oauth/callback".to_owned()
                ),
                ("code_verifier".to_owned(), VERIFIER.to_owned()),
                ("client_id".to_owned(), "linear-client".to_owned()),
                ("client_secret".to_owned(), CLIENT_SECRET.to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn exact_resource_and_fixed_code_exchange_parameters_are_sent() {
        let http = FakeHttp::new(vec![FakeReply::Response {
            status: 200,
            retry_after: None,
            body: r#"{"access_token":"access","token_type":"Bearer","expires_in":3600}"#,
        }]);
        let mut request = request();
        request.resource = Some("https://mcp.example/resource".to_owned());
        request.fixed_parameters = vec![
            ("tenant".to_owned(), "acme".to_owned()),
            ("audience".to_owned(), "api".to_owned()),
        ];

        effects(http.clone())
            .authorization_code(request)
            .await
            .expect("code exchange should succeed");

        let requests = http.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            form(&requests[0]),
            &[
                ("grant_type".to_owned(), "authorization_code".to_owned()),
                ("code".to_owned(), CODE.to_owned()),
                (
                    "redirect_uri".to_owned(),
                    "https://console.example/oauth/callback".to_owned()
                ),
                ("code_verifier".to_owned(), VERIFIER.to_owned()),
                ("resource".to_owned(), "https://mcp.example/resource".to_owned()),
                ("client_id".to_owned(), "linear-client".to_owned()),
                ("client_secret".to_owned(), CLIENT_SECRET.to_owned()),
                ("tenant".to_owned(), "acme".to_owned()),
                ("audience".to_owned(), "api".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn a_write_ahead_intent_for_another_operation_is_refused_before_transport() {
        let http = FakeHttp::new(Vec::new());
        let mut request = request();
        request.intent = write_ahead(ProviderOperation::Refresh);

        let result = effects(http.clone()).authorization_code(request).await;

        assert!(matches!(
            result,
            Err(ProviderGrantError::IntentMismatch {
                expected: ProviderOperation::AuthorizationCode,
                actual: ProviderOperation::Refresh,
            })
        ));
        assert!(http.requests().is_empty());
    }

    #[tokio::test]
    async fn fixed_parameters_cannot_override_the_code_or_pkce_verifier() {
        let http = FakeHttp::new(Vec::new());
        let mut request = request();
        request.fixed_parameters = vec![("code_verifier".to_owned(), "attacker-verifier".to_owned())];

        let result = effects(http.clone()).authorization_code(request).await;

        assert!(matches!(result, Err(ProviderGrantError::InvalidRequest(_))));
        assert!(http.requests().is_empty());
    }

    #[tokio::test]
    async fn empty_redirect_or_resource_is_refused_before_transport() {
        let http = FakeHttp::new(Vec::new());
        let mut empty_redirect = request();
        empty_redirect.redirect_uri.clear();

        let result = effects(http.clone()).authorization_code(empty_redirect).await;

        assert!(matches!(result, Err(ProviderGrantError::InvalidRequest(_))));
        assert!(http.requests().is_empty());

        let mut empty_resource = request();
        empty_resource.resource = Some(String::new());

        let result = effects(http.clone()).authorization_code(empty_resource).await;

        assert!(matches!(result, Err(ProviderGrantError::InvalidRequest(_))));
        assert!(http.requests().is_empty());
    }

    #[tokio::test]
    async fn invalid_client_remains_a_typed_client_authentication_refusal() {
        let http = FakeHttp::new(vec![FakeReply::Response {
            status: 401,
            retry_after: None,
            body: r#"{"error":"invalid_client"}"#,
        }]);

        let result = effects(http.clone()).authorization_code(request()).await;

        assert!(matches!(
            result,
            Err(ProviderGrantError::Refused(ProviderRefusal::ClientAuthentication))
        ));
        assert_eq!(http.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_lost_response_is_non_replayable_and_is_never_retried() {
        let http = FakeHttp::new(vec![FakeReply::NoResponse]);

        let result = effects(http.clone()).authorization_code(request()).await;

        assert!(matches!(
            result,
            Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
                reason: UncertaintyReason::NoResponse,
                replay_safe: false,
            }))
        ));
        assert_eq!(http.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_server_error_after_dispatch_is_non_replayable_and_is_never_retried() {
        let http = FakeHttp::new(vec![FakeReply::Response {
            status: 503,
            retry_after: None,
            body: "",
        }]);

        let result = effects(http.clone()).authorization_code(request()).await;

        assert!(matches!(
            result,
            Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
                reason: UncertaintyReason::ServerError(503),
                replay_safe: false,
            }))
        ));
        assert_eq!(http.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_malformed_success_is_non_replayable_and_is_never_retried() {
        let http = FakeHttp::new(vec![FakeReply::Response {
            status: 200,
            retry_after: None,
            body: r#"{"access_token":"partial"}"#,
        }]);

        let result = effects(http.clone()).authorization_code(request()).await;

        assert!(matches!(
            result,
            Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
                reason: UncertaintyReason::MalformedSuccess,
                replay_safe: false,
            }))
        ));
        assert_eq!(http.requests().len(), 1);
    }

    #[tokio::test]
    async fn an_oversized_response_is_non_replayable_and_is_never_retried() {
        let http = FakeHttp::new(vec![FakeReply::TooLarge]);

        let result = effects(http.clone()).authorization_code(request()).await;

        assert!(matches!(
            result,
            Err(ProviderGrantError::OutcomeUnknown(ProviderUncertainty {
                reason: UncertaintyReason::ResponseTooLarge,
                replay_safe: false,
            }))
        ));
        assert_eq!(http.requests().len(), 1);
    }

    #[test]
    fn the_adapter_preserves_the_acknowledged_exchange_operation() {
        let operation_id = ExchangeOperationId::for_attempt("attempt-7").expect("operation id");
        let durable = DurableExchangeClaim::from_durable_append(ExchangeClaim {
            attempt_ref: attempt_ref(),
            operation_id,
        });
        let exchange_intent: VerifiedExchangeIntent = durable.intent();
        let effect_request = AuthorizationCodeEffectRequest {
            intent: exchange_intent,
            token_endpoint: request().token_endpoint,
            client_authentication: request().client_authentication,
            code: secret(CODE),
            code_verifier: secret(VERIFIER),
            redirect_uri: "https://console.example/oauth/callback".to_owned(),
            resource: Some("https://mcp.example/resource".to_owned()),
            fixed_parameters: vec![("tenant".to_owned(), "acme".to_owned())],
            response: linear_response(),
        };

        let provider_request = AuthorizationCodeRequest::from(effect_request);

        assert_eq!(provider_request.intent.operation_id(), "authorization-code-attempt-7");
        assert_eq!(
            provider_request.intent.operation(),
            ProviderOperation::AuthorizationCode
        );
        assert_eq!(provider_request.code.as_str(), CODE);
        assert_eq!(provider_request.code_verifier.as_str(), VERIFIER);
        assert_eq!(
            provider_request.resource.as_deref(),
            Some("https://mcp.example/resource")
        );
        assert_eq!(
            provider_request.fixed_parameters,
            vec![("tenant".to_owned(), "acme".to_owned())]
        );
    }

    #[tokio::test]
    async fn the_custody_trait_adapter_drives_the_same_single_effect() {
        let http = FakeHttp::new(vec![FakeReply::Response {
            status: 200,
            retry_after: None,
            body: r#"{"access_token":"access","token_type":"Bearer","expires_in":3600}"#,
        }]);
        let operation_id = ExchangeOperationId::for_attempt("attempt-7").expect("operation id");
        let durable = DurableExchangeClaim::from_durable_append(ExchangeClaim {
            attempt_ref: attempt_ref(),
            operation_id,
        });
        let effect_request = AuthorizationCodeEffectRequest {
            intent: durable.intent(),
            token_endpoint: request().token_endpoint,
            client_authentication: request().client_authentication,
            code: secret(CODE),
            code_verifier: secret(VERIFIER),
            redirect_uri: "https://console.example/oauth/callback".to_owned(),
            resource: None,
            fixed_parameters: Vec::new(),
            response: linear_response(),
        };

        let tokens = effects(http.clone())
            .exchange(effect_request)
            .await
            .expect("custody adapter should dispatch");

        assert_eq!(tokens.access_token.as_str(), "access");
        assert_eq!(http.requests().len(), 1);
    }

    #[test]
    fn request_debug_redacts_code_verifier_and_client_secret() {
        let rendered = format!("{:?}", request());

        assert!(!rendered.contains(CODE));
        assert!(!rendered.contains(VERIFIER));
        assert!(!rendered.contains(CLIENT_SECRET));
        assert!(rendered.contains("SecretString(***)"));
    }
}
