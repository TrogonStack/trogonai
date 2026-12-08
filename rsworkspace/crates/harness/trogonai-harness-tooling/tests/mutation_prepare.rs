#![allow(clippy::expect_used, clippy::panic)]

//! Preparing an authorized call, from the file on disk to the prompt's rows.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, MutationInput, MutationOperation, PathSpan, PermissionTargetKind,
    PolicyEvaluatedFileTargets, Preimage, ResolvedFileMutationTargets, ResolvedPermissionTarget, TraversalAnchor,
    TraversalDirectory, TraversalScope, TraversalState,
};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{Directory, DirectoryTree, FileSystem, FsError};
use trogonai_harness_permissions::{FileTargetPreparer, authorize_prepared};
use trogonai_harness_tooling::{
    MutationBinding, MutationChange, MutationPrepareError, TARGET_MISMATCH, TargetNoLongerApprovedError,
    approved_change, approved_target_still_matches, prepared_mutation,
};
use trogonai_harness_types::FileIdentity;
use trogonai_harness_workspace::WorkspaceRoot;

const PATH: &str = "/workspace/parent/note.txt";
const ARGUMENTS: &str = r#"{"path":"parent/note.txt"}"#;

fn identity_of(files: &MemoryFileSystem, path: &str) -> FileIdentity {
    block_on(files.entry_identity(Path::new(path))).expect("the entry is in the memory filesystem")
}

/// The proof a walk of `/workspace/parent/note.txt` would have produced.
fn proof(files: &MemoryFileSystem, scope: TraversalScope) -> PolicyEvaluatedFileTargets {
    let parent = identity_of(files, "/workspace/parent");
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: PATH.len(),
            expected_identity: block_on(files.entry_identity(Path::new(PATH))).ok(),
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: "/workspace/parent".len(),
            expected_identity: Some(parent),
        },
    ];
    let anchor = TraversalAnchor {
        scope,
        path_end: "/workspace".len(),
        identity: identity_of(files, "/workspace"),
        relative_components: vec![
            PathSpan {
                start: "/workspace/".len(),
                end: "/workspace/parent".len(),
            },
            PathSpan {
                start: "/workspace/parent/".len(),
                end: PATH.len(),
            },
        ],
    };
    let traversal = vec![TraversalDirectory {
        component_index: 0,
        path_end: "/workspace/parent".len(),
        state: TraversalState::Existing(parent),
    }];
    authorize_prepared(
        ResolvedFileMutationTargets::new(PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

fn edit() -> MutationInput {
    MutationInput::Edit {
        path: "parent/note.txt".to_owned(),
        old_string: "before".to_owned(),
        new_string: "after".to_owned(),
    }
}

fn change(files: &MemoryFileSystem, input: &MutationInput, targets: &PolicyEvaluatedFileTargets) -> MutationChange {
    block_on(approved_change(files, input, targets)).expect("the call can be prepared")
}

#[test]
fn preparing_an_edit_reads_the_file_and_renders_the_change_against_it() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let targets = proof(&files, TraversalScope::Workspace);
    let input = edit();
    let change = change(&files, &input, &targets);

    let prepared = prepared_mutation(&change, MutationBinding::new("q-call", ARGUMENTS), &input, targets)
        .expect("the change can be shown");

    assert_eq!(prepared.operation(), MutationOperation::Edit);
    assert_eq!(prepared.tool_name(), "edit_file");
    assert_eq!(prepared.target_path(), PATH);
    assert_eq!(prepared.after_content(), "after\n");
    assert_eq!(
        prepared.preimage(),
        &Preimage::Present {
            content: "before\n",
            content_hash: trogonai_harness_types::ContentHash::of(b"before\n"),
        }
    );
    assert!(prepared.binding().matches("q-call", ARGUMENTS));
    assert!(!prepared.is_noop());
    assert_eq!(prepared.preview().summary().additions, 1);
}

#[test]
fn a_call_inside_the_workspace_is_shown_the_path_it_asked_for() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let targets = proof(&files, TraversalScope::Workspace);
    let input = edit();
    let change = change(&files, &input, &targets);

    let prepared = prepared_mutation(&change, MutationBinding::new("q-call", ARGUMENTS), &input, targets)
        .expect("the change can be shown");

    assert_eq!(prepared.display_path(), "parent/note.txt");
}

#[test]
fn a_call_that_left_the_workspace_is_shown_where_it_landed() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let targets = proof(&files, TraversalScope::External);
    let input = edit();
    let change = change(&files, &input, &targets);

    let prepared = prepared_mutation(&change, MutationBinding::new("q-call", ARGUMENTS), &input, targets)
        .expect("the change can be shown");

    assert_eq!(prepared.display_path(), PATH);
}

#[test]
fn writing_back_what_is_already_there_is_prepared_as_a_change_that_does_nothing() {
    let files = MemoryFileSystem::new().with_file(PATH, "same\n");
    let targets = proof(&files, TraversalScope::Workspace);
    let input = MutationInput::Write {
        path: "parent/note.txt".to_owned(),
        content: "same\n".to_owned(),
    };
    let change = change(&files, &input, &targets);

    let prepared = prepared_mutation(&change, MutationBinding::new("q-call", ARGUMENTS), &input, targets)
        .expect("the change can be shown");

    assert!(prepared.is_noop());
}

#[test]
fn a_call_whose_text_is_not_in_the_file_is_refused_before_anything_is_rendered() {
    let files = MemoryFileSystem::new().with_file(PATH, "nothing like it\n");
    let targets = proof(&files, TraversalScope::Workspace);

    let failure = block_on(approved_change(&files, &edit(), &targets)).expect_err("the edit cannot be prepared");

    match failure {
        MutationPrepareError::Refused(refusal) => {
            assert_eq!(refusal.message(), "edit_file failed: old_string not found in file")
        }
        MutationPrepareError::Host(error) => panic!("the host failed instead: {error}"),
    }
}

#[test]
fn nothing_is_prepared_when_the_walk_no_longer_matches_the_proof() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let targets = proof(&files, TraversalScope::Workspace);
    let swapped = MemoryFileSystem::new()
        .with_file("/workspace/parent/decoy.txt", "x")
        .with_file(PATH, "before\n");

    let failure =
        block_on(approved_change(&swapped, &edit(), &targets)).expect_err("the walk no longer matches the proof");

    assert!(matches!(failure, MutationPrepareError::Refused(_)));
}

/// A host that cannot be walked at all, rather than one that answers "no".
struct UnreachableTree;

#[async_trait]
impl DirectoryTree for UnreachableTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        Err(FsError::Other {
            path: "/".into(),
            message: "the mount went away".to_owned(),
        })
    }
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/workspace").expect("an absolute root")
}

fn preparer(files: MemoryFileSystem) -> FileTargetPreparer {
    FileTargetPreparer::new(Arc::new(files))
}

fn walked(files: &MemoryFileSystem, input: &MutationInput) -> PolicyEvaluatedFileTargets {
    authorize_prepared(block_on(preparer(files.clone()).prepare(&root(), input)).expect("the target resolves"))
}

#[test]
fn a_call_that_still_leads_where_it_was_approved_to_go_may_be_prepared() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let input = edit();
    let targets = walked(&files, &input);

    block_on(approved_target_still_matches(
        &preparer(files),
        &root(),
        &input,
        &targets,
    ))
    .expect("the call leads to the target it was approved for");
}

#[test]
fn a_call_whose_path_now_leads_elsewhere_is_told_the_approved_target_no_longer_matches() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let input = edit();
    let targets = walked(&files, &input);
    let moved = MemoryFileSystem::new()
        .with_directory("/workspace")
        .with_file("/elsewhere/note.txt", "before\n")
        .with_link("/workspace/parent", "/elsewhere");

    let refusal = block_on(approved_target_still_matches(
        &preparer(moved),
        &root(),
        &input,
        &targets,
    ))
    .expect_err("the proof was built for a path that is no longer this one");

    assert_eq!(refusal, TargetNoLongerApprovedError::Mismatch);
    assert_eq!(refusal.to_string(), TARGET_MISMATCH);
}

#[test]
fn a_proof_built_for_another_file_does_not_authorize_this_one() {
    let files = MemoryFileSystem::new()
        .with_file(PATH, "before\n")
        .with_file("/workspace/parent/other.txt", "before\n");
    let targets = walked(
        &files,
        &MutationInput::Edit {
            path: "parent/other.txt".to_owned(),
            old_string: "before".to_owned(),
            new_string: "after".to_owned(),
        },
    );

    let refusal = block_on(approved_target_still_matches(
        &preparer(files),
        &root(),
        &edit(),
        &targets,
    ))
    .expect_err("a proof for one file says nothing about another");

    assert_eq!(refusal, TargetNoLongerApprovedError::Mismatch);
}

#[test]
fn a_call_that_no_longer_resolves_reads_as_a_moved_target_rather_than_a_broken_host() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let input = edit();
    let targets = walked(&files, &input);

    let refusal = block_on(approved_target_still_matches(
        &preparer(MemoryFileSystem::new().with_directory("/workspace")),
        &root(),
        &input,
        &targets,
    ))
    .expect_err("a file that is gone is not the file the proof describes");

    assert_eq!(refusal, TargetNoLongerApprovedError::Mismatch);
}

#[test]
fn a_host_that_cannot_be_walked_is_not_reported_as_a_target_that_moved() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let input = edit();
    let targets = walked(&files, &input);

    let refusal = block_on(approved_target_still_matches(
        &FileTargetPreparer::new(Arc::new(UnreachableTree)),
        &root(),
        &input,
        &targets,
    ))
    .expect_err("nothing could be compared");

    assert_eq!(refusal, TargetNoLongerApprovedError::Unavailable);
}
