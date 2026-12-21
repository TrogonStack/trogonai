use super::*;

#[test]
fn admission_restores_only_omitted_stored_result_suffixes() {
    let cases = [
        (
            "result-web_fetch-1705079ba6e278c4-553514ccf082aeb9",
            "result-web_fetch-1705079ba6e278c4-553514ccf082aeb9.txt",
        ),
        (
            "result-web_fetch-1705079ba6e278c4-553514ccf082aeb9.txt",
            "result-web_fetch-1705079ba6e278c4-553514ccf082aeb9.txt",
        ),
        (
            "trogonai-command-replay-canonical.bin",
            "trogonai-command-replay-canonical.bin",
        ),
        ("unknown-dogfood-handle", "unknown-dogfood-handle"),
    ];

    for (input, expected) in cases {
        assert_eq!(normalize_admitted_handle(input).expect("a non-empty handle"), expected,);
    }
}

#[test]
fn whitespace_around_a_handle_is_trimmed_before_suffix_restoration() {
    let normalization = classify_handle_normalization("  result-read_file-abc  \n");
    assert_eq!(normalization.apply(), "result-read_file-abc.txt");
    assert!(normalization.is_needed("  result-read_file-abc  \n"));
}

#[test]
fn an_all_whitespace_handle_is_refused_at_admission() {
    assert_eq!(normalize_admitted_handle("  \t\r\n  ").unwrap_err(), EMPTY_HANDLE,);
}

#[test]
fn image_handles_without_an_extension_receive_the_stored_text_suffix() {
    let normalization = classify_handle_normalization("image-result-abc123");
    assert_eq!(normalization.apply(), "image-result-abc123.txt");
    assert!(is_image_result_handle("image-result-abc123"));
}

#[test]
fn handles_that_already_name_an_extension_are_left_alone() {
    let normalization = classify_handle_normalization("result-read_file-abc.json");
    assert_eq!(normalization.apply(), "result-read_file-abc.json");
    assert!(!normalization.is_needed("result-read_file-abc.json"));
}
