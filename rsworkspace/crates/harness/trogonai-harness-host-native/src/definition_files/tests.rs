use super::*;

#[test]
fn a_part_is_the_markdown_file_named_after_it_and_absent_without_one() {
    let directory = tempfile::tempdir().expect("tempdir");
    std::fs::write(directory.path().join("safety.md"), "# Safety\n\n- Ask first.\n").expect("write");

    let safety = read_definition_part(directory.path(), "safety").expect("readable");
    assert_eq!(safety.as_deref(), Some("# Safety\n\n- Ask first.\n"));
    assert!(
        read_definition_part(directory.path(), "identity")
            .expect("readable")
            .is_none()
    );
}

#[test]
fn a_part_too_large_or_not_text_is_refused() {
    let directory = tempfile::tempdir().expect("tempdir");
    std::fs::write(directory.path().join("big.md"), vec![b'a'; MAX_DEFINITION_BYTES + 1]).expect("write");
    std::fs::write(directory.path().join("binary.md"), [0xff, 0xfe]).expect("write");

    assert!(matches!(
        read_definition_part(directory.path(), "big"),
        Err(DefinitionReadError::TooLarge(_))
    ));
    assert!(matches!(
        read_definition_part(directory.path(), "binary"),
        Err(DefinitionReadError::NotText(_))
    ));
}

#[test]
fn only_lowercase_words_are_names_so_none_leaves_the_directory() {
    let directory = tempfile::tempdir().expect("tempdir");
    for name in ["identity", "tools-and-verification", "part-2"] {
        assert!(is_definition_name(name), "{name}");
    }
    let long = "a".repeat(MAX_DEFINITION_NAME_BYTES + 1);
    for name in ["", "../secrets", "a/b", "Safety", "a.md", "a b", long.as_str()] {
        assert!(!is_definition_name(name), "{name}");
        assert!(matches!(
            read_definition_part(directory.path(), name),
            Err(DefinitionReadError::InvalidName(_))
        ));
    }
}
