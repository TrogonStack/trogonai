use super::*;

fn layout() -> Layout {
    Layout::from_size(24, 80, 4).expect("valid test layout")
}

fn viewport() -> ViewportSelection {
    ViewportSelection {
        top_row: 2,
        bottom_row: 20,
        start_line: 0,
        partial_skip_rows: 0,
        line_count: 3,
        last_visible_row: 4,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: 0,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    }
}

fn footer() -> FooterRows {
    FooterRows {
        top: 21,
        top_divider: 21,
        banner: 21,
        banner_active: false,
        banner_rows: 0,
        input_base: 22,
        picker_divider: 23,
        picker_start: 24,
        bottom_divider: 23,
        hint: 24,
        total_rows: 4,
        composer_top_chrome_rows: 1,
    }
}

fn valid_plan() -> PaintPlan {
    PaintPlan {
        layout: layout(),
        viewport: viewport(),
        footer: footer(),
        activity: ActivityPlacement::None,
        preserved_band: FrameBand {
            top: 1,
            bottom: 1,
            owner: CellOwner::PreservedShell,
        },
        transcript_band: FrameBand {
            top: 2,
            bottom: 20,
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand::empty(CellOwner::Activity),
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 21,
            bottom: 24,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: 22,
            col: 1,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::FooterLayout,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn transient(row: u16, row_count: u16, gap_above_rows: u16) -> ActivityPlacement {
    ActivityPlacement::TransientRow {
        row,
        row_count,
        gap_above_rows,
        footer_clearance_rows: 0,
        tool_row: None,
    }
}

#[test]
fn transcript_bottom_limit_excludes_reserved_activity_and_idle_gap_rows() {
    assert_eq!(transcript_bottom_limit(42, transient(41, 1, 1), 2), 39);
    assert_eq!(transcript_bottom_limit(42, ActivityPlacement::None, 1), 40);
    assert_eq!(transcript_bottom_limit(42, ActivityPlacement::None, 0), 41);
}

#[test]
fn activity_band_maps_transient_rows_and_overlay_ownership() {
    assert_eq!(
        activity_band(transient(8, 2, 1)),
        FrameBand {
            top: 8,
            bottom: 9,
            owner: CellOwner::Activity
        }
    );
    assert_eq!(
        activity_band(ActivityPlacement::TransientRow {
            row: 8,
            row_count: 2,
            gap_above_rows: 1,
            footer_clearance_rows: 0,
            tool_row: Some(6),
        }),
        FrameBand {
            top: 6,
            bottom: 9,
            owner: CellOwner::Activity
        }
    );
    assert!(activity_band(ActivityPlacement::OverlayEntry(7)).is_empty());
    assert!(activity_band(ActivityPlacement::None).is_empty());
}

#[test]
fn painted_band_spans_painted_rows_and_band_changes() {
    let mut plan = valid_plan();
    plan.transcript_band = FrameBand {
        top: 4,
        bottom: 8,
        owner: CellOwner::Transcript,
    };
    plan.activity = transient(10, 1, 1);
    plan.activity_band = FrameBand {
        top: 10,
        bottom: 10,
        owner: CellOwner::Activity,
    };
    plan.footer.top = 12;
    plan.footer_band = FrameBand {
        top: 12,
        bottom: 16,
        owner: CellOwner::Footer,
    };

    assert_eq!(
        painted_content_band(plan),
        FrameBand {
            top: 4,
            bottom: 16,
            owner: CellOwner::Transcript
        }
    );
    assert_eq!(
        painted_band_change(
            plan,
            FrameBand {
                top: 2,
                bottom: 12,
                owner: CellOwner::Transcript
            }
        ),
        Some(FrameBand {
            top: 2,
            bottom: 16,
            owner: CellOwner::Transcript
        })
    );
    assert_eq!(
        painted_band_change(
            plan,
            FrameBand {
                top: 4,
                bottom: 16,
                owner: CellOwner::Transcript
            }
        ),
        None
    );
}

#[test]
fn active_repaint_window_can_exclude_retained_transcript_rows() {
    let mut plan = valid_plan();
    plan.transcript_band = FrameBand {
        top: 4,
        bottom: 8,
        owner: CellOwner::Transcript,
    };
    plan.activity = transient(10, 1, 1);
    plan.activity_band = FrameBand {
        top: 10,
        bottom: 10,
        owner: CellOwner::Activity,
    };
    plan.footer.top = 12;
    plan.footer_band = FrameBand {
        top: 12,
        bottom: 16,
        owner: CellOwner::Footer,
    };
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 12,
            bottom: 16,
        })
        .expect("space for invalidation");

    let full = FrameRepaintWindow::from_plan(plan, FrameRepaintWindowOptions::default());
    assert_eq!(
        full.ranges(),
        [
            FrameInvalidationRange {
                reason: FrameInvalidationReason::OwnedBandChange,
                top: 4,
                bottom: 8,
            },
            FrameInvalidationRange {
                reason: FrameInvalidationReason::OwnedBandChange,
                top: 10,
                bottom: 10,
            },
            FrameInvalidationRange {
                reason: FrameInvalidationReason::OwnedBandChange,
                top: 12,
                bottom: 16,
            }
        ]
    );
    assert_eq!(full.validate(plan), Ok(()));

    let active = FrameRepaintWindow::from_plan(
        plan,
        FrameRepaintWindowOptions {
            include_transcript: false,
            ..FrameRepaintWindowOptions::default()
        },
    );
    assert_eq!(active.ranges().len(), 2);
    assert_eq!((active.ranges()[0].top, active.ranges()[0].bottom), (10, 10));
    assert_eq!((active.ranges()[1].top, active.ranges()[1].bottom), (12, 16));
    assert_eq!(active.validate(plan), Ok(()));
}

#[test]
fn active_repaint_window_clips_broad_invalidation_below_preserved_rows() {
    let mut plan = valid_plan();
    plan.preserved_band = FrameBand {
        top: 1,
        bottom: 7,
        owner: CellOwner::PreservedShell,
    };
    plan.transcript_band = FrameBand::empty(CellOwner::Transcript);
    plan.footer.top = 8;
    plan.footer_band = FrameBand {
        top: 8,
        bottom: 10,
        owner: CellOwner::Footer,
    };
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 1,
            bottom: 12,
        })
        .expect("space for invalidation");

    let window = FrameRepaintWindow::from_plan(
        plan,
        FrameRepaintWindowOptions {
            include_transcript: false,
            ..FrameRepaintWindowOptions::default()
        },
    );
    assert_eq!(window.ranges().len(), 1);
    assert_eq!((window.ranges()[0].top, window.ranges()[0].bottom), (8, 12));
    assert_eq!(window.validate(plan), Ok(()));
}

#[test]
fn active_repaint_window_clips_broad_invalidation_around_retained_rows() {
    let mut plan = valid_plan();
    plan.transcript_band = FrameBand {
        top: 4,
        bottom: 8,
        owner: CellOwner::Transcript,
    };
    plan.activity = transient(10, 1, 1);
    plan.activity_band = FrameBand {
        top: 10,
        bottom: 10,
        owner: CellOwner::Activity,
    };
    plan.footer.top = 12;
    plan.footer_band = FrameBand {
        top: 12,
        bottom: 16,
        owner: CellOwner::Footer,
    };
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 4,
            bottom: 16,
        })
        .expect("space for invalidation");

    let window = FrameRepaintWindow::from_plan(
        plan,
        FrameRepaintWindowOptions {
            include_transcript: false,
            ..FrameRepaintWindowOptions::default()
        },
    );
    assert_eq!(window.ranges().len(), 1);
    assert_eq!((window.ranges()[0].top, window.ranges()[0].bottom), (9, 16));
    assert_eq!(window.validate(plan), Ok(()));
}

#[test]
fn active_repaint_window_keeps_transcript_rows_outside_retained_source() {
    let mut plan = valid_plan();
    plan.transcript_band = FrameBand {
        top: 4,
        bottom: 8,
        owner: CellOwner::Transcript,
    };
    plan.activity = transient(10, 1, 1);
    plan.activity_band = FrameBand {
        top: 10,
        bottom: 10,
        owner: CellOwner::Activity,
    };
    plan.footer.top = 12;
    plan.footer_band = FrameBand {
        top: 12,
        bottom: 16,
        owner: CellOwner::Footer,
    };
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 4,
            bottom: 16,
        })
        .expect("space for invalidation");

    let window = FrameRepaintWindow::from_plan(
        plan,
        FrameRepaintWindowOptions {
            include_transcript: false,
            retained_transcript_band: FrameBand {
                top: 4,
                bottom: 6,
                owner: CellOwner::Transcript,
            },
        },
    );
    assert_eq!(window.ranges().len(), 1);
    assert_eq!((window.ranges()[0].top, window.ranges()[0].bottom), (7, 16));
    assert_eq!(window.validate(plan), Ok(()));
}

#[test]
fn retry_invalidations_collapse_disjoint_ranges_into_one_bounded_request() {
    let mut window = FrameRepaintWindow::default();
    window
        .set
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 2,
            bottom: 4,
        })
        .expect("space for invalidation");
    window
        .set
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: 8,
            bottom: 10,
        })
        .expect("space for invalidation");

    let retry = window.retry_invalidations(FrameInvalidationReason::PartialWrite);
    assert_eq!(
        retry.ranges(),
        [FrameInvalidationRange {
            reason: FrameInvalidationReason::PartialWrite,
            top: 2,
            bottom: 10,
        }]
    );
}

#[test]
fn valid_normal_plan_is_accepted() {
    assert_eq!(valid_plan().validate(), Ok(()));
}

#[test]
fn paint_plan_permits_an_explicit_zero_row_footer() {
    let mut plan = valid_plan();
    plan.footer = FooterRows {
        top: plan.layout.rows(),
        top_divider: plan.layout.rows(),
        banner: plan.layout.rows(),
        banner_active: false,
        banner_rows: 0,
        input_base: plan.layout.rows(),
        picker_divider: plan.layout.rows(),
        picker_start: plan.layout.rows(),
        bottom_divider: plan.layout.rows(),
        hint: plan.layout.rows(),
        total_rows: 0,
        composer_top_chrome_rows: 1,
    };
    plan.footer_band = FrameBand::empty(CellOwner::Footer);
    plan.footer_reservation_source = FooterReservationSource::None;
    plan.cursor_target = Some(FrameCursorTarget {
        row: 4,
        col: 1,
        visible: true,
    });
    assert_eq!(plan.validate(), Ok(()));
}

#[test]
fn paint_plan_rejects_zero_terminal_dimensions() {
    let mut plan = valid_plan();
    plan.layout = Layout::from_size(24, 0, 4).expect("row geometry remains valid");
    assert_eq!(plan.validate(), Err(PaintPlanError::InvalidTerminalDimensions));
}

#[test]
fn paint_plan_allows_empty_activity_band_when_activity_is_none() {
    let mut plan = valid_plan();
    plan.activity = ActivityPlacement::None;
    plan.activity_band = FrameBand::empty(CellOwner::Activity);
    assert_eq!(plan.validate(), Ok(()));
}

#[test]
fn paint_plan_rejects_footer_and_activity_overlap() {
    let mut plan = valid_plan();
    plan.activity = transient(21, 1, 0);
    plan.activity_band = FrameBand {
        top: 21,
        bottom: 21,
        owner: CellOwner::Activity,
    };
    assert_eq!(plan.validate(), Err(PaintPlanError::BandOverlap));
}

#[test]
fn paint_plan_rejects_footer_over_transcript() {
    let mut plan = valid_plan();
    plan.footer.top = 20;
    plan.footer_band = FrameBand {
        top: 20,
        bottom: 24,
        owner: CellOwner::Footer,
    };
    assert_eq!(plan.validate(), Err(PaintPlanError::BandOverlap));
}

#[test]
fn paint_plan_rejects_gap_overlap_with_painted_bands() {
    let mut plan = valid_plan();
    plan.blank_band = FrameBand {
        top: 20,
        bottom: 20,
        owner: CellOwner::Gap,
    };
    assert_eq!(plan.validate(), Err(PaintPlanError::BandOverlap));
}

#[test]
fn paint_plan_rejects_invalidation_ranges_outside_allowed_bands() {
    let mut plan = valid_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 1,
            bottom: 1,
        })
        .expect("space for invalidation");
    assert_eq!(plan.validate(), Err(PaintPlanError::InvalidInvalidationRange));
}

#[test]
fn paint_plan_rejects_cursor_outside_layout() {
    let mut plan = valid_plan();
    plan.cursor_target = Some(FrameCursorTarget {
        row: 25,
        col: 1,
        visible: true,
    });
    assert_eq!(plan.validate(), Err(PaintPlanError::CursorOutOfBounds));
}

#[test]
fn invalid_activity_row_past_terminal_rows_is_rejected_as_invalid_band() {
    let mut plan = valid_plan();
    plan.activity = transient(25, 1, 0);
    plan.activity_band = FrameBand {
        top: 25,
        bottom: 25,
        owner: CellOwner::Activity,
    };
    assert_eq!(plan.validate(), Err(PaintPlanError::InvalidBand));
}

#[test]
fn invalid_footer_top_past_terminal_rows_is_rejected_before_band_validation() {
    let mut plan = valid_plan();
    plan.footer.top = 25;
    plan.footer_band = FrameBand {
        top: 25,
        bottom: 25,
        owner: CellOwner::Footer,
    };
    assert_eq!(plan.validate(), Err(PaintPlanError::InvalidPaintPlan));
}

#[test]
fn invalidation_capacity_collapses_with_dominant_reason_and_full_bounds() {
    let mut set = FrameInvalidationSet::empty();
    for row in 1..=MAX_FRAME_INVALIDATION_RANGES as u16 {
        set.append(FrameInvalidationRange {
            reason: FrameInvalidationReason::OwnedBandChange,
            top: row,
            bottom: row,
        })
        .expect("space before capacity");
    }
    let collapsed = set
        .append_or_collapse(FrameInvalidationRange {
            reason: FrameInvalidationReason::PartialWrite,
            top: 10,
            bottom: 12,
        })
        .expect("capacity forces collapse");
    assert_eq!(set.ranges(), [collapsed]);
    assert_eq!(collapsed.reason, FrameInvalidationReason::PartialWrite);
    assert_eq!((collapsed.top, collapsed.bottom), (1, 12));
    assert_eq!(set.dominant_reason(), Some(FrameInvalidationReason::PartialWrite));
}
