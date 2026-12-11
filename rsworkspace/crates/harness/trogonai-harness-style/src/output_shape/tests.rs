use super::*;

#[test]
fn the_named_shapes_carry_their_defaults() {
    assert_eq!(OutputShape::freehand(), OutputShape::Middle { max_chars: 40_000 });
    assert_eq!(
        OutputShape::pi(),
        OutputShape::Tail {
            max_lines: 2_000,
            max_bytes: 51_200,
        }
    );
}

#[test]
fn output_under_the_middle_limit_is_unchanged() {
    let shape = OutputShape::Middle { max_chars: 10 };

    assert_eq!(shape.apply("short"), "short");
    assert_eq!(shape.apply(""), "");
}

#[test]
fn output_of_exactly_max_chars_is_unchanged() {
    let shape = OutputShape::Middle { max_chars: 10 };

    assert_eq!(shape.apply("0123456789"), "0123456789");
}

#[test]
fn one_character_past_max_chars_keeps_head_and_tail_and_names_the_cut() {
    let shape = OutputShape::Middle { max_chars: 10 };

    assert_eq!(shape.apply("0123456789A"), "01234\n[1 character omitted]\n6789A");
}

#[test]
fn an_odd_limit_gives_the_extra_character_to_the_tail() {
    let shape = OutputShape::Middle { max_chars: 5 };

    assert_eq!(shape.apply("abcdefghij"), "ab\n[5 characters omitted]\nhij");
}

#[test]
fn the_middle_cut_counts_characters_and_never_splits_one() {
    let shape = OutputShape::Middle { max_chars: 4 };

    let shaped = shape.apply("éé🦀🦀🦀éé");

    assert_eq!(shaped, "éé\n[3 characters omitted]\néé");
}

#[test]
fn the_middle_cut_lands_beside_a_multibyte_character() {
    let shape = OutputShape::Middle { max_chars: 2 };

    assert_eq!(shape.apply("🦀ab🦀"), "🦀\n[2 characters omitted]\n🦀");
}

#[test]
fn output_under_the_tail_limits_is_unchanged() {
    let shape = OutputShape::Tail {
        max_lines: 3,
        max_bytes: 100,
    };

    assert_eq!(shape.apply("a\nb\nc\n"), "a\nb\nc\n");
    assert_eq!(shape.apply("a\nb\nc"), "a\nb\nc");
    assert_eq!(shape.apply(""), "");
}

#[test]
fn the_tail_keeps_the_last_lines_when_lines_run_out_first() {
    let shape = OutputShape::Tail {
        max_lines: 2,
        max_bytes: 100,
    };

    assert_eq!(
        shape.apply("one\ntwo\nthree\nfour\n"),
        "[2 lines and 8 bytes omitted]\nthree\nfour\n"
    );
}

#[test]
fn the_tail_keeps_the_last_lines_when_bytes_run_out_first() {
    let shape = OutputShape::Tail {
        max_lines: 100,
        max_bytes: 10,
    };

    assert_eq!(
        shape.apply("one\ntwo\nthree\nfour\n"),
        "[3 lines and 14 bytes omitted]\nfour\n"
    );
}

#[test]
fn a_line_that_fits_the_byte_limit_exactly_is_kept_whole() {
    let shape = OutputShape::Tail {
        max_lines: 100,
        max_bytes: 11,
    };

    assert_eq!(
        shape.apply("one\ntwo\nthree\nfour\n"),
        "[2 lines and 8 bytes omitted]\nthree\nfour\n"
    );
}

#[test]
fn an_unterminated_final_line_counts_as_a_line() {
    let shape = OutputShape::Tail {
        max_lines: 1,
        max_bytes: 100,
    };

    assert_eq!(shape.apply("one\ntwo"), "[1 line and 4 bytes omitted]\ntwo");
}

#[test]
fn a_final_line_longer_than_max_bytes_keeps_its_end_on_a_character_boundary() {
    let fits_the_crab = OutputShape::Tail {
        max_lines: 5,
        max_bytes: 6,
    };
    let cuts_into_the_crab = OutputShape::Tail {
        max_lines: 5,
        max_bytes: 5,
    };

    assert_eq!(
        fits_the_crab.apply("first\nab🦀cd"),
        "[1 line and 8 bytes omitted]\n🦀cd"
    );
    assert_eq!(
        cuts_into_the_crab.apply("first\nab🦀cd"),
        "[1 line and 12 bytes omitted]\ncd"
    );
}

#[test]
fn a_final_line_cut_between_ascii_bytes_keeps_exactly_max_bytes() {
    let shape = OutputShape::Tail {
        max_lines: 5,
        max_bytes: 3,
    };

    assert_eq!(shape.apply("abcdef"), "[0 lines and 3 bytes omitted]\ndef");
}

#[test]
fn a_tail_allowing_no_lines_keeps_nothing() {
    let shape = OutputShape::Tail {
        max_lines: 0,
        max_bytes: 100,
    };

    assert_eq!(shape.apply("a\nb\n"), "[2 lines and 4 bytes omitted]\n");
}
