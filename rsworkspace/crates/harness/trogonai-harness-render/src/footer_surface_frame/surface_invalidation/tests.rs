use super::*;
use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::footer_surface_frame::FooterFramePaintTrace;
use crate::footer_viewport::FooterViewport;
use crate::paint_plan::{
    CellOwner, FooterReservationSource, FrameBand, FrameCursorTarget, MAX_FRAME_INVALIDATION_RANGES,
};
use crate::transcript_runtime::TranscriptRuntime;
use crate::viewport_selection::ViewportSelection;
use trogonai_harness_types::Layout;

fn surface_test_plan() -> PaintPlan {
    let layout = Layout::from_geometry(8, 40, 4, 5, 6, 7, 8);
    let footer = FooterRows {
        top: 5,
        top_divider: 5,
        banner: 5,
        banner_active: false,
        banner_rows: 0,
        input_base: 6,
        picker_divider: 7,
        picker_start: 8,
        bottom_divider: 7,
        hint: 8,
        total_rows: 4,
        composer_top_chrome_rows: 1,
    };
    PaintPlan {
        layout,
        viewport: ViewportSelection {
            top_row: 2,
            bottom_row: 4,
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
        footer,
        activity: ActivityPlacement::None,
        preserved_band: FrameBand {
            top: 1,
            bottom: 1,
            owner: CellOwner::PreservedShell,
        },
        transcript_band: FrameBand {
            top: 2,
            bottom: 4,
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand::empty(CellOwner::Activity),
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 5,
            bottom: 8,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: 6,
            col: 1,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::FooterLayout,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn update(footer_extra: u16, footer_reserved_base_rows: u16) -> FooterExtraUpdate {
    FooterExtraUpdate {
        footer_extra,
        footer_reserved_base_rows,
        input_extra: 0,
        banner_active: false,
        picker_rows: 0,
        show_picker: false,
    }
}

fn has_invalidation(set: FrameInvalidationSet, reason: FrameInvalidationReason, top: u16, bottom: u16) -> bool {
    set.ranges()
        .iter()
        .any(|range| range.reason == reason && range.top == top && range.bottom == bottom)
}

#[test]
fn visible_footer_invalidation_skips_only_stale_offscreen_rows() {
    assert_eq!(
        visible_footer_invalidation(FrameInvalidationReason::ReservedGapClear, 9, 6).expect("valid stale geometry"),
        None
    );
    assert_eq!(
        visible_footer_invalidation(FrameInvalidationReason::ReservedGapClear, 5, 6).expect("visible geometry"),
        Some(FrameInvalidationRange {
            reason: FrameInvalidationReason::ReservedGapClear,
            top: 5,
            bottom: 6,
        })
    );
    assert!(visible_footer_invalidation(FrameInvalidationReason::ExternalClear, 0, 6).is_err());
    assert!(visible_footer_invalidation(FrameInvalidationReason::ExternalClear, 5, 0).is_err());
}

#[test]
fn footer_invalidation_wrappers_skip_stale_rows_and_record_visible_ranges() {
    let mut plan = surface_test_plan();
    append_visible_footer_invalidation(&mut plan, FrameInvalidationReason::ReservedGapClear, 9, 6)
        .expect("stale footer");
    assert!(plan.invalidation.is_empty());
    append_visible_footer_invalidation(&mut plan, FrameInvalidationReason::ReservedGapClear, 5, 6)
        .expect("visible footer");
    assert!(has_invalidation(
        plan.invalidation,
        FrameInvalidationReason::ReservedGapClear,
        5,
        6
    ));

    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(6, 40, 2, 3, 4, 5, 6),
        ..TranscriptRuntime::default()
    };
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    record_visible_external_clear_invalidation(&mut shell, 9, 6).expect("stale clear is ignored");
    assert!(shell.runtime.render_requests.pending_invalidations().is_empty());
    assert!(record_visible_external_clear_invalidation(&mut shell, 5, 0).is_err());
    record_visible_external_clear_invalidation(&mut shell, 5, 6).expect("visible clear is recorded");
    assert!(has_invalidation(
        shell.runtime.render_requests.pending_invalidations(),
        FrameInvalidationReason::ExternalClear,
        5,
        6
    ));
}

#[test]
fn footer_clear_below_compact_frame_defers_to_owned_band_invalidation() {
    let mut plan = surface_test_plan();
    plan.layout = Layout::from_geometry(8, 40, 1, 2, 3, 4, 5);
    plan.viewport.top_row = 1;
    plan.viewport.bottom_row = 1;
    plan.viewport.last_visible_row = 1;
    plan.footer.top = 2;
    plan.footer.top_divider = 2;
    plan.footer.banner = 2;
    plan.footer.input_base = 3;
    plan.footer.picker_divider = 4;
    plan.footer.picker_start = 5;
    plan.footer.bottom_divider = 4;
    plan.footer.hint = 5;
    plan.preserved_band = FrameBand::empty(CellOwner::PreservedShell);
    plan.transcript_band = FrameBand {
        top: 1,
        bottom: 1,
        owner: CellOwner::Transcript,
    };
    plan.footer_band = FrameBand {
        top: 2,
        bottom: 5,
        owner: CellOwner::Footer,
    };
    plan.cursor_target = Some(FrameCursorTarget {
        row: 3,
        col: 1,
        visible: true,
    });
    plan.validate().expect("compact plan");

    append_visible_footer_invalidation(&mut plan, FrameInvalidationReason::ExternalClear, 6, 8)
        .expect("off-band clear");
    assert!(plan.invalidation.is_empty());
    plan.validate().expect("valid after skipped clear");
}

#[test]
fn attempt_invalidations_collapse_instead_of_dropping_when_plan_is_full() {
    let mut plan = surface_test_plan();
    for _ in 0..MAX_FRAME_INVALIDATION_RANGES {
        plan.invalidation
            .append(FrameInvalidationRange {
                reason: FrameInvalidationReason::ReservedGapClear,
                top: 1,
                bottom: 1,
            })
            .expect("capacity");
    }
    let mut attempt = FrameInvalidationSet::empty();
    attempt
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ShadowFeedFailure,
            top: 2,
            bottom: 8,
        })
        .expect("attempt");

    merge_attempt_invalidations(attempt, &mut plan);

    assert_eq!(
        plan.invalidation.ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::ShadowFeedFailure,
            top: 1,
            bottom: 8,
        }]
    );
    assert!(!plan.footer_clean_allowed);
}

#[test]
fn attempt_invalidation_subsumes_overlapping_footer_clear() {
    let mut plan = surface_test_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 5,
            bottom: 8,
        })
        .expect("footer clear");
    let mut attempt = FrameInvalidationSet::empty();
    attempt
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::Resize,
            top: 1,
            bottom: 8,
        })
        .expect("attempt");

    merge_attempt_invalidations(attempt, &mut plan);

    assert_eq!(
        plan.invalidation.ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::Resize,
            top: 1,
            bottom: 8,
        }]
    );
}

#[test]
fn footer_growth_invalidation_collapses_instead_of_dropping_when_full() {
    let mut plan = surface_test_plan();
    for _ in 0..MAX_FRAME_INVALIDATION_RANGES {
        plan.invalidation
            .append(FrameInvalidationRange {
                reason: FrameInvalidationReason::ReservedGapClear,
                top: 1,
                bottom: 1,
            })
            .expect("capacity");
    }
    append_visible_footer_invalidation(&mut plan, FrameInvalidationReason::ExternalClear, 5, 8).expect("footer growth");
    assert_eq!(
        plan.invalidation.ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 1,
            bottom: 8,
        }]
    );
}

#[test]
fn reserved_gap_invalidation_collapses_instead_of_dropping_when_full() {
    let mut plan = surface_test_plan();
    for _ in 0..MAX_FRAME_INVALIDATION_RANGES {
        plan.invalidation
            .append(FrameInvalidationRange {
                reason: FrameInvalidationReason::ExternalClear,
                top: 5,
                bottom: 5,
            })
            .expect("capacity");
    }
    append_visible_footer_invalidation(&mut plan, FrameInvalidationReason::ReservedGapClear, 1, 8)
        .expect("reserved gap");
    assert_eq!(
        plan.invalidation.ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 1,
            bottom: 8,
        }]
    );
}

#[test]
fn footer_shape_invalidates_when_only_composer_top_chrome_changes() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 80, 20, 21, 22, 23, 24),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.footer_reserved_base_rows = 3;
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry.top = 21;
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };

    let invalidation = frame_footer_extra_invalidation(&shell, update(0, 2))
        .expect("valid geometry")
        .expect("changed shape");
    assert_eq!(
        invalidation,
        FrameInvalidationRange {
            reason: FrameInvalidationReason::ReservedGapClear,
            top: 21,
            bottom: 24,
        }
    );
    let mut force_redraw = false;
    assert!(apply_frame_footer_extra_update(
        &mut shell,
        &mut force_redraw,
        update(0, 2)
    ));
    assert_eq!(shell.footer_reserved_base_rows(), 2);
    assert!(shell.footer_viewport.externally_invalidated);
    assert!(force_redraw);
}

#[test]
fn footer_picker_collapse_destructively_clears_previous_footer_band() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 80, 11, 12, 13, 23, 24),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.extra_input_rows = 9;
    runtime.viewport.footer_reserved_base_rows = 2;
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry.top = 12;
    let mut trace = FooterFramePaintTrace::default();
    let shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };

    assert_eq!(
        frame_footer_extra_invalidation(&shell, update(0, 2)).expect("valid geometry"),
        Some(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 12,
            bottom: 24,
        })
    );
}

#[test]
fn candidate_invalidations_match_final_footer_invalidations() {
    let mut runtime = TranscriptRuntime {
        layout: surface_test_plan().layout,
        ..TranscriptRuntime::default()
    };
    runtime.viewport.extra_input_rows = 3;
    runtime.viewport.footer_reserved_base_rows = 2;
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry.top = 5;
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut attempt = FrameInvalidationSet::empty();
    attempt
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 2,
            bottom: 4,
        })
        .expect("attempt");

    let candidate = resolve_candidate_frame_invalidations(&shell, surface_test_plan(), Some(update(0, 2)), attempt)
        .expect("candidate");
    let mut final_plan = surface_test_plan();
    let mut force_redraw = false;
    append_measured_footer_extra_invalidation(&mut shell, &mut final_plan, &mut force_redraw, update(0, 2))
        .expect("final invalidation");
    merge_attempt_invalidations(attempt, &mut final_plan);

    assert_eq!(candidate.ranges(), final_plan.invalidation.ranges());
}

#[test]
fn measured_footer_picker_collapse_clears_previous_footer_band() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 80, 11, 12, 13, 23, 24),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.extra_input_rows = 9;
    runtime.viewport.footer_reserved_base_rows = 2;
    let mut viewport = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };
    viewport.geometry.top = 12;
    let mut trace = FooterFramePaintTrace::default();
    let mut shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    let mut plan = surface_test_plan();
    plan.layout = shell.layout();
    plan.blank_band = FrameBand {
        top: 5,
        bottom: 11,
        owner: CellOwner::Gap,
    };
    plan.footer.top = 12;
    plan.footer.top_divider = 12;
    plan.footer.banner = 12;
    plan.footer.input_base = 13;
    plan.footer.picker_divider = 23;
    plan.footer.picker_start = 24;
    plan.footer.bottom_divider = 23;
    plan.footer.hint = 24;
    plan.footer.total_rows = 13;
    plan.footer_band = FrameBand {
        top: 12,
        bottom: 24,
        owner: CellOwner::Footer,
    };
    plan.cursor_target = Some(FrameCursorTarget {
        row: 13,
        col: 1,
        visible: true,
    });
    plan.validate().expect("expanded footer plan");
    let mut force_redraw = false;

    append_measured_footer_extra_invalidation(&mut shell, &mut plan, &mut force_redraw, update(0, 2))
        .expect("picker collapse");

    assert!(has_invalidation(
        plan.invalidation,
        FrameInvalidationReason::ExternalClear,
        12,
        24
    ));
    assert!(!plan.footer_clean_allowed);
    assert!(force_redraw);
    plan.validate().expect("valid invalidated plan");
}

#[test]
fn footer_extra_invalidation_top_prefers_committed_footer_geometry() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 80, 20, 21, 22, 23, 24),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.extra_input_rows = 1;
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    let shell = SurfaceFooterShell {
        runtime: &mut runtime,
        footer_viewport: &mut viewport,
        footer_trace: &mut trace,
    };
    assert_eq!(
        footer_extra_invalidation_top(&shell),
        shell.footer_top_row_for_extra(shell.extra_input_rows())
    );
    shell.footer_viewport.has_frame = true;
    shell.footer_viewport.geometry.top = 9;
    assert_eq!(footer_extra_invalidation_top(&shell), 9);
}
