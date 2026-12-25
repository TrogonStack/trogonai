//! A saved small edit costs the size of its review, not two complete files.

#![allow(clippy::unwrap_used)]

use trogonai_harness_agent::runtime_execution_memory::capture_committed_file_presentation;
use trogonai_harness_contracts::mutation::MutationOperation;
use trogonai_harness_text::{
    FileChangeFullView, FileChangePreview, FormatStyles, PreviewPath, PreviewRow, PreviewSummary,
    format_change_full_diff, format_persisted_change_payload,
};
use trogonai_harness_tooling::mutation_apply::{ChangeTrackerHandoff, CommittedFileHandoff};
use trogonai_harness_types::{CommittedFilePresentation, ToolCallId, ToolLifecycleId, TurnId, UnixMillis};

#[test]
fn a_saved_single_line_edit_of_a_large_file_keeps_only_its_review_rows() {
    let before: String = (0..50_000)
        .map(|n| format!("entry {n:05}: unchanged package resolution data\n"))
        .collect();
    let after = before.replace("entry 25000: unchanged", "entry 25000: updated");
    let preview = FileChangePreview::new(
        PreviewPath::new("lock.txt".to_owned(), 0, false).unwrap(),
        vec![
            PreviewRow::Deletion {
                old_line: Some(25_001),
                text: "entry 25000: unchanged package resolution data".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(25_001),
                text: "entry 25000: updated package resolution data".to_owned(),
            },
        ],
        PreviewSummary {
            additions: 1,
            deletions: 1,
            truncated: false,
        },
    )
    .unwrap();
    let lifecycle = ToolLifecycleId::new(TurnId::new(7), ToolCallId::new("edit").unwrap());
    let mut handoff = CommittedFileHandoff::new(
        preview,
        ChangeTrackerHandoff {
            operation: MutationOperation::Edit,
            raw_path: "/workspace/lock.txt".to_owned(),
            previous_content: Some(before.clone()),
            committed_content: trogonai_harness_types::ContentHash::of(after.as_bytes()),
            committed_at: UnixMillis::new(1),
        },
    );
    handoff.attach_full_view(after.clone(), lifecycle.clone());
    let captured = capture_committed_file_presentation(&handoff);
    let bytes = serde_json::to_vec(&captured).unwrap();
    assert!(bytes.len() < 64 * 1024, "small edit persisted {} bytes", bytes.len());
    assert!(captured.previous_content.is_none());
    assert!(captured.after_content.is_none());
    let reopened: CommittedFilePresentation = serde_json::from_slice(&bytes).unwrap();
    let restored = format_persisted_change_payload(&reopened, &FormatStyles::default())
        .unwrap()
        .full
        .unwrap();
    let live = format_change_full_diff(
        Some(before.as_bytes()),
        Some(FileChangeFullView {
            after_content: after.as_bytes(),
            lifecycle_id: &lifecycle,
        }),
        &FormatStyles::default(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(restored, live);
}
