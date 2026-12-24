use super::*;

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("static root")
}

fn directory(path: &str, saved: bool, command_line: bool, available: bool) -> AdditionalDirectory {
    AdditionalDirectory {
        path: root(path),
        saved,
        command_line,
        available,
    }
}

#[test]
fn a_scope_never_lists_the_primary_root_twice() {
    let scope = AccessScope::new(root("/w"), [root("/w"), root("/shared"), root("/shared")]);

    assert_eq!(scope.roots(), &[root("/w"), root("/shared")]);
    assert_eq!(scope.additional(), &[root("/shared")]);
}

#[test]
fn a_path_is_attributed_to_the_primary_root_before_any_other() {
    let scope = AccessScope::new(root("/w"), [root("/w/nested")]);

    assert_eq!(
        scope.root_for_path(Path::new("/w/nested/file.txt")),
        Some(&root("/w")),
        "the primary root answers first, so a nested addition cannot shadow it"
    );
    assert_eq!(
        scope.additional_root_for_path(Path::new("/w/nested/file.txt")),
        Some(&root("/w/nested"))
    );
}

#[test]
fn a_directory_the_command_line_asked_for_survives_suppressed_configuration() {
    let entry = directory("/shared", true, true, true);

    assert!(
        entry.is_active(true),
        "suppression withdraws saved directories, not the invocation's own"
    );
}

#[test]
fn a_directory_that_is_not_there_is_never_in_scope() {
    let entry = directory("/gone", true, true, false);

    assert!(!entry.is_active(false));
}

#[test]
fn a_suppressed_saved_directory_leaves_the_scope_without_leaving_the_list() {
    let mut access = WorkspaceAccess::empty(true);
    access.merge(root("/shared"), true, false, true).expect("room");

    assert_eq!(
        access.directories().len(),
        1,
        "the user's configuration is still recorded"
    );
    assert!(access.scope(root("/w")).additional().is_empty());
}

#[test]
fn one_directory_named_by_two_sources_takes_one_slot() {
    let mut access = WorkspaceAccess::empty(false);
    access.merge(root("/shared"), true, false, false).expect("room");
    access.merge(root("/shared"), false, true, true).expect("room");

    assert_eq!(access.directories().len(), 1);
    let entry = &access.directories()[0];
    assert!(entry.is_saved() && entry.is_from_command_line() && entry.is_available());
}

#[test]
fn a_seventeenth_directory_is_refused_rather_than_dropped() {
    let mut access = WorkspaceAccess::empty(false);
    for index in 0..MAX_ADDITIONAL_DIRECTORIES {
        access
            .merge(root(&format!("/d{index}")), true, false, true)
            .expect("room");
    }

    assert!(matches!(
        access.merge(root("/one-too-many"), true, false, true),
        Err(AccessError::TooManyDirectories)
    ));
}

#[test]
fn withdrawing_a_command_line_directory_is_visible_to_the_caller() {
    let mut before = WorkspaceAccess::empty(false);
    before.merge(root("/shared"), false, true, true).expect("room");
    let after = WorkspaceAccess::empty(false);

    assert!(before.command_line_source_removed(&after));
    assert!(!after.command_line_source_removed(&before));
}

#[test]
fn the_same_directories_under_different_suppression_are_not_the_same_scope() {
    let mut suppressed = WorkspaceAccess::empty(true);
    suppressed.merge(root("/shared"), true, false, true).expect("room");
    let mut allowed = WorkspaceAccess::empty(false);
    allowed.merge(root("/shared"), true, false, true).expect("room");

    assert!(
        !suppressed.same_directories(&allowed),
        "one of them reaches the directory and the other does not"
    );
}

#[test]
fn an_empty_directory_path_is_refused_before_the_host_sees_it() {
    assert!(matches!(
        validate_input(Path::new("")),
        Err(AccessError::InvalidPath { .. })
    ));
}

#[test]
fn a_relative_removal_request_is_anchored_on_the_primary_root() {
    assert_eq!(
        absolute_input(&root("/w"), Path::new("../shared")).expect("resolved"),
        PathBuf::from("/shared")
    );
}

#[test]
fn a_path_that_is_not_there_still_normalizes_to_where_it_would_be() {
    let scope = AccessScope::primary_only(root("/w"));
    assert_eq!(
        scope
            .resolve_lexically("src/./gone/../lib.rs")
            .expect("a request inside the root is named by the request"),
        Path::new("/w/src/lib.rs"),
    );
}

#[test]
fn a_lexical_path_may_land_in_any_reachable_directory() {
    let scope = AccessScope::new(root("/w"), [root("/shared")]);
    assert_eq!(
        scope
            .resolve_lexically("/shared/docs/api.md")
            .expect("an additional directory is reachable"),
        Path::new("/shared/docs/api.md"),
    );
}

#[test]
fn a_lexical_path_that_climbs_out_of_the_scope_is_refused() {
    let scope = AccessScope::new(root("/w"), [root("/shared")]);
    assert!(matches!(
        scope.resolve_lexically("../../etc/passwd"),
        Err(ResolveError::PathOutsideWorkspace(_))
    ));
    assert!(matches!(
        scope.resolve_lexically("/sharedish/api.md"),
        Err(ResolveError::PathOutsideWorkspace(_))
    ));
}

#[test]
fn a_lexical_path_is_refused_before_it_can_name_anything_absurd() {
    let scope = AccessScope::primary_only(root("/w"));
    assert!(matches!(scope.resolve_lexically("   \t "), Err(ResolveError::Empty)));
    assert!(matches!(
        scope.resolve_lexically("~/notes.md"),
        Err(ResolveError::InvalidPath { .. })
    ));
    assert!(matches!(
        scope.resolve_lexically("src/li\0b.rs"),
        Err(ResolveError::InvalidPath { .. })
    ));
    assert!(matches!(
        scope.resolve_lexically(&"a".repeat(MAX_PATH_BYTES + 1)),
        Err(ResolveError::InvalidPath { .. })
    ));
}
