//! Delegated user token exchange (RFC 8693) and JWT-bearer grant (RFC 7523).

use trogon_std::SecretString;

use super::oauth_wire::{self, OAuthResponseSpec, RequestBuildError, TOKEN_REQUEST_TIMEOUT, TokenRequestBuilder};
use super::{
    ClientAuthentication, ProviderGrantEffects, ProviderGrantError, ProviderHttp, ProviderTokens,
    VerifiedWriteAheadIntent,
    egress::{ProviderAuthorization, ProviderRequestBody, TokenEndpoint},
};

const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const JWT_BEARER_GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const ID_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:id_token";
const JWT_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:jwt";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExchangeAssertionKind {
    Access,
    Id,
    Jwt,
}

impl ExchangeAssertionKind {
    const fn urn(self) -> &'static str {
        match self {
            Self::Access => ACCESS_TOKEN_TYPE,
            Self::Id => ID_TOKEN_TYPE,
            Self::Jwt => JWT_TOKEN_TYPE,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ActorToken {
    pub token: SecretString,
    pub kind: ExchangeAssertionKind,
}

#[derive(Debug)]
pub struct TokenExchangeRequest {
    pub intent: VerifiedWriteAheadIntent,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub subject_token: SecretString,
    pub subject_kind: ExchangeAssertionKind,
    pub actor: Option<ActorToken>,
    pub scope: Vec<String>,
    pub resources: Vec<String>,
    pub audiences: Vec<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
}

#[derive(Debug)]
pub struct JwtBearerRequest {
    pub intent: VerifiedWriteAheadIntent,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    /// The RFC 7523 assertion, signed by custody through `SignJwt`.
    pub assertion: SecretString,
    pub scope: Vec<String>,
    pub resources: Vec<String>,
    pub audiences: Vec<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
}

impl<H: ProviderHttp> ProviderGrantEffects<H> {
    /// RFC 8693 token exchange. The subject assertion may be consumptive, so
    /// an uncertain outcome is never replayed here.
    pub async fn token_exchange(&self, request: TokenExchangeRequest) -> Result<ProviderTokens, ProviderGrantError> {
        request.intent.require(super::ProviderOperation::TokenExchange)?;
        let TokenExchangeRequest {
            token_endpoint,
            client_authentication,
            subject_token,
            subject_kind,
            actor,
            scope,
            resources,
            audiences,
            fixed_parameters,
            response,
            ..
        } = request;
        let mut form = TokenRequestBuilder::new();
        client_authentication.validate()?;
        form.insert("grant_type", TOKEN_EXCHANGE_GRANT)?;
        form.insert("subject_token", subject_token.as_str().to_owned())?;
        form.insert("subject_token_type", subject_kind.urn())?;
        form.insert("requested_token_type", ACCESS_TOKEN_TYPE)?;
        if let Some(actor) = actor {
            form.insert("actor_token", actor.token.as_str().to_owned())?;
            form.insert("actor_token_type", actor.kind.urn())?;
        }
        form.scope(&scope, response.scope_separator)?;
        insert_targets(&mut form, resources, audiences)?;
        form.client_authentication(&client_authentication)?;
        form.fixed_target(&fixed_parameters)?;
        let authorization = basic_authorization(&client_authentication);
        let http_request = super::egress::ProviderHttpRequest {
            endpoint: token_endpoint,
            authorization,
            body: ProviderRequestBody::Form(form.finish()),
            accept: "application/json".to_owned(),
            extra_headers: Vec::new(),
            timeout: TOKEN_REQUEST_TIMEOUT,
        };
        let http_response = oauth_wire::execute(&self.http, http_request, false).await?;
        oauth_wire::parse_token_success(&response, &http_response.body, self.now(), Some(ACCESS_TOKEN_TYPE))
            .map_err(|_| oauth_wire::malformed_success(false))
    }

    /// RFC 7523 JWT-bearer grant. The assertion may be single-use, so an
    /// uncertain outcome is never replayed here.
    pub async fn jwt_bearer(&self, request: JwtBearerRequest) -> Result<ProviderTokens, ProviderGrantError> {
        request.intent.require(super::ProviderOperation::JwtBearer)?;
        let JwtBearerRequest {
            token_endpoint,
            client_authentication,
            assertion,
            scope,
            resources,
            audiences,
            fixed_parameters,
            response,
            ..
        } = request;
        let mut form = TokenRequestBuilder::new();
        client_authentication.validate()?;
        form.insert("grant_type", JWT_BEARER_GRANT)?;
        form.insert("assertion", assertion.as_str().to_owned())?;
        form.scope(&scope, response.scope_separator)?;
        insert_targets(&mut form, resources, audiences)?;
        form.client_authentication(&client_authentication)?;
        form.fixed_target(&fixed_parameters)?;
        let authorization = basic_authorization(&client_authentication);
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

fn insert_targets(
    form: &mut TokenRequestBuilder,
    resources: Vec<String>,
    audiences: Vec<String>,
) -> Result<(), ProviderGrantError> {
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
    Ok(())
}

fn basic_authorization(authentication: &ClientAuthentication) -> ProviderAuthorization {
    match authentication {
        ClientAuthentication::ClientSecretBasic {
            client_id,
            client_secret,
        } => ProviderAuthorization::Basic {
            username: client_id.clone(),
            password: client_secret.clone(),
        },
        _ => ProviderAuthorization::None,
    }
}
