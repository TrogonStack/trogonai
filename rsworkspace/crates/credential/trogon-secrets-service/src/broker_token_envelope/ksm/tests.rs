use super::*;

#[test]
fn ksm_errors_keep_denial_distinct_from_unavailability() {
    assert_eq!(
        KsmErrorClass::category(&KeyOperationError::ProviderUnavailable),
        KsmErrorCategory::Unavailable
    );
    assert_eq!(
        KsmErrorClass::category(&KeyOperationError::KeyUseDenied(
            trogon_key_management::KeyUseDenialReason::ProviderDenied
        )),
        KsmErrorCategory::Denied
    );
    assert_eq!(
        KsmErrorClass::category(&KeyOperationError::IntegrityFailure),
        KsmErrorCategory::Integrity
    );
}

#[test]
fn aad_binds_tenant_store_secret_purpose_and_generation() {
    let binding = TokenSetSealBinding {
        tenant_id: trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId {
            value: "tenant-node".to_owned(),
        },
        secret_ref: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef { id: "a".repeat(43) },
        purpose: CredentialPurpose::Live,
        bundle_generation: 7,
    };
    let aad = token_set_aad(&binding).expect("aad");
    let mut expected = LengthPrefixed::default();
    expected
        .push(b"trogon/sealing/token-set/v1")
        .unwrap()
        .push(b"tenant-node")
        .unwrap()
        .push(TOKEN_SET_STORE.as_bytes())
        .unwrap()
        .push(binding.secret_ref.id.as_bytes())
        .unwrap()
        .push(b"live")
        .unwrap()
        .push_raw(&7u64.to_be_bytes());
    assert_eq!(aad, expected.as_bytes());
}
