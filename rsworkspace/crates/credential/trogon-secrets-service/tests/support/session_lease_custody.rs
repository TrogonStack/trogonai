//! In-memory key custody fixtures for the live Session lease issuer.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};

use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    AuthenticatedBinding, Dek, KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability,
    KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUseDenialReason, TenantId, UnwrapDek, WrapDek, WrappedDek,
};
use trogon_secrets_service::broker_token_envelope::{
    CurrentKeyError, CurrentTokenSetKey, HistoricalKey, TenantKeyTier, TenantKeyTierError, TenantKeyTierSource,
    TokenSetKeyHistory,
};
use zeroize::Zeroizing;

fn purpose() -> KeyPurpose {
    KeyPurpose::new("sealing").expect("purpose")
}

fn key(name: &str) -> KeyRef {
    KeyRef::new(name).expect("key ref")
}

#[derive(Clone, Default)]
pub(super) struct FakeHistory {
    pub(super) entries: Arc<Mutex<Vec<HistoricalKey>>>,
}

impl FakeHistory {
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, Vec<HistoricalKey>> {
        self.entries.lock().expect("history lock")
    }
}

impl TokenSetKeyHistory for FakeHistory {
    type Error = Infallible;

    async fn entries(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Vec<HistoricalKey>, Self::Error> {
        Ok(self.entries.lock().expect("history lock").clone())
    }
}

#[derive(Clone, Default)]
pub(super) struct FakeCurrent {
    pub(super) entries: Arc<Mutex<Vec<HistoricalKey>>>,
}

impl CurrentTokenSetKey for FakeCurrent {
    async fn current_key(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Option<KeyRef>, CurrentKeyError> {
        Ok(self
            .entries
            .lock()
            .expect("current lock")
            .last()
            .map(|entry| entry.key_ref.clone()))
    }
}

#[derive(Clone, Default)]
pub(super) struct FakeTiers {
    tiers: Arc<Mutex<BTreeMap<String, TenantKeyTier>>>,
}

impl FakeTiers {
    pub(super) fn insert(&self, key_ref: &KeyRef, tier: TenantKeyTier) {
        self.tiers
            .lock()
            .expect("tier lock")
            .insert(key_ref.as_str().to_owned(), tier);
    }
}

impl TenantKeyTierSource for FakeTiers {
    async fn tier(&self, key_ref: &KeyRef) -> Result<TenantKeyTier, TenantKeyTierError> {
        self.tiers
            .lock()
            .expect("tier lock")
            .get(key_ref.as_str())
            .copied()
            .ok_or(TenantKeyTierError::UnknownKey)
    }
}

#[derive(Clone, Default)]
pub(super) struct FixtureAdmission {
    bindings: Arc<Mutex<BTreeMap<String, KeyBinding>>>,
}

impl FixtureAdmission {
    pub(super) fn insert(&self, binding: KeyBinding) {
        self.bindings
            .lock()
            .expect("binding lock")
            .insert(binding.key_ref().as_str().to_owned(), binding);
    }
}

impl KeyAdmissionView for FixtureAdmission {
    async fn binding(&self, key_ref: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        self.bindings
            .lock()
            .expect("binding lock")
            .get(key_ref.as_str())
            .cloned()
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))
    }
}

#[derive(Clone)]
pub(super) struct SharedKms(pub(super) Arc<InMemoryKeyManagement>);

impl WrapDek for SharedKms {
    type Error = KeyOperationError;

    async fn wrap_dek(
        &self,
        key_ref: &KeyRef,
        dek: Dek,
        binding: &AuthenticatedBinding,
    ) -> Result<WrappedDek, Self::Error> {
        self.0.wrap_dek(key_ref, dek, binding).await
    }
}

impl UnwrapDek for SharedKms {
    type Error = KeyOperationError;

    async fn unwrap_dek(
        &self,
        key_ref: &KeyRef,
        wrapped: &WrappedDek,
        binding: &AuthenticatedBinding,
    ) -> Result<Dek, Self::Error> {
        self.0.unwrap_dek(key_ref, wrapped, binding).await
    }
}

fn historical(generation: u32, key_ref: &KeyRef) -> HistoricalKey {
    HistoricalKey {
        generation: NonZeroU32::new(generation).expect("generation"),
        key_ref: key_ref.clone(),
    }
}

fn key_binding(tenant: &TenantId, key_ref: &KeyRef, state: KeyState) -> KeyBinding {
    KeyBinding::new(
        key_ref.clone(),
        tenant.clone(),
        purpose(),
        state,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        vec![KeyCapability::EnvelopeWrapping],
    )
}

/// Install the platform sealing key for the supplied tenant into the fixture custody adapters.
pub(super) fn install_platform(
    tenant: &TenantId,
    history: &FakeHistory,
    tiers: &FakeTiers,
    admission: &FixtureAdmission,
    kms: &SharedKms,
) -> KeyRef {
    let platform = key("platform-key");
    history.lock().push(historical(1, &platform));
    tiers.insert(&platform, TenantKeyTier::Platform);
    admission.insert(key_binding(tenant, &platform, KeyState::Active));
    kms.0
        .install_key(platform.clone(), tenant.clone(), purpose(), Zeroizing::new([9u8; 32]))
        .expect("install platform");
    platform
}
