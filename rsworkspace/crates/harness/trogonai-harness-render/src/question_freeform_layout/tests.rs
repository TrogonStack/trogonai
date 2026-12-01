use super::*;

fn width(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

#[test]
fn vertical_movement_preserves_preferred_column_across_hard_lines() {
    let buffer = "abcd\nef\nghij";
    let first = move_cursor(buffer, 11, width(20), Direction::Up, None);
    assert_eq!(first.cursor, 7);
    assert_eq!(first.preferred_column, 3);
    let second = move_cursor(
        buffer,
        first.cursor,
        width(20),
        Direction::Up,
        Some(first.preferred_column),
    );
    assert_eq!(second.cursor, 3);
    let third = move_cursor(
        buffer,
        second.cursor,
        width(20),
        Direction::Down,
        Some(second.preferred_column),
    );
    assert_eq!(third.cursor, 7);
}

#[test]
fn vertical_movement_follows_soft_wrapped_rows() {
    let buffer = "abcdefghijkl";
    let first = move_cursor(buffer, 10, width(4), Direction::Up, None);
    assert_eq!(first.cursor, 6);
    let second = move_cursor(
        buffer,
        first.cursor,
        width(4),
        Direction::Up,
        Some(first.preferred_column),
    );
    assert_eq!(second.cursor, 2);
}

#[test]
fn vertical_movement_stays_within_utf8_display_unit_boundaries() {
    let buffer = "a🙂b\nxy";
    let moved = move_cursor(buffer, buffer.len(), width(20), Direction::Up, None);
    assert_eq!(moved.cursor, 1);
    assert!(buffer.get(..moved.cursor).is_some());
}

#[test]
fn vertical_movement_preserves_a_combining_sequence_boundary() {
    let buffer = "e\u{301}x\nab";
    let moved = move_cursor(buffer, buffer.len(), width(20), Direction::Up, None);
    assert_eq!(moved.cursor, 4);
    assert!(buffer.get(..moved.cursor).is_some());
}

#[test]
fn vertical_movement_is_inert_beyond_the_first_and_last_row() {
    let buffer = "one\ntwo";
    let up = move_cursor(buffer, 2, width(20), Direction::Up, None);
    assert_eq!(up.cursor, 2);
    assert!(!up.moved);
    let down = move_cursor(buffer, buffer.len(), width(20), Direction::Down, None);
    assert_eq!(down.cursor, buffer.len());
    assert!(!down.moved);
}

#[test]
fn line_count_includes_trailing_and_exact_width_cursor_rows() {
    assert_eq!(line_count("one\n", 4, width(20)), 2);
    assert_eq!(line_count("four", 4, width(4)), 2);
}

#[test]
fn prefixes_reserve_an_ordinal_and_keep_content_positive() {
    assert_eq!(option_prefix_width(0), 7);
    assert_eq!(option_prefix_width(9), 8);
    assert_eq!(content_width(9, 20).get(), 12);
    assert_eq!(content_width(9, 0).get(), 1);
    assert_eq!(content_width(9, 8).get(), 1);
    if let Ok(index) = usize::try_from(100_000_000_000_000_u64) {
        assert_eq!(option_prefix_width(index), 4);
    }
}

#[test]
fn empty_and_exact_width_rows_have_distinct_cursor_ownership() {
    assert_eq!(line_count("", 99, width(1)), 1);
    assert_eq!(line_count("four", 3, width(4)), 1);
    assert_eq!(
        move_cursor("four", 3, width(4), Direction::Down, None),
        CursorMove {
            cursor: 4,
            preferred_column: 3,
            moved: true
        }
    );
    assert_eq!(move_cursor("four", 4, width(4), Direction::Up, None).cursor, 0);
    assert_eq!(
        move_cursor("", 99, width(1), Direction::Down, None),
        CursorMove {
            cursor: 0,
            preferred_column: 0,
            moved: false
        }
    );
}

#[test]
fn wide_display_units_make_progress_in_a_single_column() {
    let first = next_line("🙂x", 0, width(1));
    assert_eq!((first.start, first.content_end, first.next_start), (0, 4, 4));
    assert!(!first.hard_break);
    assert_eq!(line_count("🙂x", 5, width(1)), 3);
    for cursor in 1..4 {
        assert_eq!(normalized_cursor("🙂x", cursor), 0);
    }
    assert_eq!(normalized_cursor("🙂x", 99), 5);
}
