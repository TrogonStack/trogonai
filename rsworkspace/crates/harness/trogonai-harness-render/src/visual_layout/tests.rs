use std::path::PathBuf;

use trogonai_harness_input::PasteId;
use trogonai_harness_skills::SkillSource;
use trogonai_harness_types::ImageId;

use super::*;

fn test_source(input: &[u8], cursor: usize, cols: u16) -> Source<'_> {
    Source::new(input, cursor, cols)
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a forward span")
}

fn expect_point(point: CursorPoint, raw_offset: usize, row_index: usize, content_column: usize) {
    assert_eq!(
        point,
        CursorPoint {
            raw_offset,
            row_index,
            content_column,
        }
    );
}

fn expect_cursor(input: &[u8], raw_offset: usize, cols: u16, row_index: usize, content_column: usize) {
    expect_point(
        cursor_point_at(test_source(input, raw_offset, cols), raw_offset),
        raw_offset,
        row_index,
        content_column,
    );
}

fn row_at(source: Source<'_>, index: usize) -> Option<Row> {
    iterator(source).find_map(|event| match event {
        Event::RowEnd(row) if row.index == index => Some(row),
        Event::Unit(_) | Event::RowEnd(_) => None,
    })
}

fn image(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

#[test]
fn exact_input_prefixes_and_terminal_projection_are_exposed() {
    let first = input_prefix(0);
    let continuation = input_prefix(1);
    assert_eq!(first.bytes, "❯ ");
    assert_eq!(first.bytes.len(), 4);
    assert_eq!(first.cell_width, 2);
    assert_eq!(first.cell_width, visible_width(first.bytes));
    assert_eq!(continuation.bytes, "  ");
    assert_eq!(continuation.bytes.len(), 2);
    assert_eq!(continuation.cell_width, 2);
    assert_eq!(continuation.cell_width, visible_width(continuation.bytes));

    assert_eq!(
        terminal_column(
            CursorPoint {
                raw_offset: 0,
                row_index: 0,
                content_column: 0,
            },
            80,
        ),
        3
    );
    assert_eq!(
        terminal_column(
            CursorPoint {
                raw_offset: 0,
                row_index: 1,
                content_column: 0,
            },
            80,
        ),
        3
    );
    assert_eq!(
        terminal_column(
            CursorPoint {
                raw_offset: 3,
                row_index: 0,
                content_column: 3,
            },
            80,
        ),
        6
    );
    assert_eq!(
        terminal_column(
            CursorPoint {
                raw_offset: 3,
                row_index: 0,
                content_column: 3,
            },
            0,
        ),
        1
    );
}

#[test]
fn empty_input_hard_newlines_and_trailing_empty_rows_are_preserved() {
    let empty = summarize(test_source(b"", 0, 80), None);
    assert_eq!(empty.total_rows, 1);
    expect_point(empty.cursor, 0, 0, 0);
    assert_eq!(
        row_at(test_source(b"", 0, 80), 0).unwrap().break_kind,
        BreakKind::InputEnd
    );

    assert_eq!(summarize(test_source(b"a\nb", 0, 80), None).total_rows, 2);
    expect_cursor(b"a\nb", 1, 80, 0, 1);
    expect_cursor(b"a\nb", 2, 80, 1, 0);

    let multi = summarize(test_source(b"a\n\nb\n", 5, 80), None);
    assert_eq!(multi.total_rows, 4);
    expect_point(multi.cursor, 5, 3, 0);
}

#[test]
fn registered_paste_placeholders_are_targeted_only_at_boundaries() {
    let input = b"x\n[Pasted text #7, 1 line]";
    let blocks = [PastedBlock::new(
        PasteId::new(7),
        "P".repeat(1001),
        span(2, input.len()),
    )];
    let mut source = Source::new(input, 1, 80);
    source.pasted_blocks = &blocks;
    let scan = scan_adjacent_row(source, Direction::Down, None);
    expect_point(scan.target.unwrap(), 2, 1, 0);
}

#[test]
fn soft_wrap_boundaries_belong_to_the_following_row() {
    let source = test_source(b"abcd", 3, 5);
    let summary = summarize(source, None);
    assert_eq!(summary.total_rows, 2);
    expect_point(summary.cursor, 3, 1, 0);

    let first = row_at(source, 0).unwrap();
    assert_eq!(first.break_kind, BreakKind::SoftWrap);
    assert_eq!(first.raw_start, 0);
    assert_eq!(first.raw_end, 3);
    assert!(first.last_cursor_offset < first.raw_end);
}

#[test]
fn zero_capacity_widths_split_only_on_hard_newlines() {
    for cols in [0, 1, 2] {
        let source = test_source(b"abc\ndef", 7, cols);
        let summary = summarize(source, None);
        assert_eq!(summary.total_rows, 2);
        expect_point(summary.cursor, 7, 1, 3);
        assert_eq!(row_at(source, 0).unwrap().break_kind, BreakKind::HardNewline);
    }
}

#[test]
fn wide_runes_oversized_rows_combining_marks_and_invalid_utf8_are_measured() {
    expect_cursor("a界".as_bytes(), 1, 4, 1, 0);
    expect_point(cursor_point_at(test_source("a界".as_bytes(), 2, 4), 2), 1, 1, 0);
    assert_eq!(summarize(test_source("界a".as_bytes(), 0, 3), None).total_rows, 2);
    for cols in [0, 1, 2] {
        assert_eq!(summarize(test_source("界a".as_bytes(), 0, cols), None).total_rows, 1);
    }

    let combining = "a\u{301}\nb".as_bytes();
    expect_cursor(combining, "a\u{301}".len(), 80, 0, 1);
    let down = scan_adjacent_row(test_source(combining, 0, 80), Direction::Down, None);
    assert_eq!(down.total_rows, 2);
    assert_eq!(down.cursor_row, 0);
    expect_point(down.target.unwrap(), "a\u{301}\n".len(), 1, 0);

    let target_input = "x\na\u{301}\nz";
    let target = scan_adjacent_row(test_source(target_input.as_bytes(), 1, 80), Direction::Down, None);
    assert_eq!(target.total_rows, 3);
    expect_point(target.target.unwrap(), "x\na\u{301}".len(), 1, 1);

    expect_cursor(b"\xfft", 1, 80, 0, 1);
    let invalid = b"\xff\xfet";
    let units: Vec<_> = iterator(test_source(invalid, invalid.len(), 80))
        .filter_map(|event| match event {
            Event::Unit(unit) => Some(unit),
            Event::RowEnd(_) => None,
        })
        .collect();
    assert_eq!(units.len(), 3);
    for (index, unit) in units[..2].iter().enumerate() {
        assert_eq!(unit.raw_start, index);
        assert_eq!(unit.raw_end, index + 1);
        assert_eq!(unit.content_column, index);
        assert_eq!(unit.cell_width, 1);
    }
}

#[test]
fn unicode_display_units_stay_atomic_at_the_right_margin() {
    let emoji = "👍🏽";
    let input = format!("a{emoji}b");
    let source = test_source(input.as_bytes(), 0, 5);
    assert_eq!(summarize(source, None).total_rows, 2);
    expect_point(cursor_point_at(source, 1), 1, 0, 1);
    expect_point(cursor_point_at(source, 2), 1, 0, 1);
    expect_point(cursor_point_at(source, 1 + emoji.len()), 1 + emoji.len(), 1, 0);
    expect_point(cursor_point_at(source, input.len()), input.len(), 1, 1);

    let emoji_unit = iterator(source)
        .find_map(|event| match event {
            Event::Unit(unit) if unit.raw_start == 1 => Some(unit),
            Event::Unit(_) | Event::RowEnd(_) => None,
        })
        .expect("the emoji is one unit");
    assert_eq!(emoji_unit.raw_end, 1 + emoji.len());
    assert_eq!(emoji_unit.cell_width, 2);
    assert_eq!(emoji_unit.kind, UnitKind::Text);
}

#[test]
fn tabs_use_absolute_stops_and_strict_following_overflow() {
    assert_eq!(tab_advance(2, 0, 10), 6);
    assert_eq!(tab_advance(2, 6, 10), 1);
    assert_eq!(tab_advance(2, 7, 10), 0);
    assert_eq!(tab_advance(2, 0, 0), 0);
    assert_eq!(summarize(test_source(b"\tX", 0, 10), None).total_rows, 1);
    assert_eq!(
        summarize(test_source("aaaaaa\t界".as_bytes(), 0, 10), None).total_rows,
        2
    );
    assert_eq!(summarize(test_source(b"aaaaaa\tXY", 0, 10), None).total_rows, 2);
    expect_cursor(b"\tX", 1, 10, 0, 6);
}

#[test]
fn only_registered_image_placeholders_are_atomic_badges() {
    let images = [image(5)];
    let input = b"[Image #5][Image #5] [Image #6] [Image #999999999999999999999999999999999999]";
    let image_tokens = [ImageToken {
        id: ImageId::new(5),
        span: span("[Image #5]".len(), "[Image #5][Image #5]".len()),
    }];
    let mut source = Source::new(input, 3, 80);
    source.images = &images;
    source.image_tokens = &image_tokens;
    expect_point(cursor_point_at(source, 3), 3, 0, 3);

    let badges: Vec<_> = iterator(source)
        .filter_map(|event| match event {
            Event::Unit(Unit {
                kind: UnitKind::ImageBadge { attachment_index },
                cell_width,
                ..
            }) => Some((attachment_index, cell_width)),
            Event::Unit(_) | Event::RowEnd(_) => None,
        })
        .collect();
    assert_eq!(badges, vec![(0, image_badge_visible_width(5))]);
}

#[test]
fn invalid_bytes_outside_an_image_token_do_not_demote_its_badge() {
    let images = [image(1)];
    let input = b"\xff[Image #1]";
    let image_tokens = [ImageToken {
        id: ImageId::new(1),
        span: span(1, input.len()),
    }];
    let mut source = Source::new(input, input.len(), 80);
    source.images = &images;
    source.image_tokens = &image_tokens;

    assert!(iterator(source).any(|event| {
        matches!(
            event,
            Event::Unit(Unit {
                kind: UnitKind::ImageBadge { attachment_index: 0 },
                ..
            })
        )
    }));
}

#[test]
fn image_placeholders_resolve_to_their_own_attachments_by_id() {
    let images = [image(2), image(1)];
    let input = b"[Image #2] [Image #1]";
    let image_tokens = [
        ImageToken {
            id: ImageId::new(2),
            span: span(0, "[Image #2]".len()),
        },
        ImageToken {
            id: ImageId::new(1),
            span: span("[Image #2] ".len(), input.len()),
        },
    ];
    let mut source = Source::new(input, 0, 80);
    source.images = &images;
    source.image_tokens = &image_tokens;

    let badges: Vec<_> = iterator(source)
        .filter_map(|event| match event {
            Event::Unit(Unit {
                kind: UnitKind::ImageBadge { attachment_index },
                cell_width,
                ..
            }) => Some((images[attachment_index].id, cell_width)),
            Event::Unit(_) | Event::RowEnd(_) => None,
        })
        .collect();
    assert_eq!(
        badges,
        vec![(2, image_badge_visible_width(2)), (1, image_badge_visible_width(1)),]
    );
}

#[test]
fn badge_width_uses_attachment_id_instead_of_appearance_ordinal() {
    let images = [image(10)];
    let input = b"[Image #10]";
    let image_tokens = [ImageToken {
        id: ImageId::new(10),
        span: span(0, input.len()),
    }];
    let mut source = Source::new(input, 0, 80);
    source.images = &images;
    source.image_tokens = &image_tokens;

    let badges: Vec<_> = iterator(source)
        .filter_map(|event| match event {
            Event::Unit(Unit {
                kind: UnitKind::ImageBadge { attachment_index },
                cell_width,
                ..
            }) => Some((images[attachment_index].id, cell_width)),
            Event::Unit(_) | Event::RowEnd(_) => None,
        })
        .collect();
    assert_eq!(badges, vec![(10, image_badge_visible_width(10))]);
}

#[test]
fn zero_cell_tabs_remain_targets_without_forcing_soft_wraps() {
    let at_margin = test_source(b"\tX", 0, 3);
    assert_eq!(summarize(at_margin, None).total_rows, 1);
    expect_point(cursor_point_at(at_margin, 0), 0, 0, 0);
    expect_point(cursor_point_at(at_margin, 1), 1, 0, 0);
    expect_point(cursor_point_at(at_margin, 2), 2, 0, 1);

    for cols in [0, 1, 2] {
        let source = test_source(b"\tX", 2, cols);
        assert_eq!(summarize(source, None).total_rows, 1);
        expect_point(cursor_point_at(source, 1), 1, 0, 0);
        expect_point(cursor_point_at(source, 2), 2, 0, 1);
    }
}

#[test]
fn unknown_and_overflowing_image_placeholders_are_literal_text() {
    let images = [image(5)];
    let mut unknown = Source::new(b"[Image #6]", "[Image #6]".len(), 80);
    unknown.images = &images;
    assert_eq!(summarize(unknown, None).total_rows, 1);
    expect_point(cursor_point_at(unknown, 1), 1, 0, 1);
    expect_point(
        cursor_point_at(unknown, unknown.input.len()),
        unknown.input.len(),
        0,
        unknown.input.len(),
    );

    let input = b"[Image #999999999999999999999999999999999999]";
    let mut overflowing = Source::new(input, input.len(), 80);
    overflowing.images = &images;
    assert_eq!(summarize(overflowing, None).total_rows, 1);
    expect_point(cursor_point_at(overflowing, 1), 1, 0, 1);
}

#[test]
fn badge_width_tracks_multi_digit_image_ids() {
    let images = [image(1), image(10), image(100)];
    let input = b"[Image #1][Image #10][Image #100]";
    let image_tokens = [
        ImageToken {
            id: ImageId::new(1),
            span: span(0, "[Image #1]".len()),
        },
        ImageToken {
            id: ImageId::new(10),
            span: span("[Image #1]".len(), "[Image #1][Image #10]".len()),
        },
        ImageToken {
            id: ImageId::new(100),
            span: span("[Image #1][Image #10]".len(), input.len()),
        },
    ];
    let mut source = Source::new(input, 0, 200);
    source.images = &images;
    source.image_tokens = &image_tokens;

    let badges: Vec<_> = iterator(source)
        .filter_map(|event| match event {
            Event::Unit(Unit {
                kind: UnitKind::ImageBadge { attachment_index },
                cell_width,
                ..
            }) => Some((images[attachment_index].id, cell_width)),
            Event::Unit(_) | Event::RowEnd(_) => None,
        })
        .collect();
    assert_eq!(
        badges,
        vec![
            (1, image_badge_visible_width(1)),
            (10, image_badge_visible_width(10)),
            (100, image_badge_visible_width(100)),
        ]
    );
}

#[test]
fn oversized_badges_wrap_only_with_positive_capacity() {
    let images = [image(1)];
    let input = b"[Image #1]x";
    let image_tokens = [ImageToken {
        id: ImageId::new(1),
        span: span(0, "[Image #1]".len()),
    }];
    let mut positive = Source::new(input, input.len(), 10);
    positive.images = &images;
    positive.image_tokens = &image_tokens;
    assert_eq!(summarize(positive, None).total_rows, 2);
    assert_eq!(row_at(positive, 0).unwrap().break_kind, BreakKind::SoftWrap);
    expect_point(cursor_point_at(positive, "[Image #1]".len()), "[Image #1]".len(), 1, 0);

    for cols in [0, 1, 2] {
        let mut clipped = Source::new(input, input.len(), cols);
        clipped.images = &images;
        clipped.image_tokens = &image_tokens;
        assert_eq!(summarize(clipped, None).total_rows, 1);
        expect_point(
            cursor_point_at(clipped, "[Image #1]".len()),
            "[Image #1]".len(),
            0,
            image_badge_visible_width(1),
        );
    }
}

#[test]
fn cursor_offsets_beyond_input_and_short_target_rows_are_clamped() {
    expect_point(cursor_point_at(test_source(b"abc", 99, 80), 99), 3, 0, 3);
    let short = scan_adjacent_row(test_source(b"abcdef\nx", "abcdef".len(), 80), Direction::Down, None);
    assert_eq!(short.preferred_column, 6);
    expect_point(short.target.unwrap(), "abcdef\nx".len(), 1, 1);
}

#[test]
fn pointer_cells_map_to_legal_cursor_boundaries() {
    let ascii = test_source(b"abc", 0, 80);
    expect_point(cursor_point_at_position(ascii, 0, 0).unwrap(), 0, 0, 0);
    expect_point(cursor_point_at_position(ascii, 0, 1).unwrap(), 1, 0, 1);
    expect_point(cursor_point_at_position(ascii, 0, 99).unwrap(), 3, 0, 3);
    assert_eq!(cursor_point_at_position(ascii, 1, 0), None);

    let hard = test_source(b"ab\nc", 0, 80);
    expect_point(cursor_point_at_position(hard, 0, 99).unwrap(), 2, 0, 2);
    expect_point(cursor_point_at_position(hard, 1, 0).unwrap(), 3, 1, 0);

    let wrapped = test_source(b"abcdef", 0, 6);
    expect_point(cursor_point_at_position(wrapped, 0, 99).unwrap(), 3, 0, 3);
    expect_point(cursor_point_at_position(wrapped, 1, 0).unwrap(), 4, 1, 0);

    let wide = test_source("a界b".as_bytes(), 0, 80);
    expect_point(cursor_point_at_position(wide, 0, 1).unwrap(), 1, 0, 1);
    expect_point(cursor_point_at_position(wide, 0, 2).unwrap(), 1, 0, 1);
    expect_point(cursor_point_at_position(wide, 0, 3).unwrap(), 4, 0, 3);
}

#[test]
fn pointer_mapping_keeps_skill_tokens_atomic() {
    let token = SkillToken::new(
        span(0, "$review".len()),
        "review",
        PathBuf::from("/tmp/review/SKILL.md"),
        None,
    );
    let mut source = Source::new(b"$review x", 0, 80);
    source.skill_tokens = std::slice::from_ref(&token);
    expect_point(cursor_point_at_position(source, 0, 3).unwrap(), 0, 0, 0);
    expect_point(
        cursor_point_at_position(source, 0, visible_width(token.name())).unwrap(),
        "$review".len(),
        0,
        visible_width(token.name()),
    );
}

#[test]
fn soft_wrap_target_end_stays_owned_by_the_source_row() {
    let scan = scan_adjacent_row(test_source(b"abcd", "abcd".len(), 5), Direction::Up, Some(99));
    assert_eq!(scan.total_rows, 2);
    assert_eq!(scan.cursor_row, 1);
    expect_point(scan.target.unwrap(), 2, 0, 2);
}

#[test]
fn first_vertical_move_captures_the_source_column_with_the_target() {
    let up = scan_adjacent_row(test_source(b"\nabcdef", "\nabcdef".len(), 80), Direction::Up, None);
    assert_eq!(up.preferred_column, 6);
    expect_point(up.target.unwrap(), 0, 0, 0);

    let down = scan_adjacent_row(test_source(b"abcdef\n", "abcdef".len(), 80), Direction::Down, None);
    assert_eq!(down.preferred_column, 6);
    expect_point(down.target.unwrap(), "abcdef\n".len(), 1, 0);
}

#[test]
fn target_selection_and_vertical_scan_report_complete_row_facts() {
    let hard_source = test_source(b"abc\nde", "abc\nde".len(), 80);
    let hard = scan_adjacent_row(hard_source, Direction::Up, None);
    assert_eq!(hard.total_rows, 2);
    assert_eq!(hard.cursor_row, 1);
    expect_point(hard.target.unwrap(), 2, 0, 2);
    assert_eq!(hard.total_rows, summarize(hard_source, None).total_rows);

    let soft_source = test_source(b"abcdefghij", 1, 5);
    let soft = scan_adjacent_row(soft_source, Direction::Down, None);
    assert!(soft.target.is_some());
    assert_eq!(soft.total_rows, 4);
    assert_eq!(soft.cursor_row, 0);
    assert_eq!(soft.total_rows, summarize(soft_source, None).total_rows);

    let none = scan_adjacent_row(test_source(b"abc", 0, 80), Direction::Up, None);
    assert_eq!(none.target, None);
    assert_eq!(none.total_rows, 1);
    assert_eq!(none.cursor_row, 0);
}

#[test]
fn row_delta_reuses_the_measured_row_coordinate_model() {
    let source = test_source(b"one\ntwo\nthree\nfour", 1, 80);
    let down = scan_row_delta(source, Direction::Down, 2, None);
    assert_eq!(down.total_rows, 4);
    assert_eq!(down.cursor_row, 0);
    assert_eq!(down.target.unwrap().raw_offset, "one\ntwo\n".len() + 1);
    assert_eq!(down.preferred_column, 1);

    let mut bottom = source;
    bottom.cursor = bottom.input.len();
    let clamped = scan_row_delta(bottom, Direction::Down, 10, None);
    assert_eq!(clamped.target, None);
}

#[test]
fn picker_anchors_are_projected_relative_to_the_cursor_row() {
    let same = Summary {
        total_rows: 1,
        cursor: CursorPoint {
            raw_offset: 10,
            row_index: 0,
            content_column: 10,
        },
        anchor: Some(CursorPoint {
            raw_offset: 10,
            row_index: 0,
            content_column: 10,
        }),
    };
    assert_eq!(projected_anchor_column(same, 80), 13);

    let earlier = Summary {
        total_rows: 2,
        cursor: CursorPoint {
            raw_offset: 8,
            row_index: 1,
            content_column: 3,
        },
        anchor: Some(CursorPoint {
            raw_offset: 2,
            row_index: 0,
            content_column: 2,
        }),
    };
    assert_eq!(projected_anchor_column(earlier, 80), 3);
    assert_eq!(projected_anchor_column(earlier, 0), 1);
}

#[test]
fn visible_window_is_defensive_and_contains_the_cursor() {
    assert_eq!(
        visible_window(99, 0, 3),
        VisibleWindow {
            first_row: 0,
            row_count: 0,
        }
    );
    assert_eq!(
        visible_window(9, 10, 3),
        VisibleWindow {
            first_row: 7,
            row_count: 3,
        }
    );
    assert_eq!(
        visible_window(99, 10, 3),
        VisibleWindow {
            first_row: 7,
            row_count: 3,
        }
    );
    assert_eq!(
        visible_window(0, 5, 0),
        VisibleWindow {
            first_row: 0,
            row_count: 1,
        }
    );
    assert_eq!(
        visible_window(usize::MAX, usize::MAX, usize::MAX),
        VisibleWindow {
            first_row: 0,
            row_count: usize::MAX,
        }
    );
}

#[test]
fn whole_words_wrap_at_the_soft_margin() {
    let input = b"hello brave world";
    let source = test_source(input, input.len(), 12);
    assert_eq!(summarize(source, None).total_rows, 3);

    let first = row_at(source, 0).unwrap();
    assert_eq!(first.break_kind, BreakKind::SoftWrap);
    assert_eq!(&input[first.raw_start..first.raw_end], b"hello ");

    let second = row_at(source, 1).unwrap();
    assert_eq!(&input[second.raw_start..second.raw_end], b"brave ");

    let third = row_at(source, 2).unwrap();
    assert_eq!(&input[third.raw_start..third.raw_end], b"world");
    expect_point(cursor_point_at(source, "hello ".len()), "hello ".len(), 1, 0);
}

#[test]
fn words_wider_than_a_full_row_still_split_per_character() {
    let input = b"ab cdefghijklm";
    let source = test_source(input, input.len(), 12);
    assert_eq!(summarize(source, None).total_rows, 2);
    let first = row_at(source, 0).unwrap();
    assert_eq!(first.break_kind, BreakKind::SoftWrap);
    assert_eq!(first.content_width, 10);
}

#[test]
fn margin_spaces_hang_so_continuation_rows_never_start_with_one() {
    let input = b"abcdefghij kl";
    let source = test_source(input, input.len(), 12);
    assert_eq!(summarize(source, None).total_rows, 2);
    let first = row_at(source, 0).unwrap();
    assert_eq!(first.break_kind, BreakKind::SoftWrap);
    assert_eq!(&input[first.raw_start..first.raw_end], b"abcdefghij ");
    let second = row_at(source, 1).unwrap();
    assert_eq!(&input[second.raw_start..second.raw_end], b"kl");

    let multi = b"abcdefghij   kl";
    let multi_source = test_source(multi, multi.len(), 12);
    assert_eq!(summarize(multi_source, None).total_rows, 2);
    let multi_second = row_at(multi_source, 1).unwrap();
    assert_eq!(&multi[multi_second.raw_start..multi_second.raw_end], b"kl");
}

#[test]
fn word_wrap_keeps_trailing_space_on_the_previous_row() {
    let input = b"aaaa bbbbbb cc";
    let source = test_source(input, input.len(), 12);
    assert_eq!(summarize(source, None).total_rows, 2);
    let first = row_at(source, 0).unwrap();
    assert_eq!(&input[first.raw_start..first.raw_end], b"aaaa ");
    let second = row_at(source, 1).unwrap();
    assert_eq!(&input[second.raw_start..second.raw_end], b"bbbbbb cc");
}

#[test]
fn direct_limit_and_longer_restored_input_need_no_layout_allocation() {
    let direct = vec![b'x'; 4096];
    let longer = vec![b'y'; 5000];
    let direct_source = test_source(&direct, direct.len(), 80);
    let longer_source = test_source(&longer, longer.len(), 80);
    let direct_summary = summarize(direct_source, None);
    let longer_summary = summarize(longer_source, None);
    assert!(direct_summary.total_rows > 1);
    assert!(longer_summary.total_rows > direct_summary.total_rows);
    let _ = visible_window(longer_summary.cursor.row_index, longer_summary.total_rows, 4);
    assert_eq!(direct_summary.total_rows, count_rows(direct_source));
}

#[test]
fn malformed_long_input_reuses_contiguous_utf8_runs() {
    let mut input = vec![b'x'; 5000];
    input.push(0xff);
    let source = test_source(&input, input.len(), 80);
    let summary = summarize(source, None);
    assert!(summary.total_rows > 1);
    expect_point(
        summary.cursor,
        input.len(),
        summary.total_rows - 1,
        summary.cursor.content_column,
    );
}

#[test]
fn skill_token_width_ignores_internal_source_metadata() {
    let unique = SkillToken::new(span(0, "$review".len()), "review", PathBuf::from("/tmp/review"), None);
    let ambiguous = SkillToken::new(
        span(0, "$review".len()),
        "review",
        PathBuf::from("/tmp/review"),
        Some(SkillSource::WorkspaceCodex),
    );
    assert_eq!(skill_token_visible_width(&unique), "review".len());
    assert_eq!(skill_token_visible_width(&ambiguous), "review".len());
}
