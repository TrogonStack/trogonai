use super::{
    BuildInput, HARD_LINE_POLICY, HardLinePolicy, RowForLineInput, SplitLineMapping, TailOffsetRequest,
    TailViewportPolicy, TranscriptBuffer, TranscriptRef, ViewportSelection, WelcomeDecision, build_hard_line_starts,
    build_viewport_selection, hard_line_at, hard_line_index_at, resolve_tail_offset, row_for_line_index,
    selected_source_line_index, transcript_line_at,
};

fn selection(start_line: usize, line_count: usize) -> ViewportSelection {
    ViewportSelection {
        top_row: 1,
        bottom_row: 2,
        start_line,
        partial_skip_rows: 0,
        line_count,
        last_visible_row: 0,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: 0,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    }
}

#[test]
fn tail_viewport_preserves_an_unpinned_row_across_appended_output() {
    let initial = resolve_tail_offset(TailOffsetRequest {
        total_rows: 40,
        visible_rows: 10,
        policy: TailViewportPolicy {
            rows_from_bottom: 8,
            prior_total_rows: None,
            preserve_after_append: false,
        },
    });
    assert_eq!(initial.start_visual_row, 22);
    assert_eq!(initial.rows_from_bottom, 8);
    assert_eq!(initial.max_rows_from_bottom, 30);

    let grown = resolve_tail_offset(TailOffsetRequest {
        total_rows: 47,
        visible_rows: 10,
        policy: TailViewportPolicy {
            rows_from_bottom: 8,
            prior_total_rows: Some(40),
            preserve_after_append: true,
        },
    });
    assert_eq!(grown.start_visual_row, initial.start_visual_row);
    assert_eq!(grown.rows_from_bottom, 15);

    let pinned = resolve_tail_offset(TailOffsetRequest {
        total_rows: 47,
        visible_rows: 10,
        policy: TailViewportPolicy {
            rows_from_bottom: 0,
            prior_total_rows: Some(40),
            preserve_after_append: true,
        },
    });
    assert_eq!(pinned.start_visual_row, 37);
    assert_eq!(pinned.rows_from_bottom, 0);
}

#[test]
fn hard_line_eof_policy_treats_final_newline_position_as_cursor_only() {
    assert_eq!(HARD_LINE_POLICY, HardLinePolicy::EofAfterTrailingNewlineIsCursorOnly);
    let empty = build_hard_line_starts(b"");
    assert_eq!(empty.len(), 0);
    assert!(!empty.ends_with_newline);

    let no_newline = build_hard_line_starts(b"hello");
    assert_eq!(no_newline.len(), 1);
    assert!(!no_newline.ends_with_newline);
    assert_eq!(hard_line_at(b"hello", 0), b"hello");

    let one_newline = build_hard_line_starts(b"hello\n");
    assert_eq!(one_newline.len(), 1);
    assert!(one_newline.ends_with_newline);

    let two_newlines = build_hard_line_starts(b"hello\n\n");
    assert_eq!(two_newlines.len(), 2);
    assert!(two_newlines.ends_with_newline);
    assert_eq!(hard_line_at(b"hello\n\n", 0), b"hello");
    assert_eq!(hard_line_at(b"hello\n\n", 1), b"");
}

#[test]
fn hard_line_index_ignores_only_the_final_eof_newline_position() {
    assert_eq!(hard_line_index_at(b"hello\n", 5), 0);
    assert_eq!(hard_line_index_at(b"hello\n", 6), 0);
    assert_eq!(hard_line_index_at(b"hello\n\n", 6), 1);
    assert_eq!(hard_line_index_at(b"hello\n\n", 7), 1);
    assert_eq!(hard_line_index_at(b"a\nb\nc", 4), 2);
}

#[test]
fn transcript_ref_resolves_against_captured_snapshot_buffer() {
    let snapshot_bytes = b"first line\nsecond line\n".to_vec();
    let starts = [0, 11, 23];
    let snapshot = TranscriptBuffer { bytes: &snapshot_bytes };
    let line_ref = TranscriptRef {
        line_ref: transcript_line_at(&starts, snapshot.bytes.len(), 0),
    };
    assert_eq!(line_ref.resolve(snapshot), b"first line");
}

#[test]
fn viewport_selection_pins_welcome_prefix_and_remaps_replaceable_line() {
    let rows = [1, 1, 1, 1, 1, 1, 1, 1];
    let result = build_viewport_selection(BuildInput {
        top_row: 2,
        bottom_row: 6,
        line_visual_rows: &rows,
        visible_rows: 5,
        welcome_cut_line: Some(2),
        replaceable_line_index: 7,
        tail_kind: None,
    });
    assert_eq!(result.welcome_decision, WelcomeDecision::PinnedWelcome);
    assert!(result.selection.split_active);
    assert_eq!(result.selection.split_prefix_lines, 2);
    assert_eq!(result.selection.split_suffix_start_line, 5);
    assert_eq!(result.selection.line_count, 5);
    assert_eq!(result.replaceable_line_index, 4);
}

#[test]
fn viewport_selection_drops_partial_welcome_when_prefix_cannot_fit() {
    let rows = [2, 2, 1, 1];
    let result = build_viewport_selection(BuildInput {
        top_row: 2,
        bottom_row: 4,
        line_visual_rows: &rows,
        visible_rows: 3,
        welcome_cut_line: Some(2),
        replaceable_line_index: 3,
        tail_kind: None,
    });
    assert_eq!(result.welcome_decision, WelcomeDecision::DroppedPartialWelcome);
    assert!(!result.selection.split_active);
    assert_eq!(result.selection.start_line, 2);
    assert_eq!(result.selection.partial_skip_rows, 0);
    assert_eq!(result.rows_budget_unused, 1);
    assert_eq!(result.replaceable_line_index, 3);
}

#[test]
fn viewport_selection_drops_partial_welcome_when_no_suffix_row_fits() {
    let rows = [1, 3, 5];
    let result = build_viewport_selection(BuildInput {
        top_row: 2,
        bottom_row: 4,
        line_visual_rows: &rows,
        visible_rows: 3,
        welcome_cut_line: Some(1),
        replaceable_line_index: 2,
        tail_kind: None,
    });
    assert_eq!(result.welcome_decision, WelcomeDecision::DroppedPartialWelcome);
    assert!(!result.selection.split_active);
    assert_eq!(result.selection.start_line, 2);
    assert_eq!(result.selection.partial_skip_rows, 2);
    assert_eq!(result.rows_budget_unused, 0);
    assert_eq!(result.replaceable_line_index, 2);
}

#[test]
fn split_selection_maps_selected_indexes_and_hidden_source_lines() {
    let mut selected = selection(0, 4);
    selected.top_row = 3;
    selected.bottom_row = 7;
    selected.split_active = true;
    selected.split_prefix_lines = 2;
    selected.split_suffix_start_line = 5;

    assert_eq!(selected_source_line_index(selected, 0), Some(0));
    assert_eq!(selected_source_line_index(selected, 1), Some(1));
    assert_eq!(selected_source_line_index(selected, 2), Some(5));
    assert_eq!(selected_source_line_index(selected, 3), Some(6));
    let mapping = SplitLineMapping::from_selection(selected);
    assert_eq!(mapping.selected_index_for_source(3), None);
    assert_eq!(mapping.selected_index_for_source(6), Some(3));
}

#[test]
fn row_for_line_index_maps_normal_partial_and_split_selections() {
    let mut normal = selection(0, 2);
    normal.partial_skip_rows = 1;
    assert_eq!(
        row_for_line_index(RowForLineInput {
            selection: normal,
            bytes: b"abcdef\nstatus",
            line_index: 0,
            cols: 3,
            max_row: 2,
        }),
        Some(1)
    );
    assert_eq!(
        row_for_line_index(RowForLineInput {
            selection: normal,
            bytes: b"abcdef\nstatus",
            line_index: 1,
            cols: 3,
            max_row: 2,
        }),
        Some(2)
    );

    let mut split = selection(0, 4);
    split.top_row = 3;
    split.bottom_row = 7;
    split.split_active = true;
    split.split_prefix_lines = 2;
    split.split_suffix_start_line = 5;
    let bytes = b"w0\nw1\na\nb\nc\nd\nstatus";
    assert_eq!(
        row_for_line_index(RowForLineInput {
            selection: split,
            bytes,
            line_index: 3,
            cols: 80,
            max_row: 7,
        }),
        None
    );
    assert_eq!(
        row_for_line_index(RowForLineInput {
            selection: split,
            bytes,
            line_index: 6,
            cols: 80,
            max_row: 7,
        }),
        Some(6)
    );
}
