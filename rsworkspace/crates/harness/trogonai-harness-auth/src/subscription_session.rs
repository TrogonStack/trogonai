//! A subscription sign-in record, shared by Codex and Grok.

use serde_json::{Map, Value};
use thiserror::Error;
use trogonai_harness_types::{Credential, CredentialAccountId, UnixMillis};

use crate::secret::SecretBytes;

mod constants;
use constants::EXPIRY_SKEW_MS;
pub use constants::{MAX_AUTH_FILE_BYTES, SCHEMA_VERSION};

/// When a subscription access token has to be renewed by.
#[must_use]
pub fn subscription_refresh_deadline(expires_at: UnixMillis) -> UnixMillis {
    UnixMillis::new((expires_at.as_millis() - EXPIRY_SKEW_MS).max(0))
}

/// Why a stored subscription session was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SubscriptionSessionError {
    /// Not JSON, not an object, or a field is missing or of the wrong type.
    #[error("the stored subscription session is not a record trogonai wrote")]
    Malformed,
    /// A record written by a build that keeps a different format.
    #[error("the stored subscription session is of another format version")]
    UnknownVersion,
}

impl SubscriptionSessionError {
    /// One word for a trace line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Malformed => "Malformed",
            Self::UnknownVersion => "UnknownVersion",
        }
    }
}

/// A subscription sign-in, as it is kept on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionSession {
    /// The token requests are made with.
    pub access_token: Credential,
    /// The token the access token is renewed with.
    pub refresh_token: Credential,
    /// When the access token stops being accepted.
    pub expires_at: UnixMillis,
    /// The account this subscription speaks for.
    pub account_id: String,
}

impl SubscriptionSession {
    /// Whether the access token has to be renewed before it is used again.
    #[must_use]
    pub fn expired(&self, now: UnixMillis) -> bool {
        subscription_refresh_deadline(self.expires_at).as_millis() <= now.as_millis()
    }

    /// Reads a stored record.
    ///
    /// # Errors
    ///
    /// [`SubscriptionSessionError`] for anything that is not a record this build
    /// wrote.
    pub fn parse(bytes: &[u8]) -> Result<Self, SubscriptionSessionError> {
        let value: Value = serde_json::from_slice(bytes).map_err(|_| SubscriptionSessionError::Malformed)?;
        let object = value.as_object().ok_or(SubscriptionSessionError::Malformed)?;

        let version = object
            .get("version")
            .and_then(Value::as_i64)
            .ok_or(SubscriptionSessionError::Malformed)?;
        if version != SCHEMA_VERSION {
            return Err(SubscriptionSessionError::UnknownVersion);
        }

        let account_id = required_string(object, "account_id")?;
        if !valid_account_id(account_id) {
            return Err(SubscriptionSessionError::Malformed);
        }

        Ok(Self {
            access_token: credential(required_string(object, "access_token")?)?,
            refresh_token: credential(required_string(object, "refresh_token")?)?,
            expires_at: UnixMillis::new(required_integer(object, "expires_at_ms")?),
            account_id: account_id.to_owned(),
        })
    }

    /// Writes the record, in the order and with the trailing newline the
    /// reference writes.
    #[must_use]
    pub fn encode(&self) -> SecretBytes {
        let mut out = SecretBytes::empty();
        out.push_text("{\"version\":1,\"access_token\":");
        json_string(&mut out, self.access_token.expose());
        out.push_text(",\"refresh_token\":");
        json_string(&mut out, self.refresh_token.expose());
        out.push_text(&format!(
            ",\"expires_at_ms\":{},\"account_id\":",
            self.expires_at.as_millis()
        ));
        json_string(&mut out, &self.account_id);
        out.push_text("}\n");
        out
    }
}

/// Whether an account identifier is safe to send on the wire.
#[must_use]
pub fn valid_account_id(account_id: &str) -> bool {
    CredentialAccountId::parse(account_id).is_ok()
}

fn credential(raw: &str) -> Result<Credential, SubscriptionSessionError> {
    Credential::new(raw).map_err(|_| SubscriptionSessionError::Malformed)
}

fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, SubscriptionSessionError> {
    let value = object
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SubscriptionSessionError::Malformed)?;
    if value.is_empty() {
        return Err(SubscriptionSessionError::Malformed);
    }
    Ok(value)
}

fn required_integer(object: &Map<String, Value>, key: &str) -> Result<i64, SubscriptionSessionError> {
    object
        .get(key)
        .and_then(Value::as_i64)
        .ok_or(SubscriptionSessionError::Malformed)
}

fn json_string(out: &mut SecretBytes, value: &str) {
    out.push(b'"');
    for byte in value.bytes() {
        match byte {
            b'"' => out.push_text("\\\""),
            b'\\' => out.push_text("\\\\"),
            b'\n' => out.push_text("\\n"),
            b'\r' => out.push_text("\\r"),
            b'\t' => out.push_text("\\t"),
            byte if byte.is_ascii() && !byte.is_ascii_control() => out.push(byte),
            byte => out.push_text(&format!("\\u{:04x}", byte)),
        }
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests;
