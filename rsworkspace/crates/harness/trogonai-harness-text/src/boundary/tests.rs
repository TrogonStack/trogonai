use super::*;

const ACCENTED: &str = "ab\u{e9}z";

#[test]
fn backward_boundary_snaps_to_the_character_start() {
    assert_eq!(backward_boundary(ACCENTED, 0), 0);
    assert_eq!(backward_boundary(ACCENTED, 2), 2);
    assert_eq!(backward_boundary(ACCENTED, 3), 2);
    assert_eq!(backward_boundary(ACCENTED, 4), 4);
    assert_eq!(backward_boundary(ACCENTED, ACCENTED.len() + 3), ACCENTED.len());
}

#[test]
fn forward_boundary_snaps_past_the_character_tail() {
    assert_eq!(forward_boundary(ACCENTED, 0), 0);
    assert_eq!(forward_boundary(ACCENTED, 2), 2);
    assert_eq!(forward_boundary(ACCENTED, 3), 4);
    assert_eq!(forward_boundary(ACCENTED, 4), 4);
    assert_eq!(forward_boundary(ACCENTED, ACCENTED.len() + 3), ACCENTED.len());
}

#[test]
fn a_prefix_keeps_whole_characters() {
    assert_eq!(prefix_by_bytes(ACCENTED, 0), "");
    assert_eq!(prefix_by_bytes(ACCENTED, 3), "ab");
    assert_eq!(prefix_by_bytes(ACCENTED, 4), "ab\u{e9}");
    assert_eq!(prefix_by_bytes(ACCENTED, ACCENTED.len()), ACCENTED);
}

#[test]
fn a_cut_text_ends_on_the_last_whole_line_that_fits() {
    assert_eq!(line_safe_prefix("one\ntwo\n", 7), "one\n");
    assert_eq!(line_safe_prefix("one\ntwo\n", 4), "one\n");
    assert_eq!(line_safe_prefix("one\ntwo\n", 3), "one");
}

#[test]
fn a_text_that_fits_is_returned_whole_even_without_a_final_newline() {
    assert_eq!(line_safe_prefix("one\ntwo", 7), "one\ntwo");
    assert_eq!(line_safe_prefix("one\ntwo", 99), "one\ntwo");
    assert_eq!(line_safe_prefix("", 0), "");
}

#[test]
fn a_cut_without_a_line_to_end_on_still_keeps_whole_characters() {
    assert_eq!(line_safe_prefix(ACCENTED, 3), "ab");
    assert_eq!(line_safe_prefix("\u{e9}clair", 1), "");
    assert_eq!(line_safe_prefix("\u{e9}clair", 2), "\u{e9}");
}

#[test]
fn line_endings_collapse_to_line_feeds() {
    for (input, expected) in [
        ("", ""),
        ("alpha\nbeta", "alpha\nbeta"),
        ("alpha\r\nbeta", "alpha\nbeta"),
        ("alpha\rbeta", "alpha\nbeta"),
        ("\r\n\r\n", "\n\n"),
        ("\r\r\n\n", "\n\n\n"),
        ("\u{e9}\r\n\u{1f642}\r\u{5c3e}", "\u{e9}\n\u{1f642}\n\u{5c3e}"),
    ] {
        assert_eq!(normalize_line_endings(input), expected, "input {input:?}");
    }
}

#[test]
fn text_within_budget_is_borrowed() {
    let budget = HeadTailBudget {
        max_content_bytes: 64,
        marker: "...",
        head_rounding: HeadRounding::Down,
    };
    assert!(matches!(budget.apply("short"), Cow::Borrowed("short")));
}

#[test]
fn both_ends_survive_a_cut() {
    let budget = HeadTailBudget {
        max_content_bytes: 13,
        marker: "[cut]",
        head_rounding: HeadRounding::Up,
    };
    assert_eq!(budget.apply("abcdefghijklmnopqrstuvwxyz"), "abcd[cut]wxyz");
}

#[test]
fn rounding_decides_which_half_keeps_the_odd_byte() {
    let text = "abcdefghijklmnop";
    let down = HeadTailBudget {
        max_content_bytes: 8,
        marker: "-",
        head_rounding: HeadRounding::Down,
    };
    let up = HeadTailBudget {
        max_content_bytes: 8,
        marker: "-",
        head_rounding: HeadRounding::Up,
    };
    assert_eq!(down.apply(text), "abc-mnop");
    assert_eq!(up.apply(text), "abcd-nop");
}

#[test]
fn a_cut_never_splits_a_character() {
    let budget = HeadTailBudget {
        max_content_bytes: 12,
        marker: "..",
        head_rounding: HeadRounding::Down,
    };
    let text = "\u{1f642}".repeat(8);
    let out = budget.apply(&text);
    assert_eq!(out, "\u{1f642}..\u{1f642}");
    assert!(std::str::from_utf8(out.as_bytes()).is_ok());
}

#[test]
fn a_budget_smaller_than_its_marker_yields_a_clipped_marker() {
    let budget = HeadTailBudget {
        max_content_bytes: 2,
        marker: "[cut]",
        head_rounding: HeadRounding::Down,
    };
    assert_eq!(budget.apply("abcdefgh"), "[c");
}

#[test]
fn a_clipped_marker_is_never_split_mid_codepoint() {
    let budget = HeadTailBudget {
        max_content_bytes: 2,
        marker: "\u{2026}cut",
        head_rounding: HeadRounding::Down,
    };
    assert_eq!(
        budget.apply("abcdefgh"),
        "",
        "two bytes cannot hold the marker's first codepoint"
    );

    let budget = HeadTailBudget {
        max_content_bytes: 4,
        marker: "\u{2026}cut",
        head_rounding: HeadRounding::Down,
    };
    assert_eq!(budget.apply("abcdefgh"), "\u{2026}c");
}

#[test]
fn a_byte_prefix_drops_only_a_character_it_cut_short() {
    let text = "ab\u{e9}\u{20ac}\u{1f600}".as_bytes();
    // a b | é (2) | € (3) | 😀 (4)
    for (cut, kept) in [
        (2, 2),
        (3, 2),
        (4, 4),
        (5, 4),
        (6, 4),
        (7, 7),
        (8, 7),
        (9, 7),
        (10, 7),
        (11, 11),
    ] {
        assert_eq!(utf8_prefix_end(&text[..cut]), kept, "cut at {cut}");
    }
    assert_eq!(utf8_prefix_end(b""), 0);
    assert_eq!(
        utf8_prefix_end(b"\xff\xfe"),
        2,
        "bytes that are not UTF-8 are left alone"
    );
}

#[test]
fn a_byte_suffix_starts_after_a_character_it_cut_into() {
    let text = "\u{1f600}z".as_bytes();
    for (from, skipped) in [(0, 0), (1, 3), (2, 2), (3, 1), (4, 0)] {
        assert_eq!(utf8_suffix_start(&text[from..]), skipped, "cut at {from}");
    }
    assert_eq!(utf8_suffix_start(b""), 0);
    assert_eq!(
        utf8_suffix_start(b"\x80\x80\x80\x80"),
        3,
        "at most one character's worth is skipped"
    );
}
