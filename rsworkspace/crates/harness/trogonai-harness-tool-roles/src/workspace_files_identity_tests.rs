//! A revision, a page cursor, and an approved edit are each bound to the file
//! they were minted for, not to an inode number a later file can be given.

use trogonai_harness_contracts::MutationApprover;

use super::*;
use crate::mutation_approval::{ApprovedMutation, ComponentMutationApproval};

/// The file that was judged.
fn judged(kind: FileKind) -> FileIdentity {
    FileIdentity {
        device: 7,
        inode: 42,
        kind,
        birth: FileBirth::At {
            seconds: 1_795_400_000,
            nanoseconds: 414_846_304,
        },
    }
}

/// A later file the filesystem gave the same device and inode.
fn successor(kind: FileKind) -> FileIdentity {
    FileIdentity {
        birth: FileBirth::At {
            seconds: 1_795_400_000,
            nanoseconds: 416_023_436,
        },
        ..judged(kind)
    }
}

fn revision(identity: FileIdentity, content: &[u8]) -> WorkspaceRevision {
    WorkspaceRevision {
        identity,
        content: ContentHash::of(content),
    }
}

#[test]
fn a_revision_survives_its_opaque_form_with_its_birth() {
    for identity in [
        judged(FileKind::File),
        FileIdentity {
            birth: FileBirth::Unreported,
            ..judged(FileKind::Directory)
        },
        FileIdentity {
            birth: FileBirth::At {
                seconds: -1,
                nanoseconds: 999_999_999,
            },
            ..judged(FileKind::File)
        },
    ] {
        let minted = revision(identity, b"shown");
        let returned = WorkspaceRevision::from_opaque(&minted.identity_bytes(), &minted.content_bytes())
            .expect("a host-minted revision decodes");
        assert_eq!(returned, minted);
    }
}

#[test]
fn an_opaque_identity_the_host_would_not_mint_is_refused() {
    let content = [0_u8; 32];
    let minted = revision(judged(FileKind::File), b"shown").identity_bytes();

    let mut unknown_birth = minted;
    unknown_birth[17] = 2;
    let mut nanoseconds_out_of_range = minted;
    nanoseconds_out_of_range[26..30].copy_from_slice(&1_000_000_000_u32.to_be_bytes());
    let mut unreported_with_a_time = minted;
    unreported_with_a_time[17] = 0;

    for (bytes, why) in [
        (unknown_birth, "unknown birth tag"),
        (nanoseconds_out_of_range, "nanoseconds past one second"),
        (unreported_with_a_time, "unreported birth carrying a time"),
    ] {
        assert_eq!(
            WorkspaceRevision::from_opaque(&bytes, &content).err(),
            Some(WorkspaceFileError::Conflict),
            "{why}"
        );
    }
    assert_eq!(
        WorkspaceRevision::from_opaque(&minted[..17], &content).err(),
        Some(WorkspaceFileError::Conflict),
        "the identity without its birth"
    );
}

#[test]
fn a_directory_cursor_is_refused_by_a_successor_with_the_same_inode_and_listing() {
    let page = revision(judged(FileKind::Directory), b"a\nb\nc\n");
    let cursor = encode_cursor("external-0", "below", &page, 2);
    assert_eq!(decode_cursor(Some(&cursor), "external-0", "below", &page), Ok(2));

    let replaced = revision(successor(FileKind::Directory), b"a\nb\nc\n");
    assert_eq!(
        decode_cursor(Some(&cursor), "external-0", "below", &replaced),
        Err(WorkspaceFileError::Conflict)
    );
}

#[test]
fn an_approved_edit_does_not_match_a_successor_with_the_same_inode_and_content() {
    let before = b"previewed";
    let after = b"approved";
    let approval = ComponentMutationApproval::new(ApprovedMutation {
        workspace: "workspace-0".to_owned(),
        path: "result.txt".to_owned(),
        anchor: judged(FileKind::Directory),
        parent: judged(FileKind::Directory),
        created_directory: None,
        identity: Some(judged(FileKind::File)),
        before: Some(ContentHash::of(before)),
        after: ContentHash::of(after),
        bytes: after.len(),
        approver: MutationApprover::PersonOnce,
    });
    let change = |expected: WorkspaceRevision| WorkspaceChange::Write {
        target: MutationTarget {
            workspace_id: "workspace-0".to_owned(),
            relative_path: "result.txt".to_owned(),
            expected: Precondition::Matches(expected),
        },
        bytes: after.to_vec(),
    };

    assert!(approval.matches(&change(revision(judged(FileKind::File), before))));
    assert!(!approval.matches(&change(revision(successor(FileKind::File), before))));
}
