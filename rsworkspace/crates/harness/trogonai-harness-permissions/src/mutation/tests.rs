use super::*;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_types::FileKind;

use crate::grant::SessionGrant;
use crate::rule::PermissionRule;

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/ws").expect("an absolute root")
}

fn preparer(files: MemoryFileSystem) -> FileTargetPreparer {
    FileTargetPreparer::new(Arc::new(files))
}

fn write(path: &str) -> MutationInput {
    MutationInput::Write {
        path: path.to_owned(),
        content: String::new(),
    }
}

fn edit(path: &str) -> MutationInput {
    MutationInput::Edit {
        path: path.to_owned(),
        old_string: String::new(),
        new_string: String::new(),
    }
}

fn rules(entries: &[(&str, &str, PermissionAction)]) -> PermissionRuleSet {
    PermissionRuleSet::new(
        entries
            .iter()
            .map(|(permission, pattern, action)| PermissionRule::new(*permission, *pattern, *action))
            .collect(),
    )
}

fn granting(permission: &str, pattern: &str) -> SessionGrants {
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new(permission, pattern));
    grants
}

fn paths(targets: &PolicyEvaluatedFileTargets) -> Vec<&str> {
    targets
        .items()
        .iter()
        .map(|item| targets.permission_path(item))
        .collect()
}

fn prepared(files: &MemoryFileSystem, input: &MutationInput) -> PolicyEvaluatedFileTargets {
    authorize_prepared(block_on(preparer(files.clone()).prepare(&root(), input)).expect("the target resolves"))
}

#[test]
fn retained_host_projections_classify_only_the_captured_workspace_and_input() {
    struct Projection {
        input: MutationInput,
        proof: ResolvedFileMutationTargets,
    }
    impl PreparedMutationTargets for Projection {
        fn resolve(
            &self,
            workspace: &WorkspaceRoot,
            input: &MutationInput,
        ) -> Result<ResolvedFileMutationTargets, ResolutionFailure> {
            if workspace == &root() && input == &self.input {
                Ok(self.proof.clone())
            } else {
                Err(ResolutionFailure::StateChanged)
            }
        }
    }
    let input = write("note.txt");
    let files = MemoryFileSystem::new().with_directory("/ws");
    let proof = block_on(preparer(files).prepare(&root(), &input)).unwrap();
    let targets = authorize_prepared(proof.clone());
    let preparer = preparer(MemoryFileSystem::new()).with_prepared_targets(Arc::new(Projection {
        input: input.clone(),
        proof: proof.clone(),
    }));

    assert_eq!(block_on(preparer.prepare(&root(), &input)).unwrap(), proof);
    assert!(block_on(preparer.proof_matches(&root(), &input, &targets)).unwrap());
    assert!(!block_on(preparer.proof_matches(&root(), &write("other.txt"), &targets)).unwrap());
    assert!(block_on(preparer.prepare(&WorkspaceRoot::new("/other").unwrap(), &input)).is_err());
}

#[test]
fn a_proof_matches_the_call_it_was_built_for() {
    let files = MemoryFileSystem::new().with_file("/ws/note.txt", "before");
    let input = edit("note.txt");
    let targets = prepared(&files, &input);

    assert!(block_on(preparer(files).proof_matches(&root(), &input, &targets)).expect("the path still resolves"));
}

#[test]
fn a_proof_built_for_another_path_does_not_match() {
    let files = MemoryFileSystem::new()
        .with_file("/ws/note.txt", "before")
        .with_file("/ws/other.txt", "before");
    let targets = prepared(&files, &edit("other.txt"));

    assert!(
        !block_on(preparer(files).proof_matches(&root(), &edit("note.txt"), &targets))
            .expect("the path still resolves")
    );
}

#[test]
fn a_proof_for_a_path_that_now_leads_somewhere_else_does_not_match() {
    let files = MemoryFileSystem::new().with_file("/ws/real/note.txt", "before");
    let targets = prepared(&files, &edit("real/note.txt"));
    let moved = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_file("/elsewhere/note.txt", "before")
        .with_link("/ws/real", "/elsewhere");

    assert!(
        !block_on(preparer(moved).proof_matches(&root(), &edit("real/note.txt"), &targets))
            .expect("the path still resolves")
    );
}

#[test]
fn a_call_that_no_longer_resolves_does_not_match_rather_than_failing() {
    let files = MemoryFileSystem::new().with_file("/ws/note.txt", "before");
    let input = edit("note.txt");
    let targets = prepared(&files, &input);

    assert!(
        !block_on(preparer(MemoryFileSystem::new().with_directory("/ws")).proof_matches(&root(), &input, &targets))
            .expect("a missing file is an answer")
    );
}

#[test]
fn a_proof_carries_the_entry_its_parent_and_every_directory_that_would_be_created() {
    let files = MemoryFileSystem::new().with_directory("/ws/existing");
    let policy = block_on(preparer(files).evaluate(
        &root(),
        &write("existing/a/b/file.txt"),
        &PermissionRuleSet::default(),
        &SessionGrants::new(),
        &SessionGrants::new(),
    ))
    .expect("the target resolves");

    assert!(policy.prompt_required());
    let targets = policy.targets().expect("nothing was denied");
    assert_eq!(targets.anchor_path(), "/ws");
    assert_eq!(targets.anchor().scope, TraversalScope::Workspace);
    assert_eq!(targets.anchor().identity.kind, FileKind::Directory);
    assert_eq!(
        targets
            .anchor()
            .relative_components
            .iter()
            .map(|span| targets.component(*span))
            .collect::<Vec<_>>(),
        vec!["existing", "a", "b", "file.txt"]
    );
    assert_eq!(
        paths(targets),
        vec!["/ws/existing/a/b/file.txt", "/ws/existing/a/b", "/ws/existing/a"]
    );
    assert_eq!(
        targets.traversal_directories()[1].state,
        TraversalState::Create {
            permission_target_index: 2
        }
    );
    assert_eq!(
        targets.traversal_directories()[2].state,
        TraversalState::Create {
            permission_target_index: 1
        }
    );
}

#[test]
fn the_first_directory_that_exists_is_identified_rather_than_named() {
    let files = MemoryFileSystem::new().with_directory("/ws/existing");
    let targets = block_on(preparer(files).evaluate(
        &root(),
        &write("existing/a/file.txt"),
        &PermissionRuleSet::default(),
        &SessionGrants::new(),
        &SessionGrants::new(),
    ))
    .expect("the target resolves")
    .targets()
    .expect("nothing was denied")
    .clone();

    let TraversalState::Existing(identity) = targets.traversal_directories()[0].state else {
        panic!("the first component exists");
    };
    assert_eq!(identity.kind, FileKind::Directory);
    assert_ne!(identity.inode, targets.anchor().identity.inode);
}

#[test]
fn an_edit_records_the_identity_of_the_file_it_would_replace() {
    let files = MemoryFileSystem::new().with_file("/ws/existing/deeper/file.txt", "before");
    let targets = block_on(preparer(files).evaluate(
        &root(),
        &edit("existing/deeper/file.txt"),
        &PermissionRuleSet::default(),
        &SessionGrants::new(),
        &SessionGrants::new(),
    ))
    .expect("the target resolves")
    .targets()
    .expect("nothing was denied")
    .clone();

    assert_eq!(targets.traversal_directories().len(), 2);
    assert_eq!(targets.items().len(), 2);
    assert_eq!(
        targets.items()[0].expected_identity.expect("it is there").kind,
        FileKind::File
    );
    assert_eq!(targets.items()[1].disposition, FileTargetDisposition::ExistingParent);
    let TraversalState::Existing(parent) = targets.traversal_directories()[1].state else {
        panic!("the parent exists");
    };
    assert_eq!(targets.items()[1].expected_identity, Some(parent));
}

#[test]
fn a_rule_refusing_the_parent_is_reported_even_when_the_entry_only_asks() {
    let files = MemoryFileSystem::new().with_directory("/ws/existing");
    let policy = block_on(preparer(files).evaluate(
        &root(),
        &write("existing/a/b/file.txt"),
        &rules(&[
            ("edit", "existing/a/b/file.txt", PermissionAction::Ask),
            ("edit", "existing/a/b", PermissionAction::Deny),
        ]),
        &SessionGrants::new(),
        &SessionGrants::new(),
    ))
    .expect("the target resolves");

    assert_eq!(
        policy,
        FileTargetPolicy::Denied {
            target_index: 1,
            rule: Some(trogonai_harness_contracts::DenyingRule::new(
                "edit",
                "existing/a/b",
                None
            )),
        }
    );
}

#[test]
fn a_grant_covering_everything_does_not_reopen_a_directory_a_rule_closed() {
    let files = MemoryFileSystem::new().with_directory("/ws/existing");
    let policy = block_on(preparer(files).evaluate(
        &root(),
        &write("existing/a/b/file.txt"),
        &rules(&[
            ("edit", "existing/a/b/file.txt", PermissionAction::Ask),
            ("edit", "existing/a", PermissionAction::Deny),
        ]),
        &granting("edit", "/**"),
        &SessionGrants::new(),
    ))
    .expect("the target resolves");

    assert_eq!(
        policy,
        FileTargetPolicy::Denied {
            target_index: 2,
            rule: Some(trogonai_harness_contracts::DenyingRule::new("edit", "existing/a", None)),
        }
    );
}

#[test]
fn a_target_outside_the_workspace_anchors_on_its_own_parent() {
    let files = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_file("/ext/file.txt", "outside");
    let policy = block_on(preparer(files).evaluate(
        &root(),
        &edit("/ext/file.txt"),
        &PermissionRuleSet::default(),
        &granting("edit", "/**"),
        &SessionGrants::new(),
    ))
    .expect("the target resolves");

    assert!(!policy.prompt_required());
    let targets = policy.targets().expect("nothing was denied");
    assert_eq!(targets.anchor().scope, TraversalScope::External);
    assert_eq!(targets.anchor_path(), "/ext");
    assert_eq!(targets.anchor().relative_components.len(), 1);
    assert!(targets.traversal_directories().is_empty());
    assert_eq!(targets.items().len(), 2);
    assert!(targets.items().iter().all(|item| item.session_grant_allowed));
    assert_eq!(targets.items()[1].expected_identity, Some(targets.anchor().identity));
}

#[test]
fn a_new_directory_outside_the_workspace_is_still_asked_about() {
    let files = MemoryFileSystem::new().with_directory("/ws").with_directory("/ext");
    let policy = block_on(preparer(files).evaluate(
        &root(),
        &write("/ext/new/file.txt"),
        &PermissionRuleSet::default(),
        &SessionGrants::new(),
        &SessionGrants::new(),
    ))
    .expect("the target resolves");

    assert!(policy.prompt_required());
    let targets = policy.targets().expect("nothing was denied");
    assert_eq!(targets.anchor().scope, TraversalScope::External);
    assert_eq!(targets.anchor_path(), "/ext");
    assert_eq!(targets.anchor().relative_components.len(), 2);
    assert_eq!(
        targets.traversal_directories()[0].state,
        TraversalState::Create {
            permission_target_index: 1
        }
    );
}

#[test]
fn an_edit_of_something_that_is_not_there_is_refused_rather_than_prepared() {
    let files = MemoryFileSystem::new().with_directory("/ws");
    let failure =
        block_on(preparer(files).prepare(&root(), &edit("missing.txt"))).expect_err("nothing is there to edit");

    assert_eq!(failure, ResolutionFailure::NotFound);
}

#[test]
fn a_plain_file_where_a_directory_has_to_be_is_refused_as_the_wrong_kind() {
    let files = MemoryFileSystem::new().with_file("/ws/blocker", "not a directory");
    let failure =
        block_on(preparer(files).prepare(&root(), &write("blocker/file.txt"))).expect_err("the parent is a file");

    assert_eq!(failure, ResolutionFailure::NotDirectory);
}

#[test]
fn two_links_pointing_at_each_other_are_refused_as_a_loop() {
    let files = MemoryFileSystem::new()
        .with_directory("/ws")
        .with_link("/ws/loop-a", "loop-b")
        .with_link("/ws/loop-b", "loop-a");
    let failure =
        block_on(preparer(files).prepare(&root(), &write("loop-a/file.txt"))).expect_err("the links never resolve");

    assert_eq!(failure, ResolutionFailure::SymlinkLoop);
}

#[test]
fn a_blank_path_is_refused_before_the_host_is_asked_anything() {
    let files = MemoryFileSystem::new().with_directory("/ws");
    let failure = block_on(preparer(files).prepare(&root(), &write("   "))).expect_err("there is no path");

    assert_eq!(failure, ResolutionFailure::InvalidPath);
}

#[test]
fn admitting_without_rules_marks_every_target_allowed_and_asks_nothing() {
    let files = MemoryFileSystem::new().with_directory("/ws/existing");
    let prepared =
        block_on(preparer(files).prepare(&root(), &write("existing/a/file.txt"))).expect("the target resolves");
    let path = prepared.canonical_target_path().to_owned();
    let targets = authorize_prepared(prepared);

    assert_eq!(targets.canonical_target_path(), path);
    assert!(targets.items().iter().all(|item| item.rule == RuleDecision::Allow));
    assert!(targets.items().iter().all(|item| !item.session_grant_allowed));
}

#[test]
fn the_workspace_root_itself_matches_a_rule_written_as_a_dot() {
    let files = MemoryFileSystem::new().with_directory("/ws");
    let policy = block_on(preparer(files).evaluate(
        &root(),
        &write("file.txt"),
        &rules(&[("edit", ".", PermissionAction::Deny)]),
        &SessionGrants::new(),
        &SessionGrants::new(),
    ))
    .expect("the target resolves");

    assert_eq!(
        policy,
        FileTargetPolicy::Denied {
            target_index: 1,
            rule: Some(trogonai_harness_contracts::DenyingRule::new("edit", ".", None)),
        }
    );
}

#[test]
fn a_host_failure_trogonai_cannot_classify_is_reported_as_the_filesystem_being_unavailable() {
    assert_eq!(
        fs_failure(FsError::PermissionDenied("/ws".into())),
        ResolutionFailure::AccessDenied
    );
    assert_eq!(
        fs_failure(FsError::WrongKind("/ws".into())),
        ResolutionFailure::NotDirectory
    );
    assert_eq!(
        fs_failure(FsError::Other {
            path: "/ws".into(),
            message: "the mount went away".to_owned(),
        }),
        ResolutionFailure::FilesystemUnavailable
    );
}
