use super::*;

#[test]
fn output_within_the_budget_is_left_alone() {
    assert_eq!(OutputShape::head(3).apply("αβγ"), "αβγ");
    assert_eq!(OutputShape::tail(2, 4).apply("a\nb\n"), "a\nb\n");
    assert_eq!(OutputShape::head(0).apply(""), "");
}

#[test]
fn character_shapes_are_unchanged_at_the_limit_and_cut_one_past_it() {
    for shape in [OutputShape::head(4), OutputShape::head_and_tail(4)] {
        assert_eq!(shape.apply("αβγδ"), "αβγδ", "{shape:?} at the limit");
    }

    assert_eq!(
        OutputShape::head(4).apply("αβγδε"),
        "αβγδ\n[1 character omitted; continue at line 1]"
    );
    assert_eq!(
        OutputShape::head_and_tail(4).apply("αβγδε"),
        "αβ\n[1 character omitted]\nδε"
    );
}

#[test]
fn empty_output_is_left_alone_by_every_shape() {
    for shape in [
        OutputShape::head(0),
        OutputShape::head_and_tail(0),
        OutputShape::tail(0, 0),
    ] {
        assert_eq!(shape.apply(""), "", "{shape:?}");
    }
}

#[test]
fn output_shapes_keep_their_marker_contract() {
    assert_eq!(
        OutputShape::head(2).apply("abcdef"),
        "ab\n[4 characters omitted; continue at line 1]"
    );
    assert_eq!(
        OutputShape::head_and_tail(10).apply("0123456789A"),
        "01234\n[1 character omitted]\n6789A"
    );
    assert_eq!(
        OutputShape::head_and_tail(4).apply("éé🦀🦀🦀éé"),
        "éé\n[3 characters omitted]\néé"
    );
    assert_eq!(
        OutputShape::Tail {
            max_lines: 0,
            max_bytes: 100,
        }
        .apply("a\nb\n"),
        "[2 lines and 4 bytes omitted]\n"
    );
    assert_eq!(
        OutputShape::Tail {
            max_lines: 0,
            max_bytes: 100,
        }
        .apply("one\ntwo"),
        "[1 line and 7 bytes omitted]\n",
        "an unterminated final line is not a line the style counts"
    );
    assert_eq!(
        OutputShape::Tail {
            max_lines: 5,
            max_bytes: 5,
        }
        .apply("first\nab🦀cd"),
        "[1 line and 12 bytes omitted]\ncd"
    );
    assert_eq!(OutputShape::tail(1, 1).apply("ab"), "[0 lines and 1 byte omitted]\nb");
}

#[test]
fn character_budgets_count_characters_not_bytes() {
    assert_eq!(
        OutputShape::head(3).apply("日本語の文章"),
        "日本語\n[3 characters omitted; continue at line 1]"
    );
    assert_eq!(
        OutputShape::head_and_tail(5).apply("αβγδεζηθ"),
        "αβ\n[3 characters omitted]\nζηθ"
    );
}

#[test]
fn head_and_tail_split_the_budget_between_the_ends() {
    let head = "é".repeat(5);
    let tail = "🙂".repeat(5);

    let cut = OutputShape::head_and_tail(10).apply(&format!("{head}x{tail}"));

    assert_eq!(cut, format!("{head}\n[1 character omitted]\n{tail}"));
}

#[test]
fn a_tail_stops_at_whichever_limit_comes_first() {
    assert_eq!(
        OutputShape::tail(2, 100).apply("a\nb\nc\nd\n"),
        "[2 lines and 4 bytes omitted]\nc\nd\n",
        "the line limit binds"
    );
    assert_eq!(
        OutputShape::tail(10, 5).apply("aaa\nbb\ncc\n"),
        "[2 lines and 7 bytes omitted]\ncc\n",
        "the byte limit binds"
    );
}

#[test]
fn a_tail_keeps_the_last_lines_within_both_limits() {
    let kept = "x\n".repeat(2);
    assert_eq!(
        OutputShape::tail(2, 100).apply(&format!("y\n{kept}")),
        format!("[1 line and 2 bytes omitted]\n{kept}")
    );

    let line = format!("{}\n", "x".repeat(99));
    let kept = line.repeat(2);
    assert_eq!(
        OutputShape::tail(10, 200).apply(&format!("{line}{kept}")),
        format!("[1 line and 100 bytes omitted]\n{kept}")
    );
}

#[test]
fn a_tail_with_no_whole_line_room_keeps_the_end_of_the_last_line() {
    let cut = OutputShape::tail(5, 5).apply("ααααα");

    assert_eq!(
        cut, "[0 lines and 6 bytes omitted]\nαα",
        "the cut moves forward to a character boundary"
    );
}

#[test]
fn only_a_whole_file_view_is_narrowed() {
    assert_eq!(narrowed_coverage(ReadCoverage::FileShown), ReadCoverage::FileHashed);
    assert_eq!(narrowed_coverage(ReadCoverage::FileHashed), ReadCoverage::FileHashed);
    assert_eq!(narrowed_coverage(ReadCoverage::Partial), ReadCoverage::Partial);
}
