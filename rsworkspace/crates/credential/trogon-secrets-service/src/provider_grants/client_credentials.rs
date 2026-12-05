//! OAuth client-credentials grant (RFC 6749 Section 4.4).

use super::oauth_wire::{self, OAuthResponseSpec, RequestBuildError, TOKEN_REQUEST_TIMEOUT, TokenRequestBuilder};
use super::{
    ClientAuthentication, ProviderGrantEffects, ProviderGrantError, ProviderHttp, ProviderTokens,
    VerifiedWriteAheadIntent,
    egress::{ProviderAuthorization, ProviderRequestBody, TokenEndpoint},
};

#[derive(Debug)]
pub struct ClientCredentialsRequest {
    pub intent: VerifiedWriteAheadIntent,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub scope: Vec<String>,
    /// RFC 8707 resource indicators from the reviewed grant target.
    pub resources: Vec<String>,
    /// RFC 8693-style `audience` parameters from the reviewed grant target.
    pub audiences: Vec<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
}

impl<H: ProviderHttp> ProviderGrantEffects<H> {
    /// Acquires machine access. The grant is not consumptive, so a lost
    /// response is safe for custody to re-dispatch, but this effect never
    /// retries on its own.
    pub async fn client_credentials(
        &self,
        request: ClientCredentialsRequest,
    ) -> Result<ProviderTokens, ProviderGrantError> {
        request.intent.require(super::ProviderOperation::ClientCredentials)?;
        let ClientCredentialsRequest {
            token_endpoint,
            client_authentication,
            scope,
            resources,
            audiences,
            fixed_parameters,
            response,
            ..
        } = request;
        let mut form = TokenRequestBuilder::new();
        if matches!(client_authentication, ClientAuthentication::None { .. }) {
            return Err(ProviderGrantError::UnsupportedMethod(
                "client credentials require a confidential client",
            ));
        }
        client_authentication.validate()?;
        form.insert("grant_type", "client_credentials")?;
        form.scope(&scope, response.scope_separator)?;
        for resource in resources {
            if resource.is_empty() {
                return Err(ProviderGrantError::InvalidRequest(RequestBuildError::InvalidScope));
            }
            form.insert_repeated("resource", resource);
        }
        for audience in audiences {
            if audience.is_empty() {
                return Err(ProviderGrantError::InvalidRequest(RequestBuildError::InvalidScope));
            }
            form.insert_repeated("audience", audience);
        }
        form.client_authentication(&client_authentication)?;
        form.fixed_target(&fixed_parameters)?;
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
        let http_response = oauth_wire::execute(&self.http, http_request, true).await?;
        oauth_wire::parse_token_success(&response, &http_response.body, self.now(), None)
            .map_err(|_| oauth_wire::malformed_success(true))
    }
}
