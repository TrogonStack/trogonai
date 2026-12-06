use super::*;

#[test]
fn edits_and_creates_preserve_recoverability() {
    assert!(!MutationKind::Create.is_destructive());
    assert!(!MutationKind::Edit.is_destructive());
    assert!(MutationKind::Overwrite.is_destructive());
    assert!(MutationKind::Delete.is_destructive());
}

const PATH: &str = "/workspace/parent/note.txt";

fn directory(inode: u64) -> FileIdentity {
    FileIdentity {
        birth: trogonai_harness_types::FileBirth::Unreported,
        device: 1,
        inode,
        kind: FileKind::Directory,
    }
}

/// `/workspace/parent/note.txt`, anchored at `/workspace`, with `parent`
/// already there.
fn proof_parts() -> (TraversalAnchor, Vec<TraversalDirectory>, Vec<ResolvedPermissionTarget>) {
    let anchor = TraversalAnchor {
        scope: TraversalScope::Workspace,
        path_end: "/workspace".len(),
        identity: directory(10),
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
        state: TraversalState::Existing(directory(11)),
    }];
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: PATH.len(),
            expected_identity: None,
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: "/workspace/parent".len(),
            expected_identity: Some(directory(11)),
        },
    ];
    (anchor, traversal, items)
}

#[test]
fn a_proof_describing_the_path_it_names_is_accepted() {
    let (anchor, traversal, items) = proof_parts();

    let targets = FileMutationTargets::new(PATH, anchor, traversal, items).expect("valid proof");

    assert_eq!(targets.anchor_path(), "/workspace");
    assert_eq!(targets.component(targets.anchor().relative_components[0]), "parent");
    assert_eq!(
        targets.traversal_path(&targets.traversal_directories()[0]),
        "/workspace/parent"
    );
    assert_eq!(targets.permission_path(&targets.items()[0]), PATH);
}

#[test]
fn components_that_do_not_tile_the_path_cannot_form_a_proof() {
    let (mut anchor, traversal, items) = proof_parts();
    anchor.relative_components[0].start = anchor.path_end;

    assert_eq!(
        FileMutationTargets::new(PATH, anchor, traversal, items),
        Err(ProofError::ComponentCoverage),
        "a component starting on the separator names a different path than the one being written"
    );
}

#[test]
fn a_permission_target_authorizing_nothing_cannot_be_carried_along() {
    let (anchor, traversal, mut items) = proof_parts();
    items.push(ResolvedPermissionTarget {
        kind: PermissionTargetKind::Parent,
        disposition: FileTargetDisposition::CreateParent,
        path_end: "/workspace/parent".len(),
        expected_identity: None,
    });

    assert_eq!(
        FileMutationTargets::new(PATH, anchor, traversal, items),
        Err(ProofError::UnusedTarget),
        "an extra target is an approval the user gave for a path this write never touches"
    );
}

#[test]
fn a_directory_that_must_be_created_names_the_target_that_authorizes_it() {
    let (mut anchor, _, _) = proof_parts();
    anchor.identity = directory(10);
    let traversal = vec![TraversalDirectory {
        component_index: 0,
        path_end: "/workspace/parent".len(),
        state: TraversalState::Create {
            permission_target_index: 1,
        },
    }];
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: PATH.len(),
            expected_identity: None,
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::CreateParent,
            path_end: "/workspace/parent".len(),
            expected_identity: None,
        },
    ];

    assert!(FileMutationTargets::new(PATH, anchor.clone(), traversal.clone(), items.clone()).is_ok());

    let mut mismatched = items;
    mismatched[1].disposition = FileTargetDisposition::ExistingParent;
    assert_eq!(
        FileMutationTargets::new(PATH, anchor, traversal, mismatched),
        Err(ProofError::TargetMismatch),
        "creating a directory and writing through an existing one are different approvals"
    );
}

#[test]
fn a_directory_reported_as_existing_below_one_being_created_is_refused() {
    let deep = "/workspace/a/b/note.txt";
    let anchor = TraversalAnchor {
        scope: TraversalScope::Workspace,
        path_end: "/workspace".len(),
        identity: directory(10),
        relative_components: vec![
            PathSpan {
                start: "/workspace/".len(),
                end: "/workspace/a".len(),
            },
            PathSpan {
                start: "/workspace/a/".len(),
                end: "/workspace/a/b".len(),
            },
            PathSpan {
                start: "/workspace/a/b/".len(),
                end: deep.len(),
            },
        ],
    };
    let traversal = vec![
        TraversalDirectory {
            component_index: 0,
            path_end: "/workspace/a".len(),
            state: TraversalState::Create {
                permission_target_index: 2,
            },
        },
        TraversalDirectory {
            component_index: 1,
            path_end: "/workspace/a/b".len(),
            state: TraversalState::Existing(directory(12)),
        },
    ];
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: deep.len(),
            expected_identity: None,
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: "/workspace/a/b".len(),
            expected_identity: Some(directory(12)),
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::CreateParent,
            path_end: "/workspace/a".len(),
            expected_identity: None,
        },
    ];

    assert_eq!(
        FileMutationTargets::new(deep, anchor, traversal, items),
        Err(ProofError::TraversalOrder),
        "a directory cannot already be there underneath one that is not"
    );
}

#[test]
fn a_proof_charge_that_overflows_is_refused_rather_than_wrapped() {
    assert_eq!(proof_charge(usize::MAX, 1, 0, 0), None);
    assert_eq!(proof_charge(0, 0, 0, 0), Some(0));
}

#[test]
fn a_proof_larger_than_trogonai_will_carry_is_refused() {
    let (mut anchor, mut traversal, mut items) = proof_parts();
    let filler = ResolvedPermissionTarget {
        kind: PermissionTargetKind::Parent,
        disposition: FileTargetDisposition::CreateParent,
        path_end: "/workspace/parent".len(),
        expected_identity: None,
    };
    while items.len() <= MAX_FILE_TARGET_COMPONENTS {
        items.push(filler);
    }
    anchor.relative_components.clear();
    traversal.clear();

    assert!(matches!(
        FileMutationTargets::new(PATH, anchor, traversal, items),
        Err(ProofError::ComponentCount)
    ));
}

#[test]
fn a_no_op_is_only_reported_from_a_tool_that_could_have_changed_something() {
    assert!(is_mutation_tool("write_file"));
    assert!(is_mutation_tool("edit_file"));
    assert!(!is_mutation_tool("read_file"));

    assert!(result_is_noop("write_file", "No changes to /w/note.txt"));
    assert!(!result_is_noop("read_file", "No changes to /w/note.txt"));
    assert!(!result_is_noop("write_file", "Wrote /w/note.txt"));
}

#[test]
fn creating_a_file_is_a_change_even_when_it_would_be_empty() {
    assert!(!Preimage::<String>::Absent.is_noop(""));

    let present = Preimage::Present {
        content: "hi".to_owned(),
        content_hash: ContentHash::of(b"hi"),
    };
    assert!(present.is_noop("hi"));
    assert!(!present.is_noop("bye"));
}

#[test]
fn a_mutation_input_names_its_path_whichever_tool_it_came_from() {
    let write = MutationInput::Write {
        path: "note.txt".to_owned(),
        content: "hi".to_owned(),
    };
    let edit = MutationInput::Edit {
        path: "note.txt".to_owned(),
        old_string: "hi".to_owned(),
        new_string: "bye".to_owned(),
    };

    assert_eq!(write.path(), "note.txt");
    assert_eq!(edit.path(), "note.txt");
    assert_eq!(write.operation(), MutationOperation::Write);
    assert_eq!(edit.operation(), MutationOperation::Edit);
}
