use super::*;

fn commit(request_id: u64, changed_or_notice_visible: bool) -> ApprovalScreenCommit {
    ApprovalScreenCommit {
        request_id,
        rows: 14,
        cols: 80,
        file_identity_visible: false,
        all_decision_controls_visible: true,
        changed_or_notice_visible,
        document_scrollable: true,
    }
}

#[test]
fn document_scroll_saturates_and_clamps_at_both_bounds() {
    let mut state = ApprovalScreenState {
        document_scroll_rows: usize::MAX - 1,
        ..Default::default()
    };

    state.scroll_document(i32::MAX);
    assert_eq!(usize::MAX, state.document_scroll_rows);

    state.scroll_document(i32::MIN);
    assert_eq!(
        usize::MAX - i32::MIN.unsigned_abs() as usize,
        state.document_scroll_rows
    );

    state.clamp_document_scroll(6);
    assert_eq!(6, state.document_scroll_rows);

    state.scroll_document(-7);
    assert_eq!(0, state.document_scroll_rows);
}

#[test]
fn matching_commit_is_retained_across_unrelated_state_changes() {
    let mut state = ApprovalScreenState::default();
    state.scroll_document(6);
    state.record_screen_commit(21, commit(21, false));
    state.mark_file_document_hydrated();

    assert_eq!(6, state.document_scroll_rows);
    assert_eq!(Some(commit(21, false)), state.screen_commit);
    assert!(state.file_document_hydrated);
    assert!(!state.changed_or_notice_observed);
}

#[test]
fn mismatched_commit_is_ignored_without_mutating_observation_state() {
    let mut state = ApprovalScreenState {
        screen_commit: Some(commit(21, false)),
        ..Default::default()
    };

    state.record_screen_commit(22, commit(23, true));

    assert_eq!(Some(commit(21, false)), state.screen_commit);
    assert!(!state.changed_or_notice_observed);
}

#[test]
fn changed_or_notice_observation_is_sticky_across_matching_commits() {
    let mut state = ApprovalScreenState::default();

    state.record_screen_commit(21, commit(21, true));
    state.record_screen_commit(21, commit(21, false));

    assert_eq!(Some(commit(21, false)), state.screen_commit);
    assert!(state.changed_or_notice_observed);
}

#[test]
fn invalidation_only_discards_the_screen_commit() {
    let mut state = ApprovalScreenState {
        document_scroll_rows: 4,
        screen_commit: Some(commit(21, true)),
        changed_or_notice_observed: true,
        file_document_hydrated: true,
    };

    state.invalidate_screen_commit();

    assert_eq!(4, state.document_scroll_rows);
    assert_eq!(None, state.screen_commit);
    assert!(state.changed_or_notice_observed);
    assert!(state.file_document_hydrated);
}

#[test]
fn clear_restores_every_field_to_its_initial_value() {
    let mut state = ApprovalScreenState {
        document_scroll_rows: 4,
        screen_commit: Some(commit(21, true)),
        changed_or_notice_observed: true,
        file_document_hydrated: true,
    };

    state.clear();

    assert_eq!(ApprovalScreenState::default(), state);
}

#[test]
fn approval_hints_remain_ordered_widest_first_with_submit_controls() {
    assert_eq!(APPROVAL_HINT, APPROVAL_HINT_VARIANTS[0]);
    assert_eq!(APPROVAL_AMENDMENT_HINT, APPROVAL_AMENDMENT_HINT_VARIANTS[0]);

    for variants in [APPROVAL_HINT_VARIANTS, APPROVAL_AMENDMENT_HINT_VARIANTS] {
        assert!(variants.windows(2).all(|pair| pair[0].len() > pair[1].len()));
        assert!(
            variants
                .iter()
                .all(|hint| hint.contains("enter confirm") && hint.contains("esc cancel"))
        );
    }
}
