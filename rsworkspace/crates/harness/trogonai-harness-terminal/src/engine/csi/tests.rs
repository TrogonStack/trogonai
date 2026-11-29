use crate::engine::Grid;
use crate::engine::color::Color;
use crate::engine::fixture::{expect_row, grid_of};

#[test]
fn cursor_position_moves_the_cursor() {
    let grid = grid_of(10, 4, "\x1b[2;3Hab");
    expect_row(&grid, 2, "  ab");
    assert_eq!(grid.cursor_col, 5);
    assert_eq!(grid.cursor_row, 2);
}

#[test]
fn a_partial_control_sequence_survives_a_feed_boundary() {
    let mut grid = Grid::new(6, 2).expect("a grid of a usable size");
    grid.feed(b"\x1b[2;").expect("bytes within the bounds");
    grid.feed(b"3Hx").expect("bytes within the bounds");
    expect_row(&grid, 2, "  x");
}

#[test]
fn cancel_and_substitute_abandon_a_partial_control_sequence() {
    let mut grid = Grid::new(12, 2).expect("a grid of a usable size");
    grid.feed(b"\x1b[2;").expect("bytes within the bounds");
    grid.feed(b"\x18\x1b[1;1Hcsi").expect("bytes within the bounds");
    expect_row(&grid, 1, "csi");

    grid.feed(b"\x1b]8;;https://bad.example")
        .expect("bytes within the bounds");
    grid.feed(b"\x1aplain").expect("bytes within the bounds");
    expect_row(&grid, 1, "csiplain");
    assert_eq!(grid.current_style.hyperlink_id, 0);
}

#[test]
fn a_graphic_rendition_is_swallowed_and_its_text_kept() {
    expect_row(&grid_of(8, 1, "\x1b[38;5;240m[sys]\x1b[0m x"), 1, "[sys] x");
}

#[test]
fn a_private_keyboard_mode_leaves_the_presentation_alone() {
    let grid = grid_of(8, 1, "\x1b[>4;2m");
    assert_eq!(grid.current_style, crate::engine::style::Style::default());
}

#[test]
fn a_graphic_rendition_tracks_an_indexed_background_onto_written_cells() {
    let grid = grid_of(6, 1, "\x1b[48;5;236mhi\x1b[0m");
    assert_eq!(cell_bg(&grid, 1), Color::Indexed(236));
    assert_eq!(cell_bg(&grid, 2), Color::Indexed(236));
    assert_eq!(cell_bg(&grid, 3), Color::Default);
}

#[test]
fn erasing_a_line_fills_it_with_the_active_background() {
    let grid = grid_of(6, 1, "\x1b[48;5;236mhi\x1b[K");
    for col in 1..=6 {
        assert_eq!(cell_bg(&grid, col), Color::Indexed(236), "column {col}");
    }
}

#[test]
fn a_graphic_rendition_of_zero_resets_to_the_default() {
    let grid = grid_of(4, 1, "\x1b[1;4;48;5;236mhi\x1b[0mok");
    let first = grid.cell_at(1, 1).expect("a cell inside the grid");
    assert!(first.style.flags.bold);
    assert!(first.style.flags.underline);
    assert_eq!(first.style.bg, Color::Indexed(236));
    let third = grid.cell_at(1, 3).expect("a cell inside the grid");
    assert!(!third.style.flags.bold);
    assert!(!third.style.flags.underline);
    assert_eq!(third.style.bg, Color::Default);
}

#[test]
fn a_graphic_rendition_of_nine_and_twenty_nine_apply_and_clear_strikethrough() {
    let grid = grid_of(3, 1, "\x1b[9mx\x1b[29my");
    assert!(grid.cell_at(1, 1).expect("a cell inside the grid").style.flags.strike);
    assert!(!grid.cell_at(1, 2).expect("a cell inside the grid").style.flags.strike);
}

#[test]
fn a_graphic_rendition_reset_keeps_an_open_hyperlink_until_it_is_closed() {
    let grid = grid_of(
        4,
        1,
        "\x1b]8;;https://example.com\x1b\\\x1b[31mx\x1b[0my\x1b]8;;\x1b\\z",
    );
    let x = grid.cell_at(1, 1).expect("a cell inside the grid");
    let y = grid.cell_at(1, 2).expect("a cell inside the grid");
    let z = grid.cell_at(1, 3).expect("a cell inside the grid");
    assert_ne!(x.style.hyperlink_id, 0);
    assert_eq!(x.style.hyperlink_id, y.style.hyperlink_id);
    assert_eq!(z.style.hyperlink_id, 0);
    assert_eq!(y.style.fg, Color::Default);
}

#[test]
fn a_graphic_rendition_names_a_direct_colour() {
    let grid = grid_of(2, 1, "\x1b[38;2;10;20;30mx");
    assert_eq!(
        grid.cell_at(1, 1).expect("a cell inside the grid").style.fg,
        Color::Rgb { r: 10, g: 20, b: 30 }
    );
}

#[test]
fn a_graphic_rendition_with_no_parameter_resets_like_a_zero() {
    let grid = grid_of(3, 1, "\x1b[1;31mx\x1b[my");
    assert!(grid.cell_at(1, 1).expect("a cell inside the grid").style.flags.bold);
    let y = grid.cell_at(1, 2).expect("a cell inside the grid");
    assert!(!y.style.flags.bold);
    assert_eq!(y.style.fg, Color::Default);
}

#[test]
fn a_device_status_report_is_swallowed_on_a_replayed_journal() {
    expect_row(&grid_of(6, 1, "\x1b[6nok"), 1, "ok");
}

#[test]
fn the_alternate_screen_restores_a_rotated_normal_grid() {
    let grid = grid_of(5, 3, "one\ntwo\nthree\nfour\x1b[?1049halternate\x1b[?1049l");
    expect_row(&grid, 1, "two");
    expect_row(&grid, 2, "three");
    expect_row(&grid, 3, "four");
}

#[test]
fn the_alternate_screen_restores_the_normal_grid_and_cursor_visibility() {
    let mut grid = Grid::new(8, 2).expect("a grid of a usable size");
    grid.feed(b"normal\x1b[?25l\x1b[?1049h")
        .expect("bytes within the bounds");
    assert!(!grid.cursor_visible);
    grid.feed(b"approval").expect("bytes within the bounds");
    expect_row(&grid, 1, "approval");

    grid.feed(b"\x1b[?25h\x1b[?1049l").expect("bytes within the bounds");
    assert!(grid.cursor_visible);
    expect_row(&grid, 1, "normal");
}

#[test]
fn the_alternate_screen_preserves_a_normal_grid_resized_while_it_was_hidden() {
    let mut grid = Grid::new(8, 2).expect("a grid of a usable size");
    grid.feed(b"normal\x1b[?1049happroval")
        .expect("bytes within the bounds");
    grid.resize(12, 3).expect("a grid of a usable size");
    grid.feed(b"\x1b[2;1Hresized approval")
        .expect("bytes within the bounds");

    grid.feed(b"\x1b[?1049l").expect("bytes within the bounds");
    expect_row(&grid, 1, "normal");
    assert_eq!(grid.cols, 12);
    assert_eq!(grid.rows, 3);
}

#[test]
fn editing_a_scroll_region_with_origin_mode_save_restore_and_modes() {
    let mut grid = Grid::new(8, 4).expect("a grid of a usable size");

    grid.feed(b"abcdefgh\x1b[1;3H\x1b[2@XY\x1b[P\x1b[2X")
        .expect("bytes within the bounds");
    expect_row(&grid, 1, "abXY  f");

    grid.feed(b"\x1b[2;4r\x1b[?6h\x1b[1;1HA\nB\nC\nD")
        .expect("bytes within the bounds");
    assert_eq!(grid.scroll_top, 2);
    assert_eq!(grid.scroll_bottom, 4);
    assert!(grid.origin_mode);
    expect_row(&grid, 2, "B");
    expect_row(&grid, 3, "C");
    expect_row(&grid, 4, "D");

    grid.feed(b"\x1b7\x1b[4;5HZ\x1b8Q").expect("bytes within the bounds");
    assert_eq!(grid.cell_at(4, 2).expect("a cell inside the grid").codepoint, 'Q');

    grid.feed(b"\x1b[?7l\x1b[4h\x1b[?2004h\x1b[?1000h\x1b[?1004h\x1b[>1u")
        .expect("bytes within the bounds");
    assert!(!grid.autowrap);
    assert!(grid.insert_mode);
    assert!(grid.bracketed_paste);
    assert_ne!(grid.mouse_modes, 0);
    assert!(grid.focus_tracking);
    assert!(grid.keyboard_protocol);
}

/// The background of the cell at this column of the first row.
fn cell_bg(grid: &Grid, col: u16) -> Color {
    grid.cell_at(1, col).expect("a cell inside the grid").style.bg
}
