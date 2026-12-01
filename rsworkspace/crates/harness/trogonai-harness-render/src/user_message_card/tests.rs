use std::cell::Cell;

use trogonai_harness_text::visible_width_ignoring_ansi;
use trogonai_harness_types::Span;

use super::*;

fn image(id: usize, path: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: path.to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn token(start: usize, end: usize, name: &str) -> SkillTokenSpan {
    SkillTokenSpan::new(
        Span::new(start, end).expect("test token span is ordered"),
        name,
        "/tmp/review",
        None,
    )
}

fn assert_rail_structure(card: &[u8]) {
    for row in card.split(|byte| *byte == b'\n').filter(|row| !row.is_empty()) {
        assert!(row.starts_with(Theme::trogonai_dark().user_card_marker_style.as_bytes()));
        assert!(find_bytes(row, USER_TURN_RAIL, 0).is_some());
        assert!(row.ends_with(RESET_STYLE));
        assert!(find_bytes(row, b"\x1b[K", 0).is_none());
        assert!(find_bytes(row, b"\x1b[48;", 0).is_none());
    }
}

fn count_rows(card: &[u8]) -> usize {
    card.split(|byte| *byte == b'\n').filter(|row| !row.is_empty()).count()
}

#[test]
fn minimum_width_prompt_wrapping_remains_interruptible() {
    let polls = Cell::new(0);
    let mut checkpoint = BuildCheckpoint::init(|| {
        polls.set(polls.get() + 1);
        true
    });
    let result = UserMessageCard::default()
        .build_user_prompt_card_with_skill_tokens_for_terminal_presentation_interruptible(
            &vec![b'x'; 8 * 1024],
            &[],
            2,
            &[],
            Some(&mut checkpoint),
        );
    assert_eq!(result, Err(BuildCheckpointError::InputPending));
    assert_eq!(polls.get(), 1);
}

#[test]
fn a_prompt_card_draws_a_rail_rather_than_a_painted_background() {
    let card = UserMessageCard::default().build_user_prompt_card(b"hello", &[], 80);
    assert!(card.starts_with(b"\x1b[38;5;255m\xe2\x94\x83\x1b[0m \x1b[1mhello"));
    assert!(card.ends_with(b"\x1b[0m\n"));
    assert!(find_bytes(&card, b"\x1b[48;", 0).is_none());
    assert!(find_bytes(&card, b"\x1b[K", 0).is_none());
}

#[test]
fn every_prompt_row_carries_the_connected_rail() {
    let card = UserMessageCard::default().build_user_prompt_card(b"line one\nline two", &[], 80);
    assert_eq!(
        card,
        b"\x1b[38;5;255m\xe2\x94\x83\x1b[0m \x1b[1mline one\x1b[0m\n\
              \x1b[38;5;255m\xe2\x94\x83\x1b[0m \x1b[1mline two\x1b[0m\n"
    );
    assert!(find_bytes(&card, "❯".as_bytes(), 0).is_none());
}

#[test]
fn a_prompt_card_wraps_into_rail_rows() {
    let renderer = UserMessageCard::default();
    let card = renderer.build_user_prompt_card(b"hello", &[], 80);
    assert_rail_structure(&card);
    assert_eq!(count_rows(&card), 1);

    let wrapped = renderer.build_user_prompt_card(b"the quick brown fox jumps over", &[], 20);
    assert_rail_structure(&wrapped);
    assert_eq!(count_rows(&wrapped), 2);
}

#[test]
fn the_prompt_rail_follows_the_active_theme() {
    let mut renderer = UserMessageCard::default();
    let dark = renderer.build_user_prompt_card(b"hello", &[], 80);
    assert!(dark.starts_with(b"\x1b[38;5;255m\xe2\x94\x83\x1b[0m \x1b[1mhello"));

    renderer.set_style(true, None);
    let light = renderer.build_user_prompt_card(b"hello", &[], 80);
    assert!(light.starts_with(b"\x1b[38;5;235m\xe2\x94\x83\x1b[0m \x1b[1mhello"));
}

#[test]
fn bold_prompt_text_resumes_after_a_skill_token() {
    let card = UserMessageCard::default().build_user_prompt_card_with_skill_tokens(
        b"use $review now",
        &[],
        80,
        &[token(4, 11, "review")],
    );
    assert!(find_bytes(&card, b"\x1b[38;5;252mreview\x1b[0m\x1b[1m now", 0).is_some());
    assert!(card.ends_with(b"\x1b[0m\n"));
}

#[test]
fn a_prompt_row_hugs_its_message() {
    let card = UserMessageCard::default().build_user_prompt_card(b"hello", &[], 80);
    let row = card.split(|byte| *byte == b'\n').next().expect("content row");
    let visible = visible_width_ignoring_ansi(std::str::from_utf8(row).expect("rendered row is UTF-8"));
    assert_eq!(visible, 7);
    assert!(visible < 80);
}

#[test]
fn build_user_prompt_card_handles_degenerate_columns() {
    assert!(
        UserMessageCard::default()
            .build_user_prompt_card(b"anything", &[], 1)
            .is_empty()
    );
}

#[test]
fn build_user_prompt_card_handles_empty_input() {
    assert!(
        UserMessageCard::default()
            .build_user_prompt_card(b"", &[], 80)
            .is_empty()
    );
}

#[test]
fn build_user_prompt_card_preserves_multiline_text() {
    let renderer = UserMessageCard::default();
    let card = renderer.build_user_prompt_card(b"line one\nline two", &[], 80);
    assert_rail_structure(&card);
    assert_eq!(count_rows(&card), 2);
    assert!(find_bytes(&card, b"line one", 0).is_some());
    assert!(find_bytes(&card, b"line two", 0).is_some());
}

#[test]
fn selected_skills_are_colored_without_dollar_prefix() {
    let renderer = UserMessageCard::default();
    let card =
        renderer.build_user_prompt_card_with_skill_tokens(b"use $review now", &[], 80, &[token(4, 11, "review")]);
    assert!(find_bytes(&card, &renderer.accent_style, 0).is_some());
    assert!(find_bytes(&card, b"review", 0).is_some());
    assert!(find_bytes(&card, b"$review", 0).is_none());
}

#[test]
fn selected_skill_omits_internal_source_metadata_even_when_ambiguous() {
    let skill = SkillTokenSpan::new(
        Span::new(4, 11).expect("test token span is ordered"),
        "review",
        "/tmp/review",
        Some(trogonai_harness_skills::SkillSource::WorkspaceCodex),
    );
    let card =
        UserMessageCard::default().build_user_prompt_card_with_skill_tokens(b"use $review now", &[], 80, &[skill]);
    assert!(find_bytes(&card, b"review", 0).is_some());
    assert!(find_bytes(&card, b"review \xc2\xb7 workspace .codex", 0).is_none());
    assert!(find_bytes(&card, b"$review", 0).is_none());
}

#[test]
fn only_selected_duplicate_skill_spans_are_stripped() {
    let renderer = UserMessageCard::default();
    let text = b"raw $review then $review";
    let card = renderer.build_user_prompt_card_with_skill_tokens(
        text,
        &[],
        80,
        &[token(b"raw $review then ".len(), text.len(), "review")],
    );
    assert!(find_bytes(&card, b"$review then ", 0).is_some());
    assert!(find_bytes(&card, &renderer.accent_style, 0).is_some());
    assert!(find_bytes(&card, b"$review then $review", 0).is_none());
}

#[test]
fn build_user_prompt_card_wraps_on_word_boundary() {
    let renderer = UserMessageCard::default();
    let cols = 20;
    let card = renderer.build_user_prompt_card(b"the quick brown fox jumps over the lazy dog", &[], cols);
    assert_rail_structure(&card);
    for row in card.split(|byte| *byte == b'\n').filter(|row| !row.is_empty()) {
        assert!(
            visible_width_ignoring_ansi(std::str::from_utf8(row).expect("rendered row is UTF-8")) <= usize::from(cols)
        );
    }
}

#[test]
fn build_user_prompt_card_cuts_wide_grapheme_by_display_width() {
    let renderer = UserMessageCard::default();
    let card = renderer.build_user_prompt_card("a😀b".as_bytes(), &[], 5);
    assert_rail_structure(&card);
    for row in card.split(|byte| *byte == b'\n').filter(|row| !row.is_empty()) {
        assert!(visible_width_ignoring_ansi(std::str::from_utf8(row).expect("rendered row is UTF-8")) <= 5);
    }
    assert!(find_bytes(&card, "😀".as_bytes(), 0).is_some());
}

#[test]
fn build_user_prompt_card_terminates_when_wide_glyph_exceeds_window() {
    assert!(
        !UserMessageCard::default()
            .build_user_prompt_card("😀".as_bytes(), &[], 3)
            .is_empty()
    );
}

#[test]
fn build_user_prompt_card_handles_image_only_input() {
    let renderer = UserMessageCard::default();
    let card = renderer.build_user_prompt_card(b"[Image #1]", &[image(1, "/tmp/x.png")], 80);
    assert_rail_structure(&card);
    assert!(find_bytes(&card, b"[Image 1]", 0).is_some());
    assert!(find_bytes(&card, b"file://", 0).is_none());
    assert!(find_bytes(&card, b"/tmp/x.png", 0).is_none());
}

#[test]
fn build_user_prompt_card_handles_image_and_text_inline() {
    let renderer = UserMessageCard::default();
    let card = renderer.build_user_prompt_card(b"before [Image #1] after", &[image(1, "/tmp/x.png")], 80);
    assert_rail_structure(&card);
    assert!(find_bytes(&card, b"[Image 1]", 0).is_some());
    assert!(find_bytes(&card, b"before ", 0).is_some());
    assert!(find_bytes(&card, b" after", 0).is_some());
    assert_eq!(count_rows(&card), 1);
}

#[test]
fn build_user_prompt_card_wraps_when_badge_and_text_overflow() {
    let renderer = UserMessageCard::default();
    let cols = 20;
    let card = renderer.build_user_prompt_card(b"[Image #1] the quick brown fox", &[image(1, "/tmp/x.png")], cols);
    assert_rail_structure(&card);
    let first = card.split(|byte| *byte == b'\n').next().expect("content row");
    assert!(
        visible_width_ignoring_ansi(std::str::from_utf8(first).expect("rendered row is UTF-8")) <= usize::from(cols)
    );
    assert!(count_rows(&card) > 1);
}

#[test]
fn terminal_image_badges_balance_hyperlinks_across_narrow_card_rows() {
    let card = UserMessageCard::default().build_user_prompt_card_with_skill_tokens_for_terminal_presentation(
        b"AA [Image #1] ZZZ",
        &[image(1, "/tmp/x.png")],
        7,
        &[],
    );
    let mut linked_cells = 0;
    for row in card.split(|byte| *byte == b'\n').filter(|row| !row.is_empty()) {
        let prefix_count = row
            .windows(OSC8_PREFIX.len())
            .filter(|window| *window == OSC8_PREFIX)
            .count();
        let close_count = row
            .windows(OSC8_CLOSE.len())
            .filter(|window| *window == OSC8_CLOSE)
            .count();
        assert_eq!(prefix_count - close_count, close_count);

        let mut grid = trogonai_harness_terminal::engine::Grid::new(80, 1).expect("valid grid");
        grid.feed(row).expect("card row feeds emulator");
        for col in 1..=80 {
            let cell = grid.cell_at(1, col).expect("grid cell");
            if cell.style.hyperlink_id != 0 {
                linked_cells += 1;
                assert_eq!(
                    grid.hyperlink_url(cell.style.hyperlink_id),
                    Some(b"file:///tmp/x.png".as_slice())
                );
            }
            if matches!(cell.codepoint, '┃' | 'Z' | 'A') {
                assert_eq!(cell.style.hyperlink_id, 0);
            }
        }
    }
    assert_eq!(linked_cells, b"[Image 1]".len());
}

#[test]
fn build_user_prompt_card_renders_multiple_inline_placeholders() {
    let renderer = UserMessageCard::default();
    let images = [image(1, "/tmp/a.png"), image(2, "/tmp/b.png"), image(3, "/tmp/c.png")];
    let card = renderer.build_user_prompt_card(b"[Image #1] [Image #2] [Image #3]", &images, 80);
    assert_rail_structure(&card);
    for badge in [b"[Image 1]", b"[Image 2]", b"[Image 3]"] {
        assert!(find_bytes(&card, badge, 0).is_some());
    }
}

#[test]
fn build_user_prompt_card_labels_each_turn_image_with_its_own_id() {
    let renderer = UserMessageCard::default();
    let first = renderer.build_user_prompt_card(b"[Image #1] first turn", &[image(1, "/tmp/one.png")], 80);
    let second = renderer.build_user_prompt_card(b"[Image #2] second turn", &[image(2, "/tmp/two.png")], 80);
    assert_rail_structure(&first);
    assert_rail_structure(&second);
    assert!(find_bytes(&first, b"[Image 1]", 0).is_some());
    assert!(find_bytes(&second, b"[Image 2]", 0).is_some());
    assert!(find_bytes(&second, b"[Image 1]", 0).is_none());
}

#[test]
fn build_user_prompt_card_handles_leading_newline_with_image() {
    let renderer = UserMessageCard::default();
    let card = renderer.build_user_prompt_card(b"\n[Image #1] after", &[image(1, "/tmp/x.png")], 80);
    assert_rail_structure(&card);
    assert!(find_bytes(&card, b"[Image 1]", 0).is_some());
    assert!(find_bytes(&card, b"after", 0).is_some());
}

#[test]
fn image_placeholder_survives_invalid_bytes_elsewhere() {
    let renderer = UserMessageCard::default();
    let card = renderer.build_user_prompt_card(b"\xff [Image #1] \xfe", &[image(1, "/tmp/x.png")], 80);
    assert!(find_bytes(&card, b"[Image 1]", 0).is_some());
    assert!(find_bytes(&card, b"\xff", 0).is_some());
    assert!(find_bytes(&card, b"\xfe", 0).is_some());
}

#[test]
fn long_narrow_malformed_line_preserves_every_source_byte() {
    let mut text = vec![b'x'; 8 * 1024];
    text.push(0xff);
    let card = UserMessageCard::default().build_user_prompt_card(&text, &[], 3);
    assert_eq!(count_rows(&card), text.len());
    assert_eq!(card.iter().filter(|byte| **byte == b'x').count(), 8 * 1024);
    assert_eq!(card.iter().filter(|byte| **byte == 0xff).count(), 1);
}

#[test]
fn pending_terminal_card_keeps_only_the_visible_tail_rows() {
    let renderer = UserMessageCard::default();
    let card = renderer
        .build_user_prompt_card_tail_for_terminal_presentation_interruptible::<fn() -> bool>(
            b"row0\nrow1\nrow2\nrow3\nrow4",
            &[],
            80,
            &[],
            2,
            None,
        )
        .expect("tail card build");
    assert_eq!(card.iter().filter(|byte| **byte == b'\n').count(), 2);
    assert!(find_bytes(&card, b"row0", 0).is_none());
    assert!(find_bytes(&card, b"row2", 0).is_none());
    assert!(find_bytes(&card, b"row3", 0).is_some());
    assert!(find_bytes(&card, b"row4", 0).is_some());
}
