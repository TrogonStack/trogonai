use super::*;
use crate::is_terminal_safe;

#[test]
fn a_path_that_is_not_terminal_safe_cannot_be_offered() {
    for path in ["bad\nname", "bad\x1bname", "two\nlines", "a\rreturn"] {
        assert_eq!(PickerPath::new(path), None, "{path}");
    }
}

#[test]
fn a_quote_inside_a_path_is_offered_and_will_be_quoted() {
    let path = PickerPath::new("embedded-\"-quote").expect("terminal-safe");
    assert!(path.needs_quotes());
    assert_eq!(path.as_str(), "embedded-\"-quote");
}

#[test]
fn a_path_with_a_space_is_offered_and_will_be_quoted() {
    assert!(PickerPath::new("src/my file.rs").is_some_and(PickerPath::needs_quotes));
    assert!(PickerPath::new("src/my \"file\".rs").is_some_and(PickerPath::needs_quotes));
}

#[test]
fn a_path_starting_with_a_quote_may_be_offered_when_terminal_safe() {
    assert!(PickerPath::new("\"leading").is_some());
}

#[test]
fn an_ordinary_path_is_offered_unquoted() {
    let path = PickerPath::new("src/core/main.rs").expect("nothing here needs quoting");
    assert!(!path.needs_quotes());
    assert_eq!(path.to_string(), "src/core/main.rs");
    assert!(!path_needs_quotes("src/core/main.rs"));
}

#[test]
fn quoting_follows_trailing_dots_punctuation_and_special_characters() {
    assert!(path_needs_quotes("./photo.png,"));
    assert!(path_needs_quotes("./$review.txt"));
    assert!(path_needs_quotes("tail.png "));
    assert!(path_needs_quotes("src/."));
    assert!(!path_needs_quotes("café/文.txt"));
    assert!(path_needs_quotes("./a\\b.png"));
}

#[test]
fn a_token_ends_at_whitespace_outside_quotes_and_respects_escapes() {
    assert_eq!(token_end("one two", 0), 3);
    assert_eq!(token_end("one'two' three", 0), 8);
    assert_eq!(token_end(r"one\two three", 0), 7);
}

#[test]
fn at_path_codec_round_trips_punctuation_quotes_backslashes_and_unicode() {
    for path in [
        "src/main.zig",
        "./photo.png,",
        "./$review.txt",
        "./a\\b.png",
        "./a\"b.png",
        "\"leading",
        " leading.png",
        "tail.png ",
        "café/文.txt",
    ] {
        let encoded = encode(path, AtPathEncodeOptions::default()).expect("representable");
        let token = parse_at(&encoded, 0).expect("one token");
        assert_eq!(token.status, AtPathStatus::Complete, "{path}");
        let decoded = if token.quoted {
            decode(&encoded[token.path_start..token.path_end]).expect("decode")
        } else {
            encoded[token.path_start..token.path_end].to_owned()
        };
        assert_eq!(decoded, path);
    }
    assert!(!is_representable("bad\nname"));
    assert!(!is_representable("bad\x1bname"));
    assert!(!is_terminal_safe(&[0xff]));
}

#[test]
fn at_path_codec_separates_raw_query_range_from_decoded_prefix() {
    let input = r#"read @"./a\"b.png" suffix"#;
    let cursor = r#"read @"./a\"b"#.len();
    let query = query_at(input, cursor).expect("inside token");
    let mut decoded = [0_u8; 64];
    assert_eq!(query.decoded_query(&mut decoded).expect("decode"), r#"./a"b"#);
    assert_eq!(query.replace_end, r#"read @"./a\"b.png""#.len());
    assert_eq!(query_at(input, query.replace_end), None);
    assert_eq!(
        parse_at(r#"@"photo.png"other.png"#, 0).expect("token").status,
        AtPathStatus::Invalid
    );
    assert_eq!(
        parse_at(r#"@"photo.png"#, 0).expect("token").status,
        AtPathStatus::Incomplete
    );
    assert!(!parse_at(r#"@"a\.png""#, 0).expect("token").canonical_escapes);
}

#[test]
fn at_path_codec_follows_later_mentions_after_prose_quotes() {
    let input = "Compare \"@src/main.zig\" and @other";
    let query = query_at(input, input.len()).expect("last token");
    assert_eq!(query.query, "other");
}

#[test]
fn at_path_codec_bounds_decoding() {
    let mut small = [0_u8; 1];
    assert_eq!(decode_into("ab", &mut small), Err(AtPathDecodeError::NoSpaceLeft));
    assert_eq!(decode_into("\\", &mut small), Err(AtPathDecodeError::InvalidPath));
    assert_eq!(query_at(r#"@"a\"b"tail"#, 5), None);
    assert!(contains_position(r#"@"a\"#, 4));
}

#[test]
fn at_path_codec_keeps_directory_quotes_open_and_workspace_tilde_literal() {
    let directory = encode(
        "./dir name",
        AtPathEncodeOptions {
            directory: true,
            ..AtPathEncodeOptions::default()
        },
    )
    .expect("directory");
    assert_eq!(directory, r#"@"./dir name/"#);
    let path = encode(
        "~notes",
        AtPathEncodeOptions {
            workspace_relative: true,
            ..AtPathEncodeOptions::default()
        },
    )
    .expect("tilde");
    assert_eq!(path, "@./~notes");
}
