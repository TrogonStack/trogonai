//! Authenticate the signed bearer supplied by an OIDC ingress. The ingress owns login,
//! refresh and logout. A verified subject still needs the product's usual authorization.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_auth_callout::{
    AudienceAccount, VerifiedCredential,
    credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcRoots, OidcVerifier},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use http::{HeaderMap, header::AUTHORIZATION};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{AuthenticationMechanism, DashboardAuthentication, OidcJwtSpec, ProxyProof};

#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("invalid trusted-proxy configuration")]
    Configuration,
    #[error("trusted-proxy issuer discovery failed")]
    Discovery,
    #[error("a valid dashboard bearer token is required")]
    Unauthorized,
}

#[derive(Clone)]
pub struct TrustedProxy {
    tenant: AudienceAccount,
    issuer: OidcIssuerUrl,
    audience: String,
    verifier: Arc<dyn OidcVerifier>,
}

/// The only browser-visible projection of an external identity.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSession {
    pub external: bool,
    pub issuer: String,
    pub subject: String,
    pub display_name: Option<String>,
    pub expires_at_ms: u64,
    pub session_tag: String,
}

#[derive(Clone)]
pub struct ProxyIdentity {
    credential: VerifiedCredential,
    session: ExternalSession,
    binding: [u8; 32],
}

impl ProxyIdentity {
    pub fn credential(&self) -> &VerifiedCredential {
        &self.credential
    }

    pub fn session(&self) -> &ExternalSession {
        &self.session
    }

    /// A page acting on a displayed identity must still be on that login.
    /// Clients without a displayed session may omit the tag.
    pub fn matches_session(&self, headers: &HeaderMap, name: &'static str) -> bool {
        let mut tags = headers.get_all(name).iter();
        tags.next()
            .is_none_or(|tag| tag.as_bytes() == self.session.session_tag.as_bytes() && tags.next().is_none())
    }

    /// Private binding for a pending provider consent. Never send it to the browser.
    pub fn binding(&self) -> [u8; 32] {
        self.binding
    }

    pub fn is_live(&self) -> bool {
        UNIX_EPOCH
            .elapsed()
            .is_ok_and(|now| now.as_millis() < u128::from(self.session.expires_at_ms))
    }
}

fn settings(config: &DashboardAuthentication) -> Result<&OidcJwtSpec, ProxyError> {
    config.validate().map_err(|_| ProxyError::Configuration)?;
    let [method] = config.spec.methods.as_slice() else {
        return Err(ProxyError::Configuration);
    };
    match &method.mechanism {
        AuthenticationMechanism::TrustedProxy(proxy) => {
            let ProxyProof::OidcJwt(jwt) = &proxy.token.proof;
            Ok(jwt)
        }
        AuthenticationMechanism::JwtOnly(jwt) => Ok(jwt),
        AuthenticationMechanism::Oidc(_) => Err(ProxyError::Configuration),
    }
}

impl TrustedProxy {
    pub async fn discover(config: &DashboardAuthentication, tenant: &str) -> Result<Self, ProxyError> {
        Self::discover_trusting(config, tenant, &OidcRoots::default()).await
    }

    /// Trust additional issuer roots for HTTPS discovery and subsequent JWKS
    /// refreshes. Issuer, audience and same-origin checks remain mandatory.
    pub async fn discover_trusting(
        config: &DashboardAuthentication,
        tenant: &str,
        roots: &OidcRoots,
    ) -> Result<Self, ProxyError> {
        let jwt = settings(config)?;
        let issuer = OidcIssuerUrl::parse(&jwt.issuer).map_err(|_| ProxyError::Configuration)?;
        let verifier = JwksOidcVerifier::discover_trusting(issuer, vec![jwt.audience.clone()], roots)
            .await
            .map_err(|_| ProxyError::Discovery)?;
        Self::with_verifier(config, tenant, Arc::new(verifier))
    }

    /// Reuse an existing API verifier pinned to the same issuer and audience.
    pub fn with_verifier(
        config: &DashboardAuthentication,
        tenant: &str,
        verifier: Arc<dyn OidcVerifier>,
    ) -> Result<Self, ProxyError> {
        let jwt = settings(config)?;
        Ok(Self {
            tenant: AudienceAccount::try_new(tenant).map_err(|_| ProxyError::Configuration)?,
            issuer: OidcIssuerUrl::parse(&jwt.issuer).map_err(|_| ProxyError::Configuration)?,
            audience: jwt.audience.clone(),
            verifier,
        })
    }

    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<ProxyIdentity, ProxyError> {
        let token = bearer(headers).ok_or(ProxyError::Unauthorized)?;
        let credential = self
            .verifier
            .verify(&token, &self.tenant)
            .await
            .map_err(|_| ProxyError::Unauthorized)?;
        self.identity(token.as_str(), credential)
            .ok_or(ProxyError::Unauthorized)
    }

    fn identity(&self, token: &str, credential: VerifiedCredential) -> Option<ProxyIdentity> {
        // The general verifier accepts credentials with optional issuer/audience claims.
        // Require both on the exact signed payload before exposing a dashboard identity.
        let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
        let claims: Claims = serde_json::from_slice(&payload).ok()?;
        let verified = credential.claims();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        if claims.iss != self.issuer.as_str()
            || !claims.aud.contains(&self.audience)
            || claims.sub.trim().is_empty()
            || claims.sub != verified.sub.as_str()
            || verified.aud != self.tenant
            || claims.exp <= now
            || claims.iat.is_some_and(|iat| iat > now)
            || i64::try_from(claims.exp).ok()? != credential.expires_at().unix_seconds()
        {
            return None;
        }
        // A signed sid survives a refresh. Without one, bind to this token alone so
        // two independent logins of the same user never share a pending consent.
        let (source, session_id) = match claims.sid.as_deref() {
            Some(sid) if sid.trim().is_empty() => return None,
            Some(sid) => ("sid", sid),
            None => ("token", token),
        };
        let mut digest = Sha256::new();
        for field in [
            "trogonai.dashboard.external-session.v1",
            self.tenant.as_str(),
            &claims.iss,
            &self.audience,
            &claims.sub,
            source,
            session_id,
        ] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        let binding: [u8; 32] = digest.finalize().into();
        let session = ExternalSession {
            external: true,
            issuer: claims.iss,
            subject: claims.sub,
            display_name: claims.preferred_username.or(claims.name),
            expires_at_ms: claims.exp.checked_mul(1000)?,
            session_tag: URL_SAFE_NO_PAD.encode(Sha256::digest(binding)),
        };
        Some(ProxyIdentity {
            credential,
            session,
            binding,
        })
    }
}

fn bearer(headers: &HeaderMap) -> Option<BearerToken> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    if values.next().is_some() || !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    let mut parts = token.split('.');
    for _ in 0..3 {
        let part = parts.next()?;
        if part.is_empty()
            || !part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return None;
        }
    }
    parts.next().is_none().then(|| BearerToken::new(token.to_owned()))
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    sub: String,
    exp: u64,
    iat: Option<u64>,
    sid: Option<String>,
    preferred_username: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    Single(String),
    Many(Vec<String>),
}

impl Audience {
    fn contains(&self, expected: &str) -> bool {
        match self {
            Self::Single(aud) => aud == expected,
            Self::Many(values) => values.iter().any(|aud| aud == expected),
        }
    }
}

#[cfg(test)]
mod tests;
