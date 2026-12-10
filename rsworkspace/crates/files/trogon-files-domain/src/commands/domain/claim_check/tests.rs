use super::*;
use crate::commands::domain::{ProviderFileRef, SlackFileRef, TenantAccount};

fn import_id(file_id: &str) -> FileImportId {
    FileImportId::derive(
        &TenantAccount::new("tenant-a").unwrap(),
        &ProviderFileRef::SlackFile(SlackFileRef::new("T1", file_id, None).unwrap()),
    )
}

fn attempt(value: u32) -> AttemptNumber {
    AttemptNumber::new(value).unwrap()
}

#[test]
fn delivery_names_lie_under_their_attempt() {
    let id = import_id("F1");
    let locator = StorageLocator::for_delivery(&id, attempt(2), Uuid::now_v7());
    assert!(locator.as_str().starts_with(&format!("imports/{id}/2/")));
    assert!(locator.names_attempt(&id, attempt(2)));
    assert!(!locator.names_attempt(&id, attempt(1)));
    assert!(!locator.names_attempt(&import_id("F2"), attempt(2)));
}

#[test]
fn names_outside_the_attempt_prefix_are_not_the_attempts() {
    let id = import_id("F1");
    for value in [
        format!("imports/{id}/2/"),
        format!("imports/{id}/2/a/b"),
        format!("imports/{id}/20/a"),
        format!("other/{id}/2/a"),
    ] {
        assert!(
            !StorageLocator::new(value.clone())
                .unwrap()
                .names_attempt(&id, attempt(2)),
            "{value}"
        );
    }
}

#[test]
fn claim_checks_roundtrip_through_proto() {
    let claim_check = ClaimCheck::new(
        StorageLocator::new("imports/x/1/n").unwrap(),
        Sha256Digest::new([7; 32]),
    );
    assert_eq!(ClaimCheck::try_from(&claim_check.to_proto()).unwrap(), claim_check);
}

#[test]
fn claim_checks_need_a_sha256_digest() {
    let mut proto = ClaimCheck::new(
        StorageLocator::new("imports/x/1/n").unwrap(),
        Sha256Digest::new([7; 32]),
    )
    .to_proto();
    proto.digest.get_or_insert_default().value.truncate(31);
    assert_eq!(
        ClaimCheck::try_from(&proto),
        Err(ClaimCheckError::DigestLength { len: 31 })
    );
    proto.digest.get_or_insert_default().algorithm = "md5".to_string();
    assert!(matches!(
        ClaimCheck::try_from(&proto),
        Err(ClaimCheckError::UnsupportedAlgorithm { .. })
    ));
}
