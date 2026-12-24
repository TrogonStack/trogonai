use super::*;

#[test]
fn opening_bytes_name_the_format_a_file_really_is() {
    assert_eq!(
        detect_media_type_from_bytes(b"\x89PNG\r\n\x1a\ntrogonai-image-marker"),
        Some("image/png")
    );
    assert_eq!(
        detect_media_type_from_bytes(b"\xff\xd8\xfftrogonai-jpeg-marker"),
        Some("image/jpeg")
    );
    assert_eq!(detect_media_type_from_bytes(b"GIF89arest"), Some("image/gif"));
    assert_eq!(detect_media_type_from_bytes(b"RIFFQ7m2WEBPrest"), Some("image/webp"));
    assert_eq!(detect_media_type_from_bytes(b"nothing"), None);
}

#[test]
fn a_header_shorter_than_the_magic_it_would_match_is_not_that_format() {
    assert_eq!(detect_media_type_from_bytes(b"\x89PNG"), None);
    assert_eq!(detect_media_type_from_bytes(b"RIFFQ7m2"), None);
}

#[test]
fn a_path_a_file_manager_escaped_reads_back_as_the_path_it_meant() {
    assert_eq!(
        normalize_path_input("/home/me/CleanShot\\ 2026-04-08\\ at\\ 12.16.27.png"),
        "/home/me/CleanShot 2026-04-08 at 12.16.27.png"
    );
}

#[test]
fn quotes_around_a_whole_path_are_the_shells_and_not_the_paths() {
    assert_eq!(normalize_path_input("  \"/tmp/an image.png\" "), "/tmp/an image.png");
    assert_eq!(normalize_path_input("'/tmp/an image.png'"), "/tmp/an image.png");
    assert_eq!(normalize_path_input("\"/tmp/half.png"), "\"/tmp/half.png");
}

#[test]
fn a_trailing_backslash_stands_for_itself() {
    assert_eq!(normalize_path_input("/tmp/photo.png\\"), "/tmp/photo.png\\");
}

#[test]
fn a_token_that_looks_like_an_image_is_found_without_opening_anything() {
    assert!(has_image_path_token("hello /tmp/CleanShot\\ 2026.png"));
    assert!(has_image_path_token("/tmp/photo.JPG"));
    assert!(has_image_path_token("/tmp/photo.JPG,"));
    assert!(has_image_path_token("\"/tmp/quoted image.webp\""));
    assert!(has_image_path_token("\"/tmp/quoted image.webp\"!"));
    assert!(has_image_path_token("'/tmp/quoted image.gif'"));
    assert!(!has_image_path_token("hello /tmp/not-image.txt"));
}

#[test]
fn punctuation_goes_back_to_the_sentence_only_when_the_path_did_not_quote_it() {
    let comma = split_image_path_token("/tmp/photo.png,").expect("names an image");
    assert_eq!(comma.path, "/tmp/photo.png");
    assert_eq!(comma.suffix, ",");

    let mention = split_image_path_token("@~/Desktop/test.png").expect("names an image");
    assert_eq!(mention.path, "~/Desktop/test.png");
    assert_eq!(mention.suffix, "");

    let quoted_mention = split_image_path_token("@\"/tmp/quoted image.webp\"?!").expect("names an image");
    assert_eq!(quoted_mention.path, "\"/tmp/quoted image.webp\"");
    assert_eq!(quoted_mention.suffix, "?!");

    let quoted = split_image_path_token("\"/tmp/quoted image.webp\"?!").expect("names an image");
    assert_eq!(quoted.path, "\"/tmp/quoted image.webp\"");
    assert_eq!(quoted.suffix, "?!");

    assert_eq!(split_image_path_token("@@/tmp/photo.png"), None);
    assert_eq!(split_image_path_token("\"/tmp/photo.png,\""), None);
    assert_eq!(split_image_path_token("/tmp/photo.png\\,"), None);
    assert_eq!(split_image_path_token("/tmp/photo.txt,"), None);
}

#[test]
fn a_token_that_is_nothing_but_an_at_sign_names_no_path() {
    assert_eq!(split_image_path_token("@"), None);
    assert_eq!(split_image_path_token(""), None);
    assert_eq!(split_image_path_token("   "), None);
}

#[test]
fn text_that_is_not_ascii_is_scanned_without_splitting_a_character() {
    assert!(has_image_path_token("héllo /tmp/café.png"));
    assert!(!has_image_path_token("héllo /tmp/café.txt"));
    assert_eq!(
        split_image_path_token("/tmp/café.png.").expect("names an image").path,
        "/tmp/café.png"
    );
}

#[test]
fn a_quoted_space_holds_a_token_together_and_whitespace_ends_it() {
    assert_eq!(next_shell_token_end("\"a b.png\" rest", 0), 9);
    assert_eq!(next_shell_token_end("a\\ b.png rest", 0), 8);
    assert_eq!(next_shell_token_end("plain", 0), 5);
    assert!(is_whitespace(b'\t'));
    assert!(!is_whitespace(b'x'));
}

#[test]
fn a_token_that_looks_like_an_image_answers_the_cheap_question_too() {
    assert!(looks_like_image_path_token("/tmp/photo.png"));
    assert!(!looks_like_image_path_token("/tmp/photo.txt"));
}
