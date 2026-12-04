use super::{ActivityPlacement, Input, resolve, suppress_entry_overlay_for_banner};

fn input() -> Input {
    Input {
        active_label_present: false,
        activity_rows: 1,
        tool_before_activity: false,
        cursor_row: 0,
        cursor_col: 1,
        transient_gap_rows: 0,
        place_mid_line_active: false,
        entry_bound_active: false,
        stream_active: false,
        footer_top_for_extra: 0,
        footer_clearance_rows: 0,
    }
}

#[test]
fn activity_placement_reserves_row_only_for_thinking_shimmer() {
    let thinking = resolve(Input {
        active_label_present: true,
        activity_rows: 1,
        tool_before_activity: false,
        cursor_row: 5,
        cursor_col: 1,
        transient_gap_rows: 0,
        place_mid_line_active: false,
        entry_bound_active: false,
        stream_active: false,
        footer_top_for_extra: 9,
        footer_clearance_rows: 0,
    });
    assert!(!thinking.reserves_footer_row());
    assert_eq!(thinking.reserved_footer_rows(), 0);
    assert_eq!(thinking.transcript_reservation_rows(), 1);
    assert_eq!(thinking.row(), Some(5));

    let none = resolve(Input {
        active_label_present: true,
        activity_rows: 1,
        tool_before_activity: false,
        cursor_row: 5,
        cursor_col: 3,
        transient_gap_rows: 0,
        place_mid_line_active: false,
        entry_bound_active: false,
        stream_active: false,
        footer_top_for_extra: 9,
        footer_clearance_rows: 0,
    });
    assert!(!none.reserves_footer_row());
    assert_eq!(none.reserved_footer_rows(), 0);
    assert_eq!(none.transcript_reservation_rows(), 0);
    assert_eq!(none.row(), None);
}

#[test]
fn transient_activity_tracks_leading_gap_separately_from_footer_clearance() {
    let activity = resolve(Input {
        active_label_present: true,
        activity_rows: 1,
        tool_before_activity: false,
        cursor_row: 3,
        cursor_col: 1,
        transient_gap_rows: 1,
        place_mid_line_active: false,
        entry_bound_active: false,
        stream_active: false,
        footer_top_for_extra: 6,
        footer_clearance_rows: 0,
    });

    assert!(!activity.reserves_footer_row());
    assert_eq!(activity.row(), Some(4));
    assert_eq!(activity.reserved_top_row(), Some(3));
    assert_eq!(activity.transcript_reservation_rows(), 2);
    assert!(activity.row().expect("activity row") < 6);
}

#[test]
fn transient_activity_does_not_count_its_leading_gap_as_footer_clearance() {
    let activity = resolve(Input {
        active_label_present: true,
        activity_rows: 1,
        tool_before_activity: false,
        cursor_row: 10,
        cursor_col: 1,
        transient_gap_rows: 1,
        place_mid_line_active: false,
        entry_bound_active: false,
        stream_active: false,
        footer_top_for_extra: 12,
        footer_clearance_rows: 0,
    });

    assert_eq!(activity.row(), Some(11));
    assert_eq!(activity.reserved_footer_rows(), 0);
    assert_eq!(activity.reserved_top_row(), Some(10));
}

#[test]
fn mid_line_transient_activity_reserves_gap_plus_status_row_only() {
    let activity = resolve(Input {
        active_label_present: true,
        activity_rows: 1,
        tool_before_activity: false,
        cursor_row: 5,
        cursor_col: 12,
        transient_gap_rows: 1,
        place_mid_line_active: true,
        entry_bound_active: false,
        stream_active: false,
        footer_top_for_extra: 6,
        footer_clearance_rows: 0,
    });

    match activity {
        ActivityPlacement::TransientRow {
            row, gap_above_rows, ..
        } => {
            assert_eq!(row, 7);
            assert_eq!(gap_above_rows, 1);
            assert_eq!(activity.reserved_top_row(), Some(6));
            assert_eq!(activity.transcript_reservation_rows(), 2);
        }
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => {
            panic!("expected transient activity")
        }
    }
}

#[test]
fn active_entry_remains_in_the_transient_activity_band() {
    let activity = resolve(Input {
        active_label_present: false,
        activity_rows: 1,
        tool_before_activity: false,
        cursor_row: 9,
        cursor_col: 1,
        transient_gap_rows: 0,
        place_mid_line_active: false,
        entry_bound_active: true,
        stream_active: true,
        footer_top_for_extra: 10,
        footer_clearance_rows: 0,
    });

    assert_eq!(activity.row(), Some(9));
    assert_eq!(activity.reserved_footer_rows(), 0);
    match activity {
        ActivityPlacement::TransientRow {
            row, gap_above_rows, ..
        } => {
            assert_eq!(row, 9);
            assert_eq!(gap_above_rows, 0);
        }
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => {
            panic!("expected transient activity")
        }
    }
}

#[test]
fn active_entry_uses_the_single_row_payload_default() {
    let activity = resolve(Input {
        activity_rows: 4,
        entry_bound_active: true,
        stream_active: true,
        cursor_row: 9,
        cursor_col: 1,
        ..input()
    });

    assert_eq!(activity.primary_row_count(), 1);
}

#[test]
fn banner_suppression_converts_entry_overlay_to_none() {
    let mut activity = ActivityPlacement::OverlayEntry(7);
    suppress_entry_overlay_for_banner(&mut activity, true);
    assert_eq!(activity, ActivityPlacement::None);
}

#[test]
fn placement_accessors_preserve_each_enum_variant() {
    let none = ActivityPlacement::None;
    assert_eq!(none.row(), None);
    assert_eq!(none.primary_row_count(), 0);
    assert_eq!(none.tool_row(), None);
    assert_eq!(none.required_footer_top(), None);

    let overlay = ActivityPlacement::OverlayEntry(7);
    assert_eq!(overlay.row(), Some(7));
    assert_eq!(overlay.primary_row_count(), 1);
    assert_eq!(overlay.tool_row(), None);
    assert_eq!(overlay.required_footer_top(), None);

    let transient = ActivityPlacement::TransientRow {
        row: 10,
        row_count: 2,
        gap_above_rows: 3,
        footer_clearance_rows: 4,
        tool_row: Some(8),
    };
    assert_eq!(transient.row(), Some(10));
    assert_eq!(transient.primary_row_count(), 2);
    assert_eq!(transient.tool_row(), Some(8));
    assert_eq!(transient.reserved_footer_rows(), 4);
    assert!(transient.reserves_footer_row());
    assert_eq!(transient.reserved_top_row(), Some(5));
    assert_eq!(transient.transcript_reservation_rows(), 11);
    assert_eq!(transient.required_footer_top(), Some(16));
}

#[test]
fn activity_resolution_saturates_row_arithmetic_and_clamps_zero_rows() {
    let activity = resolve(Input {
        active_label_present: true,
        activity_rows: 0,
        cursor_row: u16::MAX,
        cursor_col: 1,
        transient_gap_rows: u16::MAX,
        footer_clearance_rows: u16::MAX,
        ..input()
    });
    assert_eq!(activity.row(), Some(u16::MAX));
    assert_eq!(activity.primary_row_count(), 1);
    assert_eq!(activity.reserved_top_row(), Some(1));
    assert_eq!(activity.transcript_reservation_rows(), u16::MAX);
    assert_eq!(activity.required_footer_top(), Some(u16::MAX));
}

#[test]
fn banner_suppression_leaves_inactive_and_transient_placements_unchanged() {
    let mut none = ActivityPlacement::None;
    suppress_entry_overlay_for_banner(&mut none, false);
    assert_eq!(none, ActivityPlacement::None);

    let transient = ActivityPlacement::TransientRow {
        row: 4,
        row_count: 1,
        gap_above_rows: 0,
        footer_clearance_rows: 0,
        tool_row: None,
    };
    let mut unchanged = transient;
    suppress_entry_overlay_for_banner(&mut unchanged, true);
    assert_eq!(unchanged, transient);
}

#[test]
fn tool_placement_takes_precedence_over_stream_entry_placement() {
    for (cursor_col, place_mid_line_active, expected_row) in [(1, false, Some(7)), (4, true, Some(8)), (4, false, None)]
    {
        let placement = resolve(Input {
            tool_before_activity: true,
            activity_rows: 3,
            cursor_row: 4,
            cursor_col,
            place_mid_line_active,
            transient_gap_rows: 1,
            footer_clearance_rows: 2,
            entry_bound_active: true,
            stream_active: true,
            ..input()
        });
        assert_eq!(placement.row(), expected_row);
        if let Some(row) = expected_row {
            assert_eq!(placement.tool_row(), Some(row - 2));
            assert_eq!(placement.primary_row_count(), 3);
            assert_eq!(placement.transcript_reservation_rows(), 8);
            assert_eq!(placement.required_footer_top(), Some(row + 5));
        } else {
            assert_eq!(placement, ActivityPlacement::None);
        }
    }
}

#[test]
fn inactive_banner_preserves_an_entry_overlay() {
    let mut placement = ActivityPlacement::OverlayEntry(7);
    suppress_entry_overlay_for_banner(&mut placement, false);
    assert_eq!(placement, ActivityPlacement::OverlayEntry(7));
}
