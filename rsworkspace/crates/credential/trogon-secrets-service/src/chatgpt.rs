//! OpenAI public-client authorization. The caller binds each attempt to the
//! authenticated owner and persists only the registration outside custody.

pub mod enrollment;
mod identity;
#[cfg(test)]
mod tests;
mod token;

use std::time::Duration;
use tokio::time::Instant;

use aws_lc_rs::{constant_time, rand};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_std::SecretString;
use url::{Url, form_urlencoded};
use zeroize::Zeroizing;

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const DYNAMIC: &str = "dynamic_agent_client";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const ATTEMPT_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("invalid ChatGPT authorization settings")]
    Configuration,
    #[error("reconnection requires a saved ChatGPT registration")]
    RegistrationRequired,
    #[error("the account already has a ChatGPT registration")]
    AlreadyRegistered,
    #[error("ChatGPT authorization timed out")]
    Timeout,
    #[error("the ChatGPT workspace denied the requested permission")]
    WorkspaceScopeDenied,
    #[error("the provider refused ChatGPT authorization")]
    ProviderRejected,
    #[error("the callback refers to a different ChatGPT client")]
    ClientMismatch,
    #[error("invalid ChatGPT callback")]
    Callback,
    #[error("ChatGPT access was denied")]
    Denied,
    #[error("ChatGPT token exchange could not be confirmed")]
    Exchange,
    #[error("ChatGPT rejected the refresh grant")]
    InvalidGrant,
    #[error("ChatGPT rate limited the refresh")]
    RateLimited { retry_after: Option<Duration> },
    #[error("could not connect to the ChatGPT refresh endpoint")]
    Unreachable,
    #[error("ChatGPT identity could not be verified")]
    Identity,
    #[error("ChatGPT account differs from the registered account")]
    AccountMismatch,
    #[error("ChatGPT direct access permission is missing")]
    Permission,
}

impl Error {
    pub fn outcome(&self) -> &'static str {
        match self {
            Self::Configuration => "configuration",
            Self::RegistrationRequired => "registration_required",
            Self::AlreadyRegistered => "already_registered",
            Self::Timeout => "timeout",
            Self::WorkspaceScopeDenied => "workspace_scope_denied",
            Self::ProviderRejected => "provider_rejected",
            Self::ClientMismatch => "client_mismatch",
            Self::Callback => "invalid_callback",
            Self::Denied => "access_denied",
            Self::Exchange => "exchange_failed",
            Self::InvalidGrant => "invalid_grant",
            Self::RateLimited { .. } => "rate_limited",
            Self::Unreachable => "unreachable",
            Self::Identity => "identity_unverified",
            Self::AccountMismatch => "account_mismatch",
            Self::Permission => "permission_missing",
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Registration {
    pub client_id: String,
    pub subject_hash: String,
}

impl Registration {
    fn validate(&self) -> Result<(), Error> {
        if valid_client(&self.client_id)
            && URL_SAFE_NO_PAD
                .decode(&self.subject_hash)
                .is_ok_and(|hash| hash.len() == 32)
        {
            Ok(())
        } else {
            Err(Error::Configuration)
        }
    }
}

pub struct Grant {
    pub registration: Registration,
    pub access: SecretString,
    pub refresh: SecretString,
    pub expires_at: i64,
    pub earliest_refresh_at: Option<u64>,
    pub scopes: Vec<String>,
}

#[derive(Clone)]
pub struct ChatGpt {
    issuer: String,
    http: Client,
}

pub struct Authorization {
    client: ChatGpt,
    existing: Option<Registration>,
    redirect: String,
    state: String,
    nonce: String,
    verifier: Zeroizing<String>,
    location: Url,
    started: Instant,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

fn random() -> Result<String, Error> {
    let mut bytes = Zeroizing::new([0; 32]);
    rand::fill(bytes.as_mut()).map_err(|_| Error::Configuration)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes.as_slice()))
}

fn valid_client(value: &str) -> bool {
    value != DYNAMIC
        && (1..=256).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
}

fn valid_redirect(redirect: &str) -> bool {
    let Some(port) = Url::parse(redirect).ok().and_then(|url| url.port()) else {
        return false;
    };
    port != 0 && redirect == format!("http://127.0.0.1:{port}/auth/callback")
}

impl ChatGpt {
    pub fn production() -> Result<Self, Error> {
        Self::new(ISSUER.to_owned())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn loopback(port: u16) -> Result<Self, Error> {
        if port == 0 {
            return Err(Error::Configuration);
        }
        Self::new(format!("http://127.0.0.1:{port}"))
    }

    fn new(issuer: String) -> Result<Self, Error> {
        let http = Client::builder()
            .https_only(issuer == ISSUER)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .build()
            .map_err(|_| Error::Configuration)?;
        Ok(Self { issuer, http })
    }

    pub fn token_endpoint(&self) -> String {
        format!("{}/api/accounts/oauth/token", self.issuer)
    }

    pub fn authorize(
        &self,
        host_id: &str,
        display_name: &str,
        redirect: &str,
        existing: Option<Registration>,
    ) -> Result<Authorization, Error> {
        let host = uuid::Uuid::parse_str(host_id).map_err(|_| Error::Configuration)?;
        if host.is_nil()
            || host_id != host.urn().to_string()
            || display_name.is_empty()
            || display_name.trim() != display_name
            || display_name.encode_utf16().count() > 80
            || display_name
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            || !valid_redirect(redirect)
        {
            return Err(Error::Configuration);
        }
        if let Some(registration) = &existing {
            registration.validate()?;
        }
        let state = random()?;
        let nonce = random()?;
        let verifier = Zeroizing::new(random()?);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut location =
            Url::parse(&format!("{}/api/accounts/authorize", self.issuer)).map_err(|_| Error::Configuration)?;
        location.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", existing.as_ref().map_or(DYNAMIC, |r| r.client_id.as_str())),
            ("ext_agent_host_id", host_id),
            ("resource", RESOURCE),
            ("scope", SCOPE),
            ("redirect_uri", redirect),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        if existing.is_none() {
            location.query_pairs_mut().append_pair("agent_name_hint", display_name);
        }
        Ok(Authorization {
            client: self.clone(),
            existing,
            redirect: redirect.to_owned(),
            state,
            nonce,
            verifier,
            location,
            started: Instant::now(),
        })
    }
}

impl Authorization {
    pub fn location(&self) -> &str {
        self.location.as_str()
    }

    pub fn state(&self) -> &str {
        &self.state
    }

    pub fn validate_callback(&self, callback: &str) -> Result<(), Error> {
        self.callback(callback).map(|_| ())
    }

    fn callback(&self, callback: &str) -> Result<(String, Zeroizing<String>), Error> {
        if self.started.elapsed() >= ATTEMPT_TTL {
            return Err(Error::Timeout);
        }
        if callback.len() > 16_384 || !callback.bytes().all(|b| b.is_ascii_graphic() && b != b'#') {
            return Err(Error::Callback);
        }
        let query = callback
            .strip_prefix(&self.redirect)
            .and_then(|s| s.strip_prefix('?'))
            .ok_or(Error::Callback)?;
        let (mut state, mut client, mut code, mut error, mut issuer) = (None, None, None, None, None);
        let (mut error_code, mut description, mut error_uri) = (None, None, None);
        for (key, value) in form_urlencoded::parse(query.as_bytes()) {
            let slot = match key.as_ref() {
                "state" => &mut state,
                "client_id" => &mut client,
                "code" => &mut code,
                "iss" => &mut issuer,
                "error" => &mut error,
                "error_code" => &mut error_code,
                "error_description" => &mut description,
                "error_uri" => &mut error_uri,
                _ => continue,
            };
            if slot.replace(value).is_some() {
                return Err(Error::Callback);
            }
        }
        let state = state.ok_or(Error::Callback)?;
        if constant_time::verify_slices_are_equal(state.as_bytes(), self.state.as_bytes()).is_err()
            || issuer.is_some_and(|iss| iss != self.client.issuer)
        {
            return Err(Error::Callback);
        }
        let valid = |value: &str, max| (1..=max).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic());
        if (error.is_some() == code.is_some())
            || error.as_deref().is_some_and(|value| !valid(value, 256))
            || code.as_deref().is_some_and(|value| !valid(value, 4096))
            || (error.is_none() && (error_code.is_some() || description.is_some() || error_uri.is_some()))
            || client.as_deref().is_some_and(|id| !valid_client(id))
        {
            return Err(Error::Callback);
        }
        let registered = self.existing.as_ref().map(|r| r.client_id.as_str());
        if let (Some(expected), Some(returned)) = (registered, client.as_deref())
            && returned != expected
        {
            return Err(Error::ClientMismatch);
        }
        if let Some(error) = error {
            return Err(match (error.as_ref(), error_code.as_deref()) {
                ("3p_login_workspace_scope_denied", _) | ("access_denied", Some("3p_login_workspace_scope_denied")) => {
                    Error::WorkspaceScopeDenied
                }
                ("access_denied", _) => Error::Denied,
                _ => Error::ProviderRejected,
            });
        }
        let code = code.ok_or(Error::Callback)?;
        let id = client.as_deref().or(registered).ok_or(Error::Callback)?;
        Ok((id.to_owned(), Zeroizing::new(code.into_owned())))
    }

    pub async fn exchange(self, callback: &str) -> Result<Grant, Error> {
        let (client_id, code) = self.callback(callback)?;
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", client_id.as_str()),
            ("resource", RESOURCE),
            ("code", code.as_str()),
            ("redirect_uri", self.redirect.as_str()),
            ("code_verifier", self.verifier.as_str()),
        ];
        self.client
            .request_grant(&form, &client_id, self.existing.as_ref(), Some(&self.nonce), None)
            .await
    }
}
