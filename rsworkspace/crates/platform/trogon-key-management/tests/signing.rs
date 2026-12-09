#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::{Duration, SystemTime};

use trogon_key_management::test_support::{
    InMemorySigningKeys, SigningConformanceError, TestAdmission, TestKeyState, check_signing_conformance,
};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, JwsAlgorithm, JwsSignature, KeyOperationError, KeyPurpose, KeyRef,
    KeyUseDenialReason, KeyVersion, ReadVerificationKeys, ResourceId, ResourceTypeId, SignJws, SigningInput, TenantId,
    constants::MAX_SIGNING_INPUT_BYTES,
};

fn binding(tenant: &str, purpose: &str) -> AuthenticatedBinding {
    AuthenticatedBinding::new(
        TenantId::new(tenant).unwrap(),
        ResourceTypeId::new("workload-grant-issuer").unwrap(),
        ResourceId::new("issuer-a").unwrap(),
        KeyPurpose::new(purpose).unwrap(),
        BindingVersion::new(1).unwrap(),
    )
}

fn input() -> SigningInput {
    SigningInput::new(b"header.payload".to_vec()).unwrap()
}

fn fixture() -> (InMemorySigningKeys, KeyRef, KeyRef, AuthenticatedBinding) {
    let keys = InMemorySigningKeys::default();
    let context = binding("tenant-a", "grant-signing");
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    for name in ["key-a", "key-b"] {
        keys.install_key(
            KeyRef::new(name).unwrap(),
            context.tenant().clone(),
            context.purpose().clone(),
            start,
        )
        .unwrap();
    }
    (
        keys,
        KeyRef::new("key-a").unwrap(),
        KeyRef::new("key-b").unwrap(),
        context,
    )
}

#[tokio::test]
async fn the_in_memory_signer_conforms_before_and_after_rotation() {
    let (keys, key, other, context) = fixture();
    let other_binding = binding("tenant-b", "grant-signing");
    check_signing_conformance(&keys, &key, &other, &context, &other_binding, |e| *e)
        .await
        .unwrap();
    let rotated_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_086_400);
    assert_eq!(keys.rotate(&key, rotated_at).unwrap(), KeyVersion::new(2).unwrap());
    check_signing_conformance(&keys, &key, &other, &context, &other_binding, |e| *e)
        .await
        .unwrap();
    let published = keys.verification_keys(&key, &context).await.unwrap();
    assert_eq!(published.len(), 2);
    assert_eq!(published[1].created_at(), rotated_at);
}

#[tokio::test]
async fn a_fixture_that_differs_only_in_resource_proves_nothing() {
    let (keys, key, other, context) = fixture();
    let same_scope = AuthenticatedBinding::new(
        context.tenant().clone(),
        ResourceTypeId::new("workload-grant-issuer").unwrap(),
        ResourceId::new("issuer-b").unwrap(),
        context.purpose().clone(),
        BindingVersion::new(1).unwrap(),
    );
    assert!(matches!(
        check_signing_conformance(&keys, &key, &other, &context, &same_scope, |e| *e).await,
        Err(SigningConformanceError::AliasedFixture)
    ));
}

#[tokio::test]
async fn a_verify_only_key_keeps_publishing_but_stops_signing() {
    let (keys, key, _, context) = fixture();
    keys.set_key_state(&key, TestKeyState::DecryptOnly).unwrap();
    assert_eq!(keys.verification_keys(&key, &context).await.unwrap().len(), 1);
    assert_eq!(
        keys.sign_jws(&key, KeyVersion::new(1).unwrap(), &input(), &context)
            .await
            .unwrap_err(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState)
    );
    keys.set_key_state(&key, TestKeyState::Disabled).unwrap();
    assert_eq!(
        keys.verification_keys(&key, &context).await.unwrap_err(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState)
    );
}

#[tokio::test]
async fn a_paused_backend_refuses_signing_and_publishing() {
    let (keys, key, _, context) = fixture();
    keys.set_admission(TestAdmission::Paused).unwrap();
    let paused = KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused);
    assert_eq!(
        keys.sign_jws(&key, KeyVersion::new(1).unwrap(), &input(), &context)
            .await
            .unwrap_err(),
        paused
    );
    assert_eq!(keys.verification_keys(&key, &context).await.unwrap_err(), paused);
}

#[test]
fn signing_values_reject_out_of_contract_shapes() {
    assert!(KeyVersion::new(0).is_err());
    assert!(SigningInput::new(Vec::new()).is_err());
    assert!(SigningInput::new(vec![b'a'; MAX_SIGNING_INPUT_BYTES]).is_ok());
    assert!(SigningInput::new(vec![b'a'; MAX_SIGNING_INPUT_BYTES + 1]).is_err());
    let version = KeyVersion::new(1).unwrap();
    assert!(JwsSignature::new(JwsAlgorithm::Es256, version, vec![0; 64]).is_ok());
    assert!(JwsSignature::new(JwsAlgorithm::Es256, version, vec![0; 72]).is_err());
}
