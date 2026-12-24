use std::path::Path;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![Path::new("/w").to_path_buf()],
        home: None,
        tool_result_store: None,
    }
}

fn tool() -> EditTool {
    EditTool::presented(EditPresentation::Pi)
}

fn edit(files: &MemoryFileSystem, arguments: Value) -> Result<ToolOutcome, ToolError> {
    block_on(tool().call(arguments, &context(files.clone())))
}

fn contents(files: &MemoryFileSystem, path: &str) -> String {
    block_on(files.read_to_string(Path::new(path))).expect("file reads")
}

fn bytes(files: &MemoryFileSystem, path: &str) -> Vec<u8> {
    block_on(files.read(Path::new(path))).expect("file reads")
}

#[test]
fn pi_advertises_a_path_and_a_list_of_replacements() {
    let tool = tool();
    let schema = &tool.spec().input_schema;

    assert_eq!(tool.spec().name.as_str(), "edit");
    assert!(tool.requires_approval());
    assert_eq!(tool.spec().permission_target, PermissionTarget::ToolName);
    assert_eq!(schema["required"], json!(["path", "edits"]));
    assert!(schema["properties"].get("old_text").is_none());
    assert!(schema["properties"].get("new_text").is_none());
    assert!(schema["properties"].get("oldText").is_none());
    assert!(schema["properties"].get("newText").is_none());
    assert_eq!(schema["properties"]["edits"]["type"], "array");
    assert_eq!(
        schema["properties"]["edits"]["items"]["required"],
        json!(["oldText", "newText"])
    );
}

#[test]
fn pi_file_schema_omits_extra_key_constraints_on_the_edit_and_each_replacement() {
    let pi = tool();
    let schema = &pi.spec().input_schema;
    assert!(schema.get("additionalProperties").is_none());
    let item = &schema["properties"]["edits"]["items"];
    assert_eq!(item["type"], "object");
    assert!(item.get("additionalProperties").is_none());
    for field in ["oldText", "newText"] {
        assert_eq!(item["properties"][field]["type"], "string");
    }
    assert_eq!(EditTool::new().spec().input_schema["additionalProperties"], false);
}

#[test]
fn pi_and_shared_keep_the_same_operation_identity() {
    let shared = EditTool::new();
    let pi = tool();

    assert_eq!(shared.spec().name, pi.spec().name);
    assert_eq!(shared.spec().risk, pi.spec().risk);
    assert_eq!(shared.spec().permission_target, pi.spec().permission_target);
    assert_eq!(shared.requires_approval(), pi.requires_approval());
    assert_ne!(shared.spec().input_schema, pi.spec().input_schema);
}

#[test]
fn two_disjoint_replacements_are_matched_against_the_original() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "foo\nbar\nbaz\n");

    let outcome = edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [
                {"oldText": "foo\n", "newText": "foo bar\n"},
                {"oldText": "bar\n", "newText": "BAR\n"}
            ]
        }),
    )
    .expect("edited");

    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "Successfully replaced 2 block(s) in a.txt.");
    assert_eq!(contents(&files, "/w/a.txt"), "foo bar\nBAR\nbaz\n");
}

#[test]
fn a_later_replacement_is_not_matched_against_an_earlier_one() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "alpha\nbeta\n");

    let error = edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [
                {"oldText": "alpha", "newText": "gamma"},
                {"oldText": "gamma", "newText": "delta"}
            ]
        }),
    )
    .expect_err("second match is absent from the original");

    assert!(
        matches!(&error, ToolError::Failed(message) if message == "`edits[1].oldText` was not found in a.txt"),
        "{error:?}"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "alpha\nbeta\n");
}

#[test]
fn a_missing_replacement_leaves_the_file_alone() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "alpha\nbeta\ngamma\n");

    let error = edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [
                {"oldText": "alpha\n", "newText": "ALPHA\n"},
                {"oldText": "missing\n", "newText": "MISSING\n"}
            ]
        }),
    )
    .expect_err("second match is missing");

    assert!(
        matches!(&error, ToolError::Failed(message) if message == "`edits[1].oldText` was not found in a.txt"),
        "{error:?}"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "alpha\nbeta\ngamma\n");
}

#[test]
fn overlapping_replacements_leave_the_file_alone() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "one\ntwo\nthree\n");

    let error = edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [
                {"oldText": "one\ntwo\n", "newText": "ONE\nTWO\n"},
                {"oldText": "two\nthree\n", "newText": "TWO\nTHREE\n"}
            ]
        }),
    )
    .expect_err("overlap");

    assert_eq!(
        error.to_string(),
        "edits[0] and edits[1] overlap in a.txt. Merge them into one edit or target disjoint regions."
    );
    assert_eq!(contents(&files, "/w/a.txt"), "one\ntwo\nthree\n");
}

#[test]
fn an_ambiguous_replacement_leaves_the_file_alone() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "foo foo foo");

    let error = edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [{"oldText": "foo", "newText": "bar"}]
        }),
    )
    .expect_err("ambiguous");

    assert!(
        matches!(&error, ToolError::Failed(message) if message == "`oldText` matches more than one place in a.txt"),
        "{error:?}"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "foo foo foo");
}

#[test]
fn ambiguous_whitespace_rejects_the_entire_edit_batch() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "x y z");

    let error = edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [
                {"oldText": "x", "newText": "X"},
                {"oldText": " ", "newText": "_"}
            ]
        }),
    )
    .expect_err("the space matches twice");

    assert!(
        matches!(&error, ToolError::Failed(message) if message == "`edits[1].oldText` matches more than one place in a.txt"),
        "{error:?}"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "x y z");
}

#[test]
fn an_empty_replacement_list_is_refused() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "hello\n");

    assert!(tool().validate(&json!({"path": "a.txt", "edits": []})).is_err());
    let error = edit(&files, json!({"path": "a.txt", "edits": []})).expect_err("empty");
    assert!(
        matches!(&error, ToolError::InvalidArguments(message) if message == "`edits` must contain at least one replacement"),
        "{error:?}"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "hello\n");
}

#[test]
fn a_call_that_would_leave_the_file_unchanged_is_refused() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "hello\n");

    let error = edit(
        &files,
        json!({"path": "a.txt", "edits": [{"oldText": "hello", "newText": "hello"}]}),
    )
    .expect_err("unchanged");

    assert!(
        matches!(&error, ToolError::Failed(message) if message == "the replacements left a.txt unchanged"),
        "{error:?}"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "hello\n");
}

#[test]
fn replacements_can_arrive_as_json_text_or_a_single_object() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "before\n");

    assert!(
        tool()
            .validate(&json!({
                "path": "a.txt",
                "edits": "[{\"oldText\":\"before\",\"newText\":\"after\"}]"
            }))
            .is_ok()
    );
    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": {"oldText": "before", "newText": "after"}
        }),
    )
    .expect("single object");
    assert_eq!(contents(&files, "/w/a.txt"), "after\n");
}

#[test]
fn a_top_level_pair_is_taken_as_one_more_replacement() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "alpha\nbeta\n");

    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [{"oldText": "alpha", "newText": "ALPHA"}],
            "oldText": "beta",
            "newText": "BETA"
        }),
    )
    .expect("legacy pair");

    assert_eq!(contents(&files, "/w/a.txt"), "ALPHA\nBETA\n");
}

#[test]
fn trailing_spaces_on_a_matched_line_can_be_left_out() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "line one   \nline two  \nline three\n");

    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [{"oldText": "line one\nline two\n", "newText": "replaced\n"}]
        }),
    )
    .expect("fuzzy trailing spaces");

    assert_eq!(contents(&files, "/w/a.txt"), "replaced\nline three\n");
}

#[test]
fn compatibility_forms_and_fullwidth_punctuation_can_match() {
    let files = MemoryFileSystem::new()
        .with_file("/w/compat.txt", "ＡＢＣ１２３\ncafe\u{0301}\n")
        .with_file("/w/punct.txt", "你好，世界\n你好（世界）\n");

    edit(
        &files,
        json!({
            "path": "compat.txt",
            "edits": [{"oldText": "ABC123\ncafé\n", "newText": "XYZ789\ncoffee\n"}]
        }),
    )
    .expect("nfkc");
    edit(
        &files,
        json!({
            "path": "punct.txt",
            "edits": [{"oldText": "你好,世界\n你好(世界)\n", "newText": "你好，pi\n你好(pi)\n"}]
        }),
    )
    .expect("fullwidth");

    assert_eq!(contents(&files, "/w/compat.txt"), "XYZ789\ncoffee\n");
    assert_eq!(contents(&files, "/w/punct.txt"), "你好，pi\n你好(pi)\n");
}

#[test]
fn smart_quotes_dashes_and_nbsp_can_match_ascii() {
    let files = MemoryFileSystem::new()
        .with_file("/w/quotes.txt", "console.log(\u{2018}hello\u{2019});\n")
        .with_file("/w/dquotes.txt", "const msg = \u{201C}Hello World\u{201D};\n")
        .with_file("/w/dashes.txt", "range: 1\u{2013}5\nbreak\u{2014}here\n")
        .with_file("/w/nbsp.txt", "hello\u{00A0}world\n");

    edit(
        &files,
        json!({
            "path": "quotes.txt",
            "edits": [{"oldText": "console.log('hello');", "newText": "console.log('world');"}]
        }),
    )
    .expect("quotes");
    edit(
        &files,
        json!({
            "path": "dquotes.txt",
            "edits": [{"oldText": "const msg = \"Hello World\";", "newText": "const msg = \"Goodbye\";"}]
        }),
    )
    .expect("double quotes");
    edit(
        &files,
        json!({
            "path": "dashes.txt",
            "edits": [{"oldText": "range: 1-5\nbreak-here", "newText": "range: 10-50\nbreak--here"}]
        }),
    )
    .expect("dashes");
    edit(
        &files,
        json!({
            "path": "nbsp.txt",
            "edits": [{"oldText": "hello world", "newText": "hello universe"}]
        }),
    )
    .expect("nbsp");

    assert!(contents(&files, "/w/quotes.txt").contains("world"));
    assert!(contents(&files, "/w/dquotes.txt").contains("Goodbye"));
    assert!(contents(&files, "/w/dashes.txt").contains("10-50"));
    assert_eq!(contents(&files, "/w/nbsp.txt"), "hello universe\n");
}

#[test]
fn an_exact_place_is_preferred_over_a_fuzzy_one() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "const x = 'exact';\nconst y = 'other';\n");

    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [{"oldText": "const x = 'exact';", "newText": "const x = 'changed';"}]
        }),
    )
    .expect("exact");

    assert_eq!(
        contents(&files, "/w/a.txt"),
        "const x = 'changed';\nconst y = 'other';\n"
    );
}

#[test]
fn two_places_that_match_only_after_normalization_are_ambiguous() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "hello world   \nhello world\n");

    let error = edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [{"oldText": "hello world", "newText": "replaced"}]
        }),
    )
    .expect_err("fuzzy duplicates");

    assert!(
        matches!(&error, ToolError::Failed(message) if message == "`oldText` matches more than one place in a.txt"),
        "{error:?}"
    );
    assert_eq!(contents(&files, "/w/a.txt"), "hello world   \nhello world\n");
}

#[test]
fn a_fuzzy_batch_keeps_trailing_spaces_on_untouched_lines() {
    let files = MemoryFileSystem::new().with_file(
        "/w/a.txt",
        "keep before  \nfirst target  \nfirst after\nkeep middle   \nsecond target  \nsecond after\nkeep after  \n",
    );

    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [
                {"oldText": "first target\nfirst after", "newText": "FIRST\nFIRST2"},
                {"oldText": "second target\nsecond after", "newText": "SECOND\nSECOND2"}
            ]
        }),
    )
    .expect("fuzzy batch");

    assert_eq!(
        contents(&files, "/w/a.txt"),
        "keep before  \nFIRST\nFIRST2\nkeep middle   \nSECOND\nSECOND2\nkeep after  \n"
    );
}

#[test]
fn lf_text_matches_a_crlf_file_and_keeps_its_line_endings() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "first\r\nsecond\r\nthird\r\n");

    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [{"oldText": "second\n", "newText": "REPLACED\n"}]
        }),
    )
    .expect("crlf");

    assert_eq!(bytes(&files, "/w/a.txt"), b"first\r\nREPLACED\r\nthird\r\n");
}

#[test]
fn a_leading_bom_is_kept_and_is_not_part_of_the_match() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "\u{feff}first\r\nsecond\r\nthird\r\n");

    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [{"oldText": "second\n", "newText": "REPLACED\n"}]
        }),
    )
    .expect("bom");

    assert_eq!(
        bytes(&files, "/w/a.txt"),
        "\u{feff}first\r\nREPLACED\r\nthird\r\n".as_bytes()
    );
}

#[test]
fn a_batch_on_a_bom_crlf_file_keeps_both() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "\u{feff}first\r\nsecond\r\nthird\r\nfourth\r\n");

    edit(
        &files,
        json!({
            "path": "a.txt",
            "edits": [
                {"oldText": "second\n", "newText": "SECOND\n"},
                {"oldText": "fourth\n", "newText": "FOURTH\n"}
            ]
        }),
    )
    .expect("bom crlf batch");

    assert_eq!(
        bytes(&files, "/w/a.txt"),
        "\u{feff}first\r\nSECOND\r\nthird\r\nFOURTH\r\n".as_bytes()
    );
}

#[test]
fn inserted_lines_take_the_ending_of_the_line_they_replace() {
    let files = MemoryFileSystem::new()
        .with_file("/w/crlf.txt", "first\r\nsecond\r\nthird")
        .with_file("/w/lf.txt", "first\nsecond\nthird")
        .with_file("/w/mixed.txt", "lf1\nlf2\ncr1\r\ncr2\r\n");

    edit(
        &files,
        json!({
            "path": "crlf.txt",
            "edits": [{"oldText": "second\nthird", "newText": "2a\r\n2b\nthird!"}]
        }),
    )
    .expect("crlf inserted");
    edit(
        &files,
        json!({
            "path": "lf.txt",
            "edits": [{"oldText": "second\nthird", "newText": "2a\r\n2b\nthird!"}]
        }),
    )
    .expect("lf inserted");
    edit(
        &files,
        json!({
            "path": "mixed.txt",
            "edits": [
                {"oldText": "lf1\n", "newText": "A\nB\n"},
                {"oldText": "cr1\n", "newText": "C\nD\n"}
            ]
        }),
    )
    .expect("mixed inserted");

    assert_eq!(bytes(&files, "/w/crlf.txt"), b"first\r\n2a\r\n2b\r\nthird!");
    assert_eq!(bytes(&files, "/w/lf.txt"), b"first\n2a\n2b\nthird!");
    assert_eq!(bytes(&files, "/w/mixed.txt"), b"A\nB\nlf2\nC\r\nD\r\ncr2\r\n");
}

#[test]
fn untouched_mixed_endings_and_a_lone_cr_are_kept() {
    let files = MemoryFileSystem::new()
        .with_file("/w/lf_first.txt", "a\nb\r\nX = 1\r\n")
        .with_file("/w/crlf_first.txt", "a\r\nb\nc")
        .with_file("/w/lone.txt", "a\rb\nX = 1\n")
        .with_file("/w/fuzzy.txt", "a\r\nfoo   \r\nb\n");

    edit(
        &files,
        json!({"path": "lf_first.txt", "edits": [{"oldText": "X = 1", "newText": "X = 2"}]}),
    )
    .expect("lf first");
    edit(
        &files,
        json!({"path": "crlf_first.txt", "edits": [{"oldText": "c", "newText": "C"}]}),
    )
    .expect("crlf first");
    edit(
        &files,
        json!({"path": "lone.txt", "edits": [{"oldText": "X = 1", "newText": "X = 2"}]}),
    )
    .expect("lone cr");
    edit(
        &files,
        json!({"path": "fuzzy.txt", "edits": [{"oldText": "foo\n", "newText": "FOO\n"}]}),
    )
    .expect("fuzzy mixed");

    assert_eq!(bytes(&files, "/w/lf_first.txt"), b"a\nb\r\nX = 2\r\n");
    assert_eq!(bytes(&files, "/w/crlf_first.txt"), b"a\r\nb\nC");
    assert_eq!(bytes(&files, "/w/lone.txt"), b"a\rb\nX = 2\n");
    assert_eq!(bytes(&files, "/w/fuzzy.txt"), b"a\r\nFOO\r\nb\n");
}

#[test]
fn a_kept_lone_cr_does_not_join_a_following_line_feed() {
    let files = MemoryFileSystem::new()
        .with_file("/w/insert.txt", "a\rb\nc")
        .with_file("/w/delete.txt", "a\rb\nc");

    edit(
        &files,
        json!({"path": "insert.txt", "edits": [{"oldText": "b", "newText": "\nB"}]}),
    )
    .expect("insert after cr");
    edit(
        &files,
        json!({"path": "delete.txt", "edits": [{"oldText": "b", "newText": ""}]}),
    )
    .expect("delete between cr and lf");

    assert_eq!(bytes(&files, "/w/insert.txt"), b"a\r\n\nB\nc");
    assert_eq!(bytes(&files, "/w/delete.txt"), b"a\r\n\nc");
}

#[test]
fn a_multibyte_place_is_replaced_whole() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "café ☕ time\n");

    edit(
        &files,
        json!({"path": "a.txt", "edits": [{"oldText": "☕", "newText": "tea"}]}),
    )
    .expect("unicode");

    assert_eq!(contents(&files, "/w/a.txt"), "café tea time\n");
}

#[test]
fn a_path_outside_the_workspace_is_still_refused() {
    let files = MemoryFileSystem::new().with_file("/etc/hosts", "localhost\n");

    let error = edit(
        &files,
        json!({
            "path": "/etc/hosts",
            "edits": [{"oldText": "localhost", "newText": "x"}]
        }),
    )
    .expect_err("outside");

    assert_eq!(
        error.to_string(),
        "invalid arguments: /etc/hosts is outside the workspace"
    );
    assert_eq!(contents(&files, "/etc/hosts"), "localhost\n");
}

#[test]
fn one_successful_replacement_reports_the_same_count() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "Hello, world!");

    let outcome = edit(
        &files,
        json!({"path": "a.txt", "edits": [{"oldText": "world", "newText": "testing"}]}),
    )
    .expect("edited");

    assert_eq!(outcome.content, "Successfully replaced 1 block(s) in a.txt.");
    assert_eq!(contents(&files, "/w/a.txt"), "Hello, testing!");
}
