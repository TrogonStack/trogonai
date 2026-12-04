use super::*;

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("static root")
}

#[test]
fn an_empty_root_is_refused_at_construction() {
    assert_eq!(WorkspaceRoot::new(""), Err(WorkspaceRootError::Unavailable));
}

#[test]
fn a_relative_root_is_refused_at_construction() {
    assert_eq!(
        WorkspaceRoot::new("workspace"),
        Err(WorkspaceRootError::NotAbsolute(PathBuf::from("workspace")))
    );
}

#[test]
fn a_root_is_normalized_so_containment_compares_like_for_like() {
    let root = root("/workspace/./src/..");
    assert_eq!(root.as_path(), Path::new("/workspace"));
    assert!(root.contains(Path::new("/workspace/src/lib.rs")));
}

#[test]
fn a_sibling_sharing_a_prefix_is_outside() {
    assert!(!root("/workspace").contains(Path::new("/workspace-evil/file.txt")));
}

#[test]
fn joining_climbs_out_and_says_so() {
    let root = root("/workspace");
    let escaped = root.join("../etc/passwd");
    assert_eq!(escaped, Path::new("/etc/passwd"));
    assert!(!root.contains(&escaped));
}

#[test]
fn a_path_outside_relativizes_to_itself() {
    let root = root("/workspace");
    assert_eq!(root.relativize(Path::new("/etc/passwd")), Path::new("/etc/passwd"));
    assert_eq!(
        root.relativize(Path::new("/workspace/src/lib.rs")),
        Path::new("src/lib.rs")
    );
}
