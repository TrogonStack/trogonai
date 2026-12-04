use super::*;

#[test]
fn a_path_through_generated_output_is_skipped_wherever_the_directory_sits() {
    assert!(path_contains_ignored_directory("node_modules/pkg/index.zig"));
    assert!(path_contains_ignored_directory("src/.git/config"));
    assert!(path_contains_ignored_directory(".zig-cache/o/file.o"));
    assert!(path_contains_ignored_directory("zig-out/bin/trogonai"));
    assert!(path_contains_ignored_directory(".next/server/app.js"));
    assert!(path_contains_ignored_directory("dist/app.js"));
    assert!(path_contains_ignored_directory("build/out.o"));
    assert!(path_contains_ignored_directory("coverage/lcov.info"));
}

#[test]
fn a_name_that_merely_starts_with_a_skipped_one_is_still_the_users_own() {
    assert!(!path_contains_ignored_directory("src/module/index.zig"));
    assert!(!path_contains_ignored_directory("src/node_modules_backup/index.zig"));
    assert!(!path_contains_ignored_directory("src/builders/output.zig"));
}

#[test]
fn a_directory_is_named_by_its_own_component_and_not_by_a_path() {
    assert!(is_ignored_directory_name(".git"));
    assert!(is_ignored_directory_name("node_modules"));
    assert!(!is_ignored_directory_name("src/.git"));
    assert!(!is_ignored_directory_name("node_modules_backup"));
}
