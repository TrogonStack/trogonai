use std::{env::VarError, fmt, path::PathBuf, time::Duration};

use trogon_std::env::{ReadEnv, non_blank_var};

use super::constants::{
    BROWSER_TOKEN_ENTRY, CALLBACK_PATH, CLIENT_ID, CLIENT_SECRET_BASIC, CLIENT_SECRET_FILE, CLIENT_SECRET_POST,
    DEFAULT_SESSION_LIFETIME, LOCAL_DEVELOPMENT, MAX_SESSION_LIFETIME, MIN_SESSION_LIFETIME, PUBLIC_URL,
    SESSION_LIFETIME_SECS, TAILSCALE_SOCKET, TOKEN_AUTH_METHOD,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SignInConfigError {
    #[error(
        "Tailscale sign-in requires an absolute {TAILSCALE_SOCKET} path on Unix, a private HTTPS {PUBLIC_URL}, and no other browser sign-in method"
    )]
    Tailscale,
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
    fn from_env(env: &impl ReadEnv) -> Result<Self, SignInConfigError> {
        non_blank_var(env, SESSION_LIFETIME_SECS)
            .map(|raw| Self::parse(&raw))
            .transpose()
            .map(Option::unwrap_or_default)
    }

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
        let session_lifetime = SessionLifetime::from_env(env)?;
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
    #[cfg(unix)]
    Tailscale {
        public_url: PublicUrl,
        socket: PathBuf,
        session_lifetime: SessionLifetime,
    },
    /// OIDC sign-in; the browser holds only the HttpOnly session cookie.
    SignIn(SignInConfig),
    /// No sign-in. Pages offer the pasted-token field only when token entry is on.
    WithoutSignIn(TokenEntry),
}

impl BrowserAccess {
    /// Sign-in wins over token entry. A gateway with OIDC configured never offers the token field, so turning sign-in
    /// on cannot leave a second browser credential path open behind it. The token entry value is still checked
    /// either way, so a bad one stops startup.
    pub fn from_env(env: &impl ReadEnv) -> Result<Self, SignInConfigError> {
        let token_entry = TokenEntry::from_env(env)?;
        match env.var(TAILSCALE_SOCKET) {
            Err(VarError::NotPresent) => {}
            #[cfg(unix)]
            Ok(socket)
                if std::path::Path::new(&socket).is_absolute()
                    && token_entry == TokenEntry::Off
                    && [CLIENT_ID, CLIENT_SECRET_FILE, TOKEN_AUTH_METHOD]
                        .iter()
                        .all(|name| non_blank_var(env, name).is_none()) =>
            {
                let public_url = PublicUrl::parse(&env.var(PUBLIC_URL).map_err(|_| SignInConfigError::Tailscale)?)?;
                if !public_url.origin().starts_with("https://") || !public_url.origin().ends_with(".ts.net") {
                    return Err(SignInConfigError::Tailscale);
                }
                return Ok(Self::Tailscale {
                    public_url,
                    socket: socket.into(),
                    session_lifetime: SessionLifetime::from_env(env)?,
                });
            }
            _ => return Err(SignInConfigError::Tailscale),
        }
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
            None => Self::WithoutSignIn(token_entry),
        })
    }
}
