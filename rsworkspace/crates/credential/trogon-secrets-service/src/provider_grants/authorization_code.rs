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
mod tests;
