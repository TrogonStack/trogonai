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
