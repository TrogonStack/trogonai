use trogonai_harness_terminal::engine::Color;
use trogonai_harness_types::Layout;

use super::*;
use crate::activity_overlay::ActivityPlacement;
use crate::footer_layout::FooterRows;
use crate::frame_surface::OwnerWritePolicy;
use crate::paint_plan::{
    CellOwner, FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationSet, PaintPlan,
};
use crate::viewport_selection::ViewportSelection;

#[test]
fn grid_cell_comparison_resolves_hyperlink_uri_instead_of_numeric_id() {
    let mut left = Grid::new(8, 2).expect("valid grid");
    left.feed(b"\x1b]8;;https://unused.example\x1b\\\x1b]8;;\x1b\\")
        .expect("valid hyperlink");
    left.feed(b"\x1b[1;1H\x1b]8;;https://same.example\x1b\\X\x1b]8;;\x1b\\")
        .expect("valid hyperlink");

    let mut right = Grid::new(8, 2).expect("valid grid");
    right
        .feed(b"\x1b]8;;https://same.example\x1b\\X\x1b]8;;\x1b\\")
        .expect("valid hyperlink");
    right
        .feed(b"\x1b]8;;https://unused.example\x1b\\\x1b]8;;\x1b\\")
        .expect("valid hyperlink");

    let left_cell = left.cell_at(1, 1).expect("left cell");
    let right_cell = right.cell_at(1, 1).expect("right cell");
    assert_eq!(left_cell.style.hyperlink_id, 2);
    assert_eq!(right_cell.style.hyperlink_id, 1);
    assert!(grid_cells_equal(&left, left_cell, &right, right_cell));

    let mut different = right_cell;
    different.style.hyperlink_id = 2;
    assert!(!grid_cells_equal(&left, left_cell, &right, different));

    let mut missing = right_cell;
    missing.style.hyperlink_id = 99;
    assert!(!grid_cells_equal(&left, left_cell, &right, missing));

    let mut unlinked = right_cell;
    unlinked.style.hyperlink_id = 0;
    assert!(!grid_cells_equal(&left, left_cell, &right, unlinked));

    let mut different_codepoint = right_cell;
    different_codepoint.codepoint = 'Y';
    assert!(!grid_cells_equal(&left, left_cell, &right, different_codepoint));

    let mut different_color = right_cell;
    different_color.style.fg = Color::Indexed(1);
    assert!(!grid_cells_equal(&left, left_cell, &right, different_color));

    let mut different_flags = right_cell;
    different_flags.style.flags.bold = true;
    assert!(!grid_cells_equal(&left, left_cell, &right, different_flags));
}

#[test]
fn grid_cell_comparison_distinguishes_link_identities_on_the_same_uri() {
    let mut first = Grid::new(8, 1).expect("valid grid");
    first
        .feed(b"\x1b]8;id=trogonai-1;https://example.com\x1b\\X\x1b]8;;\x1b\\")
        .expect("valid hyperlink");
    let mut second = Grid::new(8, 1).expect("valid grid");
    second
        .feed(b"\x1b]8;id=trogonai-2;https://example.com\x1b\\X\x1b]8;;\x1b\\")
        .expect("valid hyperlink");

    assert!(!grid_cells_equal(
        &first,
        first.cell_at(1, 1).expect("cell"),
        &second,
        second.cell_at(1, 1).expect("cell"),
    ));
}

#[test]
fn grid_cell_comparison_resolves_combining_suffix_bytes_instead_of_base_glyph() {
    let mut acute = Grid::new(8, 1).expect("valid grid");
    acute.feed("e\u{0301}".as_bytes()).expect("valid text");

    let mut cedilla = Grid::new(8, 1).expect("valid grid");
    cedilla.feed("e\u{0327}".as_bytes()).expect("valid text");

    assert!(!grid_cells_equal(
        &acute,
        acute.cell_at(1, 1).expect("acute cell"),
        &cedilla,
        cedilla.cell_at(1, 1).expect("cedilla cell"),
    ));
}

#[test]
fn grid_surface_comparison_resolves_remapped_hyperlink_and_combining_resources() {
    let mut grid = Grid::new(16, 3).expect("valid grid");
    grid.feed(b"\x1b]8;;https://unused.example\x1b\\\x1b]8;;\x1b\\")
        .expect("valid hyperlink");
    grid.feed("\x1b[2;1H\x1b]8;;https://same.example\x1b\\e\u{0301}\x1b]8;;\x1b\\".as_bytes())
        .expect("valid text");

    let mut surface = FrameSurface::from_shadow(cell_match_test_plan(), &grid).expect("valid frame surface");
    surface
        .write_ansi_band(
            2,
            1,
            "\x1b]8;;https://same.example\x1b\\e\u{0301}\x1b]8;;\x1b\\".as_bytes(),
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("valid band");

    let grid_cell = grid.cell_at(2, 1).expect("grid cell");
    let surface_cell = surface.cell_at(2, 1).expect("surface cell");
    assert_eq!(grid_cell.style.hyperlink_id, 2);
    assert_eq!(surface_cell.style.hyperlink_id, 2);
    assert!(grid_surface_cells_equal(&grid, grid_cell, &surface, surface_cell));

    surface
        .write_ansi_band(
            2,
            1,
            "\x1b]8;;https://same.example\x1b\\e\u{0327}\x1b]8;;\x1b\\".as_bytes(),
            CellOwner::Transcript,
            OwnerWritePolicy::SameOwner,
        )
        .expect("valid band");
    assert!(!grid_surface_cells_equal(
        &grid,
        grid_cell,
        &surface,
        surface.cell_at(2, 1).expect("surface cell"),
    ));
}

fn cell_match_test_plan() -> PaintPlan {
    PaintPlan {
        layout: Layout::from_geometry(3, 16, 2, 3, 3, 3, 3),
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
            picker_start: 3,
            bottom_divider: 3,
            hint: 3,
            total_rows: 1,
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
            bottom: 3,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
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
