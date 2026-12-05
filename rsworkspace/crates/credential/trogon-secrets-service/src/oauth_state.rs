//! Secrets-service-owned OAuth state signing and verification (ADR#0094
//! Decision 2).
//!
//! The `state` parameter is an opaque, versioned token holding exactly the
//! attempt id, nonce id, environment/callback-host audience, expiry, and
//! signing key version. It carries no tenant data a person could read, no
//! redirect URL, and no secret. The signature proves authenticity only;
//! single use comes from the authorization-attempt stream.
//!
//! The key ring is per-environment platform control-plane state, outside
//! KeyManagement, and never a tenant `KeyRef`. The private key never leaves
//! this module: [`OAuthStateKeyRingAdapter`] exposes signing and verification
//! only, and every key-bearing type redacts its `Debug` output.
//!
//! No reviewed signing transport exists. Embed the adapter in the
//! secrets-service composition root and let the Connector consent and browser
//! callback adapters call it in process; do not invent a NATS subject.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use aws_lc_rs::{digest, hmac};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa_types::google::protobuf::Timestamp;
use trogon_key_management::{KeyAdmission, KeyPurpose, KeyState, TenantId};
use trogonai_proto::connections::authorization_attempts::v1alpha1::{StateNonceId, StateSigningKeyVersion};
use trogonai_proto::connections::types::v1alpha1::AuthorizationAttemptId;
use zeroize::Zeroizing;

/// The only state-token format this adapter mints and accepts.
pub const OAUTH_STATE_TOKEN_VERSION: u8 = 1;
/// ADR#0094's ten-minute state lifetime.
pub const OAUTH_STATE_MAX_LIFETIME_SECONDS: i64 = 600;
/// The only purpose an OAuth state key may carry.
///
/// This is a local typed label for the state-signing key ring, not a
/// KeyManagement registration: ADR#0094 keeps platform control-plane state
/// outside KeyManagement purposes.
pub const OAUTH_STATE_KEY_PURPOSE: &str = "oauth-state-signing";

const TOKEN_DOMAIN: &[u8] = b"trogon/oauth-state/v1";
const KEY_LEN: usize = 32;
const TAG_LEN: usize = 32;
const MAX_ATTEMPT_ID_LEN: usize = 256;
const MAX_NONCE_ID_LEN: usize = 256;
const MAX_ENVIRONMENT_LEN: usize = 128;
const MAX_CALLBACK_HOST_LEN: usize = 255;
const MAX_STATE_LEN: usize = 4096;

/// The environment and callback host a state token is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthStateAudience {
    pub environment: String,
    pub callback_host: String,
}

/// The tenant/environment a key ring serves.
///
/// A ring is deliberately scoped to one tenant and one environment. The
/// tenant is authenticated outside the token because ADR#0094 keeps tenant
/// data out of state. The caller selects the ring for the authenticated tenant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthStateEnvironment {
    pub tenant: TenantId,
    pub environment: String,
    pub callback_host: String,
    pub purpose: KeyPurpose,
}

impl OAuthStateEnvironment {
    /// Binds a ring to `tenant`, `environment`, and `callback_host` under the
    /// OAuth state-signing purpose.
    pub fn new(
        tenant: TenantId,
        environment: impl Into<String>,
        callback_host: impl Into<String>,
    ) -> Result<Self, OAuthStateError> {
        let purpose =
            KeyPurpose::new(OAUTH_STATE_KEY_PURPOSE).map_err(|_| OAuthStateError::InvalidKeyRing("purpose"))?;
        Self::with_purpose(tenant, environment, callback_host, purpose)
    }

    /// Binds a ring with an explicit purpose. Tests use this to prove that a
    /// key from another purpose is refused.
    pub fn with_purpose(
        tenant: TenantId,
        environment: impl Into<String>,
        callback_host: impl Into<String>,
        purpose: KeyPurpose,
    ) -> Result<Self, OAuthStateError> {
        let environment = environment.into();
        let callback_host = callback_host.into();
        if !valid_environment(&environment) {
            return Err(OAuthStateError::InvalidKeyRing("environment"));
        }
        if !valid_callback_host(&callback_host) {
            return Err(OAuthStateError::InvalidKeyRing("callback host"));
        }
        Ok(Self {
            tenant,
            environment,
            callback_host,
            purpose,
        })
    }
}

/// The claims the secrets service signs into an opaque state token.
#[derive(Clone, Debug, PartialEq)]
pub struct OAuthStateClaims {
    pub attempt_id: AuthorizationAttemptId,
    pub nonce_id: StateNonceId,
    pub audience: OAuthStateAudience,
    pub expires_at: Timestamp,
    pub signing_key_version: StateSigningKeyVersion,
}

/// Claims recovered from a state token whose signature, audience, lifetime,
/// and signing-key eligibility were verified.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedOAuthState {
    pub attempt_id: AuthorizationAttemptId,
    pub nonce_id: StateNonceId,
    pub audience: OAuthStateAudience,
    pub expires_at: Timestamp,
    pub signing_key_version: StateSigningKeyVersion,
}

/// A symmetric state-signing key.
///
/// There is no accessor for the bytes. Construction is the only direction
/// material travels, so a caller cannot extract reusable secret material from
/// the adapter.
pub struct OAuthStateKeyMaterial(Zeroizing<[u8; KEY_LEN]>);

impl OAuthStateKeyMaterial {
    pub fn new(bytes: Zeroizing<[u8; KEY_LEN]>) -> Self {
        Self(bytes)
    }

    fn hmac_key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, self.0.as_ref())
    }
}

impl fmt::Debug for OAuthStateKeyMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OAuthStateKeyMaterial([REDACTED])")
    }
}

/// One version of the environment's state-signing key.
pub struct OAuthStateKeyEntry {
    version: u32,
    tenant: TenantId,
    purpose: KeyPurpose,
    state: KeyState,
    admission: KeyAdmission,
    activated_at: i64,
    retired_at: Option<i64>,
    revoked_at: Option<i64>,
    material: OAuthStateKeyMaterial,
}

impl OAuthStateKeyEntry {
    /// A current key that may sign and verify.
    pub fn active(
        version: u32,
        tenant: TenantId,
        purpose: KeyPurpose,
        activated_at: i64,
        material: OAuthStateKeyMaterial,
    ) -> Result<Self, OAuthStateError> {
        let entry = Self {
            version,
            tenant,
            purpose,
            state: KeyState::Active,
            admission: KeyAdmission::Enabled,
            activated_at,
            retired_at: None,
            revoked_at: None,
            material,
        };
        entry.validate()?;
        Ok(entry)
    }

    /// A rotated key that may verify tokens minted before rotation, for the
    /// remainder of the ten-minute state lifetime only.
    pub fn retired(
        version: u32,
        tenant: TenantId,
        purpose: KeyPurpose,
        activated_at: i64,
        retired_at: i64,
        material: OAuthStateKeyMaterial,
    ) -> Result<Self, OAuthStateError> {
        let entry = Self {
            version,
            tenant,
            purpose,
            state: KeyState::DecryptOnly,
            admission: KeyAdmission::Enabled,
            activated_at,
            retired_at: Some(retired_at),
            revoked_at: None,
            material,
        };
        entry.validate()?;
        Ok(entry)
    }

    /// A key revoked for compromise. It neither signs nor verifies.
    pub fn revoked(
        version: u32,
        tenant: TenantId,
        purpose: KeyPurpose,
        activated_at: i64,
        revoked_at: i64,
        material: OAuthStateKeyMaterial,
    ) -> Result<Self, OAuthStateError> {
        let entry = Self {
            version,
            tenant,
            purpose,
            state: KeyState::Disabled,
            admission: KeyAdmission::Enabled,
            activated_at,
            retired_at: None,
            revoked_at: Some(revoked_at),
            material,
        };
        entry.validate()?;
        Ok(entry)
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn state(&self) -> KeyState {
        self.state
    }

    pub fn admission(&self) -> KeyAdmission {
        self.admission
    }

    pub fn retired_at(&self) -> Option<i64> {
        self.retired_at
    }

    pub fn revoked_at(&self) -> Option<i64> {
        self.revoked_at
    }

    fn validate(&self) -> Result<(), OAuthStateError> {
        if self.version == 0 {
            return Err(OAuthStateError::InvalidKeyRing("key version"));
        }
        match self.state {
            KeyState::Active => {
                if self.retired_at.is_some() || self.revoked_at.is_some() {
                    return Err(OAuthStateError::InvalidKeyRing("active key timestamps"));
                }
            }
            KeyState::DecryptOnly => {
                if self.retired_at.is_none() || self.revoked_at.is_some() {
                    return Err(OAuthStateError::InvalidKeyRing("retired key timestamps"));
                }
            }
            KeyState::Disabled | KeyState::PendingDestruction | KeyState::Destroyed => {
                if self.revoked_at.is_none() {
                    return Err(OAuthStateError::InvalidKeyRing("revoked key timestamps"));
                }
            }
        }
        Ok(())
    }

    fn retire(&mut self, now: i64) {
        self.state = KeyState::DecryptOnly;
        self.retired_at = Some(now);
        self.revoked_at = None;
    }

    fn revoke(&mut self, now: i64) {
        if matches!(
            self.state,
            KeyState::Disabled | KeyState::PendingDestruction | KeyState::Destroyed
        ) {
            return;
        }
        self.state = KeyState::Disabled;
        self.revoked_at = Some(now);
    }

    fn authorize_signing(&self, environment: &OAuthStateEnvironment, now: i64) -> Result<(), OAuthStateError> {
        if self.tenant != environment.tenant || self.purpose != environment.purpose {
            return Err(OAuthStateError::KeyIneligible);
        }
        if self.admission != KeyAdmission::Enabled || self.state != KeyState::Active {
            return Err(OAuthStateError::KeyIneligible);
        }
        if self.activated_at > now {
            return Err(OAuthStateError::KeyIneligible);
        }
        Ok(())
    }

    fn authorize_verification(
        &self,
        environment: &OAuthStateEnvironment,
        expires_at: &Timestamp,
    ) -> Result<(), OAuthStateError> {
        if self.tenant != environment.tenant || self.purpose != environment.purpose {
            return Err(OAuthStateError::KeyIneligible);
        }
        if self.admission != KeyAdmission::Enabled {
            return Err(OAuthStateError::KeyIneligible);
        }
        match self.state {
            KeyState::Active => Ok(()),
            KeyState::DecryptOnly => {
                let retired_at = self.retired_at.ok_or(OAuthStateError::KeyIneligible)?;
                let last_valid = retired_at
                    .checked_add(OAUTH_STATE_MAX_LIFETIME_SECONDS)
                    .ok_or(OAuthStateError::KeyIneligible)?;
                if expires_at.seconds <= last_valid {
                    Ok(())
                } else {
                    Err(OAuthStateError::KeyIneligible)
                }
            }
            KeyState::Disabled | KeyState::PendingDestruction | KeyState::Destroyed => {
                Err(OAuthStateError::KeyIneligible)
            }
        }
    }
}

impl fmt::Debug for OAuthStateKeyEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthStateKeyEntry")
            .field("version", &self.version)
            .field("tenant", &self.tenant)
            .field("purpose", &self.purpose)
            .field("state", &self.state)
            .field("admission", &self.admission)
            .field("activated_at", &self.activated_at)
            .field("retired_at", &self.retired_at)
            .field("revoked_at", &self.revoked_at)
            .field("material", &"[REDACTED]")
            .finish()
    }
}

/// The authoritative key versions for one environment.
///
/// Rotation retires the previous current version at the rotation instant. A
/// retired version verifies only tokens whose expiry is inside the ten-minute
/// state lifetime after that instant. Revocation is immediate and permanent.
pub struct OAuthStateKeyRing {
    environment: OAuthStateEnvironment,
    current_version: u32,
    keys: BTreeMap<u32, OAuthStateKeyEntry>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl OAuthStateKeyRing {
    pub fn new(
        environment: OAuthStateEnvironment,
        current_version: u32,
        entries: Vec<OAuthStateKeyEntry>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, OAuthStateError> {
        if current_version == 0 {
            return Err(OAuthStateError::InvalidKeyRing("current version"));
        }
        if entries.is_empty() {
            return Err(OAuthStateError::InvalidKeyRing("no keys"));
        }
        let mut keys = BTreeMap::new();
        for entry in entries {
            if entry.version == 0 || entry.version > current_version {
                return Err(OAuthStateError::InvalidKeyRing("key version"));
            }
            if entry.tenant != environment.tenant || entry.purpose != environment.purpose {
                return Err(OAuthStateError::InvalidKeyRing("key scope"));
            }
            if keys.insert(entry.version, entry).is_some() {
                return Err(OAuthStateError::InvalidKeyRing("duplicate key version"));
            }
        }
        let current = keys
            .get(&current_version)
            .ok_or(OAuthStateError::InvalidKeyRing("current key"))?;
        if current.state != KeyState::Active {
            return Err(OAuthStateError::InvalidKeyRing("current key state"));
        }
        Ok(Self {
            environment,
            current_version,
            keys,
            clock,
        })
    }

    pub fn with_clock(
        environment: OAuthStateEnvironment,
        current_version: u32,
        entries: Vec<OAuthStateKeyEntry>,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<Self, OAuthStateError> {
        Self::new(environment, current_version, entries, Arc::new(clock))
    }

    pub fn environment(&self) -> &OAuthStateEnvironment {
        &self.environment
    }

    /// The version a new authorization attempt must pin.
    pub fn current_version(&self) -> u32 {
        self.current_version
    }

    /// Signs `claims` with the authoritative current version.
    pub fn sign(&self, claims: &OAuthStateClaims) -> Result<String, OAuthStateError> {
        let now = (self.clock)();
        self.validate_claims(claims, now)?;
        if claims.signing_key_version.value != self.current_version {
            return Err(OAuthStateError::NotCurrentVersion);
        }
        let entry = self
            .keys
            .get(&self.current_version)
            .ok_or(OAuthStateError::KeyIneligible)?;
        entry.authorize_signing(&self.environment, now)?;
        let payload = encode_payload(claims)?;
        let message = signed_message(&self.environment.tenant, &payload);
        let tag = hmac::sign(&entry.material.hmac_key(), &message);
        let mut token = Vec::with_capacity(1 + payload.len() + TAG_LEN);
        token.push(OAUTH_STATE_TOKEN_VERSION);
        token.extend_from_slice(&payload);
        token.extend_from_slice(tag.as_ref());
        Ok(URL_SAFE_NO_PAD.encode(token))
    }

    /// Verifies a state token.
    ///
    /// `Ok(None)` means the token is unknown, malformed, expired, for another
    /// audience, or signed by a revoked or historically ineligible key. The
    /// caller must answer it exactly like an unknown state.
    pub fn verify(&self, state: &str) -> Result<Option<VerifiedOAuthState>, OAuthStateError> {
        let Some(decoded) = decode_token(state) else {
            return Ok(None);
        };
        let Some((&version, body)) = decoded.split_first() else {
            return Ok(None);
        };
        if version != OAUTH_STATE_TOKEN_VERSION || body.len() < TAG_LEN {
            return Ok(None);
        }
        let payload_len = body.len() - TAG_LEN;
        let (payload, tag) = body.split_at(payload_len);
        let Some(claims) = decode_payload(payload) else {
            return Ok(None);
        };
        let now = (self.clock)();
        if claims.expires_at.seconds <= now {
            return Ok(None);
        }
        let Some(lifetime) = claims.expires_at.seconds.checked_sub(now) else {
            return Ok(None);
        };
        if lifetime > OAUTH_STATE_MAX_LIFETIME_SECONDS
            || (lifetime == OAUTH_STATE_MAX_LIFETIME_SECONDS && claims.expires_at.nanos > 0)
        {
            return Ok(None);
        }
        if claims.audience.environment != self.environment.environment
            || claims.audience.callback_host != self.environment.callback_host
        {
            return Ok(None);
        }
        let Some(entry) = self.keys.get(&claims.signing_key_version.value) else {
            return Ok(None);
        };
        if entry
            .authorize_verification(&self.environment, &claims.expires_at)
            .is_err()
        {
            return Ok(None);
        }
        let message = signed_message(&self.environment.tenant, payload);
        if hmac::verify(&entry.material.hmac_key(), &message, tag).is_err() {
            return Ok(None);
        }
        Ok(Some(VerifiedOAuthState {
            attempt_id: claims.attempt_id,
            nonce_id: claims.nonce_id,
            audience: claims.audience,
            expires_at: claims.expires_at,
            signing_key_version: claims.signing_key_version,
        }))
    }

    /// Promotes `entry` to current and retires the previous current version.
    pub fn rotate(&mut self, entry: OAuthStateKeyEntry) -> Result<(), OAuthStateError> {
        let now = (self.clock)();
        self.rotate_at(entry, now)
    }

    /// Promotes `entry` at `now`, so a caller can drive rotation from an
    /// authoritative clock.
    pub fn rotate_at(&mut self, entry: OAuthStateKeyEntry, now: i64) -> Result<(), OAuthStateError> {
        if entry.version <= self.current_version {
            return Err(OAuthStateError::InvalidKeyRing("rotation version"));
        }
        if entry.tenant != self.environment.tenant || entry.purpose != self.environment.purpose {
            return Err(OAuthStateError::InvalidKeyRing("key scope"));
        }
        if entry.state != KeyState::Active || entry.admission != KeyAdmission::Enabled {
            return Err(OAuthStateError::InvalidKeyRing("rotation key state"));
        }
        if self.keys.contains_key(&entry.version) {
            return Err(OAuthStateError::InvalidKeyRing("duplicate key version"));
        }
        if let Some(current) = self.keys.get_mut(&self.current_version)
            && current.state == KeyState::Active
        {
            current.retire(now);
        }
        self.current_version = entry.version;
        self.keys.insert(entry.version, entry);
        Ok(())
    }

    /// Revokes `version` for compromise. Verification fails immediately.
    pub fn revoke(&mut self, version: u32) -> Result<(), OAuthStateError> {
        let now = (self.clock)();
        self.revoke_at(version, now)
    }

    /// Revokes `version` at `now`, so a caller can drive revocation from an
    /// authoritative clock.
    pub fn revoke_at(&mut self, version: u32, now: i64) -> Result<(), OAuthStateError> {
        let entry = self.keys.get_mut(&version).ok_or(OAuthStateError::KeyIneligible)?;
        entry.revoke(now);
        Ok(())
    }

    fn validate_claims(&self, claims: &OAuthStateClaims, now: i64) -> Result<(), OAuthStateError> {
        if claims.attempt_id.value.is_empty() || claims.attempt_id.value.len() > MAX_ATTEMPT_ID_LEN {
            return Err(OAuthStateError::InvalidClaims("attempt id"));
        }
        if claims.nonce_id.value.is_empty() || claims.nonce_id.value.len() > MAX_NONCE_ID_LEN {
            return Err(OAuthStateError::InvalidClaims("nonce id"));
        }
        if claims.audience.environment != self.environment.environment {
            return Err(OAuthStateError::InvalidClaims("environment"));
        }
        if claims.audience.callback_host != self.environment.callback_host {
            return Err(OAuthStateError::InvalidClaims("callback host"));
        }
        if claims.signing_key_version.value == 0 {
            return Err(OAuthStateError::InvalidClaims("signing key version"));
        }
        let expires_at = &claims.expires_at;
        if !(0..1_000_000_000).contains(&expires_at.nanos) || expires_at.seconds <= now {
            return Err(OAuthStateError::InvalidClaims("expiry"));
        }
        let lifetime = expires_at
            .seconds
            .checked_sub(now)
            .ok_or(OAuthStateError::InvalidClaims("expiry"))?;
        if lifetime > OAUTH_STATE_MAX_LIFETIME_SECONDS
            || (lifetime == OAUTH_STATE_MAX_LIFETIME_SECONDS && expires_at.nanos > 0)
        {
            return Err(OAuthStateError::InvalidClaims("expiry"));
        }
        Ok(())
    }
}

impl fmt::Debug for OAuthStateKeyRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthStateKeyRing")
            .field("environment", &self.environment)
            .field("current_version", &self.current_version)
            .field("versions", &self.keys.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Thread-safe embeddable adapter over an [`OAuthStateKeyRing`].
///
/// It emits no reusable secret material: the only outputs are the opaque
/// state token and the verified claims. Cloned handles share rotation and revocation.
#[derive(Clone)]
pub struct OAuthStateKeyRingAdapter {
    inner: Arc<RwLock<OAuthStateKeyRing>>,
}

impl OAuthStateKeyRingAdapter {
    pub fn new(ring: OAuthStateKeyRing) -> Self {
        Self {
            inner: Arc::new(RwLock::new(ring)),
        }
    }

    pub fn current_version(&self) -> Result<u32, OAuthStateError> {
        Ok(self.read()?.current_version())
    }

    pub fn sign(&self, claims: OAuthStateClaims) -> Result<String, OAuthStateError> {
        self.read()?.sign(&claims)
    }

    pub fn verify(&self, state: &str) -> Result<Option<VerifiedOAuthState>, OAuthStateError> {
        self.read()?.verify(state)
    }

    pub fn rotate(&self, entry: OAuthStateKeyEntry) -> Result<(), OAuthStateError> {
        self.write()?.rotate(entry)
    }

    pub fn rotate_at(&self, entry: OAuthStateKeyEntry, now: i64) -> Result<(), OAuthStateError> {
        self.write()?.rotate_at(entry, now)
    }

    pub fn revoke(&self, version: u32) -> Result<(), OAuthStateError> {
        self.write()?.revoke(version)
    }

    pub fn revoke_at(&self, version: u32, now: i64) -> Result<(), OAuthStateError> {
        self.write()?.revoke_at(version, now)
    }

    fn read(&self) -> Result<std::sync::RwLockReadGuard<'_, OAuthStateKeyRing>, OAuthStateError> {
        self.inner.read().map_err(|_| OAuthStateError::Unavailable)
    }

    fn write(&self) -> Result<std::sync::RwLockWriteGuard<'_, OAuthStateKeyRing>, OAuthStateError> {
        self.inner.write().map_err(|_| OAuthStateError::Unavailable)
    }
}

impl fmt::Debug for OAuthStateKeyRingAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.inner.read() {
            Ok(ring) => f.debug_tuple("OAuthStateKeyRingAdapter").field(&*ring).finish(),
            Err(_) => f.write_str("OAuthStateKeyRingAdapter([UNAVAILABLE])"),
        }
    }
}

/// Why a state-signing operation could not be performed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OAuthStateError {
    #[error("OAuth state key ring is unavailable")]
    Unavailable,
    #[error("OAuth state key is not eligible")]
    KeyIneligible,
    #[error("OAuth state signing key version is not the authoritative current version")]
    NotCurrentVersion,
    #[error("invalid OAuth state claims: {0}")]
    InvalidClaims(&'static str),
    #[error("invalid OAuth state key ring: {0}")]
    InvalidKeyRing(&'static str),
}

fn signed_message(tenant: &TenantId, payload: &[u8]) -> Vec<u8> {
    let tenant_binding = digest::digest(&digest::SHA256, tenant.as_str().as_bytes());
    let mut message = Vec::with_capacity(TOKEN_DOMAIN.len() + 1 + tenant_binding.as_ref().len() + payload.len());
    message.extend_from_slice(TOKEN_DOMAIN);
    message.push(OAUTH_STATE_TOKEN_VERSION);
    message.extend_from_slice(tenant_binding.as_ref());
    message.extend_from_slice(payload);
    message
}

fn encode_payload(claims: &OAuthStateClaims) -> Result<Vec<u8>, OAuthStateError> {
    let attempt_id = claims.attempt_id.value.as_bytes();
    let nonce_id = claims.nonce_id.value.as_bytes();
    let environment = claims.audience.environment.as_bytes();
    let callback_host = claims.audience.callback_host.as_bytes();
    let fields: [(&[u8], usize, &'static str); 4] = [
        (attempt_id, MAX_ATTEMPT_ID_LEN, "attempt id"),
        (nonce_id, MAX_NONCE_ID_LEN, "nonce id"),
        (environment, MAX_ENVIRONMENT_LEN, "environment"),
        (callback_host, MAX_CALLBACK_HOST_LEN, "callback host"),
    ];
    let mut payload = Vec::new();
    payload.extend_from_slice(&claims.signing_key_version.value.to_be_bytes());
    payload.extend_from_slice(&claims.expires_at.seconds.to_be_bytes());
    payload.extend_from_slice(&claims.expires_at.nanos.to_be_bytes());
    for (value, max, name) in fields {
        if value.is_empty() || value.len() > max {
            return Err(OAuthStateError::InvalidClaims(name));
        }
        let len = u16::try_from(value.len()).map_err(|_| OAuthStateError::InvalidClaims(name))?;
        payload.extend_from_slice(&len.to_be_bytes());
        payload.extend_from_slice(value);
    }
    Ok(payload)
}

fn decode_token(state: &str) -> Option<Vec<u8>> {
    if state.is_empty() || state.len() > MAX_STATE_LEN {
        return None;
    }
    URL_SAFE_NO_PAD.decode(state).ok()
}

fn decode_payload(payload: &[u8]) -> Option<OAuthStateClaims> {
    let mut cursor = Cursor::new(payload);
    let signing_key_version = cursor.u32()?;
    let seconds = cursor.i64()?;
    let nanos = cursor.i32()?;
    let attempt_id = cursor.string(MAX_ATTEMPT_ID_LEN)?;
    let nonce_id = cursor.string(MAX_NONCE_ID_LEN)?;
    let environment = cursor.string(MAX_ENVIRONMENT_LEN)?;
    let callback_host = cursor.string(MAX_CALLBACK_HOST_LEN)?;
    if !cursor.is_empty()
        || signing_key_version == 0
        || seconds <= 0
        || !(0..1_000_000_000).contains(&nanos)
        || !valid_environment(&environment)
        || !valid_callback_host(&callback_host)
    {
        return None;
    }
    Some(OAuthStateClaims {
        attempt_id: AuthorizationAttemptId { value: attempt_id },
        nonce_id: StateNonceId { value: nonce_id },
        audience: OAuthStateAudience {
            environment,
            callback_host,
        },
        expires_at: Timestamp {
            seconds,
            nanos,
            ..Default::default()
        },
        signing_key_version: StateSigningKeyVersion {
            value: signing_key_version,
        },
    })
}

fn valid_environment(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_ENVIRONMENT_LEN && is_printable_ascii(value)
}

fn valid_callback_host(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_CALLBACK_HOST_LEN && is_printable_ascii(value)
}

fn is_printable_ascii(value: &str) -> bool {
    value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(len)?;
        let value = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(value)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self, max: usize) -> Option<String> {
        let len = usize::from(self.u16()?);
        if len == 0 || len > max {
            return None;
        }
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

#[cfg(feature = "connector-authority")]
mod connector_contract {
    use trogon_connector_control::authorization_attempts::{CallbackStateVerifier, VerifiedCallbackState};
    use trogon_connector_control::consent_redirect::{ConsentStateClaims, ConsentStateSigner};

    use super::{OAuthStateClaims, OAuthStateError, OAuthStateKeyRingAdapter, VerifiedOAuthState};

    impl From<ConsentStateClaims> for OAuthStateClaims {
        fn from(claims: ConsentStateClaims) -> Self {
            Self {
                attempt_id: claims.attempt_id,
                nonce_id: claims.nonce_id,
                audience: super::OAuthStateAudience {
                    environment: claims.audience.environment,
                    callback_host: claims.audience.callback_host,
                },
                expires_at: claims.expires_at,
                signing_key_version: claims.signing_key_version,
            }
        }
    }

    impl From<VerifiedOAuthState> for VerifiedCallbackState {
        fn from(verified: VerifiedOAuthState) -> Self {
            Self {
                attempt_id: verified.attempt_id,
                state_nonce_id: verified.nonce_id,
                state_signing_version: verified.signing_key_version,
            }
        }
    }

    impl ConsentStateSigner for OAuthStateKeyRingAdapter {
        type Error = OAuthStateError;

        async fn sign_state(&self, claims: ConsentStateClaims) -> Result<String, Self::Error> {
            self.sign(claims.into())
        }
    }

    impl CallbackStateVerifier for OAuthStateKeyRingAdapter {
        type Error = OAuthStateError;

        async fn verify(&self, state: &str) -> Result<Option<VerifiedCallbackState>, Self::Error> {
            Ok(OAuthStateKeyRingAdapter::verify(self, state)?.map(Into::into))
        }
    }
}

#[cfg(test)]
mod tests;
