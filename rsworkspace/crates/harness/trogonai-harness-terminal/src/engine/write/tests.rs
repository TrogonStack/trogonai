use crate::engine::Grid;
use crate::engine::fixture::{expect_grids_equal, expect_row, expect_wide_cell_invariant, grid_of};
use crate::engine::reply::FeedStats;

#[test]
fn plain_writes_land_on_the_grid() {
    let grid = grid_of(10, 3, "hello");
    expect_row(&grid, 1, "hello");
    assert_eq!(grid.cursor_col, 6);
    assert_eq!(grid.cursor_row, 1);
}

#[test]
fn a_line_feed_advances_to_the_next_row_at_column_one() {
    let grid = grid_of(10, 3, "a\nb\nc");
    expect_row(&grid, 1, "a");
    expect_row(&grid, 2, "b");
    expect_row(&grid, 3, "c");
}

#[test]
fn a_carriage_return_returns_to_column_one_without_advancing() {
    expect_row(&grid_of(10, 2, "abc\rXY"), 1, "XYc");
}

#[test]
fn autowrap_wraps_past_the_last_column_and_dec_7_disables_it() {
    let grid = grid_of(4, 3, "abcdef");
    expect_row(&grid, 1, "abcd");
    expect_row(&grid, 2, "ef");

    let grid = grid_of(4, 3, "abcdef\x1b[3;1H\x1b[?7lXXXXXYY");
    expect_row(&grid, 3, "XXXY");
}

#[test]
fn a_horizontal_tab_clears_pending_wrap_and_uses_the_next_absolute_stop() {
    let mut margin = Grid::new(8, 2).expect("a grid of a usable size");
    let mut stats = FeedStats::default();
    margin
        .feed_with_stats(b"12345678\tX", &mut stats)
        .expect("bytes within the bounds");
    expect_row(&margin, 1, "1234567X");
    expect_row(&margin, 2, "");
    assert_eq!(margin.cursor_row, 1);
    assert_eq!(margin.cursor_col, 8);
    assert!(margin.pending_wrap);
    assert_eq!(stats.scroll_rows, 0);

    let ordinary = grid_of(16, 1, "a\tb");
    expect_row(&ordinary, 1, "a       b");
    assert_eq!(ordinary.cursor_col, 10);
}

#[test]
fn erase_line_two_clears_the_whole_line() {
    expect_row(&grid_of(10, 2, "hello world\x1b[1;1H\x1b[2K"), 1, "");
}

#[test]
fn erase_line_clears_the_cursor_to_the_end_of_the_line() {
    expect_row(&grid_of(10, 2, "hello\x1b[1;3H\x1b[K"), 1, "he");
}

#[test]
fn erase_line_zero_expands_a_continuation_boundary_to_the_complete_wide_glyph() {
    let grid = grid_of(4, 1, "ab\u{754c}\x1b[1;4H\x1b[K");
    expect_wide_cell_invariant(&grid);
    expect_row(&grid, 1, "ab");
}

#[test]
fn erase_line_one_expands_a_lead_boundary_to_the_complete_wide_glyph() {
    let grid = grid_of(4, 1, "\u{754c}xy\x1b[1;1H\x1b[1K");
    expect_wide_cell_invariant(&grid);
    expect_row(&grid, 1, "  xy");
}

#[test]
fn erase_display_clears_the_cursor_to_the_end_of_the_display() {
    let grid = grid_of(5, 3, "\x1b[1;1Haaaaa\x1b[2;1Hbbbbb\x1b[3;1Hccccc\x1b[2;1H\x1b[J");
    expect_row(&grid, 1, "aaaaa");
    expect_row(&grid, 2, "");
    expect_row(&grid, 3, "");
}

#[test]
fn erase_display_zero_expands_a_continuation_boundary_to_the_complete_wide_glyph() {
    let grid = grid_of(4, 2, "ab\u{754c}\x1b[1;4H\x1b[J");
    expect_wide_cell_invariant(&grid);
    expect_row(&grid, 1, "ab");
    expect_row(&grid, 2, "");
}

#[test]
fn erase_display_one_expands_a_lead_boundary_to_the_complete_wide_glyph() {
    let grid = grid_of(4, 2, "\x1b[2;1H\u{754c}xy\x1b[2;1H\x1b[1J");
    expect_wide_cell_invariant(&grid);
    expect_row(&grid, 1, "");
    expect_row(&grid, 2, "  xy");
}

#[test]
fn erase_display_two_clears_the_entire_display() {
    let grid = grid_of(4, 2, "\x1b[1;1Hab\x1b[2;1Hcd\x1b[2J");
    expect_row(&grid, 1, "");
    expect_row(&grid, 2, "");
}

#[test]
fn a_write_clears_any_complete_wide_glyph_overlapping_its_destination() {
    for (initial, col, replacement) in [
        ("\u{754c}xy", 1, "a"),
        ("\u{754c}xy", 2, "a"),
        ("\u{754c}zz", 2, "\u{754c}"),
    ] {
        let grid = grid_of(4, 1, &format!("{initial}\x1b[1;{col}H{replacement}"));
        expect_wide_cell_invariant(&grid);
    }
}

#[test]
fn a_line_feed_at_the_last_row_scrolls() {
    let grid = grid_of(4, 2, "AAAA\nBBBB\nCCCC");
    expect_row(&grid, 1, "BBBB");
    expect_row(&grid, 2, "CCCC");
}

#[test]
fn repeated_scroll_rotations_preserve_logical_rows_through_copy_resize_and_erase() {
    let mut grid = grid_of(5, 3, "one\ntwo\nthree\nfour\nfive");
    expect_row(&grid, 1, "three");
    expect_row(&grid, 2, "four");
    expect_row(&grid, 3, "five");

    let mut copy = grid.frame_copy();
    expect_grids_equal(&grid, &copy);

    copy.feed(b"\x1b[2;2H\x1b[K").expect("bytes within the bounds");
    expect_row(&copy, 1, "three");
    expect_row(&copy, 2, "f");
    expect_row(&copy, 3, "five");

    grid.resize(7, 4).expect("a grid of a usable size");
    expect_row(&grid, 1, "three");
    expect_row(&grid, 2, "four");
    expect_row(&grid, 3, "five");
    expect_row(&grid, 4, "");
    assert_eq!(grid.row_origin, 0);
}

#[test]
fn wide_and_combining_cells_survive_repeated_row_rotations() {
    let grid = grid_of(6, 2, "\u{754c}e\u{301}\nplain\n\u{754c}e\u{301}");
    expect_wide_cell_invariant(&grid);
    expect_row(&grid, 1, "plain");
    expect_row(&grid, 2, "\u{754c}e\u{301}");
}

#[test]
fn resizing_larger_keeps_the_top_left_content() {
    let mut grid = grid_of(4, 2, "abcd\nef");
    grid.resize(6, 3).expect("a grid of a usable size");
    expect_row(&grid, 1, "abcd");
    expect_row(&grid, 2, "ef");
    expect_row(&grid, 3, "");
    assert_eq!(grid.cols, 6);
    assert_eq!(grid.rows, 3);
}

#[test]
fn resizing_smaller_clips_the_bottom_and_right_without_clearing() {
    let mut grid = grid_of(6, 3, "\x1b[1;1Haaabbb\x1b[2;1Hxxxxxx\x1b[3;1Hyyyyyy");
    grid.resize(4, 2).expect("a grid of a usable size");
    expect_row(&grid, 1, "aaab");
    expect_row(&grid, 2, "xxxx");
    assert_eq!(grid.cols, 4);
    assert_eq!(grid.rows, 2);
}

#[test]
fn narrowing_clears_a_wide_glyph_clipped_at_the_right_edge() {
    let mut grid = grid_of(4, 1, "ab\u{754c}");
    grid.resize(3, 1).expect("a grid of a usable size");
    expect_wide_cell_invariant(&grid);
    expect_row(&grid, 1, "ab");
}

#[test]
fn a_one_column_terminal_drops_wide_characters_and_still_checkpoints() {
    for bytes in ["\u{754c}", "a\u{754c}b", "\x1b[?7la\u{754c}b"] {
        let grid = grid_of(1, 3, bytes);
        expect_wide_cell_invariant(&grid);
        let payload = grid.checkpoint_payload().expect("a checkpoint payload");
        Grid::restore_checkpoint(&payload).expect("a checkpoint that restores");
    }
    let grid = grid_of(1, 3, "a\u{754c}b");
    expect_row(&grid, 1, "a");
    expect_row(&grid, 2, "b");
}

fn expect_same_screen(expected: &Grid, actual: &Grid) {
    expect_grids_equal(expected, actual);
    assert_eq!(expected.cursor_row, actual.cursor_row);
    assert_eq!(expected.cursor_col, actual.cursor_col);
    assert_eq!(expected.pending_wrap, actual.pending_wrap);
}

#[test]
fn a_character_a_later_read_continues_renders_as_if_it_arrived_in_one_read() {
    let characters = [
        "\u{2600}\u{fe0f}",
        "#\u{fe0f}\u{20e3}",
        "\u{1f1fa}\u{1f1f8}\u{1f1eb}",
        "\u{1f44d}\u{1f3fd}",
        "e\u{301}",
    ];
    // The character lands mid-row, in the last column, over the right half
    // of a wide character, without autowrap, in insert mode, and in one
    // column.
    let setups: [(u16, &str); 8] = [
        (6, "ab"),
        (6, "abcde"),
        (6, "abcd\u{754c}\r\x1b[5C"),
        (6, "\x1b[?7labcde"),
        (6, "xxxxxx\r\x1b[4hab"),
        (6, "xxxxxx\r\x1b[4habcde"),
        (1, ""),
        (1, "\x1b[?7l"),
    ];
    for (cols, prefix) in setups {
        for character in characters {
            let bytes = format!("{prefix}{character}z").into_bytes();
            let mut whole = Grid::new(cols, 3).expect("a grid of a usable size");
            whole.feed(&bytes).expect("bytes within the bounds");
            for split in prefix.len() + 1..prefix.len() + character.len() {
                let mut parts = Grid::new(cols, 3).expect("a grid of a usable size");
                parts.feed(&bytes[..split]).expect("bytes within the bounds");
                parts.feed(&bytes[split..]).expect("bytes within the bounds");
                expect_same_screen(&whole, &parts);
            }
        }
    }
}
