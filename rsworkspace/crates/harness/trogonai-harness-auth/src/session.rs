//! The session a sign-in leaves behind, and the record it is kept as.
//!
//! The issuer is checked twice for the same reason it is pinned at all. A record
//! naming another issuer is a record that would send this person's tokens
//! somewhere else, so it is refused on the way in as well as on the way out, and
//! the one exception is an end-to-end test issuer that has to be on loopback.

use serde_json::{Map, Value};
use thiserror::Error;
use trogonai_harness_host::Environment;
use trogonai_harness_types::{Credential, UnixMillis};

use crate::secret::SecretBytes;

mod constants;
pub use constants::{
    CLIENT_ID_VARIABLE, DEFAULT_CLIENT_ID, E2E_ISSUER_VARIABLE, ISSUER, MAX_AUTH_FILE_BYTES, SCHEMA_VERSION,
};
use constants::{EXPIRY_SKEW, LOOPBACK_HOSTS};

/// When an access token has to be renewed by.
///
/// Saturating, so a record claiming the epoch does not wrap into the future.
#[must_use]
pub fn refresh_deadline(expires_at: UnixMillis) -> UnixMillis {
    UnixMillis::new(expires_at.as_millis().saturating_sub(EXPIRY_SKEW))
}

/// Why a stored session was refused.
///
/// They are told apart here because the trace line that reports one is the only thing a person
/// has to go on, and "this file is for another issuer" and "this file is not JSON" call for
/// different next steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SessionError {
    /// Not JSON, not an object, or a field is missing or of the wrong type.
    #[error("the stored session is not a session record trogonai wrote")]
    Malformed,
    /// A record written by a build that keeps a different format.
    #[error("the stored session is of another format version")]
    UnknownVersion,
    /// A record naming an issuer this build does not sign in to.
    #[error("the stored session names another issuer")]
    ForeignIssuer,
}

impl SessionError {
    /// One word for a trace line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Malformed => "Malformed",
            Self::UnknownVersion => "UnknownVersion",
            Self::ForeignIssuer => "ForeignIssuer",
        }
    }
}

/// Why an end-to-end override was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum E2eOverrideError {
    /// The issuer override was not a loopback HTTP origin.
    #[error("an issuer override must be an http origin on loopback with an explicit port")]
    Issuer,
    /// An endpoint of a loopback issuer pointed off the machine.
    #[error("an endpoint of a loopback issuer must itself be http on loopback")]
    Endpoint,
}

/// A signed-in session, as it is kept on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The issuer these tokens came from.
    pub issuer: String,
    /// The OAuth client they were issued to.
    pub client_id: String,
    /// The token requests are made with.
    pub access_token: Credential,
    /// The token the access token is renewed with.
    pub refresh_token: Credential,
    /// When the access token stops being accepted.
    pub expires_at: UnixMillis,
    /// What the issuer granted.
    pub scope: String,
    /// The token type, which is a bearer token.
    pub token_type: String,
    /// The team the person chose, by the name that appears in a URL.
    pub team_slug: Option<String>,
    /// The team the person chose, by identifier.
    pub team_id: Option<String>,
}

impl Session {
    /// Whether this is the same grant as another reading of the session file.
    ///
    /// Everything but the team is compared, because the team is the one thing a
    /// caller is about to change and comparing it would mean no change was ever
    /// allowed. Anything else differing means somebody signed in again while
    /// the change was being decided, and writing the team onto that session
    /// would put it on a grant nobody chose it for.
    #[must_use]
    pub fn same_credentials(&self, other: &Self) -> bool {
        self.expires_at == other.expires_at
            && self.issuer == other.issuer
            && self.client_id == other.client_id
            && self.access_token == other.access_token
            && self.refresh_token == other.refresh_token
            && self.scope == other.scope
            && self.token_type == other.token_type
    }

    /// Whether the access token has to be renewed before it is used again.
    ///
    /// True inside [`EXPIRY_SKEW`] of expiry as well as after it.
    #[must_use]
    pub fn expired(&self, now: UnixMillis) -> bool {
        refresh_deadline(self.expires_at).as_millis() <= now.as_millis()
    }

    /// Reads a stored record.
    ///
    /// # Errors
    ///
    /// [`SessionError`] for anything that is not a record this build wrote for
    /// an issuer it signs in to.
    pub fn parse(bytes: &[u8]) -> Result<Self, SessionError> {
        let value: Value = serde_json::from_slice(bytes).map_err(|_| SessionError::Malformed)?;
        let object = value.as_object().ok_or(SessionError::Malformed)?;

        let version = object
            .get("version")
            .and_then(Value::as_i64)
            .ok_or(SessionError::Malformed)?;
        if version != SCHEMA_VERSION {
            return Err(SessionError::UnknownVersion);
        }

        let issuer = required_string(object, "issuer")?;
        if issuer != ISSUER && !is_loopback_e2e_issuer(issuer) {
            return Err(SessionError::ForeignIssuer);
        }

        Ok(Self {
            issuer: issuer.to_owned(),
            client_id: required_string(object, "client_id")?.to_owned(),
            access_token: credential(required_string(object, "access_token")?)?,
            refresh_token: credential(required_string(object, "refresh_token")?)?,
            expires_at: UnixMillis::new(required_integer(object, "expires_at_ms")?),
            scope: required_string(object, "scope")?.to_owned(),
            token_type: required_string(object, "token_type")?.to_owned(),
            team_slug: optional_string(object, "team_slug")?.map(str::to_owned),
            team_id: optional_string(object, "team_id")?.map(str::to_owned),
        })
    }

    /// Writes the record, in the order and with the trailing newline the
    /// reference writes.
    ///
    /// The bytes carry two tokens, so they are held as [`SecretBytes`] and
    /// overwritten when the caller drops them rather than left in a freed
    /// allocation.
    #[must_use]
    pub fn encode(&self) -> SecretBytes {
        let mut out = SecretBytes::empty();
        out.push_text("{\"version\":1");
        field(&mut out, "issuer", &self.issuer);
        field(&mut out, "client_id", &self.client_id);
        field(&mut out, "access_token", self.access_token.expose());
        field(&mut out, "refresh_token", self.refresh_token.expose());
        out.push_text(&format!(",\"expires_at_ms\":{}", self.expires_at.as_millis()));
        field(&mut out, "scope", &self.scope);
        field(&mut out, "token_type", &self.token_type);
        if let Some(value) = &self.team_slug {
            field(&mut out, "team_slug", value);
        }
        if let Some(value) = &self.team_id {
            field(&mut out, "team_id", value);
        }
        out.push_text("}\n");
        out
    }
}

/// The OAuth client this build signs in as.
///
/// The variable wins when it holds anything other than whitespace. That is fixed here: see
#[must_use]
pub fn configured_client_id(env: &dyn Environment) -> String {
    match env.var(CLIENT_ID_VARIABLE) {
        Some(value) if !value.trim_matches(is_blank).is_empty() => value.trim_matches(is_blank).to_owned(),
        _ => DEFAULT_CLIENT_ID.to_owned(),
    }
}

/// The issuer this build signs in to, honouring an end-to-end override.
///
/// # Errors
///
/// [`E2eOverrideError::Issuer`] when the override names anything but a loopback
/// HTTP origin, because an override that could point off the machine is a way to
/// have somebody's tokens sent somewhere else.
pub fn configured_issuer_url(env: &dyn Environment) -> Result<String, E2eOverrideError> {
    match env.var(E2E_ISSUER_VARIABLE) {
        Some(override_url) => issuer_url(Some(&override_url)).map(str::to_owned),
        None => Ok(ISSUER.to_owned()),
    }
}

/// The issuer to sign in to, given an override that may not be there.
///
/// # Errors
///
/// [`E2eOverrideError::Issuer`] when an override is not a loopback HTTP origin.
pub fn issuer_url(overridden: Option<&str>) -> Result<&str, E2eOverrideError> {
    let Some(raw) = overridden else {
        return Ok(ISSUER);
    };
    let candidate = raw.trim_end_matches('/');
    if is_loopback_http_url(candidate, Origin::Required) {
        Ok(candidate)
    } else {
        Err(E2eOverrideError::Issuer)
    }
}

/// Whether this issuer is a local one stood up by an end-to-end test.
#[must_use]
pub fn is_loopback_e2e_issuer(url: &str) -> bool {
    url != ISSUER && is_loopback_http_url(url, Origin::Required)
}

/// Refuses an endpoint of a loopback issuer that points off the machine.
///
/// A real issuer's endpoints are whatever its discovery document says. A
/// loopback issuer's are not: the document is served by a test, and a test that
/// can name any endpoint can name one that collects tokens.
///
/// # Errors
///
/// [`E2eOverrideError::Endpoint`] when the issuer is a loopback one and the
/// endpoint is not.
pub fn validate_e2e_endpoint(issuer_url: &str, endpoint: &str) -> Result<(), E2eOverrideError> {
    if is_loopback_e2e_issuer(issuer_url) && !is_loopback_http_url(endpoint, Origin::NotRequired) {
        return Err(E2eOverrideError::Endpoint);
    }
    Ok(())
}

/// Whether a URL has to be an origin and nothing more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A path, a query or a fragment is refused: an issuer is an origin.
    Required,
    /// A path is expected: an endpoint is a URL under an origin.
    NotRequired,
}

/// Whether an endpoint override points at loopback HTTP.
#[must_use]
pub(crate) fn is_loopback_http_endpoint(url: &str) -> bool {
    is_loopback_http_url(url, Origin::NotRequired)
}

/// Whether this is an HTTP URL on loopback with an explicit port.
///
/// The questions are the same ones here, asked of the string directly, because what is being
/// decided is whether to trust an override and a parser that accepts more than these rules do
/// would decide it differently.
fn is_loopback_http_url(url: &str, origin: Origin) -> bool {
    let Some(rest) = strip_http_scheme(url) else {
        return false;
    };
    let authority_len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_len);
    if origin == Origin::Required && !tail.is_empty() {
        return false;
    }
    // Userinfo is refused rather than parsed: `http://127.0.0.1:1@evil.example`
    // has a loopback-looking userinfo and a host that is not loopback at all.
    if authority.contains('@') {
        return false;
    }
    let Some((host, port)) = split_port(authority) else {
        return false;
    };
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    LOOPBACK_HOSTS
        .iter()
        .any(|loopback| host.eq_ignore_ascii_case(loopback))
}

/// The URL past its scheme, if the scheme is HTTP.
fn strip_http_scheme(url: &str) -> Option<&str> {
    let separator = url.find("://")?;
    let (scheme, rest) = url.split_at(separator);
    if scheme.eq_ignore_ascii_case("http") {
        Some(&rest["://".len()..])
    } else {
        None
    }
}

/// An authority split into its host and its port, brackets kept with the host.
fn split_port(authority: &str) -> Option<(&str, &str)> {
    let start = authority.rfind(']').map_or(0, |bracket| bracket + 1);
    let separator = authority[start..].find(':')? + start;
    Some((&authority[..separator], &authority[separator + 1..]))
}

pub(crate) fn is_blank(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\r' | '\n')
}

fn field(out: &mut SecretBytes, name: &str, value: &str) {
    out.push_text(",");
    write_json_string(out, name);
    out.push_text(":");
    write_json_string(out, value);
}

/// Writes a JSON string, escaping what JSON requires and nothing else.
fn write_json_string(out: &mut SecretBytes, value: &str) {
    out.push(b'"');
    for byte in value.bytes() {
        match byte {
            b'\\' => out.push_text("\\\\"),
            b'"' => out.push_text("\\\""),
            0x08 => out.push_text("\\b"),
            0x0c => out.push_text("\\f"),
            b'\n' => out.push_text("\\n"),
            b'\r' => out.push_text("\\r"),
            b'\t' => out.push_text("\\t"),
            0x00..=0x1f => out.push_text(&format!("\\u{byte:04x}")),
            _ => out.push(byte),
        }
    }
    out.push(b'"');
}

/// A field that has to be a non-empty string.
fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, SessionError> {
    match object.get(key).and_then(Value::as_str) {
        Some(text) if !text.is_empty() => Ok(text),
        _ => Err(SessionError::Malformed),
    }
}

/// A field that may be absent or null, but not empty when it is there.
fn optional_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, SessionError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.is_empty() => Ok(Some(text)),
        Some(_) => Err(SessionError::Malformed),
    }
}

/// A field that has to be an integer.
fn required_integer(object: &Map<String, Value>, key: &str) -> Result<i64, SessionError> {
    object.get(key).and_then(Value::as_i64).ok_or(SessionError::Malformed)
}

/// A non-empty field carried as a secret from here on.
fn credential(text: &str) -> Result<Credential, SessionError> {
    Credential::new(text).map_err(|_| SessionError::Malformed)
}

#[cfg(test)]
mod tests;
