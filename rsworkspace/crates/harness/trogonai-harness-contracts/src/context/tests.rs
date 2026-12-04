use super::*;
use crate::TargetEntryKind;

#[test]
fn an_applicable_target_names_a_resolved_entry() {
    let target = ApplicableTarget {
        path: "/workspace/docs".to_owned(),
        kind: TargetEntryKind::Directory,
    };
    assert_eq!(target.kind, TargetEntryKind::Directory);
}

#[test]
fn the_empty_context_provider_id_matches_the_contract() {
    assert_eq!(EMPTY_CONTEXT_PROVIDER_ID, "core.empty_context");
}
