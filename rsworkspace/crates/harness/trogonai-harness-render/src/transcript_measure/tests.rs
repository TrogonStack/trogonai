use super::{WalkResult, next_cursor_col_for_line, skip_visual_rows_in_line, visual_rows_for_line, walk_text};

#[test]
fn skip_visual_rows_in_line_skips_hard_newlines() {
    assert_eq!(skip_visual_rows_in_line(b"a\nb\nc\nd", 80, 2), 4);
}

#[test]
fn skip_visual_rows_in_line_skips_soft_wrap_boundaries() {
    assert_eq!(skip_visual_rows_in_line(b"abcdef", 3, 1), 3);
}

#[test]
fn skip_visual_rows_in_line_with_zero_skip_returns_zero() {
    assert_eq!(skip_visual_rows_in_line(b"anything", 40, 0), 0);
}

#[test]
fn skip_visual_rows_in_line_beyond_actual_rows_returns_text_length() {
    assert_eq!(skip_visual_rows_in_line(b"abc", 10, 5), 3);
}

#[test]
fn positional_tab_changes_following_wrap_geometry() {
    let text = b"1234567\tXYZ";
    let walked = walk_text(1, 1, text, 10);
    assert_eq!(walked.end_row, 2);
    assert_eq!(walked.end_col, 2);
    assert_eq!(visual_rows_for_line(text, 10), 2);
    assert_eq!(skip_visual_rows_in_line(text, 10, 1), 10);
}

#[test]
fn next_cursor_col_for_line_follows_the_final_wrapped_row() {
    let record = vec![b'a'; 249];
    assert_eq!(next_cursor_col_for_line(&record, 120), 10);
    assert_eq!(next_cursor_col_for_line(&record[..120], 120), 120);
}

#[test]
fn walk_text_wrap_assistant_text_and_visual_rows_agree() {
    let corpus: &[(&[u8], u16)] = &[
        (b"", 1),
        (b"a", 1),
        (b"abc", 1),
        (b"abc\ndef", 1),
        ("漢字".as_bytes(), 2),
        ("a漢".as_bytes(), 2),
        ("a\u{0301}b".as_bytes(), 1),
        ("a\u{2600}\u{FE0E}b".as_bytes(), 1),
        ("a\u{1F44D}\u{1F3FD}b".as_bytes(), 2),
        ("a\u{1F1FA}\u{1F1F8}b".as_bytes(), 2),
        ("a#\u{FE0F}\u{20E3}b".as_bytes(), 2),
        (
            "a\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}b".as_bytes(),
            2,
        ),
        ("a\u{1F469}\u{200D}\u{1F4BB}b".as_bytes(), 2),
        (b"\r", 1),
        (b"a\rb", 1),
        (b"\x1b[1;31mabc\x1b[0m", 1),
        (b"\x1b]8;;http://x\x07link\x1b]8;;\x07", 1),
        (b"\t", 1),
    ];
    let widths = [1, 2, 4, 8, 10, 40, 80];
    for &(text, min_cols) in corpus {
        for cols in widths {
            if cols < min_cols {
                continue;
            }
            let wrapped = crate::assistant_wrap::wrap_assistant_text(text, cols);
            assert_eq!(
                walk_text(1, 1, text, cols).end_row,
                walk_text(1, 1, &wrapped, cols).end_row
            );
            if !text.contains(&b'\n') {
                assert_eq!(
                    u32::from(visual_rows_for_line(text, cols)),
                    walk_text(1, 1, text, cols).end_row
                );
            }

            let total = visual_rows_for_line(text, cols);
            assert_eq!(text.len(), skip_visual_rows_in_line(text, cols, total));

            let mut previous = 0;
            for skip in 1..=total {
                let offset = skip_visual_rows_in_line(text, cols, skip);
                assert!(offset >= previous);
                previous = offset;
            }
        }
    }
}

#[test]
fn walk_text_zero_columns_preserves_row_and_column() {
    assert_eq!(walk_text(5, 3, b"abc\ndef", 0), WalkResult { end_row: 5, end_col: 3 });
}

#[test]
fn walk_text_preserves_one_past_maximum_column() {
    let result = walk_text(1, u16::MAX, b"a", u16::MAX);
    assert_eq!(result.end_row, 1);
    assert_eq!(result.end_col, u32::from(u16::MAX) + 1);
    assert_eq!(walk_text(1, u16::MAX, b"ab", u16::MAX).end_row, 2);
}
