use super::*;
use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

/// A workspace at `/ws` beside an unrelated tree at `/ext`.
fn tree() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_directory("/ws")
        .with_directory("/ext")
        .with_file("/ws/src/file.txt", "inside")
        .with_file("/ws/real/target.txt", "inside")
        .with_file("/ext/target.txt", "outside")
        .with_link("/ws/contained-dir-link", "real")
        .with_link("/ws/missing-dir-link", "real/missing-parent")
        .with_link("/ws/external-dir-link", "/ext")
        .with_link("/ws/final-link.txt", "/ext/target.txt")
        .with_link("/ws/loop-a", "loop-b")
        .with_link("/ws/loop-b", "loop-a")
}

fn resolver(files: MemoryFileSystem) -> (BoundedResolver, Arc<MemoryFileSystem>, WorkspaceRoot) {
    let files = Arc::new(files);
    let resolver = BoundedResolver::new(Arc::clone(&files) as Arc<dyn DirectoryTree>);
    (resolver, files, WorkspaceRoot::new("/ws").expect("absolute"))
}

fn components(target: &BoundedTarget) -> Vec<&str> {
    target
        .relative_components()
        .iter()
        .map(|span| target.component(*span))
        .collect()
}

#[test]
fn an_existing_workspace_target_anchors_on_the_workspace_root() {
    let (resolver, _files, root) = resolver(tree());
    let target = block_on(resolver.resolve(&root, "src/file.txt", ResolveMode::Existing)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ws/src/file.txt");
    assert_eq!(target.anchor_path(), "/ws");
    assert!(!target.anchor_is_external());
    assert_eq!(components(&target), ["src", "file.txt"]);
}

#[test]
fn an_existing_external_target_anchors_on_its_own_parent() {
    let (resolver, _files, root) = resolver(tree());
    let target = block_on(resolver.resolve(&root, "/ext/target.txt", ResolveMode::Existing)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ext/target.txt");
    assert_eq!(target.anchor_path(), "/ext");
    assert!(target.anchor_is_external());
    assert_eq!(components(&target), ["target.txt"]);
}

#[test]
fn a_missing_external_target_anchors_on_the_parent_that_does_exist() {
    let (resolver, files, root) = resolver(tree());
    let target = block_on(resolver.resolve(&root, "/ext/missing.txt", ResolveMode::Create)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ext/missing.txt");
    assert_eq!(target.anchor_path(), "/ext");
    assert!(target.anchor_is_external());
    assert_eq!(components(&target), ["missing.txt"]);
    assert!(!files.paths().contains(&PathBuf::from("/ext/missing.txt")));
}

#[test]
fn a_missing_target_is_refused_rather_than_anchored_when_it_has_to_exist() {
    let (resolver, _files, root) = resolver(tree());
    let error = block_on(resolver.resolve(&root, "src/absent.txt", ResolveMode::Existing)).expect_err("missing");

    assert!(matches!(
        error,
        BoundedResolveError::Path(ResolveError::Fs(FsError::NotFound(_)))
    ));
}

#[test]
fn a_target_with_more_components_than_the_caller_carries_is_refused() {
    let (resolver, files, root) = resolver(tree());
    let resolver = resolver.with_component_limit(2);
    let error =
        block_on(resolver.resolve(&root, "missing/parent/file.txt", ResolveMode::Create)).expect_err("too deep");

    assert!(matches!(error, BoundedResolveError::TooManyPathComponents(2)));
    assert!(!files.paths().contains(&PathBuf::from("/ws/missing")));
}

#[test]
fn a_contained_intermediate_link_resolves_through_to_the_directory_it_names() {
    let (resolver, _files, root) = resolver(tree());
    let target =
        block_on(resolver.resolve(&root, "contained-dir-link/target.txt", ResolveMode::Existing)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ws/real/target.txt");
    assert_eq!(target.anchor_path(), "/ws");
    assert!(!target.anchor_is_external());
    assert_eq!(components(&target), ["real", "target.txt"]);
}

#[test]
fn a_link_naming_a_directory_that_does_not_exist_yet_still_resolves_for_a_create() {
    let (resolver, files, root) = resolver(tree());
    let target =
        block_on(resolver.resolve(&root, "missing-dir-link/target.txt", ResolveMode::Create)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ws/real/missing-parent/target.txt");
    assert_eq!(target.anchor_path(), "/ws");
    assert!(!target.anchor_is_external());
    assert_eq!(components(&target), ["real", "missing-parent", "target.txt"]);
    assert!(
        !files
            .paths()
            .contains(&PathBuf::from("/ws/real/missing-parent/target.txt"))
    );
}

#[test]
fn an_intermediate_link_leaving_the_workspace_is_refused_before_anything_below_it_is_opened() {
    let (resolver, _files, root) = resolver(tree());
    let error =
        block_on(resolver.resolve(&root, "external-dir-link/target.txt", ResolveMode::Existing)).expect_err("escapes");

    assert!(matches!(
        error,
        BoundedResolveError::Path(ResolveError::PathOutsideWorkspace(_))
    ));
}

#[test]
fn a_final_link_resolves_to_the_link_itself_rather_than_what_it_points_at() {
    let (resolver, _files, root) = resolver(tree());
    let target = block_on(resolver.resolve(&root, "final-link.txt", ResolveMode::Existing)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ws/final-link.txt");
    assert_ne!(target.canonical_path(), "/ext/target.txt");
    assert_eq!(target.anchor_path(), "/ws");
    assert!(!target.anchor_is_external());
    assert_eq!(components(&target), ["final-link.txt"]);
}

#[test]
fn two_links_pointing_at_each_other_are_refused_as_a_loop() {
    let (resolver, _files, root) = resolver(tree());
    let error = block_on(resolver.resolve(&root, "loop-a/target.txt", ResolveMode::Existing)).expect_err("loops");

    assert!(matches!(error, BoundedResolveError::SymLinkLoop));
}

#[test]
fn a_create_target_under_a_missing_external_parent_creates_neither() {
    let (resolver, files, root) = resolver(tree());
    let target =
        block_on(resolver.resolve(&root, "/ext/new-parent/target.txt", ResolveMode::Create)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ext/new-parent/target.txt");
    assert_eq!(target.anchor_path(), "/ext");
    assert!(target.anchor_is_external());
    assert_eq!(components(&target), ["new-parent", "target.txt"]);
    assert!(!files.paths().contains(&PathBuf::from("/ext/new-parent")));
    assert!(!files.paths().contains(&PathBuf::from("/ext/new-parent/target.txt")));
}

/// A `..` that leaves the workspace is read as intent to leave, so the containment check is
/// skipped for it exactly as it is for an absolute input. Refusing here instead would be a
/// stricter product, not a truer port.
#[test]
fn a_workspace_relative_input_climbing_out_is_treated_as_a_deliberate_reach_outside() {
    let (resolver, _files, root) = resolver(tree());
    let target = block_on(resolver.resolve(&root, "../ext/target.txt", ResolveMode::Existing)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/ext/target.txt");
    assert!(target.anchor_is_external());
}

#[test]
fn a_tilde_input_expands_against_the_home_the_caller_supplied() {
    let (resolver, _files, root) = resolver(tree().with_file("/home/me/note.txt", "mine"));
    let resolver = resolver.with_home("/home/me");
    let target = block_on(resolver.resolve(&root, "~/note.txt", ResolveMode::Existing)).expect("resolvable");

    assert_eq!(target.canonical_path(), "/home/me/note.txt");
    assert_eq!(target.anchor_path(), "/home/me");
    assert!(target.anchor_is_external());
}

#[test]
fn a_blank_input_is_refused_before_the_host_is_asked_anything() {
    let (resolver, _files, root) = resolver(tree());
    let error = block_on(resolver.resolve(&root, "  \t\r\n ", ResolveMode::Existing)).expect_err("empty");

    assert!(matches!(error, BoundedResolveError::Path(ResolveError::Empty)));
}

#[test]
fn an_intermediate_component_that_is_a_plain_file_is_refused_as_the_wrong_kind() {
    let (resolver, _files, root) = resolver(tree());
    let error =
        block_on(resolver.resolve(&root, "src/file.txt/below.txt", ResolveMode::Create)).expect_err("not a directory");

    assert!(matches!(
        error,
        BoundedResolveError::Path(ResolveError::Fs(FsError::WrongKind(_)))
    ));
}
