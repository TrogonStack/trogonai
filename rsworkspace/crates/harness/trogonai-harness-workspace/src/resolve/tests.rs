use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::{PathResolver, PathScope, ResolveMode};
use crate::root::WorkspaceRoot;

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("an absolute root")
}

fn resolver(files: &Arc<MemoryFileSystem>) -> PathResolver {
    PathResolver::new(files.clone())
}

fn create_target(files: &Arc<MemoryFileSystem>, input: &str) -> super::ResolvedPath {
    block_on(resolver(files).resolve(&workspace(), input, ResolveMode::Create, PathScope::WorkspaceOnly))
        .expect("the input names a place inside the workspace")
}

fn is_directory(files: &Arc<MemoryFileSystem>, path: &str) -> bool {
    block_on(trogonai_harness_host::FileSystem::metadata(
        files.as_ref(),
        Path::new(path),
    ))
    .is_ok_and(|metadata| metadata.is_dir)
}

#[test]
fn a_literal_resolution_keeps_the_spaces_a_trimming_one_eats() {
    let files = Arc::new(
        MemoryFileSystem::new()
            .with_file("/w/ name ", "literal")
            .with_file("/w/name", "raw"),
    );

    let literal = block_on(resolver(&files).resolve_literal(
        &workspace(),
        " name ",
        ResolveMode::Existing,
        PathScope::WorkspaceOrExternal,
    ))
    .expect("a file may be named with the spaces around it");
    let raw = block_on(resolver(&files).resolve(
        &workspace(),
        " name ",
        ResolveMode::Existing,
        PathScope::WorkspaceOrExternal,
    ))
    .expect("a typed argument keeps its old leniency");

    assert_eq!(literal.as_path(), Path::new("/w/ name "));
    assert_eq!(raw.as_path(), Path::new("/w/name"));
    assert!(matches!(
        block_on(resolver(&files).resolve_literal(
            &workspace(),
            "",
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
        )),
        Err(super::ResolveError::Empty)
    ));
}

#[test]
fn every_directory_above_a_new_file_is_made() {
    let files = Arc::new(MemoryFileSystem::new().with_directory("/w"));
    let target = create_target(&files, "deep/inside/file.txt");

    block_on(resolver(&files).ensure_parent_directories(&target)).expect("the parents are made");

    assert!(is_directory(&files, "/w/deep/inside"));
    assert!(
        !block_on(trogonai_harness_host::FileSystem::exists(
            files.as_ref(),
            Path::new("/w/deep/inside/file.txt")
        )),
        "making room for a file is not writing it"
    );
}

#[test]
fn making_the_same_parents_twice_is_success_both_times() {
    let files = Arc::new(MemoryFileSystem::new().with_directory("/w"));
    let target = create_target(&files, "deep/inside/file.txt");

    block_on(resolver(&files).ensure_parent_directories(&target)).expect("the first call made them");
    block_on(resolver(&files).ensure_parent_directories(&target))
        .expect("a directory that is already there is what was asked for");
}

#[test]
fn a_file_standing_where_a_directory_has_to_go_is_refused_rather_than_replaced() {
    // Resolution refuses this before it ever gets here, so the only way to
    // reach it is what actually happens: the tree changed between the
    // resolution and the write it was for.
    let files = Arc::new(MemoryFileSystem::new().with_directory("/w"));
    let target = create_target(&files, "deep/inside/file.txt");
    block_on(trogonai_harness_host::FileSystem::write(
        files.as_ref(),
        Path::new("/w/deep"),
        b"not a directory",
    ))
    .expect("the workspace directory takes a file");

    let error =
        block_on(resolver(&files).ensure_parent_directories(&target)).expect_err("a file cannot hold a directory");

    assert!(
        matches!(&error, trogonai_harness_host::FsError::WrongKind(path) if path == Path::new("/w/deep/inside")),
        "the refusal names the directory asked for, as a real host does: {error:?}"
    );
    assert_eq!(
        block_on(trogonai_harness_host::FileSystem::read(
            files.as_ref(),
            Path::new("/w/deep")
        ))
        .expect("the file in the way is still there"),
        b"not a directory"
    );
}

#[test]
fn a_path_directly_under_the_filesystem_root_has_nothing_above_it_to_make() {
    let files = Arc::new(MemoryFileSystem::new().with_directory("/w"));
    let target = block_on(resolver(&files).resolve(
        &workspace(),
        "/file.txt",
        ResolveMode::Create,
        PathScope::WorkspaceOrExternal,
    ))
    .expect("an absolute input is a deliberate reach outside");

    block_on(resolver(&files).ensure_parent_directories(&target)).expect("the root is already there");
}
