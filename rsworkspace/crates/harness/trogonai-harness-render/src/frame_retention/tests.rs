use trogonai_harness_types::Layout;

use super::*;
use crate::footer_layout::FooterRows;
use crate::frame_scroll_plan::FrameDocumentAppend;
use crate::frame_surface::OwnerWritePolicy;
use crate::paint_plan::{CellOwner, FooterReservationSource, FrameCursorTarget, FrameInvalidationRange};
use crate::terminal_diff::{FrameTerminalTransition, prepare_terminal_movement, prepare_terminal_movement_for_frame};
use crate::viewport_selection::ViewportSelection;

fn test_plan() -> PaintPlan {
    PaintPlan {
        layout: Layout::from_geometry(4, 8, 2, 3, 3, 3, 4),
        viewport: ViewportSelection {
            top_row: 2,
            bottom_row: 2,
            start_line: 0,
            partial_skip_rows: 0,
            line_count: 1,
            last_visible_row: 2,
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        footer: FooterRows {
            top: 3,
            top_divider: 3,
            banner: 3,
            banner_active: false,
            banner_rows: 0,
            input_base: 3,
            picker_divider: 3,
            picker_start: 4,
            bottom_divider: 3,
            hint: 4,
            total_rows: 2,
            composer_top_chrome_rows: 1,
        },
        activity: ActivityPlacement::TransientRow {
            row: 1,
            row_count: 1,
            gap_above_rows: 0,
            footer_clearance_rows: 0,
            tool_row: None,
        },
        preserved_band: FrameBand::empty(CellOwner::PreservedShell),
        transcript_band: FrameBand {
            top: 2,
            bottom: 2,
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand {
            top: 1,
            bottom: 1,
            owner: CellOwner::Activity,
        },
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 3,
            bottom: 4,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: false,
        cursor_target: Some(FrameCursorTarget {
            row: 3,
            col: 1,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::FooterLayout,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn test_movement(previous: &Grid) -> PreparedTerminalMovement {
    prepare_terminal_movement(
        previous,
        &FrameDocumentAppend::default(),
        0,
        previous.cols(),
        previous.rows(),
    )
    .expect("valid movement")
}

#[test]
fn validate_accepts_only_retained_transcript_without_conflicting_invalidation() {
    let previous = Grid::new(8, 4).expect("valid grid");
    let movement = test_movement(&previous);
    let retained = RetainedTranscriptBody {
        source_area: FrameRect { top: 2, bottom: 2 },
        occupied_last_row: 2,
    };

    assert_eq!(validate(test_plan(), true, &movement, retained), Ok(()));
    assert_eq!(
        validate(test_plan(), false, &movement, retained),
        Err(FrameRetentionError::InvalidRetainedTranscriptBody)
    );

    let mut invalidated = test_plan();
    invalidated
        .invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 2,
            bottom: 2,
        })
        .expect("space for invalidation");
    assert_eq!(
        validate(invalidated, true, &movement, retained),
        Err(FrameRetentionError::InvalidRetainedTranscriptBody)
    );

    let mut owned_band_changed = test_plan();
    owned_band_changed
        .invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 2,
            bottom: 2,
        })
        .expect("space for invalidation");
    assert_eq!(validate(owned_band_changed, true, &movement, retained), Ok(()));

    let mut overlay = test_plan();
    overlay.activity = ActivityPlacement::OverlayEntry(2);
    assert_eq!(
        validate(overlay, true, &movement, retained),
        Err(FrameRetentionError::InvalidRetainedTranscriptBody)
    );

    let mut shifted_target = test_plan();
    shifted_target.transcript_band.top = retained.source_area.top + 1;
    assert_eq!(
        validate(shifted_target, true, &movement, retained),
        Err(FrameRetentionError::InvalidRetainedTranscriptBody)
    );

    let mut shortened_target = test_plan();
    shortened_target.transcript_band.bottom = retained.source_area.bottom - 1;
    assert_eq!(
        validate(shortened_target, true, &movement, retained),
        Err(FrameRetentionError::InvalidRetainedTranscriptBody)
    );
}

#[test]
fn validate_retains_primary_transcript_after_normal_screen_transition() {
    let mut previous = Grid::new(8, 4).expect("valid grid");
    previous.feed(b"normal").expect("valid ANSI");
    previous.feed(b"\x1b[?1049h").expect("valid ANSI");
    previous.feed(b"approval").expect("valid ANSI");

    let movement = prepare_terminal_movement_for_frame(
        &previous,
        &FrameDocumentAppend::default(),
        0,
        0,
        8,
        4,
        0,
        FrameTerminalTransition::RestoreNormalScreen {
            mouse_tracking_active: true,
        },
        crate::terminal_diff::FrameReset::None,
    )
    .expect("valid movement");

    assert_eq!(
        validate(
            test_plan(),
            true,
            &movement,
            RetainedTranscriptBody {
                source_area: FrameRect { top: 2, bottom: 2 },
                occupied_last_row: 2,
            },
        ),
        Ok(())
    );
}

#[test]
fn stable_retained_body_accepts_only_non_destructive_same_source_frames() {
    let flow = b"stable transcript\n";
    let source_layout = CommittedLayoutSnapshot {
        layout_id: 9,
        owned_top: 1,
        owned_band: FrameRect { top: 1, bottom: 8 },
        body_area: FrameRect { top: 1, bottom: 5 },
        transcript_area: FrameRect { top: 1, bottom: 5 },
        footer_area: FrameRect { top: 6, bottom: 8 },
        solved_frame_height: 8,
        terminal_rows: 8,
        terminal_cols: 40,
        ..CommittedLayoutSnapshot::default()
    };
    let base_candidate = StableRetainCandidate {
        full_transcript_active: false,
        committed_layout_id: source_layout.layout_id,
        committed_flow: flow,
        committed_occupied_last_row: 5,
        source_layout,
        source_bytes: flow,
        target_layout: source_layout,
        scroll_plan: FrameScrollPlan::none(source_layout.terminal_rows, 1),
        destructive_invalidation: false,
        activity_overlay_active: false,
    };

    assert_eq!(
        stable_retained_transcript_body(base_candidate),
        Some(RetainedTranscriptBody {
            source_area: source_layout.transcript_area,
            occupied_last_row: 5,
        })
    );

    let mut layout_mismatch = base_candidate;
    layout_mismatch.committed_layout_id += 1;
    assert_eq!(stable_retained_transcript_body(layout_mismatch), None);

    let mut source_mismatch = base_candidate;
    source_mismatch.source_bytes = b"different transcript\n";
    assert_eq!(stable_retained_transcript_body(source_mismatch), None);

    let mut terminal_scroll = base_candidate;
    terminal_scroll.scroll_plan.terminal_scroll_rows = 1;
    assert_eq!(stable_retained_transcript_body(terminal_scroll), None);

    let mut resized_rows = base_candidate;
    resized_rows.target_layout.terminal_rows += 1;
    assert_eq!(stable_retained_transcript_body(resized_rows), None);

    let mut resized_cols = base_candidate;
    resized_cols.target_layout.terminal_cols += 1;
    assert_eq!(stable_retained_transcript_body(resized_cols), None);

    let mut destructive = base_candidate;
    destructive.destructive_invalidation = true;
    assert_eq!(stable_retained_transcript_body(destructive), None);

    let mut activity_overlay = base_candidate;
    activity_overlay.activity_overlay_active = true;
    assert_eq!(stable_retained_transcript_body(activity_overlay), None);

    let mut full_transcript = base_candidate;
    full_transcript.full_transcript_active = true;
    assert_eq!(stable_retained_transcript_body(full_transcript), None);

    let mut shifted = base_candidate;
    shifted.target_layout.transcript_area.top = 2;
    assert_eq!(stable_retained_transcript_body(shifted), None);

    let mut shortened = base_candidate;
    shortened.target_layout.transcript_area.bottom = 4;
    assert_eq!(stable_retained_transcript_body(shortened), None);

    let mut overrun = base_candidate;
    overrun.committed_occupied_last_row = 6;
    assert_eq!(stable_retained_transcript_body(overrun), None);
}

#[test]
fn count_surface_changes_treats_identical_combining_suffixes_as_retained() {
    let mut baseline = Grid::new(8, 4).expect("valid grid");
    baseline.feed("\x1b[2;1He\u{0301}".as_bytes()).expect("valid ANSI");

    let mut surface = FrameSurface::from_shadow(test_plan(), &baseline).expect("valid surface");
    let retained_area = FrameRect { top: 2, bottom: 2 };
    surface
        .retain_transcript_band_from_grid(&baseline, retained_area)
        .expect("retain transcript");
    assert_eq!(count_surface_changes(&baseline, &surface, retained_area), 0);

    surface
        .write_ansi_band(2, 1, b"x", CellOwner::Transcript, OwnerWritePolicy::SameOwner)
        .expect("write transcript");
    assert_eq!(count_surface_changes(&baseline, &surface, retained_area), 1);
}
