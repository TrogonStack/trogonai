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
        View(KeyBinding::new(
            key,
            self.binding.tenant().clone(),
            self.binding.purpose().clone(),
            state,
            admission,
            lifecycle,
            vec![KeyCapability::EnvelopeWrapping],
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
