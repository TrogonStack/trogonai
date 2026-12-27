use trogonai_harness_contracts::mutation::MutationOperation;
use trogonai_harness_text::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_types::{ToolCallId, ToolLifecycleId, TurnId, UnixMillis};

use super::{ApplyRejection, ApplyRejectionReason, ApplyResult, ChangeTrackerHandoff, CommittedFileHandoff};

fn preview() -> FileChangePreview<String> {
    FileChangePreview::new(
        PreviewPath::new("src/main.rs".to_owned(), 4, false).expect("a path with a basename"),
        vec![PreviewRow::Addition {
            new_line: Some(1),
            text: "fn main() {}".to_owned(),
        }],
        PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("rows that agree with the summary")
}

fn tracker() -> ChangeTrackerHandoff {
    ChangeTrackerHandoff {
        operation: MutationOperation::Write,
        raw_path: "src/main.rs".to_owned(),
        previous_content: None,
        committed_content: trogonai_harness_types::ContentHash::of(b"fn main() {}\n"),
        committed_at: UnixMillis::new(1_700_000_000_000),
    }
}

#[test]
fn a_commit_starts_without_the_view_nobody_asked_for() {
    let mut handoff = CommittedFileHandoff::new(preview(), tracker());
    assert!(handoff.full_view().is_none());

    let lifecycle = ToolLifecycleId::new(TurnId::new(3), ToolCallId::new("r-call").expect("a call id"));
    handoff.attach_full_view("fn main() {}\n", lifecycle.clone());

    let full_view = handoff.full_view().expect("the view that was just attached");
    assert_eq!(full_view.after_content, "fn main() {}\n");
    assert_eq!(full_view.lifecycle_id, lifecycle);
}

#[test]
fn an_apply_answers_exactly_one_of_the_two_questions() {
    let committed = ApplyResult::Committed(Box::new(CommittedFileHandoff::new(preview(), tracker())));
    assert!(committed.committed().is_some());
    assert!(committed.rejection().is_none());

    let rejected = ApplyResult::Rejected(ApplyRejection::new(ApplyRejectionReason::StalePreimage));
    assert!(rejected.committed().is_none());
    assert_eq!(
        rejected.rejection().expect("a rejection").reason,
        ApplyRejectionReason::StalePreimage
    );
}

#[test]
fn a_rejection_that_cleaned_up_after_itself_says_so() {
    let rejection = ApplyRejection::new(ApplyRejectionReason::IoFailure);
    assert!(rejection.created_parent_residue.is_empty());
}
