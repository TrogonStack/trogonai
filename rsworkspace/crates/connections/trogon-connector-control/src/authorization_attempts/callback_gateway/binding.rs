//! Browser-cookie and session-initiator bindings for the callback edge.
//!
//! The gateway owns the `__Host-` browser cookie: it mints the random value at
//! consent start, presents only the keyed digest to the attempt, and parses the
//! cookie back at callback. The initiator binding follows ADR#0094 Decision 7
//! exactly, using a versioned key distinct from state signing.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use zeroize::Zeroizing;

use trogonai_proto::connections::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_proto::connections::types::v1alpha1 as types;

use super::super::callback::{CallbackBindings, CallbackSession};

/// `__Host-` requires Secure, Path=/ and no Domain.
pub const BROWSER_COOKIE_NAME: &str = "__Host-trogon_connector_oauth";
pub const BROWSER_COOKIE_MAX_AGE_SECONDS: u32 = 600;
const BROWSER_COOKIE_BYTES: usize = 32;
const INITIATOR_DOMAIN: &[u8] = b"connection-oauth-initiator-v1";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BindingKeyError {
    #[error("binding key version must be greater than zero")]
    Version,
    #[error("binding key version already holds a different key")]
    Conflict,
    #[error("binding key version is revoked")]
    Revoked,
}

/// HMAC key for the random browser-cookie digest. The attempt stores only the
/// digest, so this key must outlive every open attempt; rotate it by draining
/// attempts rather than by version.
#[derive(Clone)]
pub struct BrowserBindingKey(Zeroizing<[u8; 32]>);

impl BrowserBindingKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)?;
        Ok(Self(Zeroizing::new(bytes)))
    }

    pub fn digest(&self, cookie_value: &str) -> attempts_v1::BrowserBindingDigest {
        let mut mac = self.mac();
        mac.update(cookie_value.as_bytes());
        attempts_v1::BrowserBindingDigest {
            value: mac.finalize().into_bytes().to_vec(),
        }
    }

    fn mac(&self) -> Hmac<Sha256> {
        match Hmac::<Sha256>::new_from_slice(self.0.as_ref()) {
            Ok(mac) => mac,
            Err(_) => unreachable!("HMAC-SHA256 accepts a 32-byte key"),
        }
    }
}

/// Versioned HMAC keys for `SessionInitiatorBinding`.
#[derive(Clone)]
pub struct InitiatorBindingKeys {
    current: u32,
    keys: BTreeMap<u32, Zeroizing<[u8; 32]>>,
    revoked: BTreeSet<u32>,
}

impl InitiatorBindingKeys {
    pub fn new(current_version: u32, current_key: [u8; 32]) -> Result<Self, BindingKeyError> {
        if current_version == 0 {
            return Err(BindingKeyError::Version);
        }
        let mut keys = BTreeMap::new();
        keys.insert(current_version, Zeroizing::new(current_key));
        Ok(Self {
            current: current_version,
            keys,
            revoked: BTreeSet::new(),
        })
    }

    /// Keeps a previous version available for attempts that pinned it.
    pub fn with_previous(mut self, version: u32, key: [u8; 32]) -> Result<Self, BindingKeyError> {
        if version == 0 {
            return Err(BindingKeyError::Version);
        }
        if version == self.current {
            return Err(BindingKeyError::Conflict);
        }
        if let Some(existing) = self.keys.get(&version) {
            if existing.as_ref() != key {
                return Err(BindingKeyError::Conflict);
            }
            return Ok(self);
        }
        self.keys.insert(version, Zeroizing::new(key));
        Ok(self)
    }

    #[must_use]
    pub fn revoke(mut self, version: u32) -> Self {
        self.revoked.insert(version);
        self
    }

    pub const fn current_version(&self) -> u32 {
        self.current
    }

    pub fn current_binding(
        &self,
        session: &CallbackSession,
        attempt_id: &types::AuthorizationAttemptId,
    ) -> Option<attempts_v1::SessionInitiatorBinding> {
        self.binding(self.current, session, attempt_id)
    }

    pub fn binding(
        &self,
        version: u32,
        session: &CallbackSession,
        attempt_id: &types::AuthorizationAttemptId,
    ) -> Option<attempts_v1::SessionInitiatorBinding> {
        if self.revoked.contains(&version) {
            return None;
        }
        let key = self.keys.get(&version)?;
        let mut mac = match Hmac::<Sha256>::new_from_slice(key.as_ref()) {
            Ok(mac) => mac,
            Err(_) => unreachable!("HMAC-SHA256 accepts a 32-byte key"),
        };
        update_component(&mut mac, INITIATOR_DOMAIN);
        update_component(&mut mac, session.tenant_account_id.as_bytes());
        update_component(&mut mac, attempt_id.value.as_bytes());
        update_component(&mut mac, session.principal_id.as_bytes());
        Some(attempts_v1::SessionInitiatorBinding {
            key_version: version,
            digest: mac.finalize().into_bytes().to_vec(),
        })
    }
}

fn update_component(mac: &mut Hmac<Sha256>, component: &[u8]) {
    mac.update(&(component.len() as u32).to_be_bytes());
    mac.update(component);
}

/// Production [`CallbackBindings`]. Both digests are derived server-side; no
/// digest is ever accepted from callback input.
#[derive(Clone)]
pub struct HmacCallbackBindings {
    browser: BrowserBindingKey,
    initiator: InitiatorBindingKeys,
}

impl HmacCallbackBindings {
    pub const fn new(browser: BrowserBindingKey, initiator: InitiatorBindingKeys) -> Self {
        Self { browser, initiator }
    }

    pub const fn browser_key(&self) -> &BrowserBindingKey {
        &self.browser
    }

    pub const fn initiator_keys(&self) -> &InitiatorBindingKeys {
        &self.initiator
    }
}

impl CallbackBindings for HmacCallbackBindings {
    type Error = Infallible;

    async fn browser_digest(
        &self,
        cookie_value: &str,
    ) -> Result<Option<attempts_v1::BrowserBindingDigest>, Self::Error> {
        if cookie_value.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.browser.digest(cookie_value)))
    }

    async fn initiator_binding(
        &self,
        key_version: u32,
        session: &CallbackSession,
        attempt_id: &types::AuthorizationAttemptId,
    ) -> Result<Option<attempts_v1::SessionInitiatorBinding>, Self::Error> {
        Ok(self.initiator.binding(key_version, session, attempt_id))
    }
}

/// A validated random browser-binding cookie value.
#[derive(Clone, PartialEq, Eq)]
pub struct BrowserCookie(String);

impl BrowserCookie {
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; BROWSER_COOKIE_BYTES];
        getrandom::fill(&mut bytes)?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }

    pub fn parse_value(value: &str) -> Option<Self> {
        let decoded = URL_SAFE_NO_PAD.decode(value).ok()?;
        if decoded.len() != BROWSER_COOKIE_BYTES {
            return None;
        }
        Some(Self(value.to_owned()))
    }

    /// Extracts the one connector cookie from a `Cookie` header. A duplicate
    /// connector cookie is ambiguous and is refused.
    pub fn from_cookie_header(header: &str) -> Option<Self> {
        let mut found = None;
        for pair in header.split(';') {
            let pair = pair.trim();
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            if name.trim() != BROWSER_COOKIE_NAME {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(Self::parse_value(value.trim())?);
        }
        found
    }

    pub fn value(&self) -> &str {
        &self.0
    }

    /// `Set-Cookie` value. `__Host-`, Secure, HttpOnly, SameSite=Lax, Path=/,
    /// and no Domain are all required by the prefix's contract.
    pub fn set_cookie(&self, max_age_seconds: u32) -> String {
        format!(
            "{BROWSER_COOKIE_NAME}={}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_seconds}",
            self.0
        )
    }
}

impl std::fmt::Debug for BrowserCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BrowserCookie").field(&"<redacted>").finish()
    }
}
