use trogonai_harness_types::Layout;

use super::*;
use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::paint_plan::{FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationSet};
use crate::viewport_selection::ViewportSelection;

fn test_plan(activity: CellOwner) -> PaintPlan {
    let activity_placement = if activity == CellOwner::Activity {
        ActivityPlacement::TransientRow {
            row: 4,
            row_count: 1,
            gap_above_rows: 0,
            footer_clearance_rows: 0,
            tool_row: None,
        }
    } else {
        ActivityPlacement::None
    };
    PaintPlan {
        layout: Layout::from_geometry(6, 8, 4, 5, 5, 5, 6),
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
        footer: FooterRows {
            top: 5,
            top_divider: 5,
            banner: 5,
            banner_active: false,
            banner_rows: 0,
            input_base: 5,
            picker_divider: 5,
            picker_start: 6,
            bottom_divider: 5,
            hint: 6,
            total_rows: 2,
            composer_top_chrome_rows: 1,
        },
        activity: activity_placement,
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
        activity_band: if activity == CellOwner::Activity {
            FrameBand {
                top: 4,
                bottom: 4,
                owner: CellOwner::Activity,
            }
        } else {
            FrameBand::empty(CellOwner::Activity)
        },
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: 5,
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

fn shadow(cols: u16) -> Grid {
    let mut grid = Grid::new(cols, 6).expect("valid grid");
    grid.feed(b"\x1b[1;1Hshell").expect("valid ANSI");
    grid
}

#[test]
fn shell_rows_are_preserved_and_owned_bands_start_blank() {
    let surface = FrameSurface::from_shadow(test_plan(CellOwner::Activity), &shadow(8)).expect("surface");
    assert_eq!(surface.cell_at(1, 1).expect("cell").codepoint, 's');
    assert_eq!(surface.cell_at(1, 1).expect("cell").owner, CellOwner::PreservedShell);
    assert_eq!(surface.cell_at(2, 1).expect("cell").owner, CellOwner::Transcript);
    assert_eq!(surface.cell_at(4, 1).expect("cell").owner, CellOwner::Activity);
    assert_eq!(surface.cell_at(5, 1).expect("cell").owner, CellOwner::Footer);
}

#[test]
fn preserved_shell_mutation_is_rejected() {
    let mut surface = FrameSurface::from_shadow(test_plan(CellOwner::Transcript), &shadow(8)).expect("surface");
    assert_eq!(
        surface.write_cell(1, 1, blank_cell(CellOwner::PreservedShell), OwnerWritePolicy::SameOwner),
        Err(FrameSurfaceError::PreservedShellMutation)
    );
}

#[test]
fn overlay_policy_alone_allows_activity_over_transcript() {
    let mut plan = test_plan(CellOwner::Transcript);
    plan.activity = ActivityPlacement::OverlayEntry(3);
    let mut surface = FrameSurface::from_shadow(plan, &shadow(8)).expect("surface");
    let cell = FrameCell {
        codepoint: '*',
        width: 1,
        combining_suffix_id: 0,
        style: Style::default(),
        owner: CellOwner::Activity,
    };
    assert_eq!(
        surface.write_cell(3, 1, cell, OwnerWritePolicy::SameOwner),
        Err(FrameSurfaceError::WriteOutsideBand)
    );
    surface
        .write_cell(3, 1, cell, OwnerWritePolicy::ActivityOverTranscript)
        .expect("overlay");
}

#[test]
fn one_wrapped_link_keeps_its_identity_and_same_uri_links_stay_distinct() {
    let mut plan = test_plan(CellOwner::Transcript);
    plan.layout = Layout::from_geometry(6, 16, 4, 5, 5, 5, 6);
    let mut surface = FrameSurface::from_shadow(plan, &shadow(16)).expect("surface");
    let first = "\x1b]8;id=trogonai-1;https://example.com\x1b\\";
    let second = "\x1b]8;id=trogonai-2;https://example.com\x1b\\";
    let close = "\x1b]8;;\x1b\\";
    surface
        .write_ansi_band(
            2,
            2,
            format!("{first}first{close}\x1b[2;1H{first}second{close}").as_bytes(),
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("write");
    surface
        .write_ansi_band(
            4,
            1,
            format!("{second}third{close}").as_bytes(),
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("write");

    let target = surface.copy_to_target_grid().expect("target grid");
    let link_at = |row| target.cell_at(row, 1).expect("cell").style.hyperlink_id;
    assert_eq!(link_at(2), link_at(3));
    assert_ne!(link_at(2), link_at(4));
    assert_eq!(target.hyperlink_params(link_at(2)), Some(b"id=trogonai-1".as_slice()));
    assert_eq!(target.hyperlink_params(link_at(4)), Some(b"id=trogonai-2".as_slice()));
}

#[test]
fn ansi_band_preserves_wrap_newlines_unicode_and_hyperlinks() {
    let mut plan = test_plan(CellOwner::Transcript);
    plan.layout = Layout::from_geometry(6, 4, 4, 5, 5, 5, 6);
    let mut surface = FrameSurface::from_shadow(plan, &shadow(4)).expect("surface");
    let result = surface
        .write_ansi_band(2, 2, b"abcdef", CellOwner::Transcript, OwnerWritePolicy::SameOwner)
        .expect("write");
    assert_eq!(result.rows_touched, 2);
    assert_eq!(surface.cell_at(3, 1).expect("cell").codepoint, 'e');
    surface
        .write_ansi_band(
            2,
            1,
            "\x1b]8;;https://x\x1b\\X\x1b]8;;\x1b\\".as_bytes(),
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("link");
    let cell = surface.cell_at(2, 1).expect("cell");
    assert_eq!(
        surface.hyperlink_url(cell.style.hyperlink_id),
        Some(b"https://x".as_slice())
    );
}

#[test]
fn ansi_overflow_is_rejected_but_no_wrap_clamps_printable_text() {
    let mut plan = test_plan(CellOwner::Transcript);
    plan.layout = Layout::from_geometry(6, 4, 4, 5, 5, 5, 6);
    let mut surface = FrameSurface::from_shadow(plan, &shadow(4)).expect("surface");
    assert_eq!(
        surface.write_ansi_band(5, 1, b"abcdx", CellOwner::Footer, OwnerWritePolicy::SameOwner),
        Err(FrameSurfaceError::AnsiBandOverflow)
    );
    surface
        .write_ansi_band_no_wrap(5, 1, b"abcdx", CellOwner::Footer, OwnerWritePolicy::SameOwner)
        .expect("clamped");
    assert_eq!(surface.cell_at(5, 4).expect("cell").codepoint, 'x');
}

#[test]
fn materialized_grid_preserves_wide_cells_and_resources() {
    let mut surface = FrameSurface::from_shadow(test_plan(CellOwner::Transcript), &shadow(8)).expect("surface");
    surface
        .write_ansi_band(
            2,
            1,
            "漢".as_bytes(),
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("wide");
    surface.validate().expect("valid surface");
    let grid = surface.copy_to_target_grid().expect("grid");
    assert_eq!(grid.cell_at(2, 1).expect("lead").width, 2);
    assert_eq!(grid.cell_at(2, 2).expect("tail").width, 0);
}
