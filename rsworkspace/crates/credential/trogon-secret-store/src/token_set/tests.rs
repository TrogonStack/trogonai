use super::*;

fn owner() -> CredentialOwnerId {
    CredentialOwnerId::new("tenant-1").expect("owner")
}

#[test]
fn live_locator_uses_the_token_set_subtree() {
    let locator = TokenSetLocator::live(owner(), TokenSetId::new("live-ref").expect("id"));

    assert_eq!(
        locator.segments(),
        vec!["trogonai", "tenant-1", "token-sets", "live-ref"]
    );
    assert_eq!(locator.create_policy(), TokenSetCreatePolicy::Live);
}

#[test]
fn staged_locator_uses_the_attempt_subtree() {
    let locator = TokenSetLocator::staged(owner(), TokenSetId::new("attempt-1").expect("id"));

    assert_eq!(
        locator.segments(),
        vec!["trogonai", "tenant-1", "token-sets", "staged", "attempt-1"]
    );
    assert_eq!(locator.create_policy(), TokenSetCreatePolicy::Staged);
}

#[test]
fn token_set_ids_are_one_path_segment() {
    for invalid in ["", ".", "..", "a/b", "a%2Fb", "a b"] {
        assert!(TokenSetId::new(invalid).is_err(), "accepted {invalid:?}");
    }
    for valid in ["live-ref", "attempt-1", "a:b", "a_b~c.d"] {
        assert_eq!(TokenSetId::new(valid).expect("valid id").as_str(), valid);
    }
}

#[test]
fn create_policies_match_adr_0095() {
    assert_eq!(TokenSetCreatePolicy::Staged.max_versions(), 1);
    assert!(!TokenSetCreatePolicy::Staged.cas_required());
    assert_eq!(TokenSetCreatePolicy::Live.max_versions(), 2);
    assert!(TokenSetCreatePolicy::Live.cas_required());
}
