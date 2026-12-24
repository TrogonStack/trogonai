use super::{
    TestAdmission, TestKeyState,
    test_admission::{check_admission, check_binding_and_state},
};
use crate::{
    AuthenticatedBinding, JwsAlgorithm, JwsSignature, KeyOperationError, KeyPurpose, KeyRef, KeyUseDenialReason,
    KeyVersion, ReadVerificationKeys, SignJws, SigningInput, TenantId, VerificationKey,
};
use aws_lc_rs::{
    encoding::AsDer,
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use std::{collections::BTreeMap, sync::Mutex, time::SystemTime};

struct SigningKey {
    tenant: TenantId,
    purpose: KeyPurpose,
    state: TestKeyState,
    versions: Vec<(SystemTime, EcdsaKeyPair)>,
}

struct SigningStore {
    keys: BTreeMap<KeyRef, SigningKey>,
    admission: TestAdmission,
}

// Test-only ES256 fixture with provider-style versions: rotation adds a
// version and every version keeps signing until the caller stops naming it.
pub struct InMemorySigningKeys {
    store: Mutex<SigningStore>,
}

impl Default for InMemorySigningKeys {
    fn default() -> Self {
        Self {
            store: Mutex::new(SigningStore {
                keys: BTreeMap::new(),
                admission: TestAdmission::Enabled,
            }),
        }
    }
}

impl InMemorySigningKeys {
    pub fn install_key(
        &self,
        key: KeyRef,
        tenant: TenantId,
        purpose: KeyPurpose,
        created_at: SystemTime,
    ) -> Result<(), KeyOperationError> {
        let mut store = self.store.lock().map_err(|_| KeyOperationError::InternalFailure)?;
        if store.keys.contains_key(&key) {
            return Err(KeyOperationError::InternalFailure);
        }
        store.keys.insert(
            key,
            SigningKey {
                tenant,
                purpose,
                state: TestKeyState::Active,
                versions: vec![(created_at, generate()?)],
            },
        );
        Ok(())
    }

    /// Adds a version, as a provider rotation does, and returns it.
    pub fn rotate(&self, key: &KeyRef, created_at: SystemTime) -> Result<KeyVersion, KeyOperationError> {
        let mut store = self.store.lock().map_err(|_| KeyOperationError::InternalFailure)?;
        let entry = store
            .keys
            .get_mut(key)
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
        entry.versions.push((created_at, generate()?));
        version(entry.versions.len())
    }

    pub fn set_admission(&self, admission: TestAdmission) -> Result<(), KeyOperationError> {
        self.store
            .lock()
            .map_err(|_| KeyOperationError::InternalFailure)?
            .admission = admission;
        Ok(())
    }

    pub fn set_key_state(&self, key: &KeyRef, state: TestKeyState) -> Result<(), KeyOperationError> {
        self.store
            .lock()
            .map_err(|_| KeyOperationError::InternalFailure)?
            .keys
            .get_mut(key)
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?
            .state = state;
        Ok(())
    }

    fn with_key<T>(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
        permitted: &[TestKeyState],
        action: impl FnOnce(&SigningKey) -> Result<T, KeyOperationError>,
    ) -> Result<T, KeyOperationError> {
        let store = self.store.lock().map_err(|_| KeyOperationError::InternalFailure)?;
        check_admission(store.admission)?;
        let entry = store
            .keys
            .get(key)
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
        check_binding_and_state(&entry.tenant, &entry.purpose, binding, permitted.contains(&entry.state))?;
        action(entry)
    }
}

fn generate() -> Result<EcdsaKeyPair, KeyOperationError> {
    EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).map_err(|_| KeyOperationError::InternalFailure)
}

fn version(count: usize) -> Result<KeyVersion, KeyOperationError> {
    let count = u32::try_from(count).map_err(|_| KeyOperationError::InternalFailure)?;
    KeyVersion::new(count).map_err(|_| KeyOperationError::InternalFailure)
}

impl SignJws for InMemorySigningKeys {
    type Error = KeyOperationError;

    async fn sign_jws(
        &self,
        key: &KeyRef,
        version: KeyVersion,
        input: &SigningInput,
        binding: &AuthenticatedBinding,
    ) -> Result<JwsSignature, Self::Error> {
        self.with_key(key, binding, &[TestKeyState::Active], |entry| {
            let index = usize::try_from(version.get() - 1).map_err(|_| KeyOperationError::InternalFailure)?;
            let (_, pair) = entry
                .versions
                .get(index)
                .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))?;
            let signature = pair
                .sign(&SystemRandom::new(), input.as_bytes())
                .map_err(|_| KeyOperationError::InternalFailure)?;
            JwsSignature::new(JwsAlgorithm::Es256, version, signature.as_ref().to_vec())
                .map_err(|_| KeyOperationError::InternalFailure)
        })
    }
}

impl ReadVerificationKeys for InMemorySigningKeys {
    type Error = KeyOperationError;

    async fn verification_keys(
        &self,
        key: &KeyRef,
        binding: &AuthenticatedBinding,
    ) -> Result<Vec<VerificationKey>, Self::Error> {
        self.with_key(
            key,
            binding,
            &[TestKeyState::Active, TestKeyState::DecryptOnly],
            |entry| {
                entry
                    .versions
                    .iter()
                    .enumerate()
                    .map(|(index, (created_at, pair))| {
                        let spki = pair
                            .public_key()
                            .as_der()
                            .map_err(|_| KeyOperationError::InternalFailure)?;
                        Ok(VerificationKey::new(
                            version(index + 1)?,
                            JwsAlgorithm::Es256,
                            spki.as_ref().to_vec(),
                            *created_at,
                        ))
                    })
                    .collect()
            },
        )
    }
}
