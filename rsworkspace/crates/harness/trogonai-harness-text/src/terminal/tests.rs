use super::*;

const NO_CEILING: usize = usize::MAX;

fn encoded(raw: &[u8]) -> String {
    TerminalSafe::encode(raw, NO_CEILING).into_string()
}

#[test]
fn controls_line_breaks_and_invalid_bytes_are_all_spelled_out() {
    let raw = b"A\x1b[31m\n\r\x07\x7fB\xff";
    let safe = TerminalSafe::encode(raw, 128);
    assert_eq!(safe.as_str(), "A\\x1b[31m\\x0a\\x0d\\x07\\x7fB\\xff");
    assert!(!safe.was_truncated());
    assert!(!safe.as_str().contains('\x1b'));
    assert!(!safe.as_str().contains('\n'));
}

#[test]
fn prose_display_collapses_ascii_whitespace_and_escapes_other_controls() {
    let display = ProseDisplay::encode(" \talpha\n\r\nbeta\x07 end ", 128);

    assert_eq!(display.as_str(), "alpha beta\\x07 end");
    assert!(!display.was_truncated());
}

#[test]
fn prose_display_stays_within_its_encoded_byte_ceiling() {
    let display = ProseDisplay::encode("alpha beta gamma", 8);

    assert!(display.as_str().len() <= 8);
    assert!(display.was_truncated());
}

#[test]
fn prose_display_applies_the_byte_budget_after_flattening() {
    let display = ProseDisplay::encode("one  two\nthree", 8);

    assert_eq!(display.as_str(), "one t...");
    assert!(display.was_truncated());
}

#[test]
fn prose_display_reads_multiline_json_on_one_line() {
    let display = ProseDisplay::encode("  {\n  \"success\": false,\r\n\t\"info\": \"nope\"}\n", 256);

    assert_eq!(display.as_str(), "{ \"success\": false, \"info\": \"nope\"}");
    assert!(!display.was_truncated());
}

#[test]
fn prose_display_still_escapes_dangerous_controls_and_collapses_blank_input() {
    let display = ProseDisplay::encode("a\x1b[31m\nb\x07", 256);
    assert_eq!(display.as_str(), "a\\x1b[31m b\\x07");
    assert!(!display.as_str().contains('\x1b'));

    assert_eq!(ProseDisplay::encode(" \n\t\r\n ", 256).as_str(), "");
}

#[test]
fn asking_whether_text_is_safe_agrees_with_encoding_it() {
    for raw in [
        &b"src/main.zig"[..],
        "\u{c4}rger-file.txt".as_bytes(),
        "emoji-\u{1f600}.txt".as_bytes(),
        b"escape-\x1b[2J.txt",
        b"line\nbreak",
        "c1-\u{80}".as_bytes(),
        b"invalid-\xff",
    ] {
        assert_eq!(
            is_terminal_safe(raw),
            encoded(raw).as_bytes() == raw,
            "disagreement on {raw:?}"
        );
    }
}

#[test]
fn every_byte_value_becomes_printable_utf8() {
    let raw: Vec<u8> = (0..=255).collect();
    let safe = TerminalSafe::encode(&raw, 2048);
    assert!(!safe.was_truncated());
    assert!(
        safe.as_str().bytes().all(|byte| byte >= 0x20 && byte != 0x7f),
        "an escaped stream still held a control byte"
    );
}

#[test]
fn a_c1_control_is_escaped_as_the_character_it_decodes_to() {
    assert_eq!(encoded("\u{80}".as_bytes()), "\\u{0080}");
    assert_eq!(encoded("\u{202e}".as_bytes()), "\\u{202e}");
    assert_eq!(encoded("\u{feff}".as_bytes()), "\\u{feff}");
}

#[test]
fn a_ceiling_reserves_room_for_the_marker_it_will_need() {
    let safe = TerminalSafe::encode(b"abcdef", 5);
    assert_eq!(safe.as_str(), "ab...");
    assert!(safe.was_truncated());
}

#[test]
fn a_cut_never_lands_inside_an_escape() {
    // The escape for 0xff is four bytes, so a ceiling of six can hold the
    // marker and one whole escape but not two.
    let safe = TerminalSafe::encode(b"\xff\xff", 6);
    assert_eq!(safe.as_str(), "...");
    assert!(safe.was_truncated());

    let safe = TerminalSafe::encode(b"\xff\xff", 7);
    assert_eq!(safe.as_str(), "\\xff...");
}

#[test]
fn text_that_fits_is_not_marked_truncated() {
    let safe = TerminalSafe::encode(b"abc", 3);
    assert_eq!(safe.as_str(), "abc");
    assert!(!safe.was_truncated());
}

#[test]
fn chunked_encoding_matches_whole_slice_encoding_at_every_split() {
    let raw = b"head\xf0\x9f\x98\x80\x1b[31m\n\xc2\x80\xfftail";
    let expected = encoded(raw);

    for split in 0..=raw.len() {
        let mut out = String::new();
        let mut encoder = TerminalSafeEncoder::default();
        encoder.push(&raw[..split], &mut out);
        encoder.push(&raw[split..], &mut out);
        encoder.finish(&mut out);
        assert_eq!(out, expected, "split at {split}");
        assert!(!out.contains('\x1b'), "split at {split} leaked an escape");
    }
}

#[test]
fn a_character_arriving_one_byte_at_a_time_is_still_one_character() {
    let raw = "\u{1f600}".as_bytes();
    let mut out = String::new();
    let mut encoder = TerminalSafeEncoder::default();
    for byte in raw {
        encoder.push(std::slice::from_ref(byte), &mut out);
    }
    encoder.finish(&mut out);
    assert_eq!(out, "\u{1f600}");
}

#[test]
fn a_stream_ending_mid_character_escapes_the_bytes_it_has() {
    let mut out = String::new();
    let mut encoder = TerminalSafeEncoder::default();
    encoder.push(b"a\xe2\x82", &mut out);
    assert_eq!(out, "a", "an undecided character is held back");
    encoder.finish(&mut out);
    assert_eq!(out, "a\\xe2\\x82");
}

#[test]
fn split_sequences_validate_and_bad_ones_do_not() {
    let mut valid = Utf8Validator::default();
    valid.push(&[b'a', 0xe2]).expect("a lead byte is not yet wrong");
    valid.push(&[0x82]).expect("still incomplete");
    valid.push(&[0xac, b'\n']).expect("completed");
    valid.finish().expect("nothing left over");

    let mut invalid = Utf8Validator::default();
    assert_eq!(invalid.push(&[0x80]), Err(InvalidUtf8Error));

    let mut incomplete = Utf8Validator::default();
    incomplete.push(&[0xe2, 0x82]).expect("incomplete so far");
    assert_eq!(
        incomplete.finish(),
        Err(InvalidUtf8Error),
        "a stream that stops mid-character is not text"
    );
}

#[test]
fn an_overlong_encoding_is_rejected_rather_than_decoded() {
    let mut validator = Utf8Validator::default();
    assert_eq!(validator.push(&[0xc0, 0xaf]), Err(InvalidUtf8Error));
    assert_eq!(encoded(&[0xc0, 0xaf]), "\\xc0\\xaf");
}

#[test]
fn a_long_path_keeps_its_final_component_whole() {
    let raw = format!("/{}/note.txt", "a".repeat(5 * 1024));
    let tail = PathTail::encode(raw.as_bytes(), 64).expect("the basename fits");
    assert!(tail.was_truncated());
    assert!(tail.as_str().starts_with('\u{2026}'));
    assert_eq!(tail.basename(), "note.txt");
    assert!(tail.as_str().len() <= 64);
}

#[test]
fn the_retained_capacity_is_filled_to_a_token_boundary() {
    let budget = "\u{2026}".len() + "def/note.txt".len();
    let tail = PathTail::encode(b"/abcdef/note.txt", budget).expect("fits");
    assert_eq!(tail.as_str(), "\u{2026}def/note.txt");
    assert_eq!(tail.as_str().len(), budget);
    assert_eq!(tail.basename(), "note.txt");
}

#[test]
fn a_basename_that_cannot_fit_is_refused_rather_than_clipped() {
    assert_eq!(
        PathTail::encode(b"/dir/very-long-name.txt", 8),
        Err(PathTailError::BasenameTooLong { max_encoded_bytes: 8 })
    );
}

#[test]
fn a_path_exactly_at_the_ceiling_is_kept_and_one_byte_over_is_refused() {
    let exact = vec![b'x'; 4 * 1024];
    let tail = PathTail::encode(&exact, 4 * 1024).expect("exactly fits");
    assert_eq!(tail.as_str().len(), 4 * 1024);
    assert_eq!(tail.basename_start(), 0);
    assert!(!tail.was_truncated());

    let over = vec![b'y'; 4 * 1024 + 1];
    assert!(PathTail::encode(&over, 4 * 1024).is_err());
}

#[test]
fn hostile_bytes_in_a_basename_survive_as_whole_escape_tokens() {
    let tail = PathTail::encode(b"/prefix/\x1b\xf0\x28\x8c\x28.txt", 24).expect("fits");
    assert!(!tail.as_str().contains('\x1b'));
    assert_eq!(tail.basename(), "\\x1b\\xf0(\\x8c(.txt");
}

fn escaped(text: &str) -> Escaped<'_> {
    Escaped::new(text).expect("the test inputs are already escaped")
}

#[test]
fn a_trailing_run_of_escaped_text_keeps_whole_escapes() {
    assert_eq!(
        escaped("prefix/\\x1b/name.txt").suffix_by_width("/name.txt".len()),
        "/name.txt"
    );
    assert_eq!(
        escaped("prefix/\\u{0080}/name").suffix_by_width("\\u{0080}/name".len()),
        "\\u{0080}/name"
    );
    assert_eq!(escaped("prefix/\u{1f600}/x").suffix_by_width(4), "\u{1f600}/x");
}

#[test]
fn a_leading_run_of_escaped_text_keeps_whole_escapes() {
    assert_eq!(escaped("prefix/\\x1b/name.txt").prefix_by_width(11), "prefix/\\x1b");
    assert_eq!(escaped("\\u{0080}/name").prefix_by_width(8), "\\u{0080}");
    assert_eq!(escaped("\u{1f600}/xyz").prefix_by_width(4), "\u{1f600}/x");
}

#[test]
fn a_cut_never_lands_between_a_backslash_and_its_digits() {
    let encoded = TerminalSafe::encode(b"a\x1b\x07\xffb", 64);
    let text = escaped(encoded.as_str());
    for budget in 0..=crate::width::visible_width(encoded.as_str()) {
        let prefix = text.prefix_by_width(budget);
        let suffix = text.suffix_by_width(budget);
        assert!(
            is_terminal_safe(prefix.as_bytes()) && is_terminal_safe(suffix.as_bytes()),
            "budget {budget} split an escape: {prefix:?} / {suffix:?}"
        );
        assert!(!prefix.ends_with('\\'), "budget {budget} kept a bare backslash");
        assert!(encoded.as_str().ends_with(suffix));
        assert!(crate::width::visible_width(prefix) <= budget);
        assert!(crate::width::visible_width(suffix) <= budget);
    }
}

#[test]
fn text_that_still_needs_escaping_is_refused_as_escaped() {
    assert!(Escaped::new("plain/name.txt").is_some());
    assert!(Escaped::new("bell\u{7}here").is_none());
}

#[test]
fn a_width_can_be_had_without_building_the_escaped_form() {
    for raw in [
        &b"plain"[..],
        b"a\x1b[31m",
        b"\x07\x7f",
        b"\xff\xf0(",
        b"\xe6\xbc\xa2ab",
        "\u{1f600}x".as_bytes(),
        b"\xc2\x80",
    ] {
        let encoded = TerminalSafe::encode(raw, 4096);
        assert_eq!(
            visible_width_when_escaped(raw),
            crate::width::visible_width(encoded.as_str()),
            "measuring {raw:?}"
        );
    }
}

#[test]
fn a_path_ending_in_a_separator_still_points_at_its_final_component() {
    let tail = PathTail::encode(b"/alpha/beta/", 64).expect("fits");
    assert_eq!(tail.as_str(), "/alpha/beta/");
    assert_eq!(
        tail.basename(),
        "beta/",
        "a trailing separator must not produce a basename suffix index"
    );
}

#[test]
fn a_path_that_is_only_separators_has_no_tail_to_keep() {
    assert_eq!(PathTail::encode(b"/", 64), Err(PathTailError::NoBasename));
    assert_eq!(PathTail::encode(b"///", 64), Err(PathTailError::NoBasename));
    assert_eq!(PathTail::encode(b"", 64), Err(PathTailError::NoBasename));
}
