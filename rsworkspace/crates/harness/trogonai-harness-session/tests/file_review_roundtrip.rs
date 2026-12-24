//! Both saved presentation shapes survive the public conversation codec.
#![allow(clippy::panic, clippy::unwrap_used)]

use trogonai_harness_session::conversation_event::{
    ArtifactCompleteness, ConversationEnvelope, ConversationEvent, ConversationToolResult,
    decode_conversation_envelope, encode_conversation_frame,
};
use trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use trogonai_harness_types::{
    CommittedFileContent, CommittedFileKind, CommittedFileLine, CommittedFilePresentation, DiffStat, ToolCallId,
    ToolLifecycleId, TurnId,
};

#[test]
fn a_conversation_tool_result_keeps_its_committed_file_presentation() {
    for captured in 0..3 {
        let mut presentation = CommittedFilePresentation::new(
            "file.txt",
            CommittedFileKind::Edited,
            vec![CommittedFileLine::addition(2, "new")],
            DiffStat {
                additions: 1,
                deletions: 1,
            },
        )
        .from_call(ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("edit").unwrap()));
        if captured == 1 {
            presentation.review_lines = Some(trogonai_harness_types::CommittedFileReview::Inline(vec![
                CommittedFileLine::deletion(2, "old"),
                CommittedFileLine::addition(2, "new"),
            ]));
        } else if captured == 2 {
            presentation.review_lines = Some(trogonai_harness_types::CommittedFileReview::Artifact(
                trogonai_harness_types::CommittedFileReviewArtifact {
                    handle: "diff-review-retained.txt".into(),
                    length: 4096,
                    digest: trogonai_harness_types::ContentHash::of(b"retained rows"),
                },
            ));
        } else {
            presentation.previous_content = Some(CommittedFileContent::inline("old\n"));
            presentation.after_content = Some(CommittedFileContent::inline("new\n"));
        }
        let envelope = ConversationEnvelope {
            compatibility_usage_totals: None,
            schema_version: CONVERSATION_SCHEMA_VERSION,
            seq: 1,
            timestamp_ms: 1,
            event: ConversationEvent::ToolResult(Box::new(ConversationToolResult {
                call_id: "edit".into(),
                tool_name: "edit_file".into(),
                status: trogonai_harness_types::PersistedToolStatus::Success,
                artifact_ref: "result.txt".into(),
                tool_image_handle: None,
                output_fragments: vec![],
                output_bytes: Some(0),
                stored_bytes: 0,
                completeness: ArtifactCompleteness::Complete,
                preview: None,
                provider_native: false,
                review_feedback: false,
                created_at_ms: 1,
                permission_feedback: vec![],
                committed_file_presentation: Some(presentation.clone()),
                command_replay_ref: None,
                command_replay_bytes: None,
                command_process_presentation: None,
                terminal_action_presentation: None,
            })),
        };
        let encoded = encode_conversation_frame(&envelope).unwrap();
        let ConversationEvent::ToolResult(result) = decode_conversation_envelope(&encoded).unwrap().event else {
            panic!("a tool result");
        };
        assert_eq!(result.committed_file_presentation, Some(presentation));
    }
}
