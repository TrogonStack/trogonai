#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Shared, typed authentication configuration for TrogonAI browser product surfaces.
//!
//! The resource envelope intentionally uses a stable `kind` plus a typed `spec`.
//! Product gateways consume this contract and keep their own sessions and route
//! authorization separate from provider credential custody.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use url::Url;

pub const API_VERSION: &str = "trogonai.dev/v1alpha1";
pub const RESOURCE_KIND: &str = "DashboardAuthentication";
/// Canonical public discovery path for the shared product-surface authentication contract.
pub const WELL_KNOWN_AUTHENTICATION_PATH: &str = "/.well-known/trogonai-authentication";
/// Compatibility path retained while clients migrate to the well-known discovery resource.
pub const AUTHENTICATION_CONFIG_PATH: &str = "/auth/config";
pub const DEFAULT_CALLBACK_PATH: &str = "/auth/callback";
pub const MIN_SESSION_AGE_SECONDS: u64 = 5 * 60;
pub const MAX_SESSION_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "spec", rename_all = "kebab-case")]
pub enum PublicAuthenticationMechanism {
    Oidc(PublicOidcSpec),
    TrustedProxy(TrustedProxySpec),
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
    #[error("clientId must not be blank or contain whitespace or control characters")]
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
                                })
                            }
                            AuthenticationMechanism::TrustedProxy(spec) => {
                                PublicAuthenticationMechanism::TrustedProxy(spec.clone())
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
    if spec.client_id.trim().is_empty() || spec.client_id.chars().any(|c| c.is_whitespace() || c.is_control()) {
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
        ProxyProof::OidcJwt(jwt) => {
            validate_issuer(&jwt.issuer)?;
            if jwt.audience.trim().is_empty() || jwt.audience.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(ValidationError::Audience);
            }
            if jwt.token_source != TokenSource::AuthorizationHeader {
                return Err(ValidationError::TokenSource);
            }
        }
    }
    Ok(())
}

fn validate_public_origin(raw: &str) -> Result<(), ValidationError> {
    let url = Url::parse(raw).map_err(|_| ValidationError::PublicOrigin)?;
    let loopback = matches!(url.host(), Some(url::Host::Domain(host)) if host == "localhost")
        || matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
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
        && !raw.contains('?')
        && !raw.contains('#')
        && !raw.split('/').any(|segment| segment == ".." || segment == ".")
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
mod tests {
    use super::*;

    fn oidc() -> AuthenticationMethod {
        AuthenticationMethod {
            id: "company".to_owned(),
            label: Some("Company SSO".to_owned()),
            mechanism: AuthenticationMechanism::Oidc(OidcSpec {
                issuer: "https://identity.example".to_owned(),
                client_id: "console".to_owned(),
                client_secret_ref: Some(SecretRef {
                    kind: "Secret".to_owned(),
                    name: "console-oidc".to_owned(),
                    key: "client-secret".to_owned(),
                }),
                callback_path: DEFAULT_CALLBACK_PATH.to_owned(),
                scopes: vec!["openid".to_owned(), "profile".to_owned(), "email".to_owned()],
            }),
        }
    }

    fn gateway_auth(methods: Vec<AuthenticationMethod>) -> DashboardAuthentication {
        DashboardAuthentication {
            api_version: API_VERSION.to_owned(),
            kind: RESOURCE_KIND.to_owned(),
            metadata: Metadata {
                name: "console".to_owned(),
            },
            spec: DashboardAuthenticationSpec {
                public_origin: "https://console.example".to_owned(),
                session: SessionConfiguration {
                    mode: SessionMode::Gateway(GatewaySessionSpec {
                        max_age_seconds: 28_800,
                        idle_timeout_seconds: 1_800,
                    }),
                },
                methods,
            },
        }
    }

    #[test]
    fn validates_direct_oidc_resource() {
        gateway_auth(vec![oidc()]).validate().unwrap();
    }

    #[test]
    fn constructors_support_public_and_confidential_oidc_clients() {
        DashboardAuthentication::direct_oidc(
            "console",
            "default",
            OidcSpec {
                issuer: "https://identity.example".to_owned(),
                client_id: "console".to_owned(),
                client_secret_ref: None,
                callback_path: DEFAULT_CALLBACK_PATH.to_owned(),
                scopes: vec!["openid".to_owned()],
            },
            "https://console.example",
            GatewaySessionSpec {
                max_age_seconds: 3_600,
                idle_timeout_seconds: 900,
            },
        )
        .unwrap();
        DashboardAuthentication::direct_oidc(
            "board",
            "default",
            OidcSpec {
                issuer: "https://identity.example".to_owned(),
                client_id: "board".to_owned(),
                client_secret_ref: Some(SecretRef {
                    kind: "Secret".to_owned(),
                    name: "board-oidc".to_owned(),
                    key: "client-secret".to_owned(),
                }),
                callback_path: DEFAULT_CALLBACK_PATH.to_owned(),
                scopes: vec!["openid".to_owned()],
            },
            "https://console.example",
            GatewaySessionSpec {
                max_age_seconds: 3_600,
                idle_timeout_seconds: 900,
            },
        )
        .unwrap();
    }

    #[test]
    fn serializes_kind_and_spec_envelopes() {
        let value = serde_json::to_value(gateway_auth(vec![oidc()])).unwrap();
        assert_eq!(value["kind"], RESOURCE_KIND);
        assert_eq!(value["spec"]["methods"][0]["kind"], "oidc");
        assert_eq!(value["spec"]["methods"][0]["spec"]["clientId"], "console");
        assert_eq!(value["spec"]["session"]["kind"], "gateway");
    }

    #[test]
    fn public_view_omits_secret_references() {
        let value = serde_json::to_value(gateway_auth(vec![oidc()]).public_view()).unwrap();
        assert_eq!(value["kind"], RESOURCE_KIND);
        assert_eq!(value["spec"]["methods"][0]["spec"]["clientId"], "console");
        assert!(value["spec"]["methods"][0]["spec"].get("clientSecretRef").is_none());
    }

    #[test]
    fn rejects_insecure_public_origin() {
        let mut auth = gateway_auth(vec![oidc()]);
        auth.spec.public_origin = "http://dashboard.example".to_owned();
        assert_eq!(auth.validate(), Err(ValidationError::PublicOrigin));
        auth.spec.public_origin = "http://localhost:3000".to_owned();
        auth.validate().unwrap();
    }

    #[test]
    fn rejects_unsafe_issuer_and_callback() {
        let mut auth = gateway_auth(vec![oidc()]);
        {
            let AuthenticationMechanism::Oidc(spec) = &mut auth.spec.methods[0].mechanism else {
                panic!("expected oidc")
            };
            spec.issuer = "https://user:secret@[::1]".to_owned();
        }
        assert_eq!(auth.validate(), Err(ValidationError::Issuer));
        {
            let AuthenticationMechanism::Oidc(spec) = &mut auth.spec.methods[0].mechanism else {
                panic!("expected oidc")
            };
            spec.issuer = "https://identity.example".to_owned();
            spec.callback_path = "/auth/../callback".to_owned();
        }
        assert_eq!(auth.validate(), Err(ValidationError::CallbackPath));
    }

    #[test]
    fn rejects_http_loopback_issuer() {
        let mut auth = gateway_auth(vec![oidc()]);
        let AuthenticationMechanism::Oidc(spec) = &mut auth.spec.methods[0].mechanism else {
            panic!("expected oidc")
        };
        spec.issuer = "http://127.0.0.1:8080".to_owned();
        assert_eq!(auth.validate(), Err(ValidationError::Issuer));
    }

    #[test]
    fn requires_gateway_session_for_oidc() {
        let mut auth = gateway_auth(vec![oidc()]);
        auth.spec.session.mode = SessionMode::External(ExternalSessionSpec {});
        assert_eq!(auth.validate(), Err(ValidationError::OidcRequiresGatewaySession));
    }

    #[test]
    fn accepts_trusted_proxy_with_external_session() {
        let auth = DashboardAuthentication {
            api_version: API_VERSION.to_owned(),
            kind: RESOURCE_KIND.to_owned(),
            metadata: Metadata {
                name: "board".to_owned(),
            },
            spec: DashboardAuthenticationSpec {
                public_origin: "https://board.example".to_owned(),
                session: SessionConfiguration {
                    mode: SessionMode::External(ExternalSessionSpec {}),
                },
                methods: vec![AuthenticationMethod {
                    id: "envoy".to_owned(),
                    label: None,
                    mechanism: AuthenticationMechanism::TrustedProxy(TrustedProxySpec {
                        token: ProxyToken {
                            proof: ProxyProof::OidcJwt(OidcJwtSpec {
                                issuer: "https://identity.example".to_owned(),
                                audience: "board".to_owned(),
                                token_source: TokenSource::AuthorizationHeader,
                            }),
                        },
                    }),
                }],
            },
        };
        auth.validate().unwrap();
    }

    #[test]
    fn rejects_duplicate_method_ids_and_mixed_session_owners() {
        let mut auth = gateway_auth(vec![oidc(), oidc()]);
        assert_eq!(auth.validate(), Err(ValidationError::DuplicateMethodId));
        auth.spec.methods[1].id = "proxy".to_owned();
        auth.spec.methods[1].mechanism = AuthenticationMechanism::TrustedProxy(TrustedProxySpec {
            token: ProxyToken {
                proof: ProxyProof::OidcJwt(OidcJwtSpec {
                    issuer: "https://identity.example".to_owned(),
                    audience: "console".to_owned(),
                    token_source: TokenSource::AuthorizationHeader,
                }),
            },
        });
        assert_eq!(
            auth.validate(),
            Err(ValidationError::TrustedProxyRequiresExternalSession)
        );

        auth.spec.session.mode = SessionMode::External(ExternalSessionSpec {});
        assert_eq!(auth.validate(), Err(ValidationError::OidcRequiresGatewaySession));
    }
}
