//! Public-client OIDC for one operator-configured issuer and tenant.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use a2a_auth_callout::AudienceAccount;
use a2a_auth_callout::credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcVerifier};
use secrecy::ExposeSecret;
use trogon_dashboard_auth::{DashboardAuthentication, GatewaySessionSpec, OidcSpec, PublicDashboardAuthentication};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_oidc::{
    AuthorizationAttempt, ClientAuthentication, DirectOidcConfig, IdTokenClaims, OidcClient,
    OidcError as SharedOidcError,
};
use trogon_secrets_client::TenantAccount;
use url::Url;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(redundant_module_path, reason = "keep OIDC constants beside the OIDC implementation")
)]
#[path = "oidc/constants.rs"]
mod constants;

use super::{SignInPolicy, SignInRequirements, sessions::Credential};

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

pub(super) struct Oidc {
    client: OidcClient,
    pub(super) config: DirectOidcConfig,
    issuer_url: OidcIssuerUrl,
    account: AudienceAccount,
    policy: SignInPolicy,
    pub(super) authentication: PublicDashboardAuthentication,
}

/// Build the public-client settings used by the hosted and single-owner Consoles.
pub fn direct_oidc_config(issuer: &str, client_id: &str, origin: &str) -> Result<DirectOidcConfig, OidcError> {
    direct_oidc_config_with_requirements(issuer, client_id, origin, &SignInRequirements::default())
}

/// Request only the scopes needed for the configured sign-in requirements.
pub fn direct_oidc_config_with_requirements(
    issuer: &str,
    client_id: &str,
    origin: &str,
    requirements: &SignInRequirements,
) -> Result<DirectOidcConfig, OidcError> {
    let scopes: &[&str] = if requirements.require_verified_email {
        &constants::EMAIL_SCOPES
    } else {
        &constants::SCOPES
    };
    DirectOidcConfig::try_new(issuer, client_id, callback_url(origin)?.as_str(), None, scopes)
        .map_err(|_| OidcError::Configuration)
}

fn transport() -> otlp_reqwest::ClientBuilder {
    otlp_reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(otlp_reqwest::redirect::Policy::none())
        .retry(otlp_reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
}

impl Oidc {
    fn authentication_contract(config: &DirectOidcConfig, origin: &str) -> Result<DashboardAuthentication, OidcError> {
        if config.client_secret_file.is_some()
            || (config.scopes.as_slice() != constants::SCOPES && config.scopes.as_slice() != constants::EMAIL_SCOPES)
            || config.redirect_uri.as_str() != callback_url(origin)?.as_str()
        {
            return Err(OidcError::Configuration);
        }
        DashboardAuthentication::direct_oidc(
            "console",
            "oidc",
            OidcSpec {
                issuer: config.issuer.as_str().to_owned(),
                client_id: config.client_id.as_str().to_owned(),
                client_secret_ref: None,
                callback_path: config.redirect_uri.as_url().path().to_owned(),
                scopes: config.scopes.as_slice().to_vec(),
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
        config: &DirectOidcConfig,
        origin: &str,
        tenant: &TenantAccount,
        policy: SignInPolicy,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcError> {
        let authentication = Self::authentication_contract(config, origin)?.public_view();
        let issuer = config.issuer.as_str();
        let base = https_url(issuer).ok_or(OidcError::Configuration)?;
        let issuer_url = OidcIssuerUrl::parse(issuer).map_err(|_| OidcError::Configuration)?;
        let account = AudienceAccount::try_new(tenant.as_str()).map_err(|_| OidcError::Configuration)?;
        let mut builder = transport();
        if let Some(pem) = ca_pem {
            let roots = otlp_reqwest::Certificate::from_pem_bundle(pem).map_err(|_| OidcError::Configuration)?;
            let [root] = roots.try_into().map_err(|_| OidcError::Configuration)?;
            builder = builder.tls_certs_only([root]);
        }
        let http = builder.build().map_err(|_| OidcError::Configuration)?;
        let client = OidcClient::discover_with_client(http, issuer)
            .await
            .map_err(map_discovery_error)?;
        let metadata = client.metadata();
        // The shared client accepts a provider that omits these lists. This
        // public client relies on PKCE, so the issuer must advertise it.
        if !metadata.response_types_supported.iter().any(|value| value == "code")
            || !metadata
                .code_challenge_methods_supported
                .iter()
                .any(|value| value == "S256")
            || ![
                &metadata.authorization_endpoint,
                &metadata.token_endpoint,
                &metadata.jwks_uri,
            ]
            .into_iter()
            .all(|endpoint| https_url(endpoint).is_some_and(|url| url.origin() == base.origin()))
        {
            return Err(OidcError::Discovery);
        }
        Ok(Self {
            client,
            config: config.clone(),
            issuer_url,
            account,
            policy,
            authentication,
        })
    }

    fn attempt(&self, state: &str, nonce: &str, verifier: &str) -> Result<AuthorizationAttempt, OidcError> {
        let scopes: Vec<_> = self.config.scopes.as_slice().iter().map(String::as_str).collect();
        self.client
            .authorization_with_values(
                self.config.client_id.as_str(),
                self.config.redirect_uri.as_str(),
                &scopes,
                state,
                nonce,
                verifier,
            )
            .map_err(|_| OidcError::Rejected)
    }

    pub(super) fn authorize_url(&self, state: &str, nonce: &str, verifier: &str) -> Result<Url, OidcError> {
        let mut url = self.attempt(state, nonce, verifier)?.url().clone();
        // The single-owner Console lets the issuer reuse its existing SSO session.
        if !matches!(self.policy, SignInPolicy::Owner(_)) {
            url.query_pairs_mut().append_pair("prompt", "select_account");
        }
        Ok(url)
    }

    pub(super) async fn exchange(
        &self,
        code: &str,
        state: &str,
        verifier: &str,
        nonce: &str,
    ) -> Result<(SubjectPrincipal, SystemTime, Credential), OidcError> {
        let attempt = self.attempt(state, nonce, verifier)?;
        let response = self
            .client
            .exchange_code(&attempt, state, code, &ClientAuthentication::Public)
            .await
            .map_err(map_login_error)?;
        let token = response.id_token.ok_or(OidcError::Rejected)?;
        let token = token.expose_secret();
        let requirements = match &self.policy {
            SignInPolicy::Tenant(requirements) => requirements,
            SignInPolicy::Owner(_) => &SignInRequirements::default(),
        };
        let verified_token = self
            .client
            .verify_id_token_with_requirements(token, &attempt, requirements)
            .await
            .map_err(map_login_error)?;
        let claims = verified_token.claims();
        // The services this credential is sent to verify it with the callout
        // rules, so a token they would refuse must not open a session.
        let jwks = self.client.fetch_jwks_json().await.map_err(map_login_error)?;
        let jwks = serde_json::from_value(jwks).map_err(|_| OidcError::Rejected)?;
        let verifier = JwksOidcVerifier::with_static_jwks(
            self.issuer_url.clone(),
            vec![self.config.client_id.as_str().to_owned()],
            jwks,
        );
        let credential = verifier
            .verify(&BearerToken::new(token), &self.account)
            .await
            .map_err(|_| OidcError::Rejected)?;
        let person = credential
            .claims()
            .subject_principal()
            .map_err(|_| OidcError::Rejected)?;
        let verified = credential.claims();
        // Both verifiers read the same token. The session must not outlive or
        // name anyone other than the identity they agree on.
        if person.kind() != PrincipalKind::Person
            || verified.aud != self.account
            || verified.sub.as_str() != claims.subject
            || i64::try_from(claims.expires_at).ok() != Some(credential.expires_at().unix_seconds())
            || matches!(&self.policy, SignInPolicy::Owner(owner) if owner != &verified.sub)
        {
            return Err(OidcError::Rejected);
        }
        let expiry = login_deadline(claims, SystemTime::now())?;
        Ok((person, expiry, Credential::new(token.to_owned())))
    }
}

/// When the session of a login must end. An ID token issued long ago, or in the
/// future, was not issued for this login.
fn login_deadline(claims: &IdTokenClaims, now: SystemTime) -> Result<SystemTime, OidcError> {
    let issued = UNIX_EPOCH
        .checked_add(Duration::from_secs(claims.issued_at))
        .ok_or(OidcError::Rejected)?;
    let expiry = UNIX_EPOCH
        .checked_add(Duration::from_secs(claims.expires_at))
        .ok_or(OidcError::Rejected)?;
    if expiry <= now || now.duration_since(issued).map_err(|_| OidcError::Rejected)? > constants::MAX_ISSUANCE_AGE {
        return Err(OidcError::Rejected);
    }
    Ok(expiry)
}

/// Separate an issuer that could not answer from a login it did not authorize.
fn map_login_error(error: SharedOidcError) -> OidcError {
    match error {
        SharedOidcError::Http(_)
        | SharedOidcError::HttpStatus(_)
        | SharedOidcError::TokenResponse(_)
        | SharedOidcError::Jwks(_)
        | SharedOidcError::JwksUnavailable
        | SharedOidcError::ResponseTooLarge => OidcError::Request,
        _ => OidcError::Rejected,
    }
}

fn map_discovery_error(error: SharedOidcError) -> OidcError {
    match error {
        SharedOidcError::Http(_) | SharedOidcError::HttpStatus(_) | SharedOidcError::ResponseTooLarge => {
            OidcError::Request
        }
        SharedOidcError::Metadata(_)
        | SharedOidcError::InvalidDiscoveryEndpoint(_)
        | SharedOidcError::InvalidEndpoint(_)
        | SharedOidcError::IssuerMismatch
        | SharedOidcError::AuthorizationCodeUnsupported
        | SharedOidcError::PkceUnsupported => OidcError::Discovery,
        _ => OidcError::Configuration,
    }
}

fn callback_url(origin: &str) -> Result<Url, OidcError> {
    let mut callback = https_url(origin).ok_or(OidcError::Configuration)?;
    if callback.path() != "/" {
        return Err(OidcError::Configuration);
    }
    callback.set_path("/auth/callback");
    Ok(callback)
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

#[cfg(test)]
#[path = "oidc/unit.rs"]
mod tests;
