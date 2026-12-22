use std::{env::VarError, fmt, path::PathBuf, time::Duration};

use trogon_dashboard_auth::features::{DashboardFeature, DashboardFeatures};
use trogon_dashboard_auth::{DashboardAuthentication, GatewaySessionSpec, OidcSpec, SecretRef};
use trogon_std::env::{ReadEnv, non_blank_var};

use super::constants::{
    AUDIENCE, AUTH_MODE, BROWSER_TOKEN_ENTRY, CALLBACK_PATH, CLIENT_ID, CLIENT_SECRET_BASIC, CLIENT_SECRET_FILE,
    CLIENT_SECRET_POST, DEFAULT_SESSION_LIFETIME, ISSUER, LOCAL_DEVELOPMENT, MAX_SESSION_LIFETIME,
    MIN_SESSION_LIFETIME, OIDC, PUBLIC_URL, SESSION_LIFETIME_SECS, TOKEN_AUTH_METHOD, TRUSTED_PROXY,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignInConfigError {
    #[error("{AUTH_MODE} must be {OIDC}, {TRUSTED_PROXY} or unset")]
    AuthMode,
    #[error("{AUTH_MODE}={TRUSTED_PROXY} cannot be combined with {0}")]
    MixedProxy(&'static str),
    #[error("{AUTH_MODE}={TRUSTED_PROXY} requires {0}")]
    MissingProxy(String),
    #[error("browser sign-in needs {PUBLIC_URL}, {CLIENT_ID} and {CLIENT_SECRET_FILE} together; missing {0}")]
    Partial(String),
    #[error("{PUBLIC_URL} must be an https origin (http only for loopback) without path, query or credentials")]
    PublicUrl,
    #[error("{CLIENT_ID} must not contain whitespace or control characters")]
    ClientId,
    #[error("the file named by {CLIENT_SECRET_FILE} must hold a non-empty client secret")]
    ClientSecret,
    #[error(
        "{SESSION_LIFETIME_SECS} must be a whole number of seconds between {} and {}",
        MIN_SESSION_LIFETIME.as_secs(),
        MAX_SESSION_LIFETIME.as_secs()
    )]
    SessionLifetime,
    #[error("{TOKEN_AUTH_METHOD} must be {CLIENT_SECRET_BASIC} or {CLIENT_SECRET_POST}")]
    TokenAuthMethod,
    #[error("{BROWSER_TOKEN_ENTRY} must be {LOCAL_DEVELOPMENT} or unset")]
    TokenEntry,
    #[error("invalid shared dashboard authentication: {0}")]
    Contract(#[from] trogon_dashboard_auth::ValidationError),
}

/// How Board presents its client credentials at the token endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientAuthentication {
    Basic,
    Post,
}

impl ClientAuthentication {
    pub fn parse(raw: &str) -> Result<Self, SignInConfigError> {
        match raw.trim() {
            CLIENT_SECRET_BASIC => Ok(Self::Basic),
            CLIENT_SECRET_POST => Ok(Self::Post),
            _ => Err(SignInConfigError::TokenAuthMethod),
        }
    }

    /// The name RFC 8414 gives this method in `token_endpoint_auth_methods_supported`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Basic => CLIENT_SECRET_BASIC,
            Self::Post => CLIENT_SECRET_POST,
        }
    }
}

/// The origin browsers use to reach Board. Cookies, redirects and the `Origin` check all derive from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicUrl {
    base: url::Url,
    origin: String,
}

impl PublicUrl {
    pub fn parse(raw: &str) -> Result<Self, SignInConfigError> {
        let base = url::Url::parse(raw.trim()).map_err(|_| SignInConfigError::PublicUrl)?;
        let loopback = match base.host() {
            Some(url::Host::Domain(host)) => host == "localhost",
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => return Err(SignInConfigError::PublicUrl),
        };
        let secure = base.scheme() == "https" || (base.scheme() == "http" && loopback);
        if !secure
            || !base.username().is_empty()
            || base.password().is_some()
            || base.path() != "/"
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(SignInConfigError::PublicUrl);
        }
        let origin = base.origin().ascii_serialization();
        Ok(Self { base, origin })
    }

    /// The serialized origin, as browsers send it in the `Origin` header.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The redirect URI to register with the IdP.
    pub fn redirect_uri(&self) -> url::Url {
        let mut uri = self.base.clone();
        uri.set_path(CALLBACK_PATH);
        uri
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientId(String);

impl ClientId {
    pub fn parse(raw: &str) -> Result<Self, SignInConfigError> {
        let raw = raw.trim();
        if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(SignInConfigError::ClientId);
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The confidential client secret. It never appears in `Debug` output.
#[derive(Clone)]
pub struct ClientSecret(String);

impl fmt::Debug for ClientSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClientSecret(<redacted>)")
    }
}

impl ClientSecret {
    /// Parses a mounted secret file's contents, dropping the trailing newline secret tooling often adds.
    pub fn parse(contents: &str) -> Result<Self, SignInConfigError> {
        let secret = contents.trim_end_matches(['\r', '\n']);
        if secret.is_empty() || secret.chars().any(char::is_control) {
            return Err(SignInConfigError::ClientSecret);
        }
        Ok(Self(secret.to_owned()))
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

/// The absolute lifetime of a browser session; it does not slide with activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLifetime(Duration);

impl Default for SessionLifetime {
    fn default() -> Self {
        Self(DEFAULT_SESSION_LIFETIME)
    }
}

impl SessionLifetime {
    pub fn parse(raw: &str) -> Result<Self, SignInConfigError> {
        let seconds: u64 = raw.trim().parse().map_err(|_| SignInConfigError::SessionLifetime)?;
        let lifetime = Duration::from_secs(seconds);
        if !(MIN_SESSION_LIFETIME..=MAX_SESSION_LIFETIME).contains(&lifetime) {
            return Err(SignInConfigError::SessionLifetime);
        }
        Ok(Self(lifetime))
    }

    pub fn as_duration(self) -> Duration {
        self.0
    }
}

/// Browser sign-in settings read from the environment. The client secret is read later from its file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInConfig {
    pub public_url: PublicUrl,
    pub client_id: ClientId,
    pub client_secret_file: PathBuf,
    pub session_lifetime: SessionLifetime,
    /// The method the client is registered for; `None` lets discovery choose.
    pub token_auth_method: Option<ClientAuthentication>,
}

impl SignInConfig {
    /// `None` when browser sign-in is off; an error when only part of it is configured.
    pub fn from_env(env: &impl ReadEnv) -> Result<Option<Self>, SignInConfigError> {
        let public_url = non_blank_var(env, PUBLIC_URL);
        let client_id = non_blank_var(env, CLIENT_ID);
        let secret_file = non_blank_var(env, CLIENT_SECRET_FILE);
        let (public_url, client_id, secret_file) = match (public_url, client_id, secret_file) {
            (None, None, None) => return Ok(None),
            (Some(public_url), Some(client_id), Some(secret_file)) => (public_url, client_id, secret_file),
            (public_url, client_id, secret_file) => {
                let missing = [
                    (public_url.is_none(), PUBLIC_URL),
                    (client_id.is_none(), CLIENT_ID),
                    (secret_file.is_none(), CLIENT_SECRET_FILE),
                ]
                .into_iter()
                .filter_map(|(missing, name)| missing.then_some(name))
                .collect::<Vec<_>>()
                .join(", ");
                return Err(SignInConfigError::Partial(missing));
            }
        };
        let session_lifetime = non_blank_var(env, SESSION_LIFETIME_SECS)
            .map(|raw| SessionLifetime::parse(&raw))
            .transpose()?
            .unwrap_or_default();
        let token_auth_method = non_blank_var(env, TOKEN_AUTH_METHOD)
            .map(|raw| ClientAuthentication::parse(&raw))
            .transpose()?;
        Ok(Some(Self {
            public_url: PublicUrl::parse(&public_url)?,
            client_id: ClientId::parse(&client_id)?,
            client_secret_file: PathBuf::from(secret_file),
            session_lifetime,
            token_auth_method,
        }))
    }

    /// Projects Board's environment settings into the shared product-surface authentication contract.
    ///
    /// The sign-in implementation keeps reading the mounted secret and owning discovery, token verification, and
    /// sessions. This projection validates the structural contract shared by Board and the Console gateway.
    pub fn dashboard_authentication(&self, issuer: &str) -> Result<DashboardAuthentication, SignInConfigError> {
        let lifetime = self.session_lifetime.as_duration().as_secs();
        Ok(DashboardAuthentication::direct_oidc(
            "board",
            "oidc",
            OidcSpec {
                issuer: issuer.to_owned(),
                client_id: self.client_id.as_str().to_owned(),
                client_secret_ref: Some(SecretRef {
                    kind: "File".to_owned(),
                    name: self.client_secret_file.display().to_string(),
                    key: "value".to_owned(),
                }),
                callback_path: CALLBACK_PATH.to_owned(),
                scopes: vec!["openid".to_owned()],
            },
            self.public_url.origin(),
            GatewaySessionSpec {
                max_age_seconds: lifetime,
                idle_timeout_seconds: lifetime,
            },
        )?)
    }
}

/// Whether pages may offer a field for pasting a bearer token. ADR 0018 keeps credentials out of the browser, so this
/// stays off unless a local development gateway asks for it by its exact name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TokenEntry {
    #[default]
    Off,
    LocalDevelopment,
}

impl TokenEntry {
    /// Unset or empty is off. Any value other than the exact one is refused, so a typo cannot quietly change what a
    /// page offers.
    pub fn from_env(env: &impl ReadEnv) -> Result<Self, SignInConfigError> {
        match env.var(BROWSER_TOKEN_ENTRY) {
            Err(VarError::NotPresent) => Ok(Self::Off),
            Ok(value) if value.is_empty() => Ok(Self::Off),
            Ok(value) if value == LOCAL_DEVELOPMENT => Ok(Self::LocalDevelopment),
            Ok(_) | Err(VarError::NotUnicode(_)) => Err(SignInConfigError::TokenEntry),
        }
    }
}

/// How a browser gets a credential for Board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserAccess {
    /// OIDC sign-in; the browser holds only the HttpOnly session cookie.
    SignIn(SignInConfig),
    /// The ingress owns the browser session. Board verifies its bearer on every authenticated request.
    TrustedProxy(DashboardAuthentication),
    /// No sign-in. Pages offer the pasted-token field only when token entry is on.
    WithoutSignIn(TokenEntry),
}

impl BrowserAccess {
    /// A disabled dashboard must not start an OIDC client or accept old Board cookies. Trusted proxy mode also
    /// governs how the service authenticates HTTP requests, so it must survive disabling the dashboard.
    pub fn deployment(env: &impl ReadEnv, features: &DashboardFeatures) -> Result<Self, SignInConfigError> {
        Ok(match Self::from_env(env)? {
            Self::SignIn(_) | Self::WithoutSignIn(_) if !features.enabled(DashboardFeature::Board) => {
                Self::WithoutSignIn(TokenEntry::Off)
            }
            access => access,
        })
    }

    /// Sign-in wins over token entry. A gateway with OIDC configured never offers the token field, so turning sign-in
    /// on cannot leave a second browser credential path open behind it. The token entry value is still checked
    /// either way, so a bad one stops startup.
    pub fn from_env(env: &impl ReadEnv) -> Result<Self, SignInConfigError> {
        let direct = match env.var(AUTH_MODE) {
            Err(VarError::NotPresent) => false,
            Ok(mode) if mode == OIDC => true,
            Ok(mode) if mode == TRUSTED_PROXY => return Self::trusted_proxy(env),
            _ => return Err(SignInConfigError::AuthMode),
        };
        let token_entry = TokenEntry::from_env(env)?;
        Ok(match SignInConfig::from_env(env)? {
            Some(config) => {
                if token_entry == TokenEntry::LocalDevelopment {
                    tracing::warn!(
                        setting = BROWSER_TOKEN_ENTRY,
                        "local development token entry is ignored because browser sign-in is configured"
                    );
                }
                Self::SignIn(config)
            }
            None if direct => {
                return Err(SignInConfigError::Partial(format!(
                    "{PUBLIC_URL}, {CLIENT_ID}, {CLIENT_SECRET_FILE}"
                )));
            }
            None => Self::WithoutSignIn(token_entry),
        })
    }

    fn trusted_proxy(env: &impl ReadEnv) -> Result<Self, SignInConfigError> {
        for setting in [
            CLIENT_ID,
            CLIENT_SECRET_FILE,
            SESSION_LIFETIME_SECS,
            TOKEN_AUTH_METHOD,
            BROWSER_TOKEN_ENTRY,
        ] {
            match env.var(setting) {
                Err(VarError::NotPresent) => (),
                Ok(value) if value.is_empty() => (),
                _ => return Err(SignInConfigError::MixedProxy(setting)),
            }
        }
        let required = |setting: &str| {
            env.var(setting)
                .map_err(|_| SignInConfigError::MissingProxy(setting.to_owned()))
        };
        Ok(Self::TrustedProxy(DashboardAuthentication::trusted_proxy(
            "board",
            TRUSTED_PROXY,
            required(ISSUER)?,
            required(AUDIENCE)?,
            required(PUBLIC_URL)?,
        )?))
    }
}
