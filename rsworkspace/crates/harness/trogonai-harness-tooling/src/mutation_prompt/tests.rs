use super::*;

#[test]
fn a_change_is_labelled_with_the_tool_and_the_file() {
    assert_eq!(
        file_mutation_label("write_file", "notes/todo.txt"),
        "write_file notes/todo.txt"
    );
}

#[test]
fn a_label_too_long_to_carry_falls_back_to_the_shared_one() {
    let path = "a".repeat(MAX_ENCODED_LABEL_BYTES);
    assert_eq!(file_mutation_label("write_file", &path), FILE_MUTATION_LABEL);
}
