#![allow(clippy::unwrap_used)]

use crate::{
    BindingVersion, KeyAdmission, KeyBackendLifecycle, KeyCapability, KeyPurpose, KeyState, KeyUseDenialReason,
    ResourceId, ResourceTypeId, TenantId,
};

use super::*;

struct View(KeyBinding);

impl KeyAdmissionView for View {
    async fn binding(&self, _: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        Ok(self.0.clone())
    }
}

struct Fixture {
    key: KeyRef,
    binding: AuthenticatedBinding,
}

impl Fixture {
    fn new() -> Self {
        Self {
            key: KeyRef::new("tenant-wrap-key").unwrap(),
            binding: AuthenticatedBinding::new(
                TenantId::new("tenant").unwrap(),
                ResourceTypeId::new("connection").unwrap(),
                ResourceId::new("connection-fixture").unwrap(),
                KeyPurpose::new("credential").unwrap(),
                BindingVersion::new(1).unwrap(),
            ),
        }
    }

    fn view(&self, key: KeyRef, state: KeyState, admission: KeyAdmission, lifecycle: KeyBackendLifecycle) -> View {
        self.view_with(key, state, admission, lifecycle, KeyCapability::EnvelopeWrapping)
    }

    fn view_with(
        &self,
        key: KeyRef,
        state: KeyState,
        admission: KeyAdmission,
        lifecycle: KeyBackendLifecycle,
        capability: KeyCapability,
    ) -> View {
        View(KeyBinding::new(
            key,
            self.binding.tenant().clone(),
            self.binding.purpose().clone(),
            state,
            admission,
            lifecycle,
            vec![capability],
        ))
    }
}

#[tokio::test]
async fn current_record_for_a_different_key_cannot_authorize_the_requested_key() {
    let fixture = Fixture::new();
    let other = fixture.view(
        KeyRef::new("another-key").unwrap(),
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    );
    assert_eq!(
        authorize_key_use(&other, &fixture.key, &fixture.binding, KeyUsage::Unwrap).await,
        Err(KeyOperationError::BindingMismatch)
    );
}

#[tokio::test]
async fn lifecycle_pause_and_key_state_refuse_use_in_order() {
    let fixture = Fixture::new();
    for (state, admission, lifecycle, reason) in [
        (
            KeyState::Active,
            KeyAdmission::Paused,
            KeyBackendLifecycle::Retired,
            KeyUseDenialReason::BackendNotActive,
        ),
        (
            KeyState::Destroyed,
            KeyAdmission::Paused,
            KeyBackendLifecycle::Active,
            KeyUseDenialReason::BackendPaused,
        ),
        (
            KeyState::Destroyed,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::Active,
            KeyUseDenialReason::KeyState,
        ),
    ] {
        let view = fixture.view(fixture.key.clone(), state, admission, lifecycle);
        assert_eq!(
            authorize_key_use(&view, &fixture.key, &fixture.binding, KeyUsage::Unwrap).await,
            Err(KeyOperationError::KeyUseDenied(reason))
        );
    }
}

#[tokio::test]
async fn decrypt_only_admits_unwrap_and_refuses_wrap() {
    let fixture = Fixture::new();
    let view = fixture.view(
        fixture.key.clone(),
        KeyState::DecryptOnly,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    );
    assert_eq!(
        authorize_key_use(&view, &fixture.key, &fixture.binding, KeyUsage::Unwrap).await,
        Ok(())
    );
    assert_eq!(
        authorize_key_use(&view, &fixture.key, &fixture.binding, KeyUsage::Wrap).await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState))
    );
}

#[tokio::test]
async fn a_key_is_used_only_for_the_capability_it_declares() {
    let fixture = Fixture::new();
    let wrapping = fixture.view(
        fixture.key.clone(),
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    );
    let signing = fixture.view_with(
        fixture.key.clone(),
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        KeyCapability::JwsSigning,
    );
    for usage in [KeyUsage::Sign, KeyUsage::PublishVerificationKeys] {
        assert_eq!(
            authorize_key_use(&wrapping, &fixture.key, &fixture.binding, usage).await,
            Err(KeyOperationError::UnsupportedCapability)
        );
        assert_eq!(
            authorize_key_use(&signing, &fixture.key, &fixture.binding, usage).await,
            Ok(())
        );
    }
    for usage in [KeyUsage::Wrap, KeyUsage::Unwrap] {
        assert_eq!(
            authorize_key_use(&signing, &fixture.key, &fixture.binding, usage).await,
            Err(KeyOperationError::UnsupportedCapability)
        );
    }
}

#[tokio::test]
async fn a_verify_only_signing_key_publishes_its_keys_and_refuses_to_sign() {
    let fixture = Fixture::new();
    let view = fixture.view_with(
        fixture.key.clone(),
        KeyState::DecryptOnly,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        KeyCapability::JwsSigning,
    );
    assert_eq!(
        authorize_key_use(&view, &fixture.key, &fixture.binding, KeyUsage::PublishVerificationKeys).await,
        Ok(())
    );
    assert_eq!(
        authorize_key_use(&view, &fixture.key, &fixture.binding, KeyUsage::Sign).await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState))
    );
}
