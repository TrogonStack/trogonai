use crate::engine::Grid;
use crate::engine::fixture::{expect_row, expect_wide_cell_invariant, grid_of};
use crate::engine::reply::{FeedMode, FeedStats};

use super::{FeedError, MAX_STRING_BYTES};

#[test]
fn a_display_unit_keeps_its_bytes_and_its_terminal_geometry() {
    for (text, width) in [
        ("\u{2600}\u{fe0e}", 1_u8),
        ("\u{231a}\u{fe0e}", 2),
        ("\u{2600}\u{fe0f}", 2),
        ("\u{1f44d}\u{1f3fd}", 2),
        ("\u{1f1fa}\u{1f1f8}", 2),
        ("#\u{fe0f}\u{20e3}", 2),
        ("\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}", 2),
        ("\u{1f469}\u{200d}\u{1f4bb}", 2),
    ] {
        let grid = grid_of(16, 1, &format!("A{text}B"));
        expect_row(&grid, 1, &format!("A{text}B"));
        assert_eq!(grid.cursor_col, u16::from(width) + 3, "{text:?}");

        let lead = grid.cell_at(1, 2).expect("a cell inside the grid");
        assert_eq!(lead.width, width, "{text:?}");
        let first = text.chars().next().expect("a display unit has a first char");
        assert_eq!(lead.codepoint, first, "{text:?}");
        assert_eq!(
            grid.combining_suffix(lead.combining_suffix_id),
            Some(&text[first.len_utf8()..]),
            "{text:?}"
        );

        expect_row(&grid.frame_copy(), 1, &format!("A{text}B"));
    }
}

#[test]
fn a_display_unit_suffix_clears_when_its_cell_is_overwritten_or_erased() {
    for text in ["\u{2600}\u{fe0e}", "\u{1f44d}\u{1f3fd}", "\u{1f469}\u{200d}\u{1f4bb}"] {
        let grid = grid_of(8, 1, &format!("{text}\x1b[1;1HX"));
        expect_row(&grid, 1, "X");
        assert_eq!(
            grid.cell_at(1, 1).expect("a cell inside the grid").combining_suffix_id,
            0
        );

        let grid = grid_of(8, 1, &format!("{text}\x1b[1;1H{text}\x1b[1;1H\x1b[2K"));
        expect_row(&grid, 1, "");
        assert_eq!(
            grid.cell_at(1, 1).expect("a cell inside the grid").combining_suffix_id,
            0
        );
    }
}

#[test]
fn a_display_unit_survives_a_resize_that_keeps_it_and_clears_when_one_clips_it() {
    let tag_flag = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}";
    let mut grid = grid_of(3, 1, &format!("{tag_flag}x"));

    grid.resize(6, 2).expect("a grid of a usable size");
    expect_row(&grid, 1, &format!("{tag_flag}x"));
    grid.resize(3, 1).expect("a grid of a usable size");
    expect_row(&grid, 1, &format!("{tag_flag}x"));
    grid.resize(1, 1).expect("a grid of a usable size");
    expect_row(&grid, 1, "");
    assert_eq!(
        grid.cell_at(1, 1).expect("a cell inside the grid").combining_suffix_id,
        0
    );
}

#[test]
fn combining_marks_keep_the_wrap_geometry_of_their_base_character() {
    let mut base = Grid::new(4, 2).expect("a grid of a usable size");
    let mut base_stats = FeedStats::default();
    base.feed_with_stats(b"eeeee", &mut base_stats)
        .expect("bytes within the bounds");

    let mut decomposed = Grid::new(4, 2).expect("a grid of a usable size");
    let mut decomposed_stats = FeedStats::default();
    decomposed
        .feed_with_stats(
            "e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}".as_bytes(),
            &mut decomposed_stats,
        )
        .expect("bytes within the bounds");

    assert_eq!(base.cursor_row, decomposed.cursor_row);
    assert_eq!(base.cursor_col, decomposed.cursor_col);
    assert_eq!(base.pending_wrap, decomposed.pending_wrap);
    assert_eq!(base_stats, decomposed_stats);
}

#[test]
fn combining_marks_stay_attached_to_the_text_of_their_base_cell() {
    let grid = grid_of(8, 1, "e\u{301}\u{327}x");
    expect_row(&grid, 1, "e\u{301}\u{327}x");
    assert_eq!(grid.cursor_col, 3);
}

#[test]
fn a_repeated_combining_suffix_is_stored_once() {
    let grid = grid_of(8, 1, "e\u{301}e\u{301}e\u{301}");
    assert_eq!(grid.combining_suffix_pool.len(), 1);
}

#[test]
fn combining_marks_survive_a_frame_copy() {
    let source = grid_of(8, 1, "e\u{301}\u{327}");
    expect_row(&source.frame_copy(), 1, "e\u{301}\u{327}");
}

#[test]
fn a_combining_suffix_clears_with_an_overwritten_or_erased_cell() {
    let mut grid = grid_of(8, 1, "e\u{301}\x1b[1;1Hx");
    expect_row(&grid, 1, "x");
    assert_eq!(
        grid.cell_at(1, 1).expect("a cell inside the grid").combining_suffix_id,
        0
    );

    grid.feed("\x1b[1;1He\u{301}\x1b[2K".as_bytes())
        .expect("bytes within the bounds");
    expect_row(&grid, 1, "");
    assert_eq!(
        grid.cell_at(1, 1).expect("a cell inside the grid").combining_suffix_id,
        0
    );
}

#[test]
fn combining_marks_attach_to_a_wide_lead_held_at_pending_wrap() {
    let grid = grid_of(3, 1, "a\u{754c}\u{301}");
    expect_row(&grid, 1, "a\u{754c}\u{301}");
    assert!(grid.pending_wrap);
    assert_eq!(grid.cursor_col, 3);
    assert_ne!(
        grid.cell_at(1, 2).expect("a cell inside the grid").combining_suffix_id,
        0
    );
    assert_eq!(
        grid.cell_at(1, 3).expect("a cell inside the grid").combining_suffix_id,
        0
    );
}

#[test]
fn an_operating_system_command_is_discarded_without_touching_the_grid() {
    expect_row(&grid_of(6, 1, "\x1b]2;my title\x07text"), 1, "text");
    expect_row(&grid_of(6, 1, "\x1b]11;rgb:0000/0000/0000\x1b\\hello"), 1, "hello");
}

#[test]
fn a_synchronized_update_is_buffered_until_the_block_closes() {
    let mut grid = Grid::new(4, 2).expect("a grid of a usable size");
    grid.feed(b"\x1b[?2026h").expect("bytes within the bounds");
    grid.feed(b"ab").expect("bytes within the bounds");
    expect_row(&grid, 1, "");

    grid.feed(b"\x1b[?2026l").expect("bytes within the bounds");
    expect_row(&grid, 1, "ab");
}

#[test]
fn a_presentation_boundary_resumes_and_steadies_a_strikethrough() {
    let source = grid_of(2, 1, "\x1b[9mx");

    let mut resumption = String::new();
    source.write_presentation_resume(&mut resumption);
    assert_eq!(resumption, "\x1b[0m\x1b[9m");

    let mut resumed = grid_of(2, 1, &resumption);
    resumed.feed(b"y").expect("bytes within the bounds");
    assert!(
        resumed
            .cell_at(1, 1)
            .expect("a cell inside the grid")
            .style
            .flags
            .strike
    );

    let mut steady = String::new();
    source.write_presentation_steady(&mut steady);
    assert_eq!(steady, "\x1b[0m");

    resumed.feed(steady.as_bytes()).expect("bytes within the bounds");
    resumed.feed(b"z").expect("bytes within the bounds");
    assert!(
        !resumed
            .cell_at(1, 2)
            .expect("a cell inside the grid")
            .style
            .flags
            .strike
    );
}

#[test]
fn a_presentation_boundary_keeps_hyperlink_parameters_and_closes_them() {
    let mut source = grid_of(4, 1, "\x1b]8;id=trogonai-42;https://example.com\x1b\\x");

    let mut resumption = String::new();
    source.write_presentation_resume(&mut resumption);
    assert_eq!(resumption, "\x1b]8;id=trogonai-42;https://example.com\x1b\\");

    let mut steady = String::new();
    source.write_presentation_steady(&mut steady);
    assert_eq!(steady, "\x1b]8;;\x1b\\");

    source.feed(b"\x1b]8;;\x1b\\").expect("bytes within the bounds");
    let mut closed = String::new();
    source.write_presentation_resume(&mut closed);
    assert_eq!(closed, "");
}

#[test]
fn tabs_the_alternate_screen_and_a_fragmented_character_keep_the_cell_invariants() {
    let mut grid = Grid::new(12, 3).expect("a grid of a usable size");
    grid.feed(b"A\tB\x1bH\r\tC").expect("bytes within the bounds");
    assert_eq!(grid.cell_at(1, 9).expect("a cell inside the grid").codepoint, 'C');
    grid.feed(b"\x1b[?1049hALT\x1b[?1049l")
        .expect("bytes within the bounds");
    assert_eq!(grid.cell_at(1, 1).expect("a cell inside the grid").codepoint, 'A');
    grid.feed(b"\xe7\x95").expect("bytes within the bounds");
    grid.feed(b"\x8ce").expect("bytes within the bounds");
    grid.feed(b"\xcc\x81").expect("bytes within the bounds");
    expect_wide_cell_invariant(&grid);
}

#[test]
fn a_cursor_report_never_underflows_above_the_top_margin() {
    let setups: [&[u8]; 2] = [
        b"\x1b[6r\x1b[?6h\x1b7\x1b[7r\x1b8\x1b[6n",
        b"\x1b[3r\x1b[?6h\x1b[1d\x1b[6n",
    ];
    for setup in setups {
        let mut grid = Grid::new(80, 24).expect("a grid of a usable size");
        let result = grid
            .feed_mode(setup, FeedMode::NativeLive)
            .expect("bytes within the bounds");
        assert_eq!(result.replies.len(), 1, "{setup:?}");
        assert_eq!(result.replies[0].bytes, "\x1b[1;1R", "{setup:?}");
    }
}

#[test]
fn a_fragmented_query_answers_once_and_only_where_something_is_listening() {
    let mut native = Grid::new(80, 24).expect("a grid of a usable size");
    native.feed(b"\x1b[3;7H").expect("bytes within the bounds");
    let first = native
        .feed_mode(b"\x1b[6", FeedMode::NativeLive)
        .expect("bytes within the bounds");
    assert!(first.replies.is_empty());
    let second = native
        .feed_mode(b"n\x1b[18t", FeedMode::NativeLive)
        .expect("bytes within the bounds");
    assert_eq!(second.replies.len(), 2);
    assert_eq!(second.replies[0].bytes, "\x1b[3;7R");
    assert_eq!(second.replies[1].bytes, "\x1b[8;24;80t");

    for mode in [FeedMode::TmuxLive, FeedMode::JournalReplay] {
        let mut grid = Grid::new(80, 24).expect("a grid of a usable size");
        let result = grid
            .feed_mode(b"\x1b[6n\x1b[18t", mode)
            .expect("bytes within the bounds");
        assert!(result.replies.is_empty(), "{mode:?}");
    }
}

#[test]
fn the_parser_and_its_replies_hold_to_their_bounds() {
    let mut grid = Grid::new(10, 2).expect("a grid of a usable size");
    assert_eq!(
        grid.feed(b"\x1b[1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1H"),
        Err(FeedError::TooManyCsiParameters)
    );

    let mut replies = Grid::new(10, 2).expect("a grid of a usable size");
    assert_eq!(
        replies.feed_mode(&b"\x1b[5n".repeat(17), FeedMode::NativeLive).err(),
        Some(FeedError::ReplyEffectCapacityExceeded)
    );

    let mut osc = Grid::new(10, 2).expect("a grid of a usable size");
    let mut oversized = b"\x1b]".to_vec();
    oversized.resize(MAX_STRING_BYTES + 3, b'x');
    assert_eq!(osc.feed(&oversized), Err(FeedError::ControlStringTooLarge));
}

#[test]
fn text_after_broken_utf8_at_the_end_of_a_read_appears_at_once() {
    let mut grid = Grid::new(8, 1).expect("a grid of a usable size");
    grid.feed(b"caf\xe9!").expect("bytes within the bounds");
    expect_row(&grid, 1, "caf\u{fffd}!");
    grid.checkpoint_payload().expect("a checkpoint payload");
}

#[test]
fn an_escape_sequence_after_broken_utf8_split_across_reads_still_runs() {
    let mut grid = Grid::new(8, 1).expect("a grid of a usable size");
    grid.feed(b"\xe7").expect("bytes within the bounds");
    grid.feed(b"\x95\x1b[31mx").expect("bytes within the bounds");
    expect_row(&grid, 1, "\u{fffd}\u{fffd}x");
    assert_eq!(
        grid.cell_at(1, 3).expect("a cell inside the grid").style.fg,
        crate::engine::color::Color::Indexed(1)
    );
}

#[test]
fn utf8_gives_the_same_state_however_the_output_is_split_into_reads() {
    let cases: [&[u8]; 13] = [
        b"caf\xe9!",
        b"\xe7\x95\x1b[31mx",
        b"\xe2a",
        b"\xe2\x80A",
        b"\xe0\x80\x80x",
        b"\xed\xa0\x80x",
        b"\xf0\x9f\x98",
        b"\xe7\x95\x8c\xbaz",
        b"\xe7\x95\x8c",
        b"e\xcc\x81!",
        b"a\xd6\x18",
        b"\xe7\x18\x95\x8cz",
        b"\xe7\x95\x1a\x8cz",
    ];
    for bytes in cases {
        let mut whole = Grid::new(8, 1).expect("a grid of a usable size");
        whole.feed(bytes).expect("bytes within the bounds");
        let expected = whole.checkpoint_payload().expect("a checkpoint payload");

        for split in 1..bytes.len() {
            let mut parts = Grid::new(8, 1).expect("a grid of a usable size");
            parts.feed(&bytes[..split]).expect("bytes within the bounds");
            parts.feed(&bytes[split..]).expect("bytes within the bounds");
            assert_eq!(
                parts.checkpoint_payload().expect("a checkpoint payload"),
                expected,
                "{bytes:?} split at {split}"
            );
        }

        let mut single = Grid::new(8, 1).expect("a grid of a usable size");
        for byte in bytes {
            single.feed(&[*byte]).expect("bytes within the bounds");
        }
        assert_eq!(
            single.checkpoint_payload().expect("a checkpoint payload"),
            expected,
            "{bytes:?} byte by byte"
        );
    }
}
