use trogonai_harness_workspace::EntryKind;

use super::*;

#[test]
fn an_omitted_path_lists_the_workspace_root() {
    let request = Request::decode("{}").expect("decodes");

    assert_eq!(request.target(), Ok(".".to_owned()));
}

#[test]
fn a_path_that_is_not_a_string_falls_back_to_the_root() {
    let request = Request::decode(r#"{"path":7}"#).expect("decodes");

    assert_eq!(request.target(), Ok(".".to_owned()));
}

#[test]
fn arguments_that_are_not_an_object_are_refused_in_the_native_words() {
    assert_eq!(
        Request::decode("[]"),
        Err("list_files arguments must be an object".to_owned())
    );
}

#[test]
fn a_blank_path_is_an_invalid_path_named_as_it_was_sent() {
    let request = Request::decode(r#"{"path":"    "}"#).expect("decodes");

    assert_eq!(
        request.target(),
        Err("Unable to resolve list root:      (InvalidPath)".to_owned())
    );
}

#[test]
fn whitespace_around_a_path_is_not_part_of_it() {
    let request = Request::decode(r#"{"path":"src\n"}"#).expect("decodes");

    assert_eq!(request.target(), Ok("src".to_owned()));
}

#[test]
fn the_root_is_headed_with_a_dot_and_entries_carry_their_marks() {
    let body = render(
        ".",
        vec![
            ListedEntry::new("link", EntryKind::SymLink),
            ListedEntry::new("main.rs", EntryKind::Other),
            ListedEntry::new("mod", EntryKind::Directory),
        ],
        false,
    );

    assert_eq!(body, ".:\n- link@\n- main.rs\n- mod/\n");
}

#[test]
fn a_subdirectory_is_headed_with_its_workspace_path() {
    assert_eq!(render("./src//core", Vec::new(), false), "src/core:\n(empty)\n");
}

#[test]
fn an_external_directory_is_headed_with_its_absolute_path() {
    let body = render(
        "/outside/notes",
        vec![ListedEntry::new("todo.txt", EntryKind::Other)],
        false,
    );

    assert_eq!(body, "/outside/notes:\n- todo.txt\n");
}

#[test]
fn a_limited_scan_says_so_first() {
    let body = render("src", vec![ListedEntry::new("a.rs", EntryKind::Other)], true);

    assert_eq!(
        body,
        "Directory scan limited; additional entries may be omitted.\nsrc:\n- a.rs\n"
    );
}

#[test]
fn a_file_target_is_named_as_it_would_be_shown() {
    assert_eq!(
        unopened("./note.txt", "NotDir"),
        "Unable to open list directory: note.txt (NotDir)"
    );
}

#[test]
fn the_schema_has_one_optional_path() {
    let schema: Value = serde_json::from_str(constants::LIST_SCHEMA).expect("schema is JSON");

    assert_eq!(
        schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .collect::<Vec<_>>(),
        ["path"]
    );
    assert!(schema.get("required").is_none());
    assert!(schema.get("additionalProperties").is_none());
}
