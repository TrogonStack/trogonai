use super::*;

#[test]
fn a_call_naming_only_a_path_asks_for_the_full_view() {
    let request = Request::decode(r#"{"path":"src/main.rs"}"#).expect("decodes");

    assert_eq!(request.path, "src/main.rs");
    assert!(request.full_view);
    assert_eq!(request.window, LineWindow::first_page());
}

#[test]
fn a_call_naming_lines_asks_for_that_window() {
    let request = Request::decode(r#"{"path":"a.txt","start_line":3,"line_count":2}"#).expect("decodes");

    assert!(!request.full_view);
    assert_eq!(request.window, LineWindow::new(Some(3), Some(2)).expect("window"));
}

#[test]
fn a_start_line_of_zero_is_answered_with_the_native_sentence() {
    let refusal = Request::decode(r#"{"path":"a.txt","start_line":0}"#).expect_err("refused");

    assert_eq!(
        refusal,
        Refused::Answered(r#"read_file field "start_line" must be a positive integer"#.to_owned())
    );
}

#[test]
fn whitespace_around_a_path_is_not_part_of_it() {
    let request = Request::decode(r#"{"path":" \tnote.txt\r\n"}"#).expect("decodes");

    assert_eq!(request.path, "note.txt");
}

#[test]
fn a_path_of_only_whitespace_is_an_invalid_path() {
    let Err(Refused::Answered(refusal)) = Request::decode(r#"{"path":"  "}"#) else {
        panic!("a blank path is answered, not rejected as malformed");
    };

    assert!(refusal.contains(r#""error":"InvalidPath""#), "{refusal}");
}

#[test]
fn arguments_that_are_not_the_schemas_document_are_malformed() {
    for input in ["{", r#"{"start_line":1}"#, r#"{"path":7}"#] {
        assert!(matches!(Request::decode(input), Err(Refused::Malformed(_))), "{input}");
    }
}

#[test]
fn current_directory_segments_are_not_shown() {
    let request = Request::decode(r#"{"path":"./src//./main.rs"}"#).expect("decodes");

    assert_eq!(request.display_path(), "src/main.rs");
}

#[test]
fn an_absolute_path_is_shown_as_it_was_sent() {
    let request = Request::decode(r#"{"path":"/w/src/main.rs"}"#).expect("decodes");

    assert_eq!(request.display_path(), "/w/src/main.rs");
}

#[test]
fn a_roomy_invocation_keeps_the_native_bounds() {
    let budget = Budget::within(8 * 1024 * 1024, "a.txt");

    assert_eq!(budget.limits, ReadLimits::DEFAULT);
    assert_eq!(budget.image_bytes, MAX_ATTACH_IMAGE_BYTES);
}

#[test]
fn a_tight_invocation_lowers_the_text_and_image_bounds_below_it() {
    let budget = Budget::within(64 * 1024, "a.txt");

    assert!(budget.limits.max_output_bytes < 64 * 1024);
    assert_eq!(budget.image_bytes, budget.limits.max_output_bytes);
    assert_eq!(budget.limits.max_lines, ReadLimits::DEFAULT.max_lines);
}

#[test]
fn a_missing_file_names_the_path_and_the_field_that_carried_it() {
    let body = failure("FileNotFound", "missing.txt");

    assert!(body.contains(r#""error":"FileNotFound""#), "{body}");
    assert!(body.contains(r#""path":"missing.txt""#), "{body}");
    assert!(body.contains(r#""field":"path""#), "{body}");
}

#[test]
fn a_directory_is_answered_as_not_a_regular_file() {
    let body = not_a_regular_file("src");

    assert!(body.contains(r#""error":"NotRegularFile""#), "{body}");
    assert!(body.contains("read_file requires a regular file"), "{body}");
}

#[test]
fn the_schema_is_an_object_with_the_native_fields_and_no_closed_set() {
    let schema: serde_json::Value = serde_json::from_str(constants::READ_SCHEMA).expect("schema is JSON");

    assert_eq!(
        schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .collect::<Vec<_>>(),
        ["path", "start_line", "line_count"]
    );
    assert_eq!(schema["required"], serde_json::json!(["path"]));
    assert!(schema.get("additionalProperties").is_none());
}
