use super::*;

#[test]
fn current_directory_segments_and_doubled_separators_are_not_shown() {
    assert_eq!(shown("./src//./main.rs"), "src/main.rs");
    assert_eq!(shown("src/"), "src");
}

#[test]
fn the_workspace_root_is_shown_as_a_dot() {
    assert_eq!(shown("."), ".");
    assert_eq!(shown("./"), ".");
}

#[test]
fn an_absolute_path_is_shown_as_it_was_sent() {
    assert_eq!(shown("/w/src/main.rs"), "/w/src/main.rs");
}
