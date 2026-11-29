use crate::engine::Grid;
use crate::engine::fixture::{expect_grids_equal, expect_row, grid_of};
use crate::render::{CellKind, CursorShape};

/// Asserts that feeding one grid its own diff to another reproduces it.
#[track_caller]
fn expect_diff_round_trip(cols: u16, rows: u16, initial: &str, mutation: &str) {
    let mut previous = grid_of(cols, rows, initial);
    let mut next = previous.frame_copy();
    next.feed(mutation.as_bytes()).expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_to(&next, &mut diff);
    previous.feed(diff.as_bytes()).expect("bytes within the bounds");
    expect_grids_equal(&previous, &next);
}

#[test]
fn a_diff_clears_and_re_anchors_around_a_variation_selector_glyph() {
    let mut previous = grid_of(12, 1, "");
    let mut next = previous.frame_copy();
    next.feed("a \u{26A1}\u{FE0E} b".as_bytes())
        .expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_to(&next, &mut diff);
    assert!(diff.contains("\x1b[2X\u{26A1}\u{FE0E}\x1b[5G"), "{diff:?}");

    previous.feed(diff.as_bytes()).expect("bytes within the bounds");
    expect_grids_equal(&previous, &next);
}

#[test]
fn a_diff_without_a_variation_selector_does_not_re_anchor() {
    let previous = grid_of(12, 1, "");
    let mut next = previous.frame_copy();
    next.feed("a \u{26A1} b".as_bytes()).expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_to(&next, &mut diff);
    assert!(!diff.contains('G'), "{diff:?}");
    assert!(!diff.contains("2X"), "{diff:?}");
}

#[test]
fn a_diff_round_trips_a_single_cell_change() {
    expect_diff_round_trip(10, 2, "hello\nworld", "\x1b[1;3HX");
}

#[test]
fn a_diff_round_trips_a_change_across_rows() {
    expect_diff_round_trip(6, 3, "aaa\nbbb\nccc", "\x1b[1;1HZZZ\x1b[3;2HYY");
}

#[test]
fn a_diff_round_trips_an_added_background() {
    expect_diff_round_trip(6, 1, "hello ", "\x1b[1;1H\x1b[48;5;236mHI\x1b[0m");
}

#[test]
fn a_diff_of_no_change_carries_no_effect() {
    expect_diff_round_trip(4, 2, "abcd\nefgh", "");
}

#[test]
fn a_diff_round_trips_a_replaced_row() {
    expect_diff_round_trip(8, 2, "oldline1\noldline2", "\x1b[1;1Hnewline1\x1b[2;1Hnewline2");
}

#[test]
fn a_diff_round_trips_a_replaced_wide_cell() {
    expect_diff_round_trip(6, 1, "abcdef", "\x1b[1;2H\u{754c}");
}

#[test]
fn a_diff_round_trips_the_exact_bytes_of_a_display_unit() {
    for text in [
        "\u{2600}\u{fe0e}",
        "\u{2600}\u{fe0f}",
        "\u{1f44d}\u{1f3fd}",
        "\u{1f1fa}\u{1f1f8}",
        "#\u{fe0f}\u{20e3}",
        "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "\u{1f469}\u{200d}\u{1f4bb}",
    ] {
        expect_diff_round_trip(8, 1, "", text);
    }
}

#[test]
fn a_display_unit_diff_anchors_a_divider_at_its_own_column() {
    let previous = Grid::new(12, 1).expect("a grid of a usable size");
    let mut next = previous.frame_copy();
    next.feed("\u{2502} \u{231a}\u{fe0e}     \u{2502}".as_bytes())
        .expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_to(&next, &mut diff);
    assert!(diff.contains("\x1b[10G\u{2502}"), "{diff:?}");
}

#[test]
fn a_band_diff_emits_a_changed_combining_suffix() {
    let mut previous = grid_of(4, 1, "e");
    let next = grid_of(4, 1, "e\u{301}");

    let mut diff = String::new();
    previous.diff_band(&next, 1, 1, &mut diff);
    assert!(diff.contains('\u{301}'), "{diff:?}");

    previous.feed(diff.as_bytes()).expect("bytes within the bounds");
    expect_row(&previous, 1, "e\u{301}");
}

#[test]
fn a_band_diff_clears_a_shifted_wide_cell_before_repainting_over_it() {
    let previous = margin_grid(8, 1, "\x1b[1;3HA\u{1f1fa}\u{1f1f8}B");
    let next = margin_grid(8, 1, "\x1b[1;3H\u{1f1fa}\u{1f1f8}B ");
    let mut diff = String::new();
    previous.diff_band(&next, 1, 1, &mut diff);
    assert!(diff.contains("\x1b[1;3H\x1b[4X"), "{diff:?}");

    let ascii = grid_of(8, 1, "\x1b[1;3Htext");
    let ascii_next = grid_of(8, 1, "\x1b[1;3Hnext");
    let mut ascii_diff = String::new();
    ascii.diff_band(&ascii_next, 1, 1, &mut ascii_diff);
    assert!(!ascii_diff.contains("\x1b[4X"), "{ascii_diff:?}");

    let stationary = grid_of(8, 1, "\x1b[1;3H\u{1f1fa}\u{1f1f8}");
    let stationary_next = grid_of(8, 1, "\x1b[1;3H\u{1f1e8}\u{1f1e6}");
    let mut stationary_diff = String::new();
    stationary.diff_band(&stationary_next, 1, 1, &mut stationary_diff);
    assert!(!stationary_diff.contains('X'), "{stationary_diff:?}");
}

#[test]
fn a_band_diff_briefly_enables_autowrap_for_a_suffixed_wide_cell_at_the_margin() {
    let previous = margin_grid(6, 2, "");
    let next = margin_grid(6, 2, "\x1b[1;5H\u{1f469}\u{200d}\u{1f4bb}\x1b[2;1HZ");
    let mut diff = String::new();
    previous.diff_band(&next, 1, 2, &mut diff);
    assert!(diff.contains("\x1b[?7h\u{1f469}\u{200d}\u{1f4bb}\x1b[?7l"), "{diff:?}");

    let inside = margin_grid(6, 1, "");
    let inside_next = margin_grid(6, 1, "\x1b[1;4H\u{1f469}\u{200d}\u{1f4bb}");
    let mut inside_diff = String::new();
    inside.diff_band(&inside_next, 1, 1, &mut inside_diff);
    assert!(!inside_diff.contains("\x1b[?7h"), "{inside_diff:?}");
    assert!(inside_diff.contains("\u{1f469}\u{200d}\u{1f4bb}"), "{inside_diff:?}");
}

#[test]
fn a_diff_ends_by_clearing_a_style_it_left_behind() {
    let previous = Grid::new(4, 1).expect("a grid of a usable size");
    let mut next = previous.frame_copy();
    next.feed(b"\x1b[1;31mAB").expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_to(&next, &mut diff);
    assert!(diff.contains("\x1b[0m"), "{diff:?}");
}

#[test]
fn a_hyperlink_round_trips_through_a_band_diff() {
    let previous = Grid::new(16, 1).expect("a grid of a usable size");
    let mut next = previous.frame_copy();
    next.feed(b"\x1b]8;;https://x.com/vercel_dev\x1b\\@vercel_dev\x1b]8;;\x1b\\")
        .expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_band(&next, 1, 1, &mut diff);
    assert!(diff.contains("\x1b]8;;https://x.com/vercel_dev\x1b\\"), "{diff:?}");
    assert!(diff.ends_with("\x1b]8;;\x1b\\"), "{diff:?}");
}

#[test]
fn a_band_diff_reopens_a_hyperlink_for_every_row_it_emits() {
    let previous = Grid::new(4, 2).expect("a grid of a usable size");
    let mut next = previous.frame_copy();
    next.feed(b"\x1b]8;;https://example.com\x1b\\abcd\x1b[2;1Hefgh\x1b]8;;\x1b\\")
        .expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_band(&next, 1, 2, &mut diff);
    assert_eq!(diff.matches("\x1b]8;;https://example.com\x1b\\").count(), 2, "{diff:?}");
}

#[test]
fn a_band_diff_clears_an_active_presentation_before_a_plain_repaint() {
    let mut previous = Grid::new(8, 2).expect("a grid of a usable size");
    previous.defer_sync_updates = false;
    previous
        .feed(b"\x1b]8;;https://active.example\x1b\\\x1b[1m")
        .expect("bytes within the bounds");

    let mut target = Grid::new(8, 2).expect("a grid of a usable size");
    target.defer_sync_updates = false;
    target.feed(b"q").expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_band(&target, 1, 1, &mut diff);
    previous.feed(diff.as_bytes()).expect("bytes within the bounds");

    let cell = previous.cell_at(1, 1).expect("a cell inside the grid");
    assert_eq!(cell.codepoint, 'q');
    assert!(!cell.style.flags.bold);
    assert_eq!(cell.style.hyperlink_id, 0);
    assert_eq!(previous.current_style, crate::engine::style::Style::default());
}

#[test]
fn a_hyperlink_survives_a_frame_copy() {
    let source = grid_of(16, 1, "\x1b]8;;https://example.com\x1b\\X\x1b]8;;\x1b\\");
    let copy = source.frame_copy();

    let cell = copy.cell_at(1, 1).expect("a cell inside the grid");
    assert_ne!(cell.style.hyperlink_id, 0);
    assert_eq!(
        copy.hyperlink_url(cell.style.hyperlink_id),
        Some(b"https://example.com".as_slice())
    );
}

#[test]
fn a_snapshot_frames_every_row() {
    let grid = grid_of(3, 2, "\x1b[1;1Hab\x1b[2;1Hcd");
    let mut out = String::new();
    grid.snapshot(&mut out);
    assert_eq!(out, "|ab |\n|cd |\n");
}

#[test]
fn a_render_snapshot_is_the_styled_state_at_one_moment() {
    let mut grid = grid_of(5, 2, "\x1b[31;44;1mA\u{754c}\x1b[?25l\x1b[5 q");
    let snapshot = grid.render_snapshot().expect("a grid that is a screen");
    let cells = snapshot.cells();
    assert_eq!(cells[0].kind, CellKind::Single);
    assert!(cells[0].style.bold);
    assert_eq!(cells[1].kind, CellKind::Wide);
    assert_eq!(cells[2].kind, CellKind::Continuation);
    assert!(!snapshot.cursor().visible);
    assert_eq!(snapshot.cursor().shape, CursorShape::Bar);

    grid.feed(b"Z").expect("bytes within the bounds");
    assert_eq!(snapshot.cells()[0].text, "A");
}

/// A grid of this size with autowrap off, fed these bytes.
fn margin_grid(cols: u16, rows: u16, bytes: &str) -> Grid {
    let mut grid = Grid::new(cols, rows).expect("a grid of a usable size");
    grid.autowrap = false;
    grid.feed(bytes.as_bytes()).expect("bytes within the bounds");
    grid
}

#[test]
fn pending_wrap_restore_accepts_maximum_terminal_width() {
    let grid = Grid::new(u16::MAX, 1).expect("a grid of a usable size");
    let mut out = String::new();
    grid.write_pending_wrap_restore(1, &mut out)
        .expect("an empty margin row restores");
    assert!(out.starts_with("\x1b[1;65535H"));
    assert_eq!(out.as_bytes().last().copied(), Some(b' '));
}

#[test]
fn pending_wrap_restore_preserves_margin_display_cells_and_presentation() {
    let cases = [
        "12345678",
        "123456界",
        "1234567e\u{0301}",
        "123456\x1b[31m\x1b]8;;https://example.com\x1b\\界",
    ];
    for seed in cases {
        let source = margin_grid(8, 2, seed);
        let mut physical = source.frame_copy();
        let mut out = String::new();
        source
            .write_pending_wrap_restore(1, &mut out)
            .expect("a wrapped margin row restores");
        physical.feed(out.as_bytes()).expect("bytes within the bounds");
        assert!(physical.pending_wrap);
        for col in 1..=8 {
            assert!(super::cells_equal(
                &source,
                source.cell_at(1, col).expect("a cell inside the grid"),
                &physical,
                physical.cell_at(1, col).expect("a cell inside the grid"),
            ));
        }
        assert_eq!(physical.current_style, crate::engine::style::Style::default());
        physical.feed(b"X").expect("bytes within the bounds");
        assert_eq!(physical.cell_at(2, 1).expect("a cell inside the grid").codepoint, 'X');
        assert_eq!(
            physical.cell_at(2, 1).expect("a cell inside the grid").style,
            crate::engine::style::Style::default()
        );
    }
}
