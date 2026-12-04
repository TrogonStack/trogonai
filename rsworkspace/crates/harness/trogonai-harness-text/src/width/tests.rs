use super::*;

fn column(value: u16) -> Column {
    Column::new(value).expect("test columns are one-based")
}

#[test]
fn recommended_emoji_lookup_data_stays_within_the_measured_size_budget() {
    assert!(std::mem::size_of::<RgiData>() <= 22_272);
}

#[test]
fn a_clip_stops_before_an_emoji_it_cannot_fit() {
    let text = "a\u{1f600}b";
    assert_eq!(prefix_by_width(text, 2), "a");
    assert_eq!(prefix_by_width(text, 3), "a\u{1f600}");
}

#[test]
fn a_trailing_run_starts_on_a_whole_character() {
    assert_eq!(suffix_by_width("ab\u{1f600}cd", 4), "\u{1f600}cd");
}

#[test]
fn an_emoji_costs_two_cells() {
    assert_eq!(visible_width("a\u{1f600}b"), 4);
}

#[test]
fn styling_costs_nothing_to_display() {
    assert_eq!(visible_width_ignoring_ansi("\x1b[1mhello\x1b[22m"), 5);
    assert_eq!(visible_width_ignoring_ansi("\x1b[48;5;236mfoo\x1b[49m"), 3);
    assert_eq!(visible_width_ignoring_ansi("\x1b[1mEnfoque\x1b[22m"), 7);
}

#[test]
fn text_ending_in_the_last_column_has_not_wrapped() {
    assert!(!should_wrap_at(column(10), 1, column(10)));
    assert!(should_wrap_at(column(10), 2, column(10)));
    assert!(!should_wrap_at(Column::FIRST, 1, Column::FIRST));
    assert!(should_wrap_at(Column::FIRST, 2, Column::FIRST));
    assert!(!should_wrap_at(Column::FIRST, 1, column(80)));
    assert!(!should_wrap_at(column(80), 1, column(80)));
    assert!(should_wrap_at(column(80), 2, column(80)));
    assert!(should_wrap_at(column(u16::MAX), 2, column(u16::MAX)));

    for value in 2..=256 {
        assert!(!should_wrap_at(column(value), 1, column(value)));
        assert!(should_wrap_at(column(value), 1, column(value - 1)));
    }
}

#[test]
fn a_tab_lands_on_an_absolute_stop() {
    assert_eq!(next_tab_stop_column(Column::FIRST, column(80)).get(), 9);
    assert_eq!(next_tab_stop_column(column(8), column(80)).get(), 9);
    assert_eq!(next_tab_stop_column(column(9), column(80)).get(), 17);
    assert_eq!(next_tab_stop_column(Column::FIRST, column(8)).get(), 8);
    assert_eq!(next_tab_stop_column(column(10), column(10)).get(), 10);
    assert_eq!(next_tab_stop_column(column(11), column(10)).get(), 10);
    assert_eq!(next_tab_stop_column(column(u16::MAX), column(u16::MAX)).get(), u16::MAX);
}

#[test]
fn a_hyperlink_opening_stays_with_the_text_it_applies_to() {
    let text = "\x1b]8;;file:///x\x1b\\ab\x1b]8;;\x1b\\";
    let clipped = prefix_by_width_ignoring_ansi(text, 2);
    assert_eq!(visible_width_ignoring_ansi(clipped), 2);
    assert!(clipped.contains("\x1b]8;;file:///x\x1b\\"));
}

#[test]
fn a_zero_budget_keeps_nothing_even_when_styling_is_free() {
    assert_eq!(prefix_by_width_ignoring_ansi("\x1b[31mhello\x1b[0m", 0), "");
}

#[test]
fn a_trailing_run_survives_styling_around_a_multibyte_character() {
    let text = "a\x1b]8;;file:///\u{a0}.png\x1b\\[Image 1]\x1b]8;;\x1b\\";
    assert_eq!(visible_width_ignoring_ansi(suffix_by_width_ignoring_ansi(text, 9)), 9);
}

#[test]
fn styled_text_that_fits_comes_back_whole() {
    let text = "\x1b[31mhi\x1b[0m";
    assert_eq!(suffix_by_width_ignoring_ansi(text, 5), text);
}

#[test]
fn an_operating_system_command_ends_at_its_string_terminator() {
    let text = "\x1b]8;;file:///x\x1b\\body";
    assert_eq!(ansi_sequence_end(text, 0), 16);
    assert_eq!(visible_width_ignoring_ansi(text), 4);
}

#[test]
fn the_width_table_answers_for_controls_accents_and_ideographs() {
    assert_eq!(scalar_width('\u{0}'), 0);
    assert_eq!(scalar_width('\u{7}'), 0);
    assert_eq!(scalar_width('\u{9}'), 0);
    assert_eq!(scalar_width('\u{1b}'), 0);
    assert_eq!(scalar_width('\u{80}'), 0);
    assert_eq!(scalar_width('\u{9f}'), 0);
    assert_eq!(scalar_width('\u{301}'), 0);
    assert_eq!(scalar_width('\u{1ab0}'), 0);
    assert_eq!(scalar_width('\u{4e00}'), 2);
    assert_eq!(scalar_width('\u{1f600}'), 2);
    assert_eq!(scalar_width('\u{ff66}'), 1);
    assert_eq!(scalar_width('a'), 1);
    assert_eq!(scalar_width(' '), 1);
}

#[test]
fn control_and_operating_system_sequences_end_where_the_standard_says() {
    assert_eq!(ansi_sequence_end("\x1b[m", 0), 3);
    assert_eq!(ansi_sequence_end("\x1b[1;31m", 0), 7);
    assert_eq!(ansi_sequence_end("\x1b[K", 0), 3);
    assert_eq!(ansi_sequence_end("\x1b[", 0), 2);
    assert_eq!(ansi_sequence_end("\x1b]8;;url\x07", 0), 9);
    assert_eq!(ansi_sequence_end("\x1b]8;;url\x1b\\", 0), 10);
    assert_eq!(ansi_sequence_end("\x1b]8;;url", 0), 8);
    assert_eq!(ansi_sequence_end("\x1bA", 0), 2);
    assert_eq!(ansi_sequence_end("\x1b", 0), 1);
    assert_eq!(ansi_sequence_end("plain", 0), 0);
}

/// Regression for
#[test]
fn a_two_byte_escape_never_ends_inside_a_character() {
    let text = "\x1b\u{e9}x";
    let end = ansi_sequence_end(text, 0);
    assert!(
        text.is_char_boundary(end),
        "an escape ending at {end} splits the character that follows it"
    );
    assert_eq!(end, 3);
    assert_eq!(visible_width_ignoring_ansi(text), 1);
}

#[test]
fn stepping_back_lands_on_the_start_of_the_previous_character() {
    assert_eq!(previous_scalar_start("hello", 5), 4);
    assert_eq!(previous_scalar_start("a\u{1f600}b", 5), 1);
    assert_eq!(previous_scalar_start("", 0), 0);
    assert_eq!(previous_scalar_start("a", 1), 0);
}

#[test]
fn clipping_from_either_end_respects_the_budget() {
    assert_eq!(prefix_by_width("ab", 0), "");
    assert_eq!(prefix_by_width("ab", 1), "a");
    assert_eq!(prefix_by_width("ab", 2), "ab");
    assert_eq!(prefix_by_width("ab", 100), "ab");

    assert_eq!(suffix_by_width("ab", 0), "");
    assert_eq!(suffix_by_width("ab", 1), "b");
    assert_eq!(suffix_by_width("a\u{1f600}b", 3), "\u{1f600}b");
}

#[test]
fn a_status_marker_is_recognised_only_with_a_message_after_it() {
    assert_eq!(status_prefix_end("\u{25b2} error"), 4);
    assert_eq!(status_prefix_end("x error"), 2);
    assert_eq!(status_prefix_end("error text"), 0);
    assert_eq!(status_prefix_end("\u{25b2}"), 0);
    assert_eq!(status_prefix_end(""), 0);
}

#[test]
fn a_line_breaks_at_the_last_space_that_fits() {
    assert_eq!(wrap_cut_ignoring_ansi("aaaa bbbb cccc", 10), "aaaa bbbb");
    assert_eq!(wrap_cut_ignoring_ansi("aaaaabbbbbcc", 5), "aaaaa");
    assert_eq!(wrap_cut_ignoring_ansi(" abcd", 2), " a");
    assert_eq!(wrap_cut_ignoring_ansi("aaaa bbbb cccc", 20), "aaaa bbbb cccc");
    assert_eq!(wrap_cut_ignoring_ansi("\x1b[31maaaa bbbb\x1b[0m", 6), "\x1b[31maaaa");
    assert_eq!(
        wrap_cut_ignoring_ansi("see \x1b]8;id=1;https://x.io/a b\x1b\\docs more", 8),
        "see",
        "a space inside an OSC 8 target is not a break"
    );
}

#[test]
fn a_label_too_wide_for_its_slot_ends_in_an_ellipsis() {
    assert_eq!(clipped_label("ab\u{1f600}cd", 5), "ab...");
    assert_eq!(clipped_label("short", 5), "short");
    assert_eq!(clipped_label("short", 0), "");
    assert_eq!(clipped_label("abcdef", 2), "ab");
    for max_width in 0..12 {
        let clipped = clipped_label("ab\u{1f600}cd", max_width);
        assert!(
            visible_width(&clipped) <= max_width,
            "a label clipped to {max_width} came back as {clipped:?}"
        );
    }
}

#[test]
fn a_wrapped_line_does_not_start_with_the_space_it_broke_at() {
    assert_eq!(trim_break_whitespace(" \t abc"), "abc");
    assert_eq!(trim_break_whitespace("abc "), "abc ");
    assert_eq!(trim_break_whitespace("  "), "");
}

#[test]
fn the_longest_wording_that_fits_is_chosen() {
    let variants = ["long variant here", "medium one", "short"];
    assert_eq!(widest_fitting(&variants, 40), Some("long variant here"));
    assert_eq!(widest_fitting(&variants, 17), Some("long variant here"));
    assert_eq!(widest_fitting(&variants, 16), Some("medium one"));
    assert_eq!(widest_fitting(&variants, 9), Some("short"));
    assert_eq!(widest_fitting(&variants, 2), Some("short"));

    let wide = ["\u{6f22}\u{6f22}\u{6f22}", "\u{6f22}"];
    assert_eq!(widest_fitting(&wide, 5), Some("\u{6f22}"));
    assert_eq!(widest_fitting(&[], 5), None);
}

/// The sequences a terminal draws as one glyph, and the cells each takes.
const SEQUENCES: &[(&str, usize)] = &[
    ("A", 1),
    ("\u{754c}", 2),
    ("\u{2705}", 2),
    ("\u{274c}", 2),
    ("\u{2600}\u{fe0e}", 1),
    ("\u{231a}\u{fe0e}", 2),
    ("\u{26a1}\u{fe0e}", 2),
    ("\u{2600}\u{fe0f}", 2),
    ("\u{1f44d}\u{1f3fd}", 2),
    ("\u{1f1fa}\u{1f1f8}", 2),
    ("#\u{fe0f}\u{20e3}", 2),
    ("\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}", 2),
    ("\u{1f469}\u{200d}\u{1f4bb}", 2),
];

#[test]
fn a_recommended_sequence_measures_as_the_one_glyph_it_draws() {
    for &(text, width) in SEQUENCES {
        assert_eq!(visible_width(text), width, "measuring {text:?}");
    }
    assert_eq!(visible_width("a\u{301}"), 1);
}

#[test]
fn a_recommended_sequence_is_scanned_as_one_indivisible_unit() {
    for &(text, cell_width) in SEQUENCES {
        assert_eq!(
            display_unit_at(text, 0),
            DisplayUnit::new(text.len(), cell_width),
            "scanning {text:?}"
        );
    }
    assert_eq!(display_unit_at("", 0), DisplayUnit::NOTHING);
    assert_eq!(display_unit_at("abc", 3), DisplayUnit::NOTHING);
    assert_eq!(display_unit_at("\u{1f600}", 1), DisplayUnit::NOTHING);
}

#[test]
fn something_that_only_looks_like_a_sequence_is_not_joined() {
    let stray_selector = "A\u{fe0f}";
    assert_eq!(display_unit_at(stray_selector, 0), DisplayUnit::new(1, 1));
    assert_eq!(visible_width(stray_selector), 1);

    let invalid_flag = "\u{1f1e6}\u{1f1e6}";
    assert_eq!(visible_width(invalid_flag), 4);
    assert_eq!(display_unit_at(invalid_flag, 0).byte_len(), 4);

    let incomplete_keycap = "#\u{20e3}";
    assert_eq!(display_unit_at(incomplete_keycap, 0).byte_len(), 1);
    assert_eq!(visible_width(incomplete_keycap), 1);

    let incomplete_tag = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}";
    assert_eq!(display_unit_at(incomplete_tag, 0).byte_len(), 4);

    let invalid_zwj = "\u{1f469}\u{200d}A";
    assert_eq!(display_unit_at(invalid_zwj, 0).byte_len(), 4);
    assert_eq!(visible_width(invalid_zwj), 3);
}

#[test]
fn a_digit_with_no_keycap_after_it_costs_nothing_extra_to_scan() {
    let text = "0123456789#*";
    for index in 0..text.len() {
        assert_eq!(display_unit_at(text, index), DisplayUnit::new(1, 1));
    }
}

#[test]
fn clipping_never_lands_inside_a_sequence() {
    let sequence = "\u{1f44d}\u{1f3fd}";
    let text = format!("a{sequence}b");
    assert_eq!(prefix_by_width(&text, 2), "a");
    assert_eq!(prefix_by_width(&text, 3), format!("a{sequence}"));
    assert_eq!(suffix_by_width(&text, 1), "b");
    assert_eq!(suffix_by_width(&text, 3), format!("{sequence}b"));

    let styled = format!("\x1b[31m{sequence}\x1b[0m");
    assert_eq!(prefix_by_width_ignoring_ansi(&styled, 2), styled);
    assert_eq!(suffix_by_width_ignoring_ansi(&styled, 2), styled);
    assert_eq!(status_prefix_end(&format!("{sequence} active")), sequence.len() + 1);
}

/// Whether `target` is a place the scanner would stop.
fn is_display_unit_boundary(text: &str, target: usize) -> bool {
    let mut index = 0;
    while index < target {
        let unit = display_unit_at(text, index);
        if unit.byte_len == 0 || unit.byte_len > target - index {
            return false;
        }
        index += unit.byte_len;
    }
    index == target
}

#[test]
fn scanning_covers_every_byte_and_clipping_stays_on_its_boundaries() {
    let corpus = [
        "",
        "plain text",
        "\u{2600}\u{fe0e}\u{2600}\u{fe0f}",
        "\u{1f44d}\u{1f3fd}\u{1f1fa}\u{1f1f8}",
        "#\u{fe0f}\u{20e3}\u{1f469}\u{200d}\u{1f4bb}",
        "\x1b[31mstyled\x1b[0m\ta\u{301}\u{6f22}",
        "0\u{fe0f}\u{20e3}9\u{20e3}*\u{fe0f}\u{20e3}",
    ];

    for text in corpus {
        let mut expected_width = 0;
        let mut index = 0;
        while index < text.len() {
            let unit = display_unit_at(text, index);
            assert!(unit.byte_len() > 0, "no progress at {index} in {text:?}");
            assert!(unit.byte_len() <= text.len() - index);
            assert!(unit.cell_width() <= 2);
            expected_width += unit.cell_width();
            index += unit.byte_len();
        }
        assert_eq!(index, text.len(), "scanning overran {text:?}");
        assert_eq!(visible_width(text), expected_width);

        for budget in [0, expected_width / 2, expected_width + 2, 16] {
            let prefix = prefix_by_width(text, budget);
            let suffix = suffix_by_width(text, budget);
            assert!(is_display_unit_boundary(text, prefix.len()));
            assert!(is_display_unit_boundary(text, text.len() - suffix.len()));
            assert!(visible_width(prefix) <= budget);
            assert!(visible_width(suffix) <= budget);
        }
    }
}
