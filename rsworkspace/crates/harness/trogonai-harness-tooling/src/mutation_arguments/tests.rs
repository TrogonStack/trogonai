use super::*;

fn refusal(result: Result<MutationInput, ToolError>) -> String {
    result.expect_err("refused").to_string()
}

#[test]
fn a_missing_or_mistyped_field_is_named_in_the_native_wording() {
    assert_eq!(
        refusal(write_input(&serde_json::json!({"content": "x"}))),
        "invalid arguments: write_file requires string field \"path\""
    );
    assert_eq!(
        refusal(edit_input(
            &serde_json::json!({"path": "a", "old_string": 1, "new_string": "b"})
        )),
        "invalid arguments: edit_file field \"old_string\" must be a string"
    );
    assert_eq!(
        refusal(write_input(&serde_json::json!("a"))),
        "invalid arguments: write_file arguments must be an object"
    );
}

#[test]
fn content_over_the_preparation_limit_is_refused_before_the_path_is_walked() {
    let big = "x".repeat(MAX_ARGUMENT_CONTENT_BYTES + 1);
    assert_eq!(
        refusal(write_input(&serde_json::json!({"path": "a", "content": big}))),
        "invalid arguments: write_file failed: content exceeds the 4 MiB preparation limit"
    );
    assert_eq!(
        refusal(edit_input(
            &serde_json::json!({"path": "a", "old_string": "x", "new_string": big})
        )),
        "invalid arguments: edit_file failed: new_string exceeds the 4 MiB preparation limit"
    );
}

#[test]
fn a_path_over_the_limit_is_refused_as_a_preparation_bound() {
    let long = "a".repeat(MAX_PATH_BYTES + 1);
    assert_eq!(
        refusal(write_input(&serde_json::json!({"path": long, "content": ""}))),
        "invalid arguments: file mutation preparation failed: path exceeds the preparation limit"
    );
}

#[test]
fn a_single_edit_decodes_to_one_replacement() {
    let input = edit_input(&serde_json::json!({"path": "a", "old_string": "x", "new_string": "y"})).expect("decodes");

    assert_eq!(input, MutationInput::edit("a", "x", "y"));
}

#[test]
fn edits_decode_to_replacements_in_the_order_given() {
    let input = edit_input(&serde_json::json!({
        "path": "a",
        "edits": [
            {"old_string": "x", "new_string": "y"},
            {"old_string": "p", "new_string": "q"},
        ],
    }))
    .expect("decodes");

    let MutationInput::Edit { path, edits } = input else {
        panic!("an edit");
    };
    assert_eq!(path, "a");
    let pairs: Vec<_> = edits
        .iter()
        .map(|edit| (edit.old_string.as_str(), edit.new_string.as_str()))
        .collect();
    assert_eq!(pairs, [("x", "y"), ("p", "q")]);
}

#[test]
fn edits_alongside_a_top_level_pair_are_refused() {
    assert_eq!(
        refusal(edit_input(&serde_json::json!({
            "path": "a",
            "old_string": "x",
            "new_string": "y",
            "edits": [{"old_string": "p", "new_string": "q"}],
        }))),
        "invalid arguments: edit_file failed: give either old_string and new_string or edits, not both"
    );
}

#[test]
fn an_empty_or_malformed_edits_list_is_refused_naming_the_entry() {
    assert_eq!(
        refusal(edit_input(&serde_json::json!({"path": "a", "edits": []}))),
        "invalid arguments: edit_file failed: edits must hold at least one replacement"
    );
    assert_eq!(
        refusal(edit_input(&serde_json::json!({"path": "a", "edits": "x"}))),
        "invalid arguments: edit_file failed: edits must be an array"
    );
    assert_eq!(
        refusal(edit_input(&serde_json::json!({
            "path": "a",
            "edits": [{"old_string": "x", "new_string": "y"}, {"old_string": "p"}],
        }))),
        "invalid arguments: edit_file edits[1] requires string field \"new_string\""
    );
}

#[test]
fn edits_past_the_count_limit_are_refused() {
    let many: Vec<_> = (0..=MAX_EDITS_PER_CALL)
        .map(|index| serde_json::json!({"old_string": index.to_string(), "new_string": "y"}))
        .collect();

    assert_eq!(
        refusal(edit_input(&serde_json::json!({"path": "a", "edits": many}))),
        format!(
            "invalid arguments: edit_file failed: edits holds {} replacements, over the limit of {MAX_EDITS_PER_CALL}",
            MAX_EDITS_PER_CALL + 1
        )
    );
}
