use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use aws_lc_rs::hmac;
use zeroize::Zeroizing;

use super::framing::FingerprintInput;
use super::scope::RegistryScope;

/// The currently admitted epoch, key generations and external recovery fence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdmittedKeyRing {
    pub epoch: u64,
    pub write_generation: u32,
    pub accepted_generations: BTreeSet<u32>,
    pub recovery_fence: u64,
}

impl AdmittedKeyRing {
    pub fn new(
        epoch: u64,
        write_generation: u32,
        accepted_generations: BTreeSet<u32>,
        recovery_fence: u64,
    ) -> Result<Self, KeyError> {
        let ring = Self {
            epoch,
            write_generation,
            accepted_generations,
            recovery_fence,
        };
        ring.validate()?;
        Ok(ring)
    }

    pub fn validate(&self) -> Result<(), KeyError> {
        if self.epoch == 0
            || self.write_generation == 0
            || self.recovery_fence == 0
            || self.accepted_generations.is_empty()
            || self.accepted_generations.len() > 2
            || self.accepted_generations.contains(&0)
            || !self.accepted_generations.contains(&self.write_generation)
        {
            return Err(KeyError::InvalidKeyRing);
        }
        Ok(())
    }
}

/// One independently random 256-bit lookup key. The bytes are never exposed
/// and `Debug` is redacted.
#[derive(Clone)]
pub struct AccountIdentityKey(Arc<Zeroizing<[u8; 32]>>);

impl AccountIdentityKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Arc::new(Zeroizing::new(bytes)))
    }

    #[cfg(feature = "connector-authority")]
    pub(crate) fn from_material(bytes: Zeroizing<[u8; 32]>) -> Self {
        Self(Arc::new(bytes))
    }

    pub(crate) fn hmac(&self, frame: &[u8]) -> [u8; 32] {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.0[..]);
        let signature = hmac::sign(&key, frame);
        let mut value = [0u8; 32];
        value.copy_from_slice(signature.as_ref());
        value
    }
}

impl fmt::Debug for AccountIdentityKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccountIdentityKey([REDACTED])")
    }
}

/// The custody-owned lookup key source. Implementations must refuse a
/// generation that is not in the returned admitted set.
pub trait AccountIdentityKeys: Send + Sync + 'static {
    fn admitted(&self, scope: &RegistryScope) -> impl Future<Output = Result<AdmittedKeyRing, KeyError>> + Send;

    fn alias(
        &self,
        scope: &RegistryScope,
        generation: u32,
        input: &FingerprintInput,
    ) -> impl Future<Output = Result<[u8; 32], KeyError>> + Send;
}

/// A fixed deployment snapshot. This is useful only where the deployment
/// itself is the authoritative key source; it does not provide rotation.
#[derive(Clone)]
pub struct StaticAccountIdentityKeys {
    rings: Arc<BTreeMap<RegistryScope, StaticKeyRing>>,
}

#[derive(Clone)]
pub struct StaticKeyRing {
    admitted: AdmittedKeyRing,
    keys: BTreeMap<u32, AccountIdentityKey>,
}

impl StaticKeyRing {
    pub fn new(
        admitted: AdmittedKeyRing,
        keys: impl IntoIterator<Item = (u32, AccountIdentityKey)>,
    ) -> Result<Self, KeyError> {
        admitted.validate()?;
        let keys: BTreeMap<_, _> = keys.into_iter().collect();
        for generation in &admitted.accepted_generations {
            if !keys.contains_key(generation) {
                return Err(KeyError::MissingGeneration(*generation));
            }
        }
        Ok(Self { admitted, keys })
    }
}

impl fmt::Debug for StaticKeyRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticKeyRing")
            .field("admitted", &self.admitted)
            .field("keys", &"<redacted>")
            .finish()
    }
}

impl StaticAccountIdentityKeys {
    pub fn new(rings: impl IntoIterator<Item = (RegistryScope, StaticKeyRing)>) -> Result<Self, KeyError> {
        let mut by_scope = BTreeMap::new();
        for (scope, ring) in rings {
            if by_scope.insert(scope, ring).is_some() {
                return Err(KeyError::DuplicateScope);
            }
        }
        Ok(Self {
            rings: Arc::new(by_scope),
        })
    }
}

impl fmt::Debug for StaticAccountIdentityKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaticAccountIdentityKeys")
            .field("scopes", &self.rings.keys().collect::<Vec<_>>())
            .field("keys", &"<redacted>")
            .finish()
    }
}

impl AccountIdentityKeys for StaticAccountIdentityKeys {
    async fn admitted(&self, scope: &RegistryScope) -> Result<AdmittedKeyRing, KeyError> {
        self.rings
            .get(scope)
            .map(|ring| ring.admitted.clone())
            .ok_or(KeyError::Unavailable)
    }

    async fn alias(
        &self,
        scope: &RegistryScope,
        generation: u32,
        input: &FingerprintInput,
    ) -> Result<[u8; 32], KeyError> {
        let ring = self.rings.get(scope).ok_or(KeyError::Unavailable)?;
        if generation == 0
            || input.lookup_generation != generation
            || !ring.admitted.accepted_generations.contains(&generation)
            || input.boundary.tenant != *scope.tenant()
            || input.boundary.custody_project_id != scope.project()
        {
            return Err(KeyError::Denied);
        }
        let key = ring.keys.get(&generation).ok_or(KeyError::Denied)?;
        Ok(key.hmac(&input.frame().map_err(|_| KeyError::InvalidKeyRing)?))
    }
}

/// Fail-closed stand-in for the missing custody key authority.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableAccountIdentityKeys;

impl AccountIdentityKeys for UnavailableAccountIdentityKeys {
    async fn admitted(&self, _scope: &RegistryScope) -> Result<AdmittedKeyRing, KeyError> {
        Err(KeyError::Unavailable)
    }

    async fn alias(
        &self,
        _scope: &RegistryScope,
        _generation: u32,
        _input: &FingerprintInput,
    ) -> Result<[u8; 32], KeyError> {
        Err(KeyError::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum KeyError {
    #[error("the account-identity key authority is unavailable")]
    Unavailable,
    #[error("the account-identity key ring is invalid")]
    InvalidKeyRing,
    #[error("the account-identity key generation is not admitted")]
    Denied,
    #[error("the account-identity key is compromised")]
    Compromised,
    #[error("the account-identity key generation has no key material")]
    MissingGeneration(u32),
    #[error("the account-identity key scope is duplicated")]
    DuplicateScope,
}
