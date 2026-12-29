#![allow(clippy::unwrap_used)]

use nkeys::KeyPair;
use trogon_decider_nats::require_protected_history;

use super::*;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

#[test]
fn approval_stream_config_is_protected_history_for_one_literal_tenant() {
    let account = tenant();
    let config = approval_stream_config(&account);
    require_protected_history(&config).unwrap();
    assert_eq!(config.name, APPROVAL_STREAM);
    assert_eq!(config.subjects, vec![approval_subjects(&account)]);
    assert!(
        config
            .subjects
            .iter()
            .all(|subject| subject.starts_with(account.as_str())),
        "MSG.GET is stream-wide; keep one literal broker tenant"
    );
    assert!(
        !config
            .subjects
            .iter()
            .any(|subject| subject.starts_with("*.") || subject == ">")
    );
}

#[test]
fn approval_stream_config_isolates_tenants_by_subject_filter() {
    let left = tenant();
    let right = tenant();
    assert_ne!(left, right);
    assert_ne!(
        approval_stream_config(&left).subjects,
        approval_stream_config(&right).subjects
    );
}
