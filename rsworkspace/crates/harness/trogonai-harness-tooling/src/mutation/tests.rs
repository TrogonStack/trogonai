use trogonai_harness_contracts::mutation::{
    FileIdentity, FileKind, FileTargetDisposition, PathSpan, PermissionTargetKind, ResolvedFileMutationTargets,
    ResolvedPermissionTarget, TraversalAnchor, TraversalDirectory, TraversalScope, TraversalState,
};
use trogonai_harness_permissions::authorize_prepared;
use trogonai_harness_text::{PreviewOptions, PreviewPath, PreviewSummary, build_bounded_preview};

use super::*;

const PATH: &str = "/workspace/parent/note.txt";

fn directory(inode: u64) -> FileIdentity {
    FileIdentity {
        birth: trogonai_harness_types::FileBirth::Unreported,
        device: 1,
        inode,
        kind: FileKind::Directory,
    }
}

/// The proof for `/workspace/parent/note.txt`, every target allowed.
fn proof() -> PolicyEvaluatedFileTargets {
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
    authorize_prepared(
        ResolvedFileMutationTargets::new(PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

/// The preview a prompt would show for replacing `before` with `after`.
fn preview(before: &str, after: &str) -> FileChangePreview<String> {
    let projection = build_bounded_preview(before.as_bytes(), after.as_bytes(), &PreviewOptions::default())
        .expect("the two files fit the preview budget");
    let summary = PreviewSummary {
        additions: projection.additions(),
        deletions: projection.deletions(),
        truncated: projection.truncated(),
    };
    let path = PreviewPath::new("parent/note.txt".to_owned(), "parent/".len(), false)
        .expect("the path and its basename agree");
    FileChangePreview::new(path, projection.lines().to_vec(), summary).expect("a projected preview is a valid one")
}

fn prepared<'c>(before: Option<&'c str>, after: &'c str) -> PreparedFileMutation<'c> {
    let preimage = match before {
        None => Preimage::Absent,
        Some(content) => Preimage::Present {
            content,
            content_hash: ContentHash::of(content.as_bytes()),
        },
    };
    PreparedFileMutation::new(
        MutationBinding::new("q-call", r#"{"path":"note.txt"}"#),
        MutationOperation::Write,
        proof(),
        PreparedContent {
            preimage,
            after_content: after,
            preview: preview(before.unwrap_or_default(), after),
            review: FileReview::new(before.unwrap_or_default().as_bytes(), after.as_bytes())
                .expect("the two files can be counted"),
        },
    )
}

#[test]
fn a_binding_answers_for_one_call_and_the_arguments_it_carried() {
    let binding = MutationBinding::new("q-call", r#"{"path":"note.txt"}"#);

    assert_eq!(binding.call_id(), "q-call");
    assert!(binding.matches("q-call", r#"{"path":"note.txt"}"#));
    assert!(!binding.matches("z-call", r#"{"path":"note.txt"}"#));
    assert!(!binding.matches("q-call", r#"{"path":"other.txt"}"#));
    assert_eq!(binding.arguments_hash(), &ContentHash::of(br#"{"path":"note.txt"}"#));
}

#[test]
fn a_commit_is_claimed_once() {
    let claim = CommitClaim::new();

    assert!(!claim.is_taken());
    assert!(claim.take());
    assert!(claim.is_taken());
    assert!(!claim.take());
}

#[test]
fn a_prepared_mutation_reads_its_paths_off_what_proved_them() {
    let mutation = prepared(Some("before\n"), "after\n");

    assert_eq!(mutation.target_path(), PATH);
    assert_eq!(mutation.display_path(), "parent/note.txt");
    assert_eq!(mutation.tool_name(), "write_file");
    assert_eq!(mutation.operation(), MutationOperation::Write);
    assert_eq!(mutation.after_content(), "after\n");
    assert_eq!(mutation.policy_targets().items().len(), 2);
    assert!(!mutation.commit().is_taken());
}

#[test]
fn writing_a_file_what_it_already_holds_changes_nothing() {
    assert!(prepared(Some("same\n"), "same\n").is_noop());
    assert!(!prepared(Some("before\n"), "after\n").is_noop());
    assert!(!prepared(None, "").is_noop());
}

#[test]
fn a_prepared_mutation_shows_the_change_in_both_the_sizes_it_is_asked_for() {
    let mutation = prepared(Some("before\n"), "after\n");

    let rows = mutation.preview().lines();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].text(), "before");
    assert_eq!(rows[1].text(), "after");
    assert_eq!(mutation.preview().summary().additions, 1);

    let review = mutation.review();
    assert_eq!(review.row_count(), 2);
    assert_eq!(review.additions(), 1);
    assert_eq!(review.deletions(), 1);
    assert_eq!(review.viewport(1, 1).rows()[0].text(), b"after");
}

#[test]
fn one_proof_answers_whether_the_mutation_was_prepared_or_not() {
    let input = MutationInput::Write {
        path: "note.txt".to_owned(),
        content: "after\n".to_owned(),
    };
    let authorization = FileExecutionAuthorization::new(input, proof());

    assert!(authorization.prepared().is_none());
    assert!(authorization.grant_offer().is_none());
    assert!(authorization.approval_intent().is_none());
    assert!(!authorization.read_disclosure_required());
    assert_eq!(authorization.policy_targets().canonical_target_path(), PATH);

    let authorization = authorization
        .with_prepared(prepared(Some("before\n"), "after\n"))
        .with_approval_intent(FileApprovalIntent::Mutation)
        .requiring_read_disclosure();

    assert_eq!(
        authorization
            .prepared()
            .expect("the mutation was prepared")
            .target_path(),
        authorization.policy_targets().canonical_target_path()
    );
    assert_eq!(authorization.approval_intent(), Some(FileApprovalIntent::Mutation));
    assert!(authorization.read_disclosure_required());
    assert_eq!(authorization.input().path(), "note.txt");
}

#[test]
fn a_mutation_that_cannot_be_prepared_says_so_in_words_the_model_reads() {
    let semantic = SemanticError::new("the change is too large");
    assert_eq!(semantic.message(), "the change is too large");
    assert_eq!(semantic.to_string(), "the change is too large");

    let failure: PrepareResult<'_> = Err(semantic);
    assert!(matches!(failure, Err(reported) if reported.message().contains("too large")));
}
