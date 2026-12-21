use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::{Layout, Metrics};

use super::*;
use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::frame_scroll_plan::{FrameDocumentAppend, FrameScrollPlan};
use crate::paint_plan::{
    FooterReservationSource, FrameBand, FrameInvalidationSet, FrameRepaintWindow, FrameRepaintWindowOptions, PaintPlan,
};
use crate::terminal_diff::{
    FrameCommitInput, FrameSinkWriteResult, FrameTerminalTransition, ShadowCommitState, flush_frame,
};
use crate::viewport_selection::ViewportSelection;

fn geometry(top: u16) -> Geometry {
    Geometry {
        top,
        top_divider: top,
        input_base: top,
        bottom_divider: top,
        hint: top,
        ..Geometry::default()
    }
}

fn footer_surface_test_plan(cols: u16) -> PaintPlan {
    PaintPlan {
        layout: Layout::from_geometry(6, cols, 3, 4, 5, 5, 6),
        viewport: ViewportSelection {
            top_row: 2,
            bottom_row: 3,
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
            top: 4,
            top_divider: 4,
            banner: 4,
            banner_active: false,
            banner_rows: 0,
            input_base: 5,
            picker_divider: 5,
            picker_start: 6,
            bottom_divider: 5,
            hint: 6,
            total_rows: 3,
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
            bottom: 3,
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand::empty(CellOwner::Activity),
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 4,
            bottom: 6,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: 5,
            col: 1,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::FooterLayout,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

fn surface(cols: u16, plan: PaintPlan) -> FrameSurface {
    let shadow = Grid::new(cols, 6).expect("valid shadow");
    FrameSurface::from_shadow(plan, &shadow).expect("valid surface")
}

#[test]
fn composed_frame_installation_transfers_rows() {
    let mut viewport = FooterViewport::default();
    viewport.push_owned_row(4, b"old".to_vec());
    let mut composed = ComposedFooterFrame::default();
    composed.push_composed_row(5, b"new".to_vec());
    composed.cursor = Cursor { row: 5, col: 4 };
    composed.cursor_visible = false;

    viewport.install_composed_frame(geometry(5), &mut composed);

    assert_eq!(
        viewport.rows,
        [ComposedFooterRow {
            row: 5,
            text: b"new".to_vec(),
        }]
    );
    assert_eq!(viewport.cursor, Cursor { row: 5, col: 4 });
    assert!(!viewport.cursor_visible);
    assert!(composed.rows.is_empty());
}

#[test]
fn committed_footer_geometry_maps_pointer_cells_into_its_input_window() {
    let geometry = Geometry {
        top: 4,
        top_divider: 4,
        input_first: 5,
        input_window_first: 7,
        input_base: 7,
        bottom_divider: 8,
        hint: 9,
        ..Geometry::default()
    };

    assert_eq!(
        geometry.input_pointer_position(5, 1, 2),
        Some(InputPointerPosition {
            row_index: 7,
            content_column: 0,
        })
    );
    assert_eq!(
        geometry.input_pointer_position(7, 6, 2),
        Some(InputPointerPosition {
            row_index: 9,
            content_column: 3,
        })
    );
    assert_eq!(geometry.input_pointer_position(4, 3, 2), None);
    assert_eq!(geometry.input_pointer_position(8, 3, 2), None);
    assert_eq!(geometry.input_pointer_position(5, 0, 2), None);
}

#[test]
fn painting_footer_writes_footer_owners_cursor_and_remaps_hyperlinks() {
    let plan = footer_surface_test_plan(16);
    let mut surface = surface(16, plan);
    let mut frame = ComposedFooterFrame::default();
    frame.push_composed_row(4, b"top".to_vec());
    frame.push_composed_row(5, b"\x1b]8;;https://example.com\x1b\\X\x1b]8;;\x1b\\".to_vec());
    frame.cursor = Cursor { row: 5, col: 2 };

    let result = paint_footer_into_surface(&mut surface, &frame).expect("footer paint");

    assert_eq!(
        result,
        FooterPaintResult {
            painted_rows: 2,
            top_row: 4,
            cursor_row: 5,
            cursor_col: 2,
        }
    );
    assert_eq!(
        surface.cursor_target(),
        Some(FrameCursorTarget {
            row: 5,
            col: 2,
            visible: true,
        })
    );
    for row in 4..=6 {
        for col in 1..=16 {
            assert_eq!(surface.cell_at(row, col).expect("footer cell").owner, CellOwner::Footer);
        }
    }
    let linked_cell = surface.cell_at(5, 1).expect("linked cell");
    assert_ne!(linked_cell.style.hyperlink_id, 0);
    assert_eq!(
        surface.hyperlink_url(linked_cell.style.hyperlink_id),
        Some(b"https://example.com".as_slice())
    );
    surface.validate().expect("valid surface");
}

#[test]
fn painting_footer_preserves_planned_hidden_cursor_visibility() {
    let mut plan = footer_surface_test_plan(16);
    plan.cursor_target = Some(FrameCursorTarget {
        row: 5,
        col: 1,
        visible: false,
    });
    let mut surface = surface(16, plan);
    surface.set_cursor_target(FrameCursorTarget {
        row: 2,
        col: 1,
        visible: true,
    });
    let mut frame = ComposedFooterFrame::default();
    frame.push_composed_row(5, b">".to_vec());
    frame.cursor = Cursor { row: 5, col: 2 };

    paint_footer_into_surface(&mut surface, &frame).expect("footer paint");

    assert_eq!(
        surface.cursor_target(),
        Some(FrameCursorTarget {
            row: 5,
            col: 2,
            visible: false,
        })
    );
}

#[test]
fn painting_footer_preserves_composed_hidden_cursor_visibility() {
    let plan = footer_surface_test_plan(16);
    let mut surface = surface(16, plan);
    let mut frame = ComposedFooterFrame::default();
    frame.push_composed_row(4, b"  Bash command".to_vec());
    frame.cursor = Cursor { row: 4, col: 1 };
    frame.cursor_visible = false;

    paint_footer_into_surface(&mut surface, &frame).expect("footer paint");

    assert_eq!(
        surface.cursor_target(),
        Some(FrameCursorTarget {
            row: 4,
            col: 1,
            visible: false,
        })
    );
}

#[test]
fn composed_hidden_cursor_stays_hidden_through_terminal_frame_flush() {
    let mut previous = Grid::new(16, 6).expect("valid shadow");
    let plan = footer_surface_test_plan(16);
    let mut surface = FrameSurface::from_shadow(plan, &previous).expect("valid surface");
    let mut frame = ComposedFooterFrame::default();
    frame.push_composed_row(4, b"  Bash command".to_vec());
    frame.push_composed_row(5, b"  Do you want to proceed?".to_vec());
    frame.push_composed_row(6, b"    1. Yes".to_vec());
    frame.cursor = Cursor { row: 4, col: 1 };
    frame.cursor_visible = false;
    paint_footer_into_surface(&mut surface, &frame).expect("footer paint");

    let mut output = Vec::new();
    let mut sink = |metrics: &mut Metrics, bytes: &[u8]| {
        output.extend_from_slice(bytes);
        metrics.add_ansi_bytes(bytes.len());
        FrameSinkWriteResult::Complete
    };
    let mut metrics = Metrics::default();
    let document_append = FrameDocumentAppend::default();
    let result = flush_frame(FrameCommitInput {
        previous: &mut previous,
        surface: &surface,
        repaint_window: FrameRepaintWindow::from_plan(plan, FrameRepaintWindowOptions::default()),
        synchronized_update: true,
        history_reset_uses_ris: false,
        scroll_plan: FrameScrollPlan::none(plan.layout.rows(), 1),
        document_append: &document_append,
        terminal_transition: FrameTerminalTransition::None,
        prepared_movement: None,
        sink: &mut sink,
        metrics: &mut metrics,
    })
    .expect("frame flush");

    assert_eq!(result.shadow_state, ShadowCommitState::Committed);
    assert_eq!(result.committed_cursor_row, 4);
    assert_eq!(result.committed_cursor_col, 1);
    assert!(!result.committed_cursor_visible);
    assert!(output.windows(b"Bash command".len()).any(|w| w == b"Bash command"));
    assert!(output.windows(b"\x1b[?25l".len()).any(|w| w == b"\x1b[?25l"));
    assert!(!output.windows(b"\x1b[?25h".len()).any(|w| w == b"\x1b[?25h"));
}

#[test]
fn painting_footer_rejects_rows_outside_footer_band() {
    let plan = footer_surface_test_plan(16);
    let mut surface = surface(16, plan);
    let mut frame = ComposedFooterFrame::default();
    frame.push_composed_row(3, b"bad".to_vec());

    assert_eq!(
        paint_footer_into_surface(&mut surface, &frame),
        Err(FrameSurfaceError::WriteOutsideBand)
    );
}

#[test]
fn painting_footer_clamps_a_row_that_exceeds_footer_width() {
    let plan = footer_surface_test_plan(4);
    let mut surface = surface(4, plan);
    let mut frame = ComposedFooterFrame::default();
    frame.push_composed_row(4, b"abcde".to_vec());

    paint_footer_into_surface(&mut surface, &frame).expect("footer paint");

    assert_eq!(surface.cell_at(4, 1).expect("first cell").codepoint, 'a');
    assert_eq!(surface.cell_at(4, 4).expect("last cell").codepoint, 'e');
}
