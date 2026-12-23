#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Shared, typed authentication configuration for TrogonAI browser product surfaces.
//!
//! The resource envelope intentionally uses a stable `kind` plus a typed `spec`.
//! Product gateways consume this contract and keep their own sessions and route
//! authorization separate from provider credential custody.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use url::Url;

mod constants;
pub mod features;
pub mod proxy;

pub use constants::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardAuthentication {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub kind: String,
    pub metadata: Metadata,
    pub spec: DashboardAuthenticationSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metadata {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardAuthenticationSpec {
    #[serde(rename = "publicOrigin")]
    pub public_origin: String,
    pub session: SessionConfiguration,
    pub methods: Vec<AuthenticationMethod>,
}

/// The browser-safe projection of [`DashboardAuthentication`]. Secret references and other
/// credential-bearing fields are deliberately absent from this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicDashboardAuthentication {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub kind: String,
    pub metadata: Metadata,
    pub spec: PublicDashboardAuthenticationSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicDashboardAuthenticationSpec {
    #[serde(rename = "publicOrigin")]
    pub public_origin: String,
    pub session: SessionConfiguration,
    pub methods: Vec<PublicAuthenticationMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticationMethod {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub mechanism: AuthenticationMechanism,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicAuthenticationMethod {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub mechanism: PublicAuthenticationMechanism,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "spec", rename_all = "kebab-case")]
pub enum AuthenticationMechanism {
    Oidc(OidcSpec),
    TrustedProxy(TrustedProxySpec),
    JwtOnly(OidcJwtSpec),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "spec", rename_all = "kebab-case")]
pub enum PublicAuthenticationMechanism {
    Oidc(PublicOidcSpec),
    TrustedProxy(TrustedProxySpec),
    JwtOnly(OidcJwtSpec),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcSpec {
    pub issuer: String,
    #[serde(rename = "clientId")]
    pub client_id: String,
    #[serde(default, rename = "clientSecretRef", skip_serializing_if = "Option::is_none")]
    pub client_secret_ref: Option<SecretRef>,
    #[serde(default = "default_callback_path", rename = "callbackPath")]
    pub callback_path: String,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicOidcSpec {
    pub issuer: String,
    #[serde(rename = "clientId")]
    pub client_id: String,
    #[serde(rename = "callbackPath")]
    pub callback_path: String,
    pub scopes: Vec<String>,
    #[serde(rename = "scopeSource")]
    pub scope_source: OidcScopeSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OidcScopeSource {
    /// The minimum scopes known before issuer discovery completes.
    Required,
    /// The scopes sent in authorization requests.
    Effective,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedProxySpec {
    pub token: ProxyToken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyToken {
    #[serde(flatten)]
    pub proof: ProxyProof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "spec", rename_all = "kebab-case")]
pub enum ProxyProof {
    OidcJwt(OidcJwtSpec),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcJwtSpec {
    pub issuer: String,
    pub audience: String,
    #[serde(default = "default_token_source", rename = "tokenSource")]
    pub token_source: TokenSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TokenSource {
    AuthorizationHeader,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRef {
    #[serde(default = "default_secret_kind")]
    pub kind: String,
    pub name: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfiguration {
    #[serde(flatten)]
    pub mode: SessionMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "spec", rename_all = "kebab-case")]
pub enum SessionMode {
    Gateway(GatewaySessionSpec),
    External(ExternalSessionSpec),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySessionSpec {
    #[serde(rename = "maxAgeSeconds")]
    pub max_age_seconds: u64,
    #[serde(rename = "idleTimeoutSeconds")]
    pub idle_timeout_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ExternalSessionSpec {}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("apiVersion must be {API_VERSION}")]
    ApiVersion,
    #[error("kind must be {RESOURCE_KIND}")]
    ResourceKind,
    #[error("metadata.name must not be blank")]
    ResourceName,
    #[error(
        "publicOrigin must be an HTTPS origin or an HTTP loopback origin without a path, credentials, query, or fragment"
    )]
    PublicOrigin,
    #[error("at least one authentication method is required")]
    MethodsRequired,
    #[error("authentication method id must not be blank")]
    MethodId,
    #[error("authentication method label must not be blank when present")]
    MethodLabel,
    #[error("authentication method ids must be unique")]
    DuplicateMethodId,
    #[error("OIDC methods require a gateway-owned session")]
    OidcRequiresGatewaySession,
    #[error("trusted-proxy methods require an externally-owned session")]
    TrustedProxyRequiresExternalSession,
    #[error("only one trusted-proxy method is supported")]
    MultipleTrustedProxies,
    #[error("issuer must be an HTTPS URL without credentials, query, or fragment")]
    Issuer,
    #[error("clientId must not be blank or contain control characters")]
    ClientId,
    #[error("clientSecretRef.kind, name, and key must not be blank")]
    SecretRef,
    #[error("callbackPath must be an absolute path without query, fragment, or traversal")]
    CallbackPath,
    #[error("scopes must include openid and must not contain blanks or duplicates")]
    Scopes,
    #[error("gateway session age must be between {MIN_SESSION_AGE_SECONDS} and {MAX_SESSION_AGE_SECONDS} seconds")]
    SessionAge,
    #[error("gateway idle timeout must be non-zero and no greater than max age")]
    IdleTimeout,
    #[error("trusted-proxy audience must not be blank or contain whitespace")]
    Audience,
    #[error("proxy token source must be authorization-header")]
    TokenSource,
}

impl DashboardAuthentication {
    /// Builds and validates a gateway-owned direct OIDC resource from adapter configuration.
    ///
    /// The caller supplies only structural configuration. Network discovery, code exchange,
    /// token verification, and session storage remain owned by the product gateway.
    pub fn direct_oidc(
        name: impl Into<String>,
        method_id: impl Into<String>,
        oidc: OidcSpec,
        public_origin: impl Into<String>,
        session: GatewaySessionSpec,
    ) -> Result<Self, ValidationError> {
        let resource = Self {
            api_version: API_VERSION.to_owned(),
            kind: RESOURCE_KIND.to_owned(),
            metadata: Metadata { name: name.into() },
            spec: DashboardAuthenticationSpec {
                public_origin: public_origin.into(),
                session: SessionConfiguration {
                    mode: SessionMode::Gateway(session),
                },
                methods: vec![AuthenticationMethod {
                    id: method_id.into(),
                    label: None,
                    mechanism: AuthenticationMechanism::Oidc(oidc),
                }],
            },
        };
        resource.validate()?;
        Ok(resource)
    }

    /// Builds and validates an externally managed trusted-proxy resource.
    pub fn trusted_proxy(
        name: impl Into<String>,
        method_id: impl Into<String>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
        public_origin: impl Into<String>,
    ) -> Result<Self, ValidationError> {
        let resource = Self {
            api_version: API_VERSION.to_owned(),
            kind: RESOURCE_KIND.to_owned(),
            metadata: Metadata { name: name.into() },
            spec: DashboardAuthenticationSpec {
                public_origin: public_origin.into(),
                session: SessionConfiguration {
                    mode: SessionMode::External(ExternalSessionSpec {}),
                },
                methods: vec![AuthenticationMethod {
                    id: method_id.into(),
                    label: None,
                    mechanism: AuthenticationMechanism::TrustedProxy(TrustedProxySpec {
                        token: ProxyToken {
                            proof: ProxyProof::OidcJwt(OidcJwtSpec {
                                issuer: issuer.into(),
                                audience: audience.into(),
                                token_source: TokenSource::AuthorizationHeader,
                            }),
                        },
                    }),
                }],
            },
        };
        resource.validate()?;
        Ok(resource)
    }

    /// Builds and validates a bearer-only resource. The service verifies the
    /// configured JWT on each request and does not create a browser session.
    pub fn jwt_only(
        name: impl Into<String>,
        method_id: impl Into<String>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
        public_origin: impl Into<String>,
    ) -> Result<Self, ValidationError> {
        let resource = Self {
            api_version: API_VERSION.to_owned(),
            kind: RESOURCE_KIND.to_owned(),
            metadata: Metadata { name: name.into() },
            spec: DashboardAuthenticationSpec {
                public_origin: public_origin.into(),
                session: SessionConfiguration {
                    mode: SessionMode::External(ExternalSessionSpec {}),
                },
                methods: vec![AuthenticationMethod {
                    id: method_id.into(),
                    label: None,
                    mechanism: AuthenticationMechanism::JwtOnly(OidcJwtSpec {
                        issuer: issuer.into(),
                        audience: audience.into(),
                        token_source: TokenSource::AuthorizationHeader,
                    }),
                }],
            },
        };
        resource.validate()?;
        Ok(resource)
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.api_version != API_VERSION {
            return Err(ValidationError::ApiVersion);
        }
        if self.kind != RESOURCE_KIND {
            return Err(ValidationError::ResourceKind);
        }
        if self.metadata.name.trim().is_empty() {
            return Err(ValidationError::ResourceName);
        }
        validate_public_origin(&self.spec.public_origin)?;
        if self.spec.methods.is_empty() {
            return Err(ValidationError::MethodsRequired);
        }

        let mut ids = HashSet::with_capacity(self.spec.methods.len());
        let mut oidc_count = 0;
        let mut proxy_count = 0;
        for method in &self.spec.methods {
            if method.id.trim().is_empty() {
                return Err(ValidationError::MethodId);
            }
            if method.label.as_ref().is_some_and(|label| label.trim().is_empty()) {
                return Err(ValidationError::MethodLabel);
            }
            if !ids.insert(method.id.trim()) {
                return Err(ValidationError::DuplicateMethodId);
            }
            match &method.mechanism {
                AuthenticationMechanism::Oidc(spec) => {
                    oidc_count += 1;
                    validate_oidc(spec)?;
                }
                AuthenticationMechanism::TrustedProxy(spec) => {
                    proxy_count += 1;
                    validate_proxy(spec)?;
                }
                AuthenticationMechanism::JwtOnly(spec) => {
                    proxy_count += 1;
                    validate_jwt(spec)?;
                }
            }
        }

        if oidc_count > 0 && !matches!(self.spec.session.mode, SessionMode::Gateway(_)) {
            return Err(ValidationError::OidcRequiresGatewaySession);
        }
        if proxy_count > 0 && !matches!(self.spec.session.mode, SessionMode::External(_)) {
            return Err(ValidationError::TrustedProxyRequiresExternalSession);
        }
        if proxy_count > 1 {
            return Err(ValidationError::MultipleTrustedProxies);
        }

        if let SessionMode::Gateway(session) = &self.spec.session.mode {
            if !(MIN_SESSION_AGE_SECONDS..=MAX_SESSION_AGE_SECONDS).contains(&session.max_age_seconds) {
                return Err(ValidationError::SessionAge);
            }
            if session.idle_timeout_seconds == 0 || session.idle_timeout_seconds > session.max_age_seconds {
                return Err(ValidationError::IdleTimeout);
            }
        }
        Ok(())
    }

    /// Projects the validated resource into the metadata that a browser may inspect.
    ///
    /// Secret references are intentionally dropped before serialization. The resulting value is suitable for a
    /// pre-login same-origin discovery endpoint and does not grant access to any session or provider credential.
    pub fn public_view(&self) -> PublicDashboardAuthentication {
        PublicDashboardAuthentication {
            api_version: self.api_version.clone(),
            kind: self.kind.clone(),
            metadata: self.metadata.clone(),
            spec: PublicDashboardAuthenticationSpec {
                public_origin: self.spec.public_origin.clone(),
                session: self.spec.session.clone(),
                methods: self
                    .spec
                    .methods
                    .iter()
                    .map(|method| PublicAuthenticationMethod {
                        id: method.id.clone(),
                        label: method.label.clone(),
                        mechanism: match &method.mechanism {
                            AuthenticationMechanism::Oidc(spec) => {
                                PublicAuthenticationMechanism::Oidc(PublicOidcSpec {
                                    issuer: spec.issuer.clone(),
                                    client_id: spec.client_id.clone(),
                                    callback_path: spec.callback_path.clone(),
                                    scopes: spec.scopes.clone(),
                                    scope_source: OidcScopeSource::Effective,
                                })
                            }
                            AuthenticationMechanism::TrustedProxy(spec) => {
                                PublicAuthenticationMechanism::TrustedProxy(spec.clone())
                            }
                            AuthenticationMechanism::JwtOnly(spec) => {
                                PublicAuthenticationMechanism::JwtOnly(spec.clone())
                            }
                        },
                    })
                    .collect(),
            },
        }
    }
}

fn validate_oidc(spec: &OidcSpec) -> Result<(), ValidationError> {
    validate_issuer(&spec.issuer)?;
    if spec.client_id.trim().is_empty() || spec.client_id.chars().any(char::is_control) {
        return Err(ValidationError::ClientId);
    }
    if let Some(secret_ref) = &spec.client_secret_ref
        && (secret_ref.kind.trim().is_empty() || secret_ref.name.trim().is_empty() || secret_ref.key.trim().is_empty())
    {
        return Err(ValidationError::SecretRef);
    }
    if !valid_callback_path(&spec.callback_path) {
        return Err(ValidationError::CallbackPath);
    }
    validate_scopes(&spec.scopes)
}

fn validate_proxy(spec: &TrustedProxySpec) -> Result<(), ValidationError> {
    match &spec.token.proof {
        ProxyProof::OidcJwt(jwt) => validate_jwt(jwt)?,
    }
    Ok(())
}

fn validate_jwt(jwt: &OidcJwtSpec) -> Result<(), ValidationError> {
    validate_issuer(&jwt.issuer)?;
    if jwt.audience.trim().is_empty() || jwt.audience.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ValidationError::Audience);
    }
    if jwt.token_source != TokenSource::AuthorizationHeader {
        return Err(ValidationError::TokenSource);
    }
    Ok(())
}

fn validate_public_origin(raw: &str) -> Result<(), ValidationError> {
    let url = Url::parse(raw).map_err(|_| ValidationError::PublicOrigin)?;
    let loopback = matches!(url.host(), Some(url::Host::Domain(host)) if host == "localhost")
        || matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback)) || url.origin().ascii_serialization() != raw {
        return Err(ValidationError::PublicOrigin);
    }
    Ok(())
}

fn validate_issuer(raw: &str) -> Result<(), ValidationError> {
    let url = Url::parse(raw).map_err(|_| ValidationError::Issuer)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ValidationError::Issuer);
    }
    Ok(())
}

fn valid_callback_path(raw: &str) -> bool {
    raw.starts_with('/')
        && !raw.starts_with("//")
        && !raw.contains('?')
        && !raw.contains('#')
        && !raw.split('/').any(|segment| {
            matches!(
                segment.to_ascii_lowercase().as_str(),
                "." | ".." | "%2e" | ".%2e" | "%2e." | "%2e%2e"
            )
        })
        && !raw.chars().any(|c| c.is_control() || c == '\\')
}

fn validate_scopes(scopes: &[String]) -> Result<(), ValidationError> {
    let mut seen = HashSet::with_capacity(scopes.len());
    if !scopes.iter().any(|scope| scope == "openid")
        || scopes
            .iter()
            .any(|scope| scope.trim().is_empty() || scope.chars().any(char::is_whitespace))
        || scopes.iter().any(|scope| !seen.insert(scope))
    {
        return Err(ValidationError::Scopes);
    }
    Ok(())
}

fn default_callback_path() -> String {
    DEFAULT_CALLBACK_PATH.to_owned()
}

fn default_scopes() -> Vec<String> {
    vec!["openid".to_owned(), "profile".to_owned(), "email".to_owned()]
}

fn default_secret_kind() -> String {
    "Secret".to_owned()
}

fn default_token_source() -> TokenSource {
    TokenSource::AuthorizationHeader
}

#[cfg(test)]
mod tests;
