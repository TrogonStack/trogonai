use a2a_auth_callout::credentials::oidc::{OidcIssuerUrl, OidcRoots};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;

use super::config::{ClientAuthentication, ClientId, ClientSecret};
use super::constants::{OUTBOUND_CONNECT_TIMEOUT, OUTBOUND_TIMEOUT};
use super::secrets::{CodeChallenge, CodeVerifier, Nonce, OAuthState};

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("OIDC discovery request failed")]
    Discovery(#[source] reqwest::Error),
    #[error("OIDC discovery document is malformed")]
    Document(#[source] serde_json::Error),
    #[error("OIDC discovery issuer does not match the configured issuer")]
    IssuerMismatch,
    #[error("OIDC {0} must be an https URL (http only for loopback) without credentials or fragment")]
    Endpoint(&'static str),
    #[error("the IdP does not advertise the authorization code response type")]
    CodeFlow,
    #[error("the IdP does not advertise PKCE with S256")]
    PkceS256,
    #[error("the IdP supports neither client_secret_basic nor client_secret_post")]
    ClientAuthentication,
    #[error("the IdP does not advertise {0} in token_endpoint_auth_methods_supported")]
    ClientAuthenticationUnsupported(&'static str),
    #[error("the IdP does not advertise the openid scope")]
    OpenIdScope,
}

/// Why a code exchange failed. Never carries IdP response text.
#[derive(Debug, thiserror::Error)]
pub enum ExchangeError {
    #[error("token endpoint unreachable")]
    Transport(#[source] reqwest::Error),
    #[error("token endpoint refused the exchange with status {0}")]
    Refused(reqwest::StatusCode),
    #[error("token endpoint response held no ID token")]
    MissingIdToken,
}

#[derive(Deserialize)]
struct DiscoveryDocument {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    response_types_supported: Option<Vec<String>>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    scopes_supported: Option<Vec<String>>,
}

/// The parts of an IdP's discovery document that the authorization code flow needs.
#[derive(Debug, Clone)]
pub struct ProviderMetadata {
    authorization_endpoint: url::Url,
    token_endpoint: url::Url,
    client_authentication: ClientAuthentication,
    scope: String,
}

fn endpoint(raw: &str, name: &'static str) -> Result<url::Url, ProviderError> {
    let url = url::Url::parse(raw).map_err(|_| ProviderError::Endpoint(name))?;
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err(ProviderError::Endpoint(name)),
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(ProviderError::Endpoint(name));
    }
    Ok(url)
}

pub(crate) fn http_client(issuer_roots: &OidcRoots) -> reqwest::Result<reqwest::Client> {
    issuer_roots
        .trusted_by(reqwest::Client::builder())
        .timeout(OUTBOUND_TIMEOUT)
        .connect_timeout(OUTBOUND_CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

impl ProviderMetadata {
    /// `preferred` is the method the client is registered for; without it the IdP's advertised methods decide.
    pub async fn discover(
        http: &reqwest::Client,
        issuer: &OidcIssuerUrl,
        preferred: Option<ClientAuthentication>,
    ) -> Result<Self, ProviderError> {
        let uri = format!(
            "{}/.well-known/openid-configuration",
            issuer.as_str().trim_end_matches('/')
        );
        let document = http
            .get(uri)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(ProviderError::Discovery)?
            .bytes()
            .await
            .map_err(ProviderError::Discovery)?;
        Self::from_document(issuer, &document, preferred)
    }

    pub fn from_document(
        issuer: &OidcIssuerUrl,
        document: &[u8],
        preferred: Option<ClientAuthentication>,
    ) -> Result<Self, ProviderError> {
        let document: DiscoveryDocument = serde_json::from_slice(document).map_err(ProviderError::Document)?;
        if document.issuer != issuer.as_str() {
            return Err(ProviderError::IssuerMismatch);
        }
        if document
            .response_types_supported
            .as_ref()
            .is_some_and(|types| !types.iter().any(|t| t == "code"))
        {
            return Err(ProviderError::CodeFlow);
        }
        if !document.code_challenge_methods_supported.iter().any(|m| m == "S256") {
            return Err(ProviderError::PkceS256);
        }
        // RFC 8414 makes client_secret_basic the default when the IdP lists nothing.
        let methods = document
            .token_endpoint_auth_methods_supported
            .unwrap_or_else(|| vec![ClientAuthentication::Basic.as_str().to_owned()]);
        let advertises = |method: ClientAuthentication| methods.iter().any(|m| m == method.as_str());
        let client_authentication = match preferred {
            Some(method) if advertises(method) => method,
            Some(method) => return Err(ProviderError::ClientAuthenticationUnsupported(method.as_str())),
            None if advertises(ClientAuthentication::Basic) => ClientAuthentication::Basic,
            None if advertises(ClientAuthentication::Post) => ClientAuthentication::Post,
            None => return Err(ProviderError::ClientAuthentication),
        };
        let scope = match document.scopes_supported {
            None => "openid".to_owned(),
            Some(scopes) => {
                if !scopes.iter().any(|s| s == "openid") {
                    return Err(ProviderError::OpenIdScope);
                }
                // Profile and email only label the session in the browser; Board identifies people by `sub`.
                ["openid", "profile", "email"]
                    .into_iter()
                    .filter(|wanted| scopes.iter().any(|s| s == wanted))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        };
        tracing::info!(
            configured = ?preferred.map(ClientAuthentication::as_str),
            chosen = client_authentication.as_str(),
            "OIDC token endpoint client authentication"
        );
        Ok(Self {
            authorization_endpoint: endpoint(&document.authorization_endpoint, "authorization_endpoint")?,
            token_endpoint: endpoint(&document.token_endpoint, "token_endpoint")?,
            client_authentication,
            scope,
        })
    }

    pub fn client_authentication(&self) -> ClientAuthentication {
        self.client_authentication
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub(crate) fn authorization_url(
        &self,
        client_id: &ClientId,
        redirect_uri: &url::Url,
        state: &OAuthState,
        nonce: &Nonce,
        challenge: &CodeChallenge,
    ) -> url::Url {
        let mut url = self.authorization_endpoint.clone();
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id.as_str())
            .append_pair("redirect_uri", redirect_uri.as_str())
            .append_pair("scope", &self.scope)
            .append_pair("state", state.expose())
            .append_pair("nonce", nonce.expose())
            .append_pair("code_challenge", challenge.as_str())
            .append_pair("code_challenge_method", "S256");
        url
    }

    /// Redeems an authorization code as a confidential client and returns the raw ID token.
    pub(crate) async fn exchange(
        &self,
        http: &reqwest::Client,
        client_id: &ClientId,
        secret: &ClientSecret,
        redirect_uri: &url::Url,
        code: &str,
        verifier: &CodeVerifier,
    ) -> Result<String, ExchangeError> {
        #[derive(Deserialize)]
        struct TokenResponse {
            id_token: Option<String>,
        }
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("grant_type", "authorization_code")
                .append_pair("code", code)
                .append_pair("redirect_uri", redirect_uri.as_str())
                .append_pair("code_verifier", verifier.expose());
            if self.client_authentication == ClientAuthentication::Post {
                form.append_pair("client_id", client_id.as_str())
                    .append_pair("client_secret", secret.expose());
            }
            form.finish()
        };
        let request = http
            .post(self.token_endpoint.clone())
            .header(http::header::ACCEPT, "application/json")
            .header(http::header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        let request = match self.client_authentication {
            ClientAuthentication::Basic => {
                // RFC 6749 section 2.3.1 form-encodes both parts before joining them.
                let encode = |value: &str| url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>();
                let credentials = format!("{}:{}", encode(client_id.as_str()), encode(secret.expose()));
                request.header(
                    http::header::AUTHORIZATION,
                    format!("Basic {}", STANDARD.encode(credentials)),
                )
            }
            ClientAuthentication::Post => request,
        };
        let response = request.body(body).send().await.map_err(ExchangeError::Transport)?;
        if !response.status().is_success() {
            return Err(ExchangeError::Refused(response.status()));
        }
        response
            .json::<TokenResponse>()
            .await
            .map_err(ExchangeError::Transport)?
            .id_token
            .filter(|token| !token.is_empty())
            .ok_or(ExchangeError::MissingIdToken)
    }
}
