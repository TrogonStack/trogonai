//! Public-client OIDC for one operator-configured issuer and tenant.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use a2a_auth_callout::credentials::oidc::{BearerToken, JwksOidcVerifier, OidcClientId, OidcIssuerUrl};
use a2a_auth_callout::{AudienceAccount, jwt::ExternalSubject};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, RequestBuilder, StatusCode, header};
use serde::{Deserialize, de::DeserializeOwned};
use trogon_dashboard_auth::{DashboardAuthentication, GatewaySessionSpec, OidcSpec, PublicDashboardAuthentication};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_secrets_client::TenantAccount;
use url::Url;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(redundant_module_path, reason = "keep OIDC constants beside the OIDC implementation")
)]
#[path = "oidc/constants.rs"]
mod constants;

use super::sessions::Credential;

#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    #[error("invalid Console OIDC settings")]
    Configuration,
    #[error("Console OIDC discovery failed")]
    Discovery,
    #[error("Console OIDC request failed")]
    Request,
    #[error("Console OIDC login was rejected")]
    Rejected,
}

#[derive(Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    response_types_supported: Vec<String>,
    code_challenge_methods_supported: Vec<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
    error: Option<String>,
}

pub(super) struct Oidc {
    http: Client,
    pub(super) issuer: OidcIssuerUrl,
    client: OidcClientId,
    account: AudienceAccount,
    callback: Url,
    authorization: Url,
    token: Url,
    jwks: Url,
    owner: Option<ExternalSubject>,
    pub(super) authentication: PublicDashboardAuthentication,
}

fn transport() -> reqwest::ClientBuilder {
    Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
}

impl Oidc {
    fn authentication_contract(
        issuer: &str,
        client_id: &str,
        origin: &str,
    ) -> Result<DashboardAuthentication, OidcError> {
        DashboardAuthentication::direct_oidc(
            "console",
            "oidc",
            OidcSpec {
                issuer: issuer.to_owned(),
                client_id: client_id.to_owned(),
                client_secret_ref: None,
                callback_path: "/auth/callback".to_owned(),
                scopes: vec!["openid".to_owned()],
            },
            origin,
            GatewaySessionSpec {
                max_age_seconds: 60 * 60,
                idle_timeout_seconds: 60 * 60,
            },
        )
        .map_err(|_| OidcError::Configuration)
    }

    pub(super) async fn discover(
        issuer: &str,
        client_id: &str,
        origin: &str,
        tenant: &TenantAccount,
        owner: Option<ExternalSubject>,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcError> {
        let authentication = Self::authentication_contract(issuer, client_id, origin)?.public_view();
        let mut transport = transport();
        if let Some(pem) = ca_pem {
            let roots = reqwest::Certificate::from_pem_bundle(pem).map_err(|_| OidcError::Configuration)?;
            let [root] = roots.try_into().map_err(|_| OidcError::Configuration)?;
            transport = transport.tls_built_in_root_certs(false).add_root_certificate(root);
        }
        let http = transport.build().map_err(|_| OidcError::Configuration)?;
        let issuer = OidcIssuerUrl::parse(issuer).map_err(|_| OidcError::Configuration)?;
        let base = https_url(issuer.as_str()).ok_or(OidcError::Configuration)?;
        let mut callback = https_url(origin).ok_or(OidcError::Configuration)?;
        if callback.path() != "/" || client_id.chars().any(char::is_control) {
            return Err(OidcError::Configuration);
        }
        callback.set_path("/auth/callback");
        let client = OidcClientId::new(client_id).map_err(|_| OidcError::Configuration)?;
        let account = AudienceAccount::try_new(tenant.as_str()).map_err(|_| OidcError::Configuration)?;
        let discovery = format!(
            "{}/.well-known/openid-configuration",
            issuer.as_str().trim_end_matches('/')
        );
        let doc: Metadata = document(http.get(discovery)).await?;
        if doc.issuer != issuer.as_str()
            || !doc.response_types_supported.iter().any(|v| v == "code")
            || !doc.code_challenge_methods_supported.iter().any(|v| v == "S256")
        {
            return Err(OidcError::Discovery);
        }
        let endpoint = |raw: &str| {
            https_url(raw)
                .filter(|url| url.origin() == base.origin())
                .ok_or(OidcError::Discovery)
        };
        Ok(Self {
            http,
            owner,
            issuer,
            client,
            account,
            callback,
            authorization: endpoint(&doc.authorization_endpoint)?,
            token: endpoint(&doc.token_endpoint)?,
            jwks: endpoint(&doc.jwks_uri)?,
            authentication,
        })
    }

    pub(super) fn authorize_url(&self, state: &str, nonce: &str, challenge: &str) -> Url {
        let mut url = self.authorization.clone();
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", self.client.as_str()),
            ("redirect_uri", self.callback.as_str()),
            ("scope", "openid"),
            ("state", state),
            ("nonce", nonce),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ]);
        // The single-owner Console lets the issuer reuse its existing SSO session.
        if self.owner.is_none() {
            url.query_pairs_mut().append_pair("prompt", "select_account");
        }
        url
    }

    pub(super) async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        nonce: &str,
    ) -> Result<(SubjectPrincipal, SystemTime, Credential), OidcError> {
        if code.is_empty()
            || nonce.is_empty()
            || !(43..=128).contains(&verifier.len())
            || !verifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
        {
            return Err(OidcError::Rejected);
        }
        let request = self.http.post(self.token.clone()).form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", self.client.as_str()),
            ("redirect_uri", self.callback.as_str()),
            ("code_verifier", verifier),
        ]);
        let reply: TokenResponse = document(request).await?;
        if reply.error.is_some() || reply.id_token.is_empty() {
            return Err(OidcError::Rejected);
        }
        let token = BearerToken::new(reply.id_token);
        // Use the JWKS endpoint pinned by this discovery, fetching fresh keys
        // on every exchange so an issuer key rotation needs no restart.
        let jwks = document(self.http.get(self.jwks.clone())).await?;
        let verifier =
            JwksOidcVerifier::with_static_jwks(self.issuer.clone(), vec![self.client.as_str().to_owned()], jwks);
        let verified = verifier
            .verify_internal(&token, &self.account)
            .await
            .map_err(|_| OidcError::Rejected)?;
        let principal = verified.claims().subject_principal().map_err(|_| OidcError::Rejected)?;
        if principal.kind() != PrincipalKind::Person || verified.claims().aud != self.account {
            return Err(OidcError::Rejected);
        }

        // The callout returns the principal and deadline. Read the additional
        // browser binding claims only from the exact token it just verified.
        let payload = token.as_str().split('.').nth(1).ok_or(OidcError::Rejected)?;
        let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| OidcError::Rejected)?;
        let claims: LoginClaims = serde_json::from_slice(&bytes).map_err(|_| OidcError::Rejected)?;
        let expiry = claims.deadline(self.issuer.as_str(), self.client.as_str(), nonce, SystemTime::now())?;
        if claims.sub != verified.claims().sub.as_str()
            || self.owner.as_ref().is_some_and(|owner| owner != &verified.claims().sub)
            || i64::try_from(claims.exp).ok() != Some(verified.expires_at().unix_seconds())
        {
            return Err(OidcError::Rejected);
        }
        Ok((principal, expiry, Credential::new(token.as_str().to_owned())))
    }
}

fn https_url(raw: &str) -> Option<Url> {
    let authority = raw.strip_prefix("https://")?.split('/').next()?;
    if authority.is_empty()
        || authority.contains('@')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

async fn document<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, OidcError> {
    let mut response = request.send().await.map_err(|_| OidcError::Request)?;
    let ty = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(str::trim)
        .ok_or(OidcError::Request)?;
    if response.status() != StatusCode::OK
        || !(ty.eq_ignore_ascii_case("application/json") || ty.eq_ignore_ascii_case("application/jwk-set+json"))
        || response
            .content_length()
            .is_some_and(|n| n > constants::MAX_DOCUMENT_BYTES as u64)
    {
        return Err(OidcError::Request);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| OidcError::Request)? {
        if bytes.len().saturating_add(chunk.len()) > constants::MAX_DOCUMENT_BYTES {
            return Err(OidcError::Request);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| OidcError::Request)
}

#[derive(Deserialize)]
struct LoginClaims {
    iss: String,
    sub: String,
    nonce: String,
    aud: Audience,
    #[serde(default, deserialize_with = "authorized_party")]
    azp: Option<String>,
    exp: u64,
    iat: u64,
}

fn authorized_party<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

impl LoginClaims {
    fn deadline(&self, issuer: &str, client: &str, nonce: &str, now: SystemTime) -> Result<SystemTime, OidcError> {
        let audience_matches = match &self.aud {
            Audience::Single(value) => value == client,
            Audience::Multiple(values) => {
                values.iter().any(|v| v == client) && (values.len() == 1 || self.azp.is_some())
            }
        };
        let issued = UNIX_EPOCH
            .checked_add(Duration::from_secs(self.iat))
            .ok_or(OidcError::Rejected)?;
        let expiry = UNIX_EPOCH
            .checked_add(Duration::from_secs(self.exp))
            .ok_or(OidcError::Rejected)?;
        if self.iss != issuer
            || aws_lc_rs::constant_time::verify_slices_are_equal(self.nonce.as_bytes(), nonce.as_bytes()).is_err()
            || !audience_matches
            || self.azp.as_deref().is_some_and(|party| party != client)
            || expiry <= now
            || now.duration_since(issued).map_err(|_| OidcError::Rejected)? > constants::MAX_ISSUANCE_AGE
        {
            return Err(OidcError::Rejected);
        }
        Ok(expiry)
    }
}

#[cfg(test)]
#[path = "oidc/unit.rs"]
mod tests;
