//! Rotated verification of the signed OAuth state.
//!
//! Production uses the secrets service's in-process
//! `oauth_state::OAuthStateKeyRingAdapter`, which implements both
//! [`ConsentStateSigner`] and [`CallbackStateVerifier`] over one cloneable
//! key-ring handle. The gateway stays generic over those traits; no remote
//! key-ring or state-signing transport is assumed.
//!
//! [`Ed25519StateSigner`] and [`RotatingStateVerifier`] are local fixtures for
//! tests and development only. They are not the production custody path.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use trogonai_proto::connections::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_proto::connections::types::v1alpha1 as types;

use super::super::callback::{CallbackStateVerifier, VerifiedCallbackState};
use crate::consent_redirect::{ConsentStateAudience, ConsentStateClaims, ConsentStateSigner};

const STATE_MAGIC: &[u8; 4] = b"tcs1";
const STATE_DOMAIN: &[u8] = b"trogon.connector.oauth.state.v1";
const SIGNATURE_LEN: usize = 64;
const MAX_STATE_TOKEN_LEN: usize = 4096;
const MAX_COMPONENT_LEN: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StateCodecError {
    #[error("state claim is invalid: {0}")]
    InvalidClaim(&'static str),
    #[error("state token is too long")]
    TooLong,
    #[error("state token is malformed")]
    Malformed,
    #[error("state signing key version does not match the signer")]
    VersionMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StateKeyError {
    #[error("state signing key version must be greater than zero")]
    Version,
    #[error("state signing key bytes are invalid")]
    Key,
    #[error("state signing key version already holds a different key")]
    Conflict,
}

/// Private state-signing key held by the secrets service.
#[derive(Clone)]
pub struct StateSigningKey {
    version: u32,
    signing: SigningKey,
}

impl StateSigningKey {
    pub fn from_seed(version: u32, seed: [u8; 32]) -> Result<Self, StateKeyError> {
        if version == 0 {
            return Err(StateKeyError::Version);
        }
        Ok(Self {
            version,
            signing: SigningKey::from_bytes(&seed),
        })
    }

    pub const fn version(&self) -> u32 {
        self.version
    }

    pub fn verifying_key(&self) -> StateVerifyingKey {
        StateVerifyingKey {
            version: self.version,
            verifying: self.signing.verifying_key(),
        }
    }
}

/// Public state-verification key the connections service may hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateVerifyingKey {
    version: u32,
    verifying: VerifyingKey,
}

impl StateVerifyingKey {
    pub fn from_bytes(version: u32, bytes: [u8; 32]) -> Result<Self, StateKeyError> {
        if version == 0 {
            return Err(StateKeyError::Version);
        }
        let verifying = VerifyingKey::from_bytes(&bytes).map_err(|_| StateKeyError::Key)?;
        Ok(Self { version, verifying })
    }

    pub const fn version(&self) -> u32 {
        self.version
    }
}

/// Verification keys by version. Revocation is separate from removal so an
/// operator can prove a compromised version is refused even if it is still
/// configured.
#[derive(Clone, Debug, Default)]
pub struct StateKeyring {
    keys: BTreeMap<u32, VerifyingKey>,
    revoked: BTreeSet<u32>,
}

impl StateKeyring {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: StateVerifyingKey) -> Result<(), StateKeyError> {
        if key.version == 0 {
            return Err(StateKeyError::Version);
        }
        if let Some(existing) = self.keys.get(&key.version) {
            if existing != &key.verifying {
                return Err(StateKeyError::Conflict);
            }
            return Ok(());
        }
        self.keys.insert(key.version, key.verifying);
        Ok(())
    }

    pub fn revoke(&mut self, version: u32) {
        self.revoked.insert(version);
    }

    fn key(&self, version: u32) -> Option<&VerifyingKey> {
        if self.revoked.contains(&version) {
            return None;
        }
        self.keys.get(&version)
    }
}

/// Local fixture signer. Production signing belongs to the secrets service's
/// `OAuthStateKeyRingAdapter`.
#[derive(Clone)]
pub struct Ed25519StateSigner {
    key: StateSigningKey,
}

impl Ed25519StateSigner {
    pub const fn new(key: StateSigningKey) -> Self {
        Self { key }
    }

    pub fn verifying_key(&self) -> StateVerifyingKey {
        self.key.verifying_key()
    }
}

impl ConsentStateSigner for Ed25519StateSigner {
    type Error = StateCodecError;

    async fn sign_state(&self, claims: ConsentStateClaims) -> Result<String, Self::Error> {
        if claims.signing_key_version.value != self.key.version {
            return Err(StateCodecError::VersionMismatch);
        }
        let body = encode_body(&claims)?;
        let mut signing_input = Vec::with_capacity(STATE_DOMAIN.len() + body.len());
        signing_input.extend_from_slice(STATE_DOMAIN);
        signing_input.extend_from_slice(&body);
        let signature = self.key.signing.sign(&signing_input);
        let mut token = body;
        token.extend_from_slice(&signature.to_bytes());
        let encoded = URL_SAFE_NO_PAD.encode(token);
        if encoded.len() > MAX_STATE_TOKEN_LEN {
            return Err(StateCodecError::TooLong);
        }
        Ok(encoded)
    }
}

/// Local fixture verifier. Production verification belongs to the secrets
/// service's `OAuthStateKeyRingAdapter`.
#[derive(Clone)]
pub struct RotatingStateVerifier {
    keyring: StateKeyring,
    audience: ConsentStateAudience,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl RotatingStateVerifier {
    pub fn new(keyring: StateKeyring, audience: ConsentStateAudience) -> Self {
        Self {
            keyring,
            audience,
            clock: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs() as i64)
                    .unwrap_or_default()
            }),
        }
    }

    #[must_use]
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Returns `None` for every malformed, expired, mis-audienced, unknown-key
    /// or revoked-key state. The caller answers all of them identically.
    pub fn verify_token(&self, token: &str) -> Option<VerifiedCallbackState> {
        if token.is_empty() || token.len() > MAX_STATE_TOKEN_LEN {
            return None;
        }
        let decoded = URL_SAFE_NO_PAD.decode(token).ok()?;
        let (body, signature_bytes) = decoded.split_at_checked(decoded.len().checked_sub(SIGNATURE_LEN)?)?;
        let signature_bytes: [u8; SIGNATURE_LEN] = signature_bytes.try_into().ok()?;
        let signature = Signature::from_bytes(&signature_bytes);
        let parsed = ParsedState::parse(body)?;
        let key = self.keyring.key(parsed.version)?;
        let mut signing_input = Vec::with_capacity(STATE_DOMAIN.len() + body.len());
        signing_input.extend_from_slice(STATE_DOMAIN);
        signing_input.extend_from_slice(body);
        key.verify(&signing_input, &signature).ok()?;
        if parsed.environment != self.audience.environment.as_bytes()
            || parsed.callback_host != self.audience.callback_host.as_bytes()
        {
            return None;
        }
        if (self.clock)() >= parsed.expires_at_seconds {
            return None;
        }
        let attempt_id = std::str::from_utf8(parsed.attempt_id).ok()?;
        let nonce_id = std::str::from_utf8(parsed.nonce_id).ok()?;
        if attempt_id.is_empty() || nonce_id.is_empty() {
            return None;
        }
        Some(VerifiedCallbackState {
            attempt_id: types::AuthorizationAttemptId {
                value: attempt_id.to_owned(),
            },
            state_nonce_id: attempts_v1::StateNonceId {
                value: nonce_id.to_owned(),
            },
            state_signing_version: attempts_v1::StateSigningKeyVersion { value: parsed.version },
        })
    }
}

impl CallbackStateVerifier for RotatingStateVerifier {
    type Error = Infallible;

    async fn verify(&self, state: &str) -> Result<Option<VerifiedCallbackState>, Self::Error> {
        Ok(self.verify_token(state))
    }
}

/// Holds one cloneable state-authority handle for both consent signing and
/// callback verification.
///
/// Clone the secrets service's `OAuthStateKeyRingAdapter` into this assembly so
/// rotation and revocation are shared by construction. The adapter selects the
/// key ring for the authenticated tenant, so the tenant never enters the state
/// token.
#[derive(Clone)]
pub struct SharedStateAuthority<T> {
    signer: T,
    verifier: T,
}

impl<T: Clone> SharedStateAuthority<T> {
    pub fn new(handle: T) -> Self {
        Self {
            signer: handle.clone(),
            verifier: handle,
        }
    }

    pub fn signer(&self) -> T {
        self.signer.clone()
    }

    pub fn verifier(&self) -> T {
        self.verifier.clone()
    }

    /// Binds the cloned verifier to the authenticated tenant.
    pub fn tenant_verifier(&self, tenant_account_id: impl Into<String>) -> SingleTenantStateAuthority<T> {
        SingleTenantStateAuthority::new(tenant_account_id, self.verifier.clone())
    }

    pub fn into_parts(self) -> (T, T) {
        (self.signer, self.verifier)
    }
}

/// Selects the state verifier for the authenticated tenant.
///
/// The state token deliberately carries no tenant. The gateway must choose the
/// tenant's key ring from the verified session, never from callback input.
pub trait CallbackStateAuthority {
    type Error: std::error::Error + Send + Sync + 'static;

    fn verify_for(
        &self,
        tenant_account_id: &str,
        state: &str,
    ) -> impl Future<Output = Result<Option<VerifiedCallbackState>, Self::Error>> + Send;
}

/// One tenant's state authority.
#[derive(Clone)]
pub struct SingleTenantStateAuthority<V> {
    tenant_account_id: String,
    verifier: V,
}

impl<V> SingleTenantStateAuthority<V> {
    pub fn new(tenant_account_id: impl Into<String>, verifier: V) -> Self {
        Self {
            tenant_account_id: tenant_account_id.into(),
            verifier,
        }
    }
}

impl<V> CallbackStateAuthority for SingleTenantStateAuthority<V>
where
    V: CallbackStateVerifier + Sync,
{
    type Error = V::Error;

    async fn verify_for(
        &self,
        tenant_account_id: &str,
        state: &str,
    ) -> Result<Option<VerifiedCallbackState>, Self::Error> {
        if tenant_account_id != self.tenant_account_id {
            return Ok(None);
        }
        self.verifier.verify(state).await
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TenantStateAuthorityError {
    #[error("tenant account id is invalid")]
    Tenant,
    #[error("a state authority is already registered for tenant '{0}'")]
    DuplicateTenant(String),
}

/// Tenant-keyed state authorities for a multi-tenant gateway.
#[derive(Clone)]
pub struct TenantStateAuthorities<V> {
    verifiers: BTreeMap<String, V>,
}

impl<V> Default for TenantStateAuthorities<V> {
    fn default() -> Self {
        Self {
            verifiers: BTreeMap::new(),
        }
    }
}

impl<V> TenantStateAuthorities<V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &mut self,
        tenant_account_id: impl Into<String>,
        verifier: V,
    ) -> Result<(), TenantStateAuthorityError> {
        let tenant_account_id = tenant_account_id.into();
        if tenant_account_id.is_empty() || tenant_account_id.chars().any(char::is_control) {
            return Err(TenantStateAuthorityError::Tenant);
        }
        if self.verifiers.contains_key(&tenant_account_id) {
            return Err(TenantStateAuthorityError::DuplicateTenant(tenant_account_id));
        }
        self.verifiers.insert(tenant_account_id, verifier);
        Ok(())
    }
}

impl<V> CallbackStateAuthority for TenantStateAuthorities<V>
where
    V: CallbackStateVerifier + Sync,
{
    type Error = V::Error;

    async fn verify_for(
        &self,
        tenant_account_id: &str,
        state: &str,
    ) -> Result<Option<VerifiedCallbackState>, Self::Error> {
        let Some(verifier) = self.verifiers.get(tenant_account_id) else {
            return Ok(None);
        };
        verifier.verify(state).await
    }
}

struct ParsedState<'a> {
    version: u32,
    expires_at_seconds: i64,
    attempt_id: &'a [u8],
    nonce_id: &'a [u8],
    environment: &'a [u8],
    callback_host: &'a [u8],
}

impl<'a> ParsedState<'a> {
    fn parse(body: &'a [u8]) -> Option<Self> {
        let mut cursor = body;
        let magic = take(&mut cursor, STATE_MAGIC.len())?;
        if magic != STATE_MAGIC {
            return None;
        }
        let version = u32::from_be_bytes(take(&mut cursor, 4)?.try_into().ok()?);
        if version == 0 {
            return None;
        }
        let expires_at_seconds = i64::from_be_bytes(take(&mut cursor, 8)?.try_into().ok()?);
        let _nanos = i32::from_be_bytes(take(&mut cursor, 4)?.try_into().ok()?);
        let attempt_id = take_component(&mut cursor)?;
        let nonce_id = take_component(&mut cursor)?;
        let environment = take_component(&mut cursor)?;
        let callback_host = take_component(&mut cursor)?;
        if !cursor.is_empty() {
            return None;
        }
        Some(Self {
            version,
            expires_at_seconds,
            attempt_id,
            nonce_id,
            environment,
            callback_host,
        })
    }
}

fn encode_body(claims: &ConsentStateClaims) -> Result<Vec<u8>, StateCodecError> {
    if claims.signing_key_version.value == 0 {
        return Err(StateCodecError::InvalidClaim("signing key version"));
    }
    if claims.attempt_id.value.is_empty() {
        return Err(StateCodecError::InvalidClaim("attempt id"));
    }
    if claims.nonce_id.value.is_empty() {
        return Err(StateCodecError::InvalidClaim("nonce id"));
    }
    if claims.audience.environment.is_empty() || claims.audience.callback_host.is_empty() {
        return Err(StateCodecError::InvalidClaim("audience"));
    }
    let mut body = Vec::new();
    body.extend_from_slice(STATE_MAGIC);
    body.extend_from_slice(&claims.signing_key_version.value.to_be_bytes());
    body.extend_from_slice(&claims.expires_at.seconds.to_be_bytes());
    body.extend_from_slice(&claims.expires_at.nanos.to_be_bytes());
    put_component(&mut body, claims.attempt_id.value.as_bytes())?;
    put_component(&mut body, claims.nonce_id.value.as_bytes())?;
    put_component(&mut body, claims.audience.environment.as_bytes())?;
    put_component(&mut body, claims.audience.callback_host.as_bytes())?;
    Ok(body)
}

fn put_component(body: &mut Vec<u8>, value: &[u8]) -> Result<(), StateCodecError> {
    let len = u16::try_from(value.len()).map_err(|_| StateCodecError::TooLong)?;
    if value.len() > MAX_COMPONENT_LEN {
        return Err(StateCodecError::TooLong);
    }
    body.extend_from_slice(&len.to_be_bytes());
    body.extend_from_slice(value);
    Ok(())
}

fn take<'a>(cursor: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (head, tail) = cursor.split_at_checked(len)?;
    *cursor = tail;
    Some(head)
}

fn take_component<'a>(cursor: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = u16::from_be_bytes(take(cursor, 2)?.try_into().ok()?) as usize;
    if len > MAX_COMPONENT_LEN {
        return None;
    }
    take(cursor, len)
}
