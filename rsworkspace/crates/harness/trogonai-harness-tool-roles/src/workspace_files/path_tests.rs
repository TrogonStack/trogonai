use super::relative_to_root;
use std::path::Path;

#[test]
fn an_absolute_path_inside_the_root_names_the_same_workspace_file() {
    let root = Path::new("/workspace/project");
    assert_eq!(relative_to_root("/workspace/project/src/main.rs", root), "src/main.rs");
    assert_eq!(relative_to_root("src/main.rs", root), "src/main.rs");
}

#[test]
fn an_absolute_path_outside_the_root_is_left_to_be_refused() {
    let root = Path::new("/workspace/project");
    assert_eq!(
        relative_to_root("/workspace/other/main.rs", root),
        "/workspace/other/main.rs"
    );
    assert!(super::relative_components(&relative_to_root("/etc/passwd", root)).is_err());
}

#[test]
fn a_parent_step_inside_the_workspace_names_the_file_it_reaches() {
    assert_eq!(
        super::relative_components("pkg/../pkg/note.txt").unwrap(),
        ["pkg", "note.txt"]
    );
    assert_eq!(super::relative_components("./a/b/../c").unwrap(), ["a", "c"]);
    assert_eq!(super::relative_components("a/..").unwrap(), Vec::<String>::new());
}

#[test]
fn a_parent_step_above_the_workspace_root_is_refused() {
    for path in ["..", "../outside.txt", "pkg/../../outside.txt", "a/b/../../../c"] {
        assert!(super::relative_components(path).is_err(), "{path}");
    }
}
