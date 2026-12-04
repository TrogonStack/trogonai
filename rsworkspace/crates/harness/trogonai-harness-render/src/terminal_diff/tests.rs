use trogonai_harness_types::Layout;

use super::*;
use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::frame_surface::OwnerWritePolicy;
use crate::paint_plan::{
    CellOwner, FooterReservationSource, FrameBand, FrameInvalidationRange, FrameRepaintWindowOptions,
};
use crate::viewport_selection::ViewportSelection;

#[derive(Default)]
struct TestSink {
    bytes: Vec<u8>,
    fail: bool,
    fail_after_prefix: Option<usize>,
    fail_after_scroll_rows: Option<u16>,
    fail_on_call: Option<usize>,
    invalid_progress: bool,
    write_calls: usize,
}

impl FrameSink for TestSink {
    fn write_frame(&mut self, _: &mut Metrics, bytes: &[u8]) -> FrameSinkWriteResult {
        self.write_calls += 1;
        if self.fail_on_call == Some(self.write_calls) {
            return partial(0);
        }
        if self.write_calls == 1 && self.invalid_progress {
            return partial(bytes.len() + 1);
        }
        if self.write_calls == 1 {
            if let Some(rows) = self.fail_after_scroll_rows {
                let start = find_bytes(bytes, b"\x1b[4;1H").unwrap_or(0);
                let accepted = (start + b"\x1b[4;1H".len() + usize::from(rows)).min(bytes.len());
                self.bytes.extend_from_slice(&bytes[..accepted]);
                return partial(accepted);
            }
            if let Some(prefix) = self.fail_after_prefix {
                let accepted = prefix.min(bytes.len());
                self.bytes.extend_from_slice(&bytes[..accepted]);
                return partial(accepted);
            }
            if self.fail {
                return partial(0);
            }
        }
        self.bytes.extend_from_slice(bytes);
        FrameSinkWriteResult::Complete
    }
}

fn partial(accepted_bytes: usize) -> FrameSinkWriteResult {
    FrameSinkWriteResult::Partial {
        accepted_bytes,
        error: "test frame write failure".to_owned(),
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn assert_grids_equal(expected: &Grid, actual: &Grid) {
    assert_eq!(expected.rows(), actual.rows());
    assert_eq!(expected.cols(), actual.cols());
    assert_eq!(
        expected.render_snapshot().expect("snapshot").cursor(),
        actual.render_snapshot().expect("snapshot").cursor()
    );
    for row in 1..=expected.rows() {
        for col in 1..=expected.cols() {
            assert!(grid_cells_equal(
                expected,
                expected.cell_at(row, col).expect("cell"),
                actual,
                actual.cell_at(row, col).expect("cell"),
            ));
        }
    }
}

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
        activity: ActivityPlacement::None,
        preserved_band: FrameBand {
            top: 1,
            bottom: 1,
            owner: CellOwner::PreservedShell,
        },
        transcript_band: FrameBand {
            top: 2,
            bottom: 2,
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand::empty(CellOwner::Activity),
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 3,
            bottom: 4,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: 3,
            col: 2,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::FooterLayout,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn make_surface(previous: &Grid, plan: PaintPlan) -> FrameSurface {
    let mut surface = FrameSurface::from_shadow(plan, previous).expect("surface");
    surface
        .write_ansi_band(
            plan.transcript_band.top,
            1,
            b"hi",
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("transcript");
    surface
        .write_ansi_band(
            plan.footer_band.top,
            1,
            b">",
            CellOwner::Footer,
            OwnerWritePolicy::SameOwner,
        )
        .expect("footer");
    surface
}

fn make_combining_surface(previous: &Grid, plan: PaintPlan) -> FrameSurface {
    let mut surface = FrameSurface::from_shadow(plan, previous).expect("surface");
    surface
        .write_ansi_band(
            plan.transcript_band.top,
            1,
            "e\u{0301}".as_bytes(),
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("combining transcript");
    surface
        .write_ansi_band(
            plan.footer_band.top,
            1,
            b">",
            CellOwner::Footer,
            OwnerWritePolicy::SameOwner,
        )
        .expect("footer");
    surface
}

fn flush_test_frame(
    previous: &mut Grid,
    surface: &FrameSurface,
    sink: &mut TestSink,
    scroll_rows: u16,
    append: &FrameDocumentAppend,
    movement: Option<&PreparedTerminalMovement>,
    synchronized_update: bool,
) -> Result<FrameCommitResult, TerminalDiffError> {
    let mut metrics = Metrics::default();
    flush_frame(FrameCommitInput {
        previous,
        surface,
        repaint_window: FrameRepaintWindow::from_plan(surface.plan, FrameRepaintWindowOptions::default()),
        synchronized_update,
        history_reset_uses_ris: false,
        scroll_plan: crate::frame_scroll_plan::merge(surface.plan.layout.rows(), 1, 0, u32::from(scroll_rows)),
        document_append: append,
        terminal_transition: movement
            .map(|prepared| prepared.terminal_transition)
            .unwrap_or_default(),
        prepared_movement: movement,
        sink,
        metrics: &mut metrics,
    })
}

#[test]
fn normal_screen_transition_precedes_document_movement_in_the_prepared_shadow() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"normal\x1b[?1049halternate").expect("feed");
    let append = FrameDocumentAppend {
        bytes: b"doc".to_vec(),
        start_row: 2,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement_for_frame(
        &previous,
        &append,
        0,
        0,
        8,
        4,
        0,
        FrameTerminalTransition::RestoreNormalScreen {
            mouse_tracking_active: true,
        },
        FrameReset::None,
    )
    .expect("movement");
    assert_eq!(
        &movement.bytes[movement.segments.terminal_transition.start..movement.segments.terminal_transition.end],
        alternate_screen_frame_restore_sequence(true).as_bytes()
    );
    assert_eq!(
        movement.segments.terminal_transition.end,
        movement.segments.document_append.start
    );
    let mut row = String::new();
    movement.post_movement.row_text_trimmed(1, &mut row);
    assert_eq!(row, "normal");
}

#[test]
fn terminal_movement_rejects_bare_lf_document_bytes() {
    let previous = Grid::new(8, 4).expect("grid");
    let append = FrameDocumentAppend {
        bytes: b"a\nb".to_vec(),
        ..FrameDocumentAppend::default()
    };
    assert!(matches!(
        prepare_terminal_movement(&previous, &append, 0, 8, 4),
        Err(TerminalDiffError::InvalidFrameScrollPlan)
    ));
}

#[test]
fn terminal_movement_brackets_document_append_with_temporary_autowrap_restoration() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[?7l").expect("feed");
    let append = FrameDocumentAppend {
        bytes: b"doc".to_vec(),
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 0, 8, 4).expect("movement");
    assert!(movement.bytes.windows(5).any(|bytes| bytes == b"\x1b[?7h"));
    assert!(movement.bytes.windows(5).any(|bytes| bytes == b"\x1b[?7l"));
}

#[test]
fn recovery_bytes_restore_disabled_autowrap_in_each_steady_state() {
    assert!(recovery_bytes(false, false).ends_with(b"\x1b[?7l\x1b[?25h"));
    assert!(recovery_bytes(true, false).contains(&b'7'));
    assert!(!recovery_bytes(false, true).windows(5).any(|b| b == b"\x1b[?7l"));
}

#[test]
fn sink_progress_validator_rejects_accepted_bytes_beyond_supplied_frame() {
    let result = FrameSinkWriteResult::Partial {
        accepted_bytes: 4,
        error: "failure".to_owned(),
    };
    assert!(matches!(
        accepted_bytes_for_sink_result(b"abc", &result),
        Err(TerminalDiffError::InvalidFrameSinkProgress)
    ));
}

#[test]
fn terminal_movement_clears_only_bounded_history_rows_before_alignment() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous
        .feed(b"\x1b[1;1Hone\x1b[2;1Htwo\x1b[3;1Hthree\x1b[4;1Hfour")
        .expect("feed");
    let append = FrameDocumentAppend {
        bytes: b"\r\n".to_vec(),
        start_row: 1,
        start_col: 1,
        start_pending_wrap: false,
        clear: FrameDocumentAppendClear::Rows(1),
        reset_replay: false,
    };
    let movement = prepare_terminal_movement(&previous, &append, 1, 8, 4).expect("movement");
    assert!(movement.has_document_append());
    assert!(movement.bytes.windows(10).any(|b| b == b"\x1b[1;1H\x1b[2K"));
    assert!(!movement.bytes.windows(10).any(|b| b == b"\x1b[2;1H\x1b[2K"));
}

#[test]
fn flush_writes_one_diff_and_updates_the_shadow_after_sink_success() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        false,
    )
    .expect("flush");
    assert!(result.is_committed());
    assert_eq!(result.committed_cursor(), surface.plan.cursor_target);
    assert!(result.bytes_written > 0);
    assert!(find_bytes(&sink.bytes, b"hi").is_some());
    assert_eq!(previous.cell_at(2, 1).expect("cell").codepoint, 'h');
    let hide = find_bytes(&sink.bytes, b"\x1b[?25l").expect("hide");
    let cursor = find_bytes(&sink.bytes, b"\x1b[3;2H").expect("cursor");
    let show = find_bytes(&sink.bytes, b"\x1b[?25h").expect("show");
    assert!(hide < cursor && cursor < show);
}

#[test]
fn flush_commits_hidden_cursor_coordinates_without_showing_it() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let mut plan = test_plan();
    plan.cursor_target = Some(FrameCursorTarget {
        row: 4,
        col: 8,
        visible: false,
    });
    let surface = make_surface(&previous, plan);
    let mut sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("flush");
    assert!(result.is_committed());
    assert_eq!(previous.cursor_row(), 4);
    assert_eq!(cursor_col(&previous), 8);
    assert!(!cursor_visible(&previous));
    assert!(find_bytes(&sink.bytes, b"\x1b[?25h").is_none());
}

#[test]
fn flush_skips_a_noop_frame_without_toggling_cursor_visibility() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let first = make_surface(&previous, test_plan());
    let mut first_sink = TestSink::default();
    flush_test_frame(
        &mut previous,
        &first,
        &mut first_sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("first");
    let second = make_surface(&previous, test_plan());
    let mut second_sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &second,
        &mut second_sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("second");
    assert_eq!(result.bytes_written, 0);
    assert_eq!(result.changed_cells, 0);
    assert_eq!(second_sink.write_calls, 0);
}

#[test]
fn flush_restores_visible_cursor_after_synchronized_update() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink::default();
    flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("flush");
    let begin = find_bytes(&sink.bytes, b"\x1b[?2026h").expect("begin");
    let hide = find_bytes(&sink.bytes, b"\x1b[?25l").expect("hide");
    let cursor = find_bytes(&sink.bytes, b"\x1b[3;2H").expect("cursor");
    let end = find_bytes(&sink.bytes, b"\x1b[?2026l").expect("end");
    let show = find_bytes(&sink.bytes, b"\x1b[?25h").expect("show");
    assert!(begin < hide && hide < cursor && cursor < end && end < show);
}

#[test]
fn flush_resets_the_terminal_inside_the_synchronized_repaint() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[1;1Hshell").expect("feed");
    let mut plan = test_plan();
    plan.reset_terminal = true;
    let surface = make_surface(&previous, plan);
    let mut sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("flush");
    assert!(result.full_repaint);
    assert!(find_bytes(&sink.bytes, b"\x1b[0m\x1b[2J\x1b[3J\x1b[H").is_some());
}

#[test]
fn flush_emits_and_attributes_terminal_scroll_inside_the_frame() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[1;1Hone\x1b[2;1Htwo\x1b[3;1Hold").expect("feed");
    let mut plan = test_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::TerminalScroll,
            top: 2,
            bottom: 4,
        })
        .expect("invalidation");
    let surface = make_surface(&previous, plan);
    let mut sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        1,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("flush");
    assert_eq!(result.terminal_scroll_rows_applied(), 1);
    assert_eq!(result.scroll_attribution.total_scroll_rows(), 1);
    assert!(find_bytes(&sink.bytes, b"\x1b[4;1H\n").is_some());
}

#[test]
fn flush_full_repaints_destructive_invalidations_but_diffs_owned_changes() {
    for (reason, expected_full_repaint) in [
        (FrameInvalidationReason::ExternalClear, true),
        (FrameInvalidationReason::OwnedBandChange, false),
        (FrameInvalidationReason::ReservedGapClear, false),
    ] {
        let mut previous = Grid::new(8, 4).expect("grid");
        let mut plan = test_plan();
        plan.invalidation
            .append(FrameInvalidationRange {
                reason,
                top: 2,
                bottom: 4,
            })
            .expect("invalidation");
        let surface = make_surface(&previous, plan);
        let mut sink = TestSink::default();
        let result = flush_test_frame(
            &mut previous,
            &surface,
            &mut sink,
            0,
            &FrameDocumentAppend::default(),
            None,
            false,
        )
        .expect("flush");
        assert_eq!(result.full_repaint, expected_full_repaint);
    }
}

#[test]
fn flush_does_not_update_the_shadow_after_a_sink_failure() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink {
        fail: true,
        ..TestSink::default()
    };
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        false,
    )
    .expect("recover");
    assert_eq!(result.shadow_state, ShadowCommitState::TerminalPartialWrite);
    assert!(result.committed_cursor().is_none());
    assert_eq!(previous.cell_at(2, 1).expect("cell").codepoint, ' ');
    assert_eq!(sink.bytes, recovery_bytes(false, true));
}

#[test]
fn flush_treats_an_accepted_prefix_as_partial_write_recovery() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink {
        fail_after_prefix: Some(4),
        ..TestSink::default()
    };
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        false,
    )
    .expect("recover");
    let retry = result.retry_invalidation().expect("retry");
    assert_eq!((retry.top, retry.bottom), (2, 4));
}

#[test]
fn flush_reports_scroll_accepted_before_a_later_partial_write() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink {
        fail_after_scroll_rows: Some(1),
        ..TestSink::default()
    };
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        1,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("recover");
    assert_eq!(result.terminal_scroll_rows_committed, 1);
}

#[test]
fn flush_rejects_interrupted_append_impossible_progress_and_failed_cleanup() {
    let append = FrameDocumentAppend {
        bytes: b"x\r\n".to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let movement = prepare_terminal_movement(&previous, &append, 1, 8, 4).expect("movement");
    let mut sink = TestSink {
        fail_after_prefix: Some(b"\x1b[?25l".len() + movement.document_append_start + 1),
        ..TestSink::default()
    };
    assert!(matches!(
        flush_test_frame(&mut previous, &surface, &mut sink, 1, &append, Some(&movement), false),
        Err(TerminalDiffError::DocumentAppendInterrupted)
    ));

    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink {
        invalid_progress: true,
        ..TestSink::default()
    };
    assert!(matches!(
        flush_test_frame(
            &mut previous,
            &surface,
            &mut sink,
            0,
            &FrameDocumentAppend::default(),
            None,
            false
        ),
        Err(TerminalDiffError::InvalidFrameSinkProgress)
    ));

    let mut previous = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink {
        fail: true,
        fail_on_call: Some(2),
        ..TestSink::default()
    };
    assert!(matches!(
        flush_test_frame(
            &mut previous,
            &surface,
            &mut sink,
            1,
            &FrameDocumentAppend::default(),
            None,
            true
        ),
        Err(TerminalDiffError::TerminalSyncRecoveryFailed)
    ));
}

#[test]
fn normal_screen_restore_and_repaint_commit_in_one_sink_write() {
    for synchronized_update in [false, true] {
        let mut previous = Grid::new(8, 4).expect("grid");
        previous.feed(b"normal\x1b[?1049halternate").expect("alternate");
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
            FrameReset::None,
        )
        .expect("movement");
        let surface = make_surface(&movement.post_movement, test_plan());
        let mut sink = TestSink::default();
        let result = flush_test_frame(
            &mut previous,
            &surface,
            &mut sink,
            0,
            &FrameDocumentAppend::default(),
            Some(&movement),
            synchronized_update,
        )
        .expect("flush");
        assert!(result.is_committed());
        assert_eq!(sink.write_calls, 1);
        let restore =
            find_bytes(&sink.bytes, alternate_screen_frame_restore_sequence(true).as_bytes()).expect("restore");
        if synchronized_update {
            assert!(find_bytes(&sink.bytes, b"\x1b[?2026h").expect("begin") < restore);
            assert!(restore < find_bytes(&sink.bytes, b"\x1b[?2026l").expect("end"));
        } else {
            assert!(find_bytes(&sink.bytes, b"\x1b[?2026h").is_none());
        }
        let mut row = String::new();
        previous.row_text_trimmed(1, &mut row);
        assert_eq!(row, "normal");
    }
}

#[test]
fn nonempty_zero_scroll_document_append_is_committed_even_when_target_matches() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[3;1H").expect("cursor");
    let append = FrameDocumentAppend {
        bytes: b"\x1b]8;;https://append.example\x1b\\\x1b]8;;\x1b\\".to_vec(),
        start_row: 3,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 0, 8, 4).expect("movement");
    let mut plan = test_plan();
    plan.cursor_target = Some(FrameCursorTarget {
        row: 3,
        col: 1,
        visible: true,
    });
    let surface = FrameSurface::from_shadow(plan, &movement.post_movement).expect("surface");
    let mut sink = TestSink::default();
    let result =
        flush_test_frame(&mut previous, &surface, &mut sink, 0, &append, Some(&movement), false).expect("flush");
    assert!(result.document_append_applied());
    assert_eq!(sink.write_calls, 1);
    assert!(find_bytes(&sink.bytes, b"https://append.example").is_some());
}

#[test]
fn reset_replay_uses_materialized_rows_as_the_commit_expectation() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[3;1HSTALE").expect("feed");
    let append = FrameDocumentAppend {
        bytes: b"replay\r\n".to_vec(),
        start_row: 4,
        reset_replay: true,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 0, 8, 4).expect("movement");
    let mut plan = test_plan();
    plan.reset_terminal = true;
    let surface = make_surface(&movement.post_movement, plan);
    let mut sink = TestSink::default();
    let result =
        flush_test_frame(&mut previous, &surface, &mut sink, 0, &append, Some(&movement), true).expect("flush");
    let receipt = result.scroll_commit_receipt.expect("receipt");
    assert_eq!(receipt.planned_terminal_scroll_rows, 0);
    assert_eq!(
        receipt.expected_terminal_scroll_rows,
        result.terminal_scroll_rows_committed
    );
    assert_eq!(receipt.unplanned_terminal_scroll_rows, 0);
    assert!(receipt.complete());
}

#[test]
fn complete_document_append_is_acknowledged_before_later_repaint_failure() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let append = FrameDocumentAppend {
        bytes: b"x\r\n".to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 1, 8, 4).expect("movement");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink {
        fail_after_prefix: Some(b"\x1b[?25l".len() + movement.document_append_end),
        ..TestSink::default()
    };
    let result =
        flush_test_frame(&mut previous, &surface, &mut sink, 1, &append, Some(&movement), false).expect("partial");
    assert!(result.document_append_committed);
    assert_eq!(result.terminal_scroll_rows_committed, 1);
}

#[test]
fn partial_write_repairs_only_the_scroll_rows_the_sink_accepted() {
    for (accepted_rows, expected_first) in [(0, 'o'), (2, 't')] {
        let mut previous = Grid::new(8, 4).expect("grid");
        previous.feed(b"\x1b[1;1Hone\x1b[2;1Htwo\x1b[3;1Hthree").expect("feed");
        let surface = make_surface(&previous, test_plan());
        let mut sink = if accepted_rows == 0 {
            TestSink {
                fail_after_prefix: Some(2),
                ..TestSink::default()
            }
        } else {
            TestSink {
                fail_after_scroll_rows: Some(2),
                ..TestSink::default()
            }
        };
        let result = flush_test_frame(
            &mut previous,
            &surface,
            &mut sink,
            2,
            &FrameDocumentAppend::default(),
            None,
            true,
        )
        .expect("partial");
        assert_eq!(result.terminal_scroll_rows_committed, accepted_rows);
        assert_eq!(previous.cell_at(1, 1).expect("cell").codepoint, expected_first);
    }
}

#[test]
fn committed_and_repaired_shadows_preserve_decawm_off() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.set_defer_sync_updates(false);
    previous.feed(b"\x1b[?7l").expect("autowrap off");
    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink::default();
    flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("commit");
    assert!(!autowrap(&previous));

    let surface = make_surface(&previous, test_plan());
    let mut sink = TestSink {
        fail_after_scroll_rows: Some(1),
        ..TestSink::default()
    };
    flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        1,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("partial");
    assert!(!autowrap(&previous));
}

#[test]
fn flush_full_repaint_preserves_combining_suffix_bytes() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let mut plan = test_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 2,
            bottom: 2,
        })
        .expect("invalidation");
    plan.footer_clean_allowed = false;
    let surface = make_combining_surface(&previous, plan);
    let mut sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("flush");
    assert!(result.full_repaint);
    assert!(find_bytes(&sink.bytes, "e\u{0301}".as_bytes()).is_some());
    let mut row = String::new();
    previous.row_text_trimmed(2, &mut row);
    assert_eq!(row, "e\u{0301}");
}

#[test]
fn flush_skips_an_unchanged_combining_suffix_frame() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let first = make_combining_surface(&previous, test_plan());
    let mut first_sink = TestSink::default();
    flush_test_frame(
        &mut previous,
        &first,
        &mut first_sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("first");
    let second = make_combining_surface(&previous, test_plan());
    let mut second_sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &second,
        &mut second_sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("second");
    assert_eq!(result.bytes_written, 0);
    assert_eq!(result.changed_cells, 0);
    assert_eq!(second_sink.write_calls, 0);
}

#[test]
fn flush_uses_ris_before_a_terminal_history_reset() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[?7l\x1b[1;1Hshell").expect("seed");
    let mut plan = test_plan();
    plan.reset_terminal = true;
    let surface = make_surface(&previous, plan);
    let mut sink = TestSink::default();
    let mut metrics = Metrics::default();
    flush_frame(FrameCommitInput {
        previous: &mut previous,
        surface: &surface,
        repaint_window: FrameRepaintWindow::from_plan(surface.plan, FrameRepaintWindowOptions::default()),
        synchronized_update: true,
        history_reset_uses_ris: true,
        scroll_plan: crate::frame_scroll_plan::merge(surface.plan.layout.rows(), 1, 0, 0),
        document_append: &FrameDocumentAppend::default(),
        terminal_transition: FrameTerminalTransition::None,
        prepared_movement: None,
        sink: &mut sink,
        metrics: &mut metrics,
    })
    .expect("flush");
    let ris = find_bytes(&sink.bytes, b"\x1bc").expect("ris");
    let interactive = find_bytes(&sink.bytes, INTERACTIVE_MODE_ENABLE_SEQUENCE.as_bytes()).expect("modes");
    let sync = find_bytes(&sink.bytes, b"\x1b[?2026h").expect("sync");
    let hide = find_bytes(&sink.bytes, b"\x1b[?25l").expect("hide");
    let scrollback = find_bytes(&sink.bytes, b"\x1b[3J").expect("scrollback");
    assert!(ris < sync);
    assert!(ris < interactive);
    assert!(interactive < sync);
    assert!(sync < hide);
    assert!(hide < scrollback);
}

#[test]
fn flush_reports_document_movement_beyond_terminal_height_as_committed() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let mut plan = test_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::TerminalScroll,
            top: 2,
            bottom: 4,
        })
        .expect("invalidation");
    plan.footer_clean_allowed = false;
    let surface = make_surface(&previous, plan);
    let mut sink = TestSink::default();
    let result = flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        99,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("flush");
    assert_eq!(result.shadow_state, ShadowCommitState::Committed);
    assert_eq!(result.terminal_scroll_rows_committed, 99);
}

#[test]
fn normal_screen_restore_preserves_saved_modes_through_reset_replay() {
    let mut previous = Grid::new(8, 4).expect("grid");
    previous.feed(b"\x1b[?7lnormal\x1b[?1049halternate").expect("alternate");
    let transition = FrameTerminalTransition::RestoreNormalScreen {
        mouse_tracking_active: true,
    };
    let append = FrameDocumentAppend {
        bytes: b"result\r\n".to_vec(),
        reset_replay: true,
        ..FrameDocumentAppend::default()
    };
    let movement =
        prepare_terminal_movement_for_frame(&previous, &append, 0, 0, 8, 4, 0, transition, FrameReset::Clear)
            .expect("movement");
    assert!(!autowrap(&movement.post_movement));
    assert!(find_bytes(&movement.bytes, b"\x1b[?7l").is_some());
    let mut plan = test_plan();
    plan.reset_terminal = true;
    let surface = make_surface(&movement.post_movement, plan);
    let mut sink = TestSink::default();
    let result =
        flush_test_frame(&mut previous, &surface, &mut sink, 0, &append, Some(&movement), true).expect("flush");
    assert!(result.is_committed());
    assert!(!autowrap(&previous));
    assert_eq!(
        sink.bytes
            .windows(ALTERNATE_SCREEN_LEAVE_SEQUENCE.len())
            .filter(|window| { *window == ALTERNATE_SCREEN_LEAVE_SEQUENCE.as_bytes() })
            .count(),
        1
    );
    let sync = find_bytes(&sink.bytes, b"\x1b[?2026h").expect("sync");
    let hide = find_bytes(&sink.bytes, b"\x1b[?25l").expect("hide");
    let reset = find_bytes(&sink.bytes, b"\x1b[0m\x1b[2J\x1b[3J\x1b[H").expect("reset");
    let restore = find_bytes(&sink.bytes, transition.sequence()).expect("normal-screen restore");
    assert!(sync < hide);
    assert!(hide < reset);
    assert!(restore < reset);
}

#[test]
fn partial_retry_invalidation_follows_the_requested_repaint_window() {
    let mut previous = Grid::new(8, 4).expect("grid");
    let mut plan = test_plan();
    plan.invalidation
        .append(FrameInvalidationRange {
            reason: FrameInvalidationReason::ExternalClear,
            top: 3,
            bottom: 4,
        })
        .expect("invalidation");
    let surface = make_surface(&previous, plan);
    let mut sink = TestSink {
        fail: true,
        ..TestSink::default()
    };
    let mut metrics = Metrics::default();
    let result = flush_frame(FrameCommitInput {
        previous: &mut previous,
        surface: &surface,
        repaint_window: FrameRepaintWindow::from_plan(
            surface.plan,
            FrameRepaintWindowOptions {
                include_transcript: false,
                ..FrameRepaintWindowOptions::default()
            },
        ),
        synchronized_update: false,
        history_reset_uses_ris: false,
        scroll_plan: FrameScrollPlan::none(4, 1),
        document_append: &FrameDocumentAppend::default(),
        terminal_transition: FrameTerminalTransition::None,
        prepared_movement: None,
        sink: &mut sink,
        metrics: &mut metrics,
    })
    .expect("partial");
    let retry = result.retry_invalidation().expect("retry");
    assert_eq!(retry.reason, FrameInvalidationReason::PartialWrite);
    assert_eq!((retry.top, retry.bottom), (3, 4));
}

#[test]
fn flush_preserves_osc_8_hyperlink_diff_output() {
    let mut previous = Grid::new(16, 4).expect("grid");
    let mut plan = test_plan();
    plan.layout = Layout::from_geometry(4, 16, 2, 3, 3, 3, 4);
    let mut surface = FrameSurface::from_shadow(plan, &previous).expect("surface");
    surface
        .write_ansi_band(
            2,
            1,
            b"\x1b]8;;https://example.com\x1b\\X\x1b]8;;\x1b\\",
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("hyperlink");
    surface
        .write_ansi_band(3, 1, b">", CellOwner::Footer, OwnerWritePolicy::SameOwner)
        .expect("footer");
    let mut sink = TestSink::default();
    flush_test_frame(
        &mut previous,
        &surface,
        &mut sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        false,
    )
    .expect("flush");
    assert!(find_bytes(&sink.bytes, b"\x1b]8;;https://example.com\x1b\\").is_some());
    let cell = previous.cell_at(2, 1).expect("cell");
    assert_eq!(
        previous.hyperlink_url(cell.style.hyperlink_id),
        Some(b"https://example.com".as_slice())
    );
}

#[test]
fn authoritative_shadow_steady_state_rejects_mode_presentation_and_cursor_drift() {
    let mut expected = Grid::new(8, 4).expect("expected");
    expected.feed(b"\x1b[?7l").expect("autowrap");
    let mut shadow = expected.clone();
    shadow.set_defer_sync_updates(false);
    assert!(authoritative_shadow_has_steady_state(&shadow, false, true));

    let mut synchronized = shadow.clone();
    synchronized.feed(b"\x1b[?2026h").expect("sync");
    assert!(!authoritative_shadow_has_steady_state(&synchronized, false, true));
    let wrapped = Grid::new(8, 4).expect("wrapped");
    assert!(!authoritative_shadow_has_steady_state(&wrapped, false, true));
    let mut hidden = shadow.clone();
    hidden.feed(b"\x1b[?25l").expect("hidden");
    assert!(!authoritative_shadow_has_steady_state(&hidden, false, true));
    let mut styled = shadow.clone();
    styled.feed(b"\x1b[1m").expect("style");
    assert!(!authoritative_shadow_has_steady_state(&styled, false, true));
    let mut linked = shadow;
    linked.feed(b"\x1b]8;;https://example.com\x1b\\").expect("link");
    assert!(!authoritative_shadow_has_steady_state(&linked, false, true));
}

#[test]
fn prepared_movement_keeps_append_links_before_painted_links() {
    let mut previous = Grid::new(16, 4).expect("grid");
    previous
        .feed(b"\x1b]8;;https://old.example\x1b\\\x1b]8;;\x1b\\")
        .expect("old link");
    let append = FrameDocumentAppend {
        bytes: concat!(
            "\x1b]8;;https://a.example\x1b\\a\x1b]8;;\x1b\\\r\n",
            "1\r\n2\r\n3\r\n4\r\n",
            "\x1b]8;;https://b.example\x1b\\b\x1b]8;;\x1b\\"
        )
        .as_bytes()
        .to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    let movement = prepare_terminal_movement(&previous, &append, 5, 16, 4).expect("movement");
    assert_eq!(
        movement.post_movement.hyperlink_url(1),
        Some(b"https://old.example".as_slice())
    );
    assert_eq!(
        movement.post_movement.hyperlink_url(2),
        Some(b"https://a.example".as_slice())
    );
    assert_eq!(
        movement.post_movement.hyperlink_url(3),
        Some(b"https://b.example".as_slice())
    );
    let mut plan = test_plan();
    plan.layout = Layout::from_geometry(4, 16, 2, 3, 3, 3, 4);
    let mut surface = FrameSurface::from_shadow(plan, &movement.post_movement).expect("surface");
    surface
        .write_ansi_band(
            2,
            1,
            b"\x1b]8;;https://b.example\x1b\\B\x1b]8;;\x1b\\",
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("existing link");
    surface
        .write_ansi_band(
            3,
            1,
            b"\x1b]8;;https://c.example\x1b\\C\x1b]8;;\x1b\\",
            CellOwner::Footer,
            OwnerWritePolicy::SameOwner,
        )
        .expect("painted link");
    assert_eq!(surface.hyperlink_url(4), Some(b"https://c.example".as_slice()));
    let mut sink = TestSink::default();
    let result =
        flush_test_frame(&mut previous, &surface, &mut sink, 5, &append, Some(&movement), false).expect("flush");
    assert!(result.is_committed());
    assert!(result.document_append_committed);
    assert_eq!(previous.hyperlink_url(4), Some(b"https://c.example".as_slice()));
}

#[test]
fn retry_acknowledges_document_append_and_scroll_exactly_once() {
    let append = FrameDocumentAppend {
        bytes: b"x\r\n".to_vec(),
        start_row: 4,
        ..FrameDocumentAppend::default()
    };
    let mut previous = Grid::new(8, 4).expect("grid");
    let movement = prepare_terminal_movement(&previous, &append, 1, 8, 4).expect("movement");
    let surface = make_surface(&movement.post_movement, test_plan());
    let mut first_sink = TestSink {
        fail_after_prefix: Some(b"\x1b[?2026h".len() + b"\x1b[?25l".len() + movement.document_append_end),
        ..TestSink::default()
    };
    let failed = flush_test_frame(
        &mut previous,
        &surface,
        &mut first_sink,
        1,
        &append,
        Some(&movement),
        true,
    )
    .expect("partial");
    assert!(!failed.is_committed());
    assert!(failed.document_append_applied());
    let scroll_plan = crate::frame_scroll_plan::merge(4, 1, 0, 1);
    assert_eq!(failed.scroll_commit(scroll_plan).physical_terminal_scroll_rows, 1);

    let mut retry_plan = test_plan();
    retry_plan
        .invalidation
        .append(failed.retry_invalidation().expect("retry"))
        .expect("invalidation");
    let retry_surface = make_surface(&previous, retry_plan);
    let mut retry_sink = TestSink::default();
    let retry = flush_test_frame(
        &mut previous,
        &retry_surface,
        &mut retry_sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("retry");
    assert!(retry.is_committed());
    assert!(find_bytes(&retry_sink.bytes, &append.bytes).is_none());
}

#[test]
fn partial_terminal_sequence_cuts_retry_to_the_uninterrupted_grid_and_cursor() {
    let mut uninterrupted = Grid::new(8, 4).expect("grid");
    let surface = make_surface(&uninterrupted, test_plan());
    let mut uninterrupted_sink = TestSink::default();
    flush_test_frame(
        &mut uninterrupted,
        &surface,
        &mut uninterrupted_sink,
        0,
        &FrameDocumentAppend::default(),
        None,
        true,
    )
    .expect("uninterrupted");
    let sync_end = find_bytes(&uninterrupted_sink.bytes, b"\x1b[?2026l").expect("sync end");
    let paint = find_bytes(&uninterrupted_sink.bytes, b"hi").expect("paint");
    for cut in [2, b"\x1b[?2026h".len(), paint + 1, sync_end + 2] {
        let mut authoritative = Grid::new(8, 4).expect("grid");
        let mut physical = Grid::new(8, 4).expect("grid");
        let surface = make_surface(&authoritative, test_plan());
        let mut failing_sink = TestSink {
            fail_after_prefix: Some(cut),
            ..TestSink::default()
        };
        let failed = flush_test_frame(
            &mut authoritative,
            &surface,
            &mut failing_sink,
            0,
            &FrameDocumentAppend::default(),
            None,
            true,
        )
        .expect("partial");
        assert!(!failed.is_committed());
        physical.feed(&failing_sink.bytes).expect("physical prefix");

        let mut retry_plan = test_plan();
        retry_plan
            .invalidation
            .append(failed.retry_invalidation().expect("retry"))
            .expect("invalidation");
        let retry_surface = make_surface(&authoritative, retry_plan);
        let mut retry_sink = TestSink::default();
        let retry = flush_test_frame(
            &mut authoritative,
            &retry_surface,
            &mut retry_sink,
            0,
            &FrameDocumentAppend::default(),
            None,
            true,
        )
        .expect("retry");
        assert!(retry.is_committed());
        physical.feed(&retry_sink.bytes).expect("physical retry");
        assert_grids_equal(&uninterrupted, &authoritative);
        assert_grids_equal(&uninterrupted, &physical);
    }
}

#[test]
fn normal_screen_restore_partial_write_retries_to_the_committed_frame() {
    let transition = FrameTerminalTransition::RestoreNormalScreen {
        mouse_tracking_active: true,
    };
    let mut expected = Grid::new(8, 4).expect("grid");
    expected.feed(b"normal\x1b[?1049halternate").expect("alternate");
    let expected_movement = prepare_terminal_movement_for_frame(
        &expected,
        &FrameDocumentAppend::default(),
        0,
        0,
        8,
        4,
        0,
        transition,
        FrameReset::None,
    )
    .expect("movement");
    let expected_surface = make_surface(&expected_movement.post_movement, test_plan());
    let mut expected_sink = TestSink::default();
    flush_test_frame(
        &mut expected,
        &expected_surface,
        &mut expected_sink,
        0,
        &FrameDocumentAppend::default(),
        Some(&expected_movement),
        true,
    )
    .expect("expected");

    let mut authoritative = Grid::new(8, 4).expect("grid");
    authoritative.feed(b"normal\x1b[?1049halternate").expect("alternate");
    let mut physical = authoritative.clone();
    let movement = prepare_terminal_movement_for_frame(
        &authoritative,
        &FrameDocumentAppend::default(),
        0,
        0,
        8,
        4,
        0,
        transition,
        FrameReset::None,
    )
    .expect("movement");
    let surface = make_surface(&movement.post_movement, test_plan());
    let cut = b"\x1b[?2026h".len() + b"\x1b[?25l".len() + transition.sequence().len() + 3;
    let mut failing_sink = TestSink {
        fail_after_prefix: Some(cut),
        ..TestSink::default()
    };
    let failed = flush_test_frame(
        &mut authoritative,
        &surface,
        &mut failing_sink,
        0,
        &FrameDocumentAppend::default(),
        Some(&movement),
        true,
    )
    .expect("partial");
    physical.feed(&failing_sink.bytes).expect("physical prefix");

    let mut retry_plan = test_plan();
    retry_plan
        .invalidation
        .append(failed.retry_invalidation().expect("retry"))
        .expect("invalidation");
    let retry_movement = prepare_terminal_movement_for_frame(
        &authoritative,
        &FrameDocumentAppend::default(),
        0,
        0,
        8,
        4,
        0,
        transition,
        FrameReset::None,
    )
    .expect("retry movement");
    let retry_surface = make_surface(&retry_movement.post_movement, retry_plan);
    let mut retry_sink = TestSink::default();
    flush_test_frame(
        &mut authoritative,
        &retry_surface,
        &mut retry_sink,
        0,
        &FrameDocumentAppend::default(),
        Some(&retry_movement),
        true,
    )
    .expect("retry");
    physical.feed(&retry_sink.bytes).expect("physical retry");
    assert_grids_equal(&expected, &authoritative);
    assert_grids_equal(&expected, &physical);
}

#[test]
fn partial_writes_across_resize_external_clear_and_reset_retry_to_the_same_state() {
    #[derive(Clone, Copy)]
    enum RecoveryScenario {
        Resize,
        ExternalClear,
        Reset,
    }

    for scenario in [
        RecoveryScenario::Resize,
        RecoveryScenario::ExternalClear,
        RecoveryScenario::Reset,
    ] {
        let plan = match scenario {
            RecoveryScenario::Resize => {
                let mut plan = test_plan();
                plan.layout = Layout::from_geometry(5, 8, 3, 4, 4, 4, 5);
                plan.viewport.bottom_row = 3;
                plan.viewport.last_visible_row = 3;
                plan.transcript_band.bottom = 3;
                plan.footer = FooterRows {
                    top: 4,
                    top_divider: 4,
                    banner: 4,
                    banner_active: false,
                    banner_rows: 0,
                    input_base: 4,
                    picker_divider: 4,
                    picker_start: 5,
                    bottom_divider: 4,
                    hint: 5,
                    total_rows: 2,
                    composer_top_chrome_rows: 1,
                };
                plan.footer_band = FrameBand {
                    top: 4,
                    bottom: 5,
                    owner: CellOwner::Footer,
                };
                plan.cursor_target = Some(FrameCursorTarget {
                    row: 4,
                    col: 2,
                    visible: true,
                });
                plan
            }
            RecoveryScenario::ExternalClear => {
                let mut plan = test_plan();
                plan.invalidation
                    .append(FrameInvalidationRange {
                        reason: FrameInvalidationReason::ExternalClear,
                        top: 2,
                        bottom: 4,
                    })
                    .expect("invalidation");
                plan
            }
            RecoveryScenario::Reset => {
                let mut plan = test_plan();
                plan.reset_terminal = true;
                plan
            }
        };

        let frame_reset = if plan.reset_terminal {
            FrameReset::Clear
        } else {
            FrameReset::None
        };
        let mut expected = Grid::new(8, 4).expect("grid");
        expected.feed(b"\x1b[1;1Hold\x1b[2;1Hstate").expect("seed");
        let expected_movement = prepare_terminal_movement_for_frame(
            &expected,
            &FrameDocumentAppend::default(),
            0,
            0,
            plan.layout.cols(),
            plan.layout.rows(),
            0,
            FrameTerminalTransition::None,
            frame_reset,
        )
        .expect("movement");
        let expected_surface = make_surface(&expected_movement.post_movement, plan);
        let mut expected_sink = TestSink::default();
        flush_test_frame(
            &mut expected,
            &expected_surface,
            &mut expected_sink,
            0,
            &FrameDocumentAppend::default(),
            Some(&expected_movement),
            true,
        )
        .expect("expected");

        let mut authoritative = Grid::new(8, 4).expect("grid");
        authoritative.feed(b"\x1b[1;1Hold\x1b[2;1Hstate").expect("seed");
        let mut physical = authoritative.clone();
        match scenario {
            RecoveryScenario::Resize => {
                physical.resize(8, 5).expect("resize");
            }
            RecoveryScenario::ExternalClear => {
                physical
                    .feed(b"\x1b[2;1H\x1b[2K\x1b[3;1H\x1b[2K\x1b[4;1H\x1b[2K")
                    .expect("external clear");
            }
            RecoveryScenario::Reset => {}
        }
        let movement = prepare_terminal_movement_for_frame(
            &authoritative,
            &FrameDocumentAppend::default(),
            0,
            0,
            plan.layout.cols(),
            plan.layout.rows(),
            0,
            FrameTerminalTransition::None,
            frame_reset,
        )
        .expect("movement");
        let surface = make_surface(&movement.post_movement, plan);
        let mut failing_sink = TestSink {
            fail_after_prefix: Some(3),
            ..TestSink::default()
        };
        let failed = flush_test_frame(
            &mut authoritative,
            &surface,
            &mut failing_sink,
            0,
            &FrameDocumentAppend::default(),
            Some(&movement),
            true,
        )
        .expect("partial");
        physical.feed(&failing_sink.bytes).expect("physical prefix");

        let mut retry_plan = plan;
        retry_plan
            .invalidation
            .append(failed.retry_invalidation().expect("retry"))
            .expect("invalidation");
        let retry_movement = prepare_terminal_movement_for_frame(
            &authoritative,
            &FrameDocumentAppend::default(),
            0,
            0,
            retry_plan.layout.cols(),
            retry_plan.layout.rows(),
            0,
            FrameTerminalTransition::None,
            frame_reset,
        )
        .expect("retry movement");
        let retry_surface = make_surface(&retry_movement.post_movement, retry_plan);
        let mut retry_sink = TestSink::default();
        flush_test_frame(
            &mut authoritative,
            &retry_surface,
            &mut retry_sink,
            0,
            &FrameDocumentAppend::default(),
            Some(&retry_movement),
            true,
        )
        .expect("retry");
        physical.feed(&retry_sink.bytes).expect("physical retry");
        assert_grids_equal(&expected, &authoritative);
        assert_grids_equal(&expected, &physical);
    }
}

// `flushFrame shadow feed retry converges physical and authoritative grids` and the deterministic clone/feed/resize fault cases are not expressible through the Rust API. Partial sink recovery and convergence are covered above.
