//! Stored OAuth refresh-token grant (ADR#0095 Decision 3).

use trogon_std::SecretString;

use super::oauth_wire::{self, OAuthResponseSpec, RequestBuildError, TOKEN_REQUEST_TIMEOUT, TokenRequestBuilder};
use super::{
    ClientAuthentication, ProviderGrantEffects, ProviderGrantError, ProviderHttp, ProviderTokens,
    VerifiedWriteAheadIntent,
    egress::{ProviderAuthorization, ProviderRequestBody, TokenEndpoint},
};

#[derive(Debug)]
pub struct RefreshRequest {
    pub intent: VerifiedWriteAheadIntent,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub refresh_token: SecretString,
    /// A narrower scope to request. `None` omits `scope`, retaining the
    /// current committed grant under RFC 6749.
    pub scope: Option<Vec<String>>,
    /// RFC 8707 resource indicator for MCP profiles.
    pub resource: Option<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
}

impl<H: ProviderHttp> ProviderGrantEffects<H> {
    /// Spends the current refresh token once. The caller must have appended
    /// `CredentialRefreshDispatched`; a lost or malformed response is
    /// `OutcomeUnknown` and is never replayed here.
    pub async fn refresh(&self, request: RefreshRequest) -> Result<ProviderTokens, ProviderGrantError> {
        request.intent.require(super::ProviderOperation::Refresh)?;
        let RefreshRequest {
            token_endpoint,
            client_authentication,
            refresh_token,
            scope,
            resource,
            fixed_parameters,
            response,
            ..
        } = request;
        let mut form = TokenRequestBuilder::new();
        client_authentication.validate()?;
        form.insert("grant_type", "refresh_token")?;
        form.insert("refresh_token", refresh_token.as_str().to_owned())?;
        if let Some(scope) = &scope {
            form.scope(scope, response.scope_separator)?;
        }
        if let Some(resource) = resource {
            if resource.is_empty() {
                return Err(ProviderGrantError::InvalidRequest(RequestBuildError::InvalidScope));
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
        let http_request = super::egress::ProviderHttpRequest {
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
