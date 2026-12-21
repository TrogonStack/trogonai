//! Complete reviews must remain recoverable without enlarging session frames.
#![allow(clippy::panic, clippy::unwrap_used)]

use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::execution_externalization::externalize_conversation_turn_results;
use trogonai_harness_types::execution::{ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{
    CommittedFileKind, CommittedFileLine, CommittedFilePresentation, DiffStat, PersistedToolResult,
    PersistedToolStatus, ToolCallId, ToolLifecycleId, ToolName, TurnId,
};

#[test]
fn large_review_rows_stay_out_of_the_session_frame() {
    futures_executor::block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR),
            "/session",
            ChildMode::Writable,
        )
        .await
        .unwrap();
        let call = ToolCallId::new("edit").unwrap();
        let mut presentation = CommittedFilePresentation::new(
            "large.txt",
            CommittedFileKind::Edited,
            vec![CommittedFileLine::notice("preview")],
            DiffStat::default(),
        )
        .from_call(ToolLifecycleId::new(TurnId::new(1), call.clone()));
        presentation.review_lines = Some(trogonai_harness_types::CommittedFileReview::Inline(vec![
            CommittedFileLine::addition(1, "a".repeat(128 * 1024)),
        ]));
        let mut result = PersistedToolResult::new(
            call,
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited",
        );
        result.memory = result.memory.committing(presentation);
        let mut entry = AssistantHistoryTurn::new(UserTurn::new("edit"), "done");
        entry.execution.tool_steps.push(ToolExecutionStep {
            tool_results: vec![result],
            ..ToolExecutionStep::default()
        });
        let mut turn = HistoryTurn::Assistant(Box::new(entry));
        externalize_conversation_turn_results(&mut turn, Some(&mut capability), false)
            .await
            .unwrap();
        let HistoryTurn::Assistant(entry) = &turn else {
            unreachable!()
        };
        let saved = entry.execution.tool_steps[0].tool_results[0]
            .memory
            .committed_file()
            .unwrap();
        let bytes = serde_json::to_vec(saved).unwrap();
        assert!(bytes.len() < 16 * 1024, "review kept {} bytes inline", bytes.len());
        let review = saved.review_lines.as_ref().unwrap();
        let loaded = trogonai_harness_session::execution_externalization::resolve_committed_file_review_for_resume(
            &mut capability,
            review,
        )
        .await
        .unwrap();
        assert_eq!(loaded, vec![CommittedFileLine::addition(1, "a".repeat(128 * 1024))]);
        let trogonai_harness_types::CommittedFileReview::Artifact(artifact) = review else {
            panic!("large review must be retained beside the log");
        };
        for changed in [
            trogonai_harness_types::CommittedFileReviewArtifact {
                length: artifact.length + 1,
                ..artifact.clone()
            },
            trogonai_harness_types::CommittedFileReviewArtifact {
                digest: trogonai_harness_types::ContentHash::of(b"other"),
                ..artifact.clone()
            },
            trogonai_harness_types::CommittedFileReviewArtifact {
                handle: "result-other.txt".into(),
                ..artifact.clone()
            },
            trogonai_harness_types::CommittedFileReviewArtifact {
                handle: "diff-review-missing.txt".into(),
                ..artifact.clone()
            },
        ] {
            assert!(
                trogonai_harness_session::execution_externalization::resolve_committed_file_review_for_resume(
                    &mut capability,
                    &trogonai_harness_types::CommittedFileReview::Artifact(changed),
                )
                .await
                .is_none()
            );
        }
    });
}
