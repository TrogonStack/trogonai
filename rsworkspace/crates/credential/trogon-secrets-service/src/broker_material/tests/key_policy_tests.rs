use trogon_key_management::{
    KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyOperationError, KeyRef,
    KeyState, KeyUseDenialReason, TenantId,
};

use super::*;

fn key() -> KeyRef {
    KeyRef::new("key-1").expect("key")
}

struct FakeView {
    binding: Result<KeyBinding, KeyOperationError>,
}

impl KeyAdmissionView for FakeView {
    async fn binding(&self, _key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        self.binding.clone()
    }
}

fn binding(state: KeyState) -> KeyBinding {
    KeyBinding::new(
        key(),
        TenantId::new("tenant-node").expect("tenant"),
        trogon_key_management::KeyPurpose::new("sealing").expect("purpose"),
        state,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        vec![KeyCapability::EnvelopeWrapping],
    )
}

fn request() -> KeyPolicyRequest {
    KeyPolicyRequest {
        tenant_id: tenant(),
        acquisition_ref: AcquisitionRef::default(),
        credential_operation_id: CredentialOperationId {
            value: "operation".to_owned(),
        },
        credential_generation: 1,
        correlation_id: correlation(),
    }
}

fn policy(view: FakeView) -> KeyManagementKeyPolicy<FakeView, StaticSealingKeyRefs> {
    KeyManagementKeyPolicy::new(view, StaticSealingKeyRefs::new(vec![key()]))
}

#[tokio::test]
async fn an_active_wrapping_key_is_eligible() {
    let policy = policy(FakeView {
        binding: Ok(binding(KeyState::Active)),
    });
    assert_eq!(
        policy.recheck(request()).await.expect("decision"),
        KeyPolicyDecision::Eligible
    );
}

#[tokio::test]
async fn a_decrypt_only_key_may_still_open_an_existing_envelope() {
    let policy = policy(FakeView {
        binding: Ok(binding(KeyState::DecryptOnly)),
    });
    assert_eq!(
        policy.recheck(request()).await.expect("decision"),
        KeyPolicyDecision::Eligible
    );
}

#[tokio::test]
async fn a_destroyed_key_denies() {
    let policy = policy(FakeView {
        binding: Ok(binding(KeyState::Destroyed)),
    });
    assert_eq!(
        policy.recheck(request()).await.expect("decision"),
        KeyPolicyDecision::Denied
    );
}

#[tokio::test]
async fn an_unavailable_backend_is_not_a_denial() {
    let policy = policy(FakeView {
        binding: Err(KeyOperationError::ProviderUnavailable),
    });
    assert_eq!(
        policy.recheck(request()).await.unwrap_err(),
        KeyPolicyError::Unavailable
    );
}

#[tokio::test]
async fn an_unknown_key_is_denied() {
    let policy = policy(FakeView {
        binding: Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)),
    });
    assert_eq!(
        policy.recheck(request()).await.expect("decision"),
        KeyPolicyDecision::Denied
    );
}

#[tokio::test]
async fn an_empty_key_set_fails_closed() {
    let policy = KeyManagementKeyPolicy::new(
        FakeView {
            binding: Ok(binding(KeyState::Active)),
        },
        StaticSealingKeyRefs::new(Vec::new()),
    );
    assert_eq!(
        policy.recheck(request()).await.unwrap_err(),
        KeyPolicyError::Unavailable
    );
}

struct SplitKeyView;

impl KeyAdmissionView for SplitKeyView {
    async fn binding(&self, key_ref: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        if key_ref == &key() {
            return Ok(binding(KeyState::Active));
        }
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused))
    }
}

#[tokio::test]
async fn an_eligible_platform_key_cannot_override_a_customer_key_veto() {
    let customer_key = KeyRef::new("customer-key").expect("key");
    let policy = KeyManagementKeyPolicy::new(SplitKeyView, StaticSealingKeyRefs::new(vec![key(), customer_key]));

    assert_eq!(
        policy.recheck(request()).await.expect("decision"),
        KeyPolicyDecision::Denied
    );
}

#[tokio::test]
async fn a_binding_for_another_key_cannot_authorize_use() {
    let other_key = KeyRef::new("other-key").expect("key");
    let policy = KeyManagementKeyPolicy::new(
        FakeView {
            binding: Ok(binding(KeyState::Active)),
        },
        StaticSealingKeyRefs::new(vec![other_key]),
    );

    assert_eq!(
        policy.recheck(request()).await.expect("decision"),
        KeyPolicyDecision::Denied
    );
}
