use super::*;

#[test]
fn a_file_needing_approval_is_read_only_under_a_root_whose_approval_covers_it() {
    assert!(permits(
        ResolvedReadDecision::NeedsApproval,
        ReadRootAuthorization::Descendants
    ));
    assert!(!permits(
        ResolvedReadDecision::NeedsApproval,
        ReadRootAuthorization::DefaultRead
    ));
}

#[test]
fn a_denied_or_unjudgeable_file_is_never_read() {
    for authorization in [ReadRootAuthorization::Descendants, ReadRootAuthorization::DefaultRead] {
        assert!(!permits(ResolvedReadDecision::Deny, authorization));
        assert!(!permits(ResolvedReadDecision::Unsupported, authorization));
    }
}
