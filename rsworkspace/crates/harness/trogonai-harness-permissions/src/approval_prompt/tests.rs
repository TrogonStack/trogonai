use trogonai_harness_contracts::{FileApprovalIntent, FileApprovalScope, MutationOperation};
use trogonai_harness_text::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_types::MenuStep;

use crate::amendment::AmendedChoice;
use crate::approval::Action;
use crate::request::FileApprovalRequest;
use crate::session_state::{
    ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, RuleIdentity, RuleKey, RuleKind, SetRule,
};

use super::{ApprovalPrompt, PermissionRequest, RuleManagementRefusedError, Tracer};

fn rule_event() -> ConfirmedRuleEvent {
    ConfirmedRuleEvent::Set(SetRule {
        key: RuleKey::new(
            RuleKind::FileMutation,
            RuleIdentity::new(b"file_mutation\0note.txt").expect("an identity"),
        ),
        display_identity: DisplayIdentity::new(b"note.txt").expect("a display identity"),
        decision: ConfirmedDecision::Allow,
        expected_generation: None,
    })
}

fn a_file_request() -> FileApprovalRequest {
    let preview = FileChangePreview::new(
        PreviewPath::new("note.txt".to_owned(), 0, false).expect("a path"),
        vec![
            PreviewRow::Deletion {
                old_line: Some(2),
                text: "before".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(2),
                text: "after".to_owned(),
            },
        ],
        PreviewSummary {
            additions: 1,
            deletions: 1,
            truncated: false,
        },
    )
    .expect("a preview");
    FileApprovalRequest::new(
        MutationOperation::Edit,
        FileApprovalIntent::Mutation,
        preview,
        FileApprovalScope::WorkspaceFiles,
    )
}

fn about_a_file(id: u64, label: &str) -> PermissionRequest {
    PermissionRequest::new(id, label)
        .expect("a request")
        .about_a_file(a_file_request())
        .expect("a file request")
}

#[test]
fn asking_again_is_not_asking_something_else() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(&tracer, Some(about_a_file(0, "edit_file note.txt"))));

    let policy = prompt.amendment_policy();
    prompt
        .decision_mut()
        .apply(&tracer, Action::MoveChoice(MenuStep::Previous), policy, None);
    assert_eq!(prompt.decision().button(), 2);

    assert!(!prompt.sync_request(&tracer, Some(about_a_file(0, "edit_file note.txt"))));
    assert_eq!(prompt.decision().button(), 2);
}

#[test]
fn a_different_question_starts_the_answer_over() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(&tracer, Some(about_a_file(0, "edit_file note.txt"))));
    let policy = prompt.amendment_policy();
    prompt
        .decision_mut()
        .apply(&tracer, Action::MoveChoice(MenuStep::Previous), policy, None);

    let command = PermissionRequest::new(0, "shell.run npm test")
        .expect("a request")
        .about_a_command("npm test");
    assert!(prompt.sync_request(&tracer, Some(command)));
    assert_eq!(
        prompt.request().map(PermissionRequest::label),
        Some("shell.run npm test")
    );
    assert!(prompt.request().and_then(PermissionRequest::file).is_none());
    assert_eq!(prompt.decision().button(), 0);
}

#[test]
fn taking_the_question_down_twice_only_changes_anything_once() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(&tracer, Some(about_a_file(0, "edit_file note.txt"))));
    assert!(prompt.sync_request(&tracer, None));
    assert!(!prompt.is_active());
    assert!(!prompt.sync_request(&tracer, None));
}

/// Two requests can say the same thing and still be different questions.
#[test]
fn the_same_words_under_a_new_id_is_a_new_question() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(&tracer, Some(about_a_file(10, "file_mutation"))));
    let policy = prompt.amendment_policy();
    prompt
        .decision_mut()
        .apply(&tracer, Action::MoveChoice(MenuStep::Previous), policy, None);

    assert!(prompt.sync_request(&tracer, Some(about_a_file(11, "file_mutation"))));
    assert_eq!(prompt.request().map(PermissionRequest::id), Some(11));
    assert_eq!(prompt.decision().button(), 0);
}

#[test]
fn a_diff_belongs_to_the_question_it_was_computed_for() {
    let tracer = Tracer::disabled();
    let review = trogonai_harness_text::FileReview::new(b"", b"one\ntwo\n").expect("a review");
    let mut prompt = ApprovalPrompt::new();

    assert!(prompt.sync_request(&tracer, Some(about_a_file(10, "file_mutation"))));
    assert!(prompt.sync_review(Some(&review)));
    assert!(prompt.current_review().is_some());

    assert!(prompt.sync_request(&tracer, Some(about_a_file(11, "file_mutation"))));
    assert!(prompt.current_review().is_none());
}

#[test]
fn a_question_about_no_file_is_shown_no_diff() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    let command = PermissionRequest::new(21, "shell.run printf '%s' command-review")
        .expect("a request")
        .about_a_command("printf '%s' command-review");
    assert!(prompt.sync_request(&tracer, Some(command)));

    assert!(!prompt.sync_review(None));
    assert!(prompt.current_review().is_none());
}

#[test]
fn a_projection_reads_the_question_the_keyboard_and_the_diff_at_once() {
    let tracer = Tracer::disabled();
    let review = trogonai_harness_text::FileReview::new(b"", b"one\ntwo\n").expect("a review");
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.projection().is_none());

    assert!(prompt.sync_request(&tracer, Some(about_a_file(41, "edit_file note.txt"))));
    assert!(prompt.sync_review(Some(&review)));
    for action in [
        Action::Tab,
        Action::InsertAscii(b'y'),
        Action::MoveChoice(MenuStep::Previous),
        Action::Tab,
        Action::InsertAscii(b'n'),
    ] {
        let policy = prompt.amendment_policy();
        prompt.decision_mut().apply(&tracer, action, policy, None);
    }

    let projection = prompt.projection().expect("a question is up");
    assert_eq!(projection.request().id(), 41);
    assert_eq!(projection.request().label(), "edit_file note.txt");
    assert_eq!(projection.decision().button(), 2);
    assert!(projection.can_amend_selected());
    assert_eq!(projection.note_for(AmendedChoice::Allow), "y");
    assert_eq!(projection.note_for(AmendedChoice::Deny), "n");
    assert_eq!(projection.cursor_for(AmendedChoice::Allow), 1);
    assert_eq!(projection.cursor_for(AmendedChoice::Deny), 1);
    assert!(projection.review().is_some());
}

#[test]
fn a_rule_confirmation_is_refused_a_request_that_would_also_run_something() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    let event = rule_event();

    let runnable = PermissionRequest::new(3, "always allow edit_file").expect("a request");
    assert_eq!(
        prompt.sync_rule_management(&tracer, runnable, event.clone()),
        Err(RuleManagementRefusedError::NotConfirmationOnly)
    );

    let about_a_file = about_a_file(3, "always allow edit_file").confirming_only();
    assert_eq!(
        prompt.sync_rule_management(&tracer, about_a_file, event.clone()),
        Err(RuleManagementRefusedError::AboutAFile)
    );
    assert!(!prompt.is_active());

    let confirmation = PermissionRequest::new(3, "always allow edit_file")
        .expect("a request")
        .confirming_only();
    prompt
        .sync_rule_management(&tracer, confirmation, event)
        .expect("a rule to confirm");
    assert!(prompt.is_active());
    assert!(prompt.rule_management().is_some());
    assert_eq!(prompt.decision().offered().count(), 2);
}

#[test]
fn an_answered_question_leaves_no_rule_behind() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    let confirmation = PermissionRequest::new(4, "always allow edit_file")
        .expect("a request")
        .confirming_only();
    prompt
        .sync_rule_management(&tracer, confirmation, rule_event())
        .expect("a rule to confirm");

    prompt.clear_after_accepted_submission(&tracer);
    assert!(!prompt.is_active());
    assert!(prompt.rule_management().is_none());
    assert!(prompt.projection().is_none());
}
