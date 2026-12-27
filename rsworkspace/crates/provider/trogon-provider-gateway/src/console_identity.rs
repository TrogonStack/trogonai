//! OIDC sign-in and opaque browser sessions shared by both Console servers.
//! The HTTP server must check the request origin before beginning or ending a session.

#[path = "console/oidc.rs"]
mod oidc;
#[path = "console/sessions.rs"]
mod sessions;

use std::{sync::Arc, time::Duration};

use a2a_auth_callout::jwt::ExternalSubject;
use axum::http::{HeaderMap, HeaderValue};
use oidc::Oidc;
pub use oidc::{OidcError, direct_oidc_config};
pub use sessions::Credential;
use sessions::Sessions;
use trogon_dashboard_auth::PublicDashboardAuthentication;
use trogon_identity_types::SubjectPrincipal;
use trogon_oidc::{DirectOidcConfig, IdTokenClaims};
use trogon_secrets_client::TenantAccount;
use url::Url;

#[derive(Clone, Debug)]
pub struct KeycloakClientRole(String);

impl std::str::FromStr for KeycloakClientRole {
    type Err = &'static str;

    fn from_str(role: &str) -> Result<Self, Self::Err> {
        if role.is_empty()
            || !role
                .bytes()
                .enumerate()
                .all(|(i, c)| c.is_ascii_alphanumeric() || c == b'_' || (i > 0 && matches!(c, b'.' | b'-')))
        {
            return Err("expected a Keycloak client role name");
        }
        Ok(Self(role.to_owned()))
    }
}

impl KeycloakClientRole {
    fn allows(&self, claims: &IdTokenClaims, client_id: &str) -> bool {
        use serde_json::Value;

        claims.azp.as_deref() == Some(client_id)
            && claims.extra.get("email_verified") == Some(&Value::Bool(true))
            && claims
                .extra
                .get("email")
                .and_then(Value::as_str)
                .is_some_and(|email| !email.trim().is_empty())
            && claims
                .extra
                .get("resource_access")
                .and_then(|access| access.get(client_id)?.get("roles")?.as_array())
                .is_some_and(|roles| roles.iter().any(|role| role.as_str() == Some(&self.0)))
    }
}

enum SignInPolicy {
    Tenant,
    Owner(ExternalSubject),
    Keycloak(KeycloakClientRole),
}

#[derive(Clone)]
pub struct ConsoleIdentity {
    oidc: Arc<Oidc>,
    sessions: Sessions,
}

impl ConsoleIdentity {
    /// Restrict sign-in to one configured issuer subject. The private root, if
    /// present, applies only to discovery, token exchange and key verification.
    pub async fn discover(
        issuer: &str,
        client_id: &str,
        origin: &str,
        tenant: &TenantAccount,
        owner_subject: &str,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcError> {
        if owner_subject.trim() != owner_subject || owner_subject.chars().any(char::is_control) {
            return Err(OidcError::Configuration);
        }
        let owner = ExternalSubject::new(owner_subject).map_err(|_| OidcError::Configuration)?;
        let config = direct_oidc_config(issuer, client_id, origin)?;
        Self::open(&config, origin, tenant, SignInPolicy::Owner(owner), ca_pem).await
    }

    /// The hosted relay authorizes each signed-in person at the requested service.
    pub async fn discover_for_tenant(
        issuer: &str,
        client_id: &str,
        origin: &str,
        tenant: &TenantAccount,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcError> {
        let config = direct_oidc_config(issuer, client_id, origin)?;
        Self::discover_with_config(&config, origin, tenant, None, ca_pem).await
    }

    /// Start a tenant's public-client sign-in with its configured Console callback.
    pub async fn discover_with_config(
        config: &DirectOidcConfig,
        origin: &str,
        tenant: &TenantAccount,
        keycloak_client_role: Option<KeycloakClientRole>,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcError> {
        let policy = keycloak_client_role.map_or(SignInPolicy::Tenant, SignInPolicy::Keycloak);
        Self::open(config, origin, tenant, policy, ca_pem).await
    }

    async fn open(
        config: &DirectOidcConfig,
        origin: &str,
        tenant: &TenantAccount,
        policy: SignInPolicy,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OidcError> {
        let oidc = Oidc::discover(config, origin, tenant, policy, ca_pem).await?;
        Ok(Self {
            oidc: Arc::new(oidc),
            sessions: Sessions::swept(),
        })
    }

    pub fn issuer(&self) -> &str {
        self.oidc.config.issuer.as_str()
    }

    pub fn authentication(&self) -> &PublicDashboardAuthentication {
        &self.oidc.authentication
    }

    pub fn begin(&self, headers: &HeaderMap) -> Option<(HeaderValue, Url)> {
        let login = self.sessions.begin(headers)?;
        let url = self
            .oidc
            .authorize_url(&login.state, &login.nonce, &login.verifier)
            .ok()?;
        Some((login.cookie, url))
    }

    pub async fn finish(&self, headers: &HeaderMap, code: &str, state: &str) -> Result<HeaderValue, OidcError> {
        let pending = self.sessions.consume(headers, state).ok_or(OidcError::Rejected)?;
        let (person, expiry, credential) = self
            .oidc
            .exchange(code, state, &pending.verifier, &pending.nonce)
            .await?;
        self.sessions
            .establish(pending, person, expiry, credential)
            .ok_or(OidcError::Rejected)
    }

    pub fn authenticate(&self, headers: &HeaderMap) -> Option<SubjectPrincipal> {
        self.sessions.authenticate(headers)
    }

    pub fn binding(&self, headers: &HeaderMap) -> Option<[u8; 32]> {
        self.sessions.binding(headers)
    }

    pub fn remaining(&self, headers: &HeaderMap) -> Option<Duration> {
        self.sessions.remaining(headers)
    }

    /// The signed-in person's verified ID token, for as long as the session is live.
    pub fn credential(&self, headers: &HeaderMap) -> Option<Credential> {
        self.sessions.credential(headers)
    }

    pub fn logout(&self, headers: &HeaderMap) -> HeaderValue {
        self.sessions.logout(headers)
    }
}
