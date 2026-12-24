//! Legacy execution bytes must retain their meaning when captured reviews are added.
#![allow(clippy::unwrap_used)]

use trogonai_harness_session::durable_turn::{durable_execution_json, parse_durable_execution};
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep};
use trogonai_harness_types::{
    CommittedFileKind, CommittedFileLine, CommittedFilePresentation, CommittedFileReview, DiffStat,
    PersistedToolResult, PersistedToolStatus, ToolCallId, ToolLifecycleId, ToolName, TurnId,
};

fn execution(captured: bool) -> ExecutionMemory {
    let call = ToolCallId::new("edit").unwrap();
    let mut presentation = CommittedFilePresentation::new(
        "file.txt",
        CommittedFileKind::Edited,
        vec![CommittedFileLine::addition(1, "new")],
        DiffStat::default(),
    )
    .from_call(ToolLifecycleId::new(TurnId::new(1), call.clone()));
    if captured {
        presentation.review_lines = Some(CommittedFileReview::Inline(vec![CommittedFileLine::addition(1, "new")]));
    }
    let mut result = PersistedToolResult::new(
        call,
        ToolName::new("edit_file").unwrap(),
        PersistedToolStatus::Success,
        "edited",
    );
    result.memory = result.memory.committing(presentation);
    ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            tool_results: vec![result],
            ..ToolExecutionStep::default()
        }],
        ..ExecutionMemory::default()
    }
}

#[test]
fn ordinary_execution_keeps_its_existing_schema() {
    let encoded = durable_execution_json(&execution(false));
    assert_eq!(encoded["schema_version"], 13);
    assert!(
        encoded["tool_steps"][0]["tool_results"][0]["committed_file_presentation"]
            .get("review_lines")
            .is_none()
    );
    assert!(parse_durable_execution(&encoded).is_ok());
}

#[test]
fn captured_review_execution_uses_a_distinct_schema() {
    let memory = execution(true);
    let encoded = durable_execution_json(&memory);
    assert_eq!(encoded["schema_version"], 14);
    assert_eq!(parse_durable_execution(&encoded).unwrap(), memory);
}

#[test]
fn an_old_schema_cannot_acquire_new_review_authority() {
    let mut encoded = durable_execution_json(&execution(true));
    encoded["schema_version"] = 13.into();
    assert!(parse_durable_execution(&encoded).is_err());
}
