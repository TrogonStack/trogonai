use trogonai_harness_text::picker_path::{AtPathDecodeError, query_at};

use super::*;

fn result(path: &str) -> SearchResultRef<'_> {
    SearchResultRef {
        path,
        kind: CandidateKind::File,
        matched_spans: &[],
    }
}

fn copy(paths: &[&str]) -> Rows {
    Rows::copy(&paths.iter().map(|path| result(path)).collect::<Vec<_>>()).expect("rows fit")
}

#[test]
fn prepared_rows_cannot_replace_presented_identity_before_acknowledgement() {
    let mut state = FileCompletionState::new();
    let query = query_at("@./", 3).expect("active query");
    assert!(state.reconcile(Some(query), 1, false));
    state.stage(
        ReadableRevision::default(),
        Status::Ready,
        Some(copy(&["./b.txt", "./c.txt"])),
    );
    let mut index = 0;
    let mut window = 0;
    assert!(state.selected(index).is_none());
    let receipt = state.view(index, window).receipt.expect("receipt");
    state.acknowledge(receipt, &mut index, &mut window);
    state.navigate(&mut index, &mut window, 1);
    state.stage(
        ReadableRevision::default(),
        Status::Ready,
        Some(copy(&["./a.txt", "./b.txt", "./c.txt"])),
    );
    assert_eq!(state.selected(index).map(|row| row.path.as_str()), Some("./c.txt"));
    let receipt = state.view(index, window).receipt.expect("receipt");
    assert_eq!(receipt.selected, Some(2));
    state.distrust();
    assert!(state.selected(index).is_none());
    state.acknowledge(receipt, &mut index, &mut window);
    assert_eq!(state.selected(index).map(|row| row.path.as_str()), Some("./c.txt"));
    state.invalidate();
    assert!(state.reconcile(Some(query), 1, false));
    state.acknowledge(receipt, &mut index, &mut window);
    assert!(state.selected(index).is_none());
}

#[test]
fn owned_rows_refuse_batches_larger_than_capacity() {
    let paths: Vec<String> = (0..CAPACITY + 1).map(|index| format!("./{index}.txt")).collect();
    let oversized: Vec<SearchResultRef<'_>> = paths
        .iter()
        .map(|path| SearchResultRef {
            path: path.as_str(),
            kind: CandidateKind::File,
            matched_spans: &[],
        })
        .collect();
    assert_eq!(Rows::copy(&oversized), Err(RowsCopyError::NoSpaceLeft));
}

#[test]
fn missing_selection_requires_navigation_and_retry_never_acknowledges() {
    let mut state = FileCompletionState::new();
    assert!(state.reconcile(query_at("@.", 2), 0, false));
    let mut index = 0;
    let mut window = 0;
    state.stage(ReadableRevision::default(), Status::Ready, Some(copy(&["./a"])));
    state.acknowledge(
        state.view(index, window).receipt.expect("receipt"),
        &mut index,
        &mut window,
    );
    state.stage(ReadableRevision::default(), Status::Ready, Some(copy(&["./b"])));
    let view = state.view(index, window);
    assert_eq!(view.status, Status::Stale);
    assert_eq!(state.selected(index).map(|row| row.path.as_str()), Some("./a"));
    state.acknowledge(view.receipt.expect("receipt"), &mut index, &mut window);
    assert!(state.selected(index).is_none());
    state.navigate(&mut index, &mut window, 1);
    assert_eq!(state.selected(index).map(|row| row.path.as_str()), Some("./b"));
    state.stage(ReadableRevision::default(), Status::Unavailable, None);
    state.acknowledge(
        state.view(index, window).receipt.expect("receipt"),
        &mut index,
        &mut window,
    );
    state.retry();
    assert!(!state.accepted_empty());
    assert!(state.selected(index).is_none());
    state.stage(ReadableRevision::default(), Status::Ready, Some(copy(&["./b"])));
    state.acknowledge(
        state.view(index, window).receipt.expect("receipt"),
        &mut index,
        &mut window,
    );
    assert_eq!(state.selected(index).map(|row| row.path.as_str()), Some("./b"));
    state.stage(ReadableRevision::default(), Status::Empty, None);
    assert!(!state.accepted_empty());
    state.acknowledge(
        state.view(index, window).receipt.expect("receipt"),
        &mut index,
        &mut window,
    );
    assert!(state.accepted_empty());
}

#[test]
fn rejected_selection_stays_unselected_through_loading_and_retry() {
    let mut state = FileCompletionState::new();
    assert!(state.reconcile(query_at("@./", 3), 0, false));
    let mut index = 0;
    let mut window = 0;
    state.stage(
        ReadableRevision::default(),
        Status::Ready,
        Some(copy(&["./b.txt", "./c.txt"])),
    );
    state.acknowledge(
        state.view(index, window).receipt.expect("receipt"),
        &mut index,
        &mut window,
    );
    state.navigate(&mut index, &mut window, 1);
    assert_eq!(state.selected(index).map(|row| row.path.as_str()), Some("./c.txt"));
    state.reject_selection();
    state.retry();
    for status in [Status::Loading, Status::Unavailable, Status::Empty, Status::Loading] {
        state.stage(ReadableRevision::default(), status, None);
        state.acknowledge(
            state.view(index, window).receipt.expect("receipt"),
            &mut index,
            &mut window,
        );
        assert!(state.selected(index).is_none());
        assert!(!state.accepted_empty());
    }
    state.stage(ReadableRevision::default(), Status::Ready, Some(copy(&["./b.txt"])));
    let retry_view = state.view(index, window);
    assert_eq!(retry_view.status, Status::Stale);
    assert!(retry_view.receipt.expect("receipt").selected.is_none());
    state.acknowledge(retry_view.receipt.expect("receipt"), &mut index, &mut window);
    assert!(state.selected(index).is_none());
    state.navigate(&mut index, &mut window, 1);
    assert_eq!(state.selected(index).map(|row| row.path.as_str()), Some("./b.txt"));
}

#[test]
fn occurrence_scope_and_cursor_changes_invalidate_identical_query_authority() {
    let mut state = FileCompletionState::new();
    let input = "@foo @foo";
    assert!(state.reconcile(query_at(input, 4), 1, true));
    state.stage(
        ReadableRevision {
            scope_epoch: 1,
            ..ReadableRevision::default()
        },
        Status::Empty,
        None,
    );
    let mut index = 0;
    let mut window = 0;
    let receipt = state.view(index, window).receipt.expect("receipt");
    state.acknowledge(receipt, &mut index, &mut window);
    assert!(state.accepted_empty());
    assert!(!state.reconcile(query_at(input, 4), 1, true));
    assert!(!state.needs_lookup(ReadableRevision {
        scope_epoch: 1,
        ..ReadableRevision::default()
    }));
    state.distrust();
    assert!(!state.needs_lookup(ReadableRevision {
        scope_epoch: 1,
        ..ReadableRevision::default()
    }));
    assert!(state.reconcile(query_at(input, input.len()), 1, true));
    assert!(!state.needs_lookup(ReadableRevision {
        scope_epoch: 1,
        ..ReadableRevision::default()
    }));
    state.acknowledge(receipt, &mut index, &mut window);
    assert!(!state.accepted_empty());
    assert!(state.reconcile(query_at(input, input.len()), 2, true));
    assert!(state.needs_lookup(ReadableRevision {
        scope_epoch: 2,
        ..ReadableRevision::default()
    }));
}

#[test]
fn decode_failures_leave_lookup_empty_without_panicking() {
    let mut state = FileCompletionState::new();
    let query = AtPathQuery {
        query: "\\",
        at_offset: 0,
        token_start: 2,
        replace_end: 3,
        quoted: true,
    };
    assert!(state.reconcile(Some(query), 0, false));
    assert!(state.lookup_len.is_none());
    let mut buffer = [0_u8; MAX_PATH_LEN];
    assert_eq!(query.decoded_query(&mut buffer), Err(AtPathDecodeError::InvalidPath));
}
