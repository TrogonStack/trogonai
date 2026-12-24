use super::*;

#[test]
fn a_path_below_the_one_it_is_measured_from_loses_the_shared_head() {
    assert_eq!(
        relative(Path::new("/w"), Path::new("/w/src/main.rs")),
        Path::new("src/main.rs")
    );
    assert_eq!(
        relative(Path::new("/w/"), Path::new("/w/./src//main.rs")),
        Path::new("src/main.rs")
    );
}

#[test]
fn a_path_outside_the_one_it_is_measured_from_climbs_out_of_it() {
    assert_eq!(relative(Path::new("/w/a/b"), Path::new("/w/c")), Path::new("../../c"));
    assert_eq!(relative(Path::new("/w"), Path::new("/etc")), Path::new("../etc"));
}

#[test]
fn the_same_place_measured_from_itself_is_no_path_at_all() {
    assert_eq!(relative(Path::new("/w"), Path::new("/w")), Path::new(""));
    assert_eq!(relative(Path::new("/w"), Path::new("/w/.")), Path::new(""));
}

#[test]
fn dot_segments_and_repeated_separators_collapse() {
    assert_eq!(normalize(Path::new("/a/./b//c")), Path::new("/a/b/c"));
    assert_eq!(normalize(Path::new("/a/b/../c")), Path::new("/a/c"));
    assert_eq!(normalize(Path::new("/a/b/")), Path::new("/a/b"));
}

#[test]
fn climbing_past_the_root_stays_at_the_root() {
    assert_eq!(normalize(Path::new("/../../a")), Path::new("/a"));
    assert_eq!(normalize(Path::new("/..")), Path::new("/"));
}

#[test]
fn a_relative_climb_past_the_start_is_dropped() {
    assert_eq!(normalize(Path::new("a/../../b")), Path::new("b"));
}

#[test]
fn an_absolute_relative_part_replaces_the_base() {
    assert_eq!(
        resolve_against(Path::new("/workspace"), Path::new("/etc/passwd")),
        Path::new("/etc/passwd")
    );
    assert_eq!(
        resolve_against(Path::new("/workspace"), Path::new("src/../lib.rs")),
        Path::new("/workspace/lib.rs")
    );
}

#[test]
fn containment_preserves_exact_child_empty_root_and_prefix_semantics() {
    assert!(path_inside(Path::new("/workspace"), Path::new("/workspace")));
    assert!(path_inside(Path::new("/workspace"), Path::new("/workspace/file.txt")));
    assert!(path_inside(Path::new("/workspace/"), Path::new("/workspace/file.txt")));
    assert!(path_inside(Path::new(""), Path::new("")));
    assert!(!path_inside(Path::new(""), Path::new("/workspace")));
    assert!(!path_inside(
        Path::new("/workspace"),
        Path::new("/workspace-evil/file.txt")
    ));
}
