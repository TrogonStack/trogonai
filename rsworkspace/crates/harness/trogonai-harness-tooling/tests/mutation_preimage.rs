#![allow(clippy::expect_used, clippy::panic)]

//! Reading the file a mutation was approved against, once the world has moved on.

use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, MutationInput, PathSpan, PermissionTargetKind, PolicyEvaluatedFileTargets, Preimage,
    ResolvedFileMutationTargets, ResolvedPermissionTarget, TraversalAnchor, TraversalDirectory, TraversalScope,
    TraversalState,
};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::authorize_prepared;
use trogonai_harness_tooling::MutationPrepareError;
use trogonai_harness_tooling::{MAX_CONTENT_BYTES, read_approved_preimage};
use trogonai_harness_types::{ContentHash, FileIdentity, FileKind};

const PATH: &str = "/workspace/parent/note.txt";
const ANCHOR_END: usize = "/workspace".len();
const PARENT_END: usize = "/workspace/parent".len();

/// An entry no memory filesystem will ever hand back.
fn stranger(kind: FileKind) -> FileIdentity {
    FileIdentity {
        birth: trogonai_harness_types::FileBirth::Unreported,
        device: 9,
        inode: 999,
        kind,
    }
}

fn identity_of(files: &MemoryFileSystem, path: &str) -> FileIdentity {
    block_on(files.entry_identity(Path::new(path))).expect("the entry is in the memory filesystem")
}

fn components() -> Vec<PathSpan> {
    vec![
        PathSpan {
            start: "/workspace/".len(),
            end: PARENT_END,
        },
        PathSpan {
            start: "/workspace/parent/".len(),
            end: PATH.len(),
        },
    ]
}

/// The proof a walk of `/workspace/parent/note.txt` would have produced.
fn proof(anchor: FileIdentity, parent: TraversalState, target: Option<FileIdentity>) -> PolicyEvaluatedFileTargets {
    let parent_item = match parent {
        TraversalState::Existing(identity) => ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: PARENT_END,
            expected_identity: Some(identity),
        },
        TraversalState::Create { .. } => ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::CreateParent,
            path_end: PARENT_END,
            expected_identity: None,
        },
    };
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: PATH.len(),
            expected_identity: target,
        },
        parent_item,
    ];
    let anchor = TraversalAnchor {
        scope: TraversalScope::Workspace,
        path_end: ANCHOR_END,
        identity: anchor,
        relative_components: components(),
    };
    let traversal = vec![TraversalDirectory {
        component_index: 0,
        path_end: PARENT_END,
        state: parent,
    }];
    authorize_prepared(
        ResolvedFileMutationTargets::new(PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

/// A filesystem holding `/workspace/parent/note.txt`, and the proof for it.
fn approved(content: &str) -> (MemoryFileSystem, PolicyEvaluatedFileTargets) {
    let files = MemoryFileSystem::new().with_file(PATH, content);
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(identity_of(&files, PATH)),
    );
    (files, targets)
}

fn edit() -> MutationInput {
    MutationInput::Edit {
        path: "parent/note.txt".to_owned(),
        old_string: "before".to_owned(),
        new_string: "after".to_owned(),
    }
}

fn write() -> MutationInput {
    MutationInput::Write {
        path: "parent/note.txt".to_owned(),
        content: "after".to_owned(),
    }
}

fn read(
    files: &MemoryFileSystem,
    input: &MutationInput,
    targets: &PolicyEvaluatedFileTargets,
) -> Result<Preimage<String>, MutationPrepareError> {
    block_on(read_approved_preimage(files, input, targets))
}

fn refusal(files: &MemoryFileSystem, input: &MutationInput, targets: &PolicyEvaluatedFileTargets) -> String {
    match read(files, input, targets) {
        Err(MutationPrepareError::Refused(failure)) => failure.message().to_owned(),
        other => panic!("the read was not refused: {other:?}"),
    }
}

#[test]
fn the_approved_file_is_read_and_its_bytes_are_what_the_hash_is_of() {
    let (files, targets) = approved("before\n");

    let preimage = read(&files, &edit(), &targets).expect("the file is still the approved one");

    assert_eq!(
        preimage,
        Preimage::Present {
            content: "before\n".to_owned(),
            content_hash: ContentHash::of(b"before\n"),
        }
    );
}

#[test]
fn a_target_that_was_never_there_is_absent_for_a_write() {
    let files = MemoryFileSystem::new().with_directory("/workspace/parent");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        None,
    );

    let preimage = read(&files, &write(), &targets).expect("a write may create the file");

    assert_eq!(preimage, Preimage::Absent);
}

#[test]
fn a_target_that_was_never_there_is_refused_for_an_edit() {
    let files = MemoryFileSystem::new().with_directory("/workspace/parent");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        None,
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_target_that_appeared_after_the_decision_is_refused() {
    let files = MemoryFileSystem::new().with_file(PATH, "somebody else wrote this\n");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        None,
    );

    assert_eq!(
        refusal(&files, &write(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_target_that_went_away_after_the_decision_is_refused() {
    let files = MemoryFileSystem::new().with_directory("/workspace/parent");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(stranger(FileKind::File)),
    );

    assert_eq!(
        refusal(&files, &write(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_target_replaced_by_another_file_is_refused() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(stranger(FileKind::File)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_target_that_is_now_a_link_is_not_read_through() {
    let files = MemoryFileSystem::new()
        .with_directory("/workspace/parent")
        .with_link(PATH, "/etc/passwd");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(stranger(FileKind::File)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: target is not a regular file"
    );
}

#[test]
fn a_target_that_is_now_a_directory_is_refused_as_not_a_file() {
    let files = MemoryFileSystem::new().with_directory(PATH);
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(stranger(FileKind::File)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: target is not a regular file"
    );
}

#[test]
fn an_anchor_that_is_not_the_directory_it_was_is_refused_before_anything_is_read() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let targets = proof(
        stranger(FileKind::Directory),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(identity_of(&files, PATH)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_traversed_directory_that_is_not_the_one_it_was_is_refused() {
    let files = MemoryFileSystem::new().with_file(PATH, "before\n");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(stranger(FileKind::Directory)),
        Some(identity_of(&files, PATH)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_traversed_directory_that_is_now_a_link_is_not_followed() {
    let files = MemoryFileSystem::new()
        .with_directory("/workspace")
        .with_link("/workspace/parent", "/elsewhere");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(stranger(FileKind::Directory)),
        Some(stranger(FileKind::File)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_parent_the_write_would_create_may_still_be_missing() {
    let files = MemoryFileSystem::new().with_directory("/workspace");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Create {
            permission_target_index: 1,
        },
        None,
    );

    let preimage = read(&files, &write(), &targets).expect("a missing parent may be created");

    assert_eq!(preimage, Preimage::Absent);
}

#[test]
fn a_parent_the_write_would_create_and_somebody_else_already_did_is_refused() {
    let files = MemoryFileSystem::new().with_directory("/workspace/parent");
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Create {
            permission_target_index: 1,
        },
        None,
    );

    assert_eq!(
        refusal(&files, &write(), &targets),
        "file mutation preparation failed: approved filesystem identity changed"
    );
}

#[test]
fn a_file_the_host_will_not_hand_over_is_not_reported_as_a_changed_identity() {
    let (files, targets) = approved("before\n");
    let refused = files.with_refused(PATH);

    assert_eq!(
        refusal(&refused, &edit(), &targets),
        "file mutation preparation failed: unable to read the approved preimage"
    );
}

#[test]
fn a_file_grown_past_the_preparation_limit_is_refused_rather_than_held() {
    let files = MemoryFileSystem::new().with_file(PATH, "x".repeat(MAX_CONTENT_BYTES + 1));
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(identity_of(&files, PATH)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: preimage exceeds the 16 MiB preparation limit"
    );
}

#[test]
fn a_file_exactly_at_the_preparation_limit_is_still_read() {
    let files = MemoryFileSystem::new().with_file(PATH, "x".repeat(MAX_CONTENT_BYTES));
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(identity_of(&files, PATH)),
    );

    let preimage = read(&files, &edit(), &targets).expect("the file is at the limit, not past it");

    assert!(matches!(preimage, Preimage::Present { ref content, .. } if content.len() == MAX_CONTENT_BYTES));
}

#[test]
fn a_file_that_is_not_text_is_not_offered_as_a_preimage() {
    let files = MemoryFileSystem::new().with_bytes(PATH, vec![0xff, 0xfe, 0x00]);
    let targets = proof(
        identity_of(&files, "/workspace"),
        TraversalState::Existing(identity_of(&files, "/workspace/parent")),
        Some(identity_of(&files, PATH)),
    );

    assert_eq!(
        refusal(&files, &edit(), &targets),
        "file mutation preparation failed: unable to read the approved preimage"
    );
}
