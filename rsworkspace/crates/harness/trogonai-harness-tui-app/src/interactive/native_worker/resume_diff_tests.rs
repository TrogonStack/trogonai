//! Tests for native worker resume diffs.

use futures_executor::block_on;
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_types::lifecycle_id::{ToolLifecycleId, TurnId};
use trogonai_harness_types::{
    CommittedFileKind, CommittedFileLine, CommittedFilePresentation, DiffStat, ToolCall, ToolCallId, ToolName,
};

use super::*;

fn capability() -> SessionChildCapability {
    block_on(SessionChildCapability::init(
        MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR),
        "/session".to_owned(),
        trogonai_harness_session::child_store::Mode::Writable,
    ))
    .expect("an in-memory capability")
}

fn edit_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("edit-call").expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        r#"{"path":"src/large.rs"}"#.to_owned(),
    )
}

fn successful_result(committed: CommittedFilePresentation) -> PersistedToolResult {
    let mut result = PersistedToolResult::new(
        ToolCallId::new("edit-call").expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "edited".to_owned(),
    );
    result.memory = trogonai_harness_types::ToolResultMemory::inline(6, 6, false).committing(committed);
    result
}

fn presentation_with(
    previous: Option<CommittedFileContent>,
    after: Option<CommittedFileContent>,
) -> CommittedFilePresentation {
    CommittedFilePresentation {
        review_lines: None,
        path: "src/large.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::addition(1, "changed")],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: previous,
        after_content: after,
        lifecycle_id: Some(ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new("edit-call").expect("a call id"),
        )),
    }
}

fn large_text(byte: u8, len: usize) -> String {
    String::from_utf8(vec![byte; len]).expect("ascii bytes are valid utf-8")
}

#[test]
fn a_call_that_did_not_commit_a_file_carries_no_diff() {
    let mut artifacts = capability();
    let call = ToolCall::local(
        ToolCallId::new("read-call").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        r#"{"path":"src/large.rs"}"#.to_owned(),
    );
    let result = PersistedToolResult::new(
        ToolCallId::new("read-call").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "read".to_owned(),
    );

    let diff = block_on(resolve_committed_file_diff(&mut artifacts, &call, &result));

    assert!(diff.is_none());
}

#[test]
fn an_inline_committed_file_renders_a_full_diff_on_resume() {
    let mut artifacts = capability();
    let call = edit_call();
    let presentation = presentation_with(
        Some(CommittedFileContent::inline("before")),
        Some(CommittedFileContent::inline("after")),
    );
    let result = successful_result(presentation);

    let diff = block_on(resolve_committed_file_diff(&mut artifacts, &call, &result))
        .expect("a committed write_file/edit_file call carries a diff");

    assert!(
        diff.full.is_some(),
        "an inline snapshot captured beside the change renders its full diff immediately"
    );
}

#[test]
fn a_spilled_committed_file_snapshot_expands_to_a_full_diff_on_resume() {
    let mut artifacts = capability();
    let call = edit_call();
    let after = large_text(b'a', 32 * 1024);
    let presentation = presentation_with(
        Some(CommittedFileContent::inline("before")),
        Some(CommittedFileContent::inline(after.clone())),
    );
    let mut turn = HistoryTurn::Assistant(Box::new(trogonai_harness_types::AssistantHistoryTurn::new(
        trogonai_harness_types::UserTurn::new("edit"),
        "",
    )));
    let HistoryTurn::Assistant(assistant) = &mut turn else {
        unreachable!("just constructed as an assistant turn")
    };
    assistant.execution.tool_steps = vec![trogonai_harness_types::ToolExecutionStep {
        tool_results: vec![successful_result(presentation)],
        ..trogonai_harness_types::ToolExecutionStep::default()
    }];
    block_on(
        trogonai_harness_session::execution_externalization::externalize_conversation_turn_results(
            &mut turn,
            Some(&mut artifacts),
            false,
        ),
    )
    .expect("spilling a large snapshot does not fail");
    let HistoryTurn::Assistant(spilled) = &turn else {
        unreachable!("stayed an assistant turn")
    };
    let presentation = spilled.execution.tool_steps[0].tool_results[0]
        .memory
        .committed_file()
        .expect("the committed file presentation survives externalization")
        .clone();
    assert!(
        presentation
            .after_content
            .as_ref()
            .and_then(CommittedFileContent::as_inline)
            .is_none(),
        "the after content must actually be spilled for this test to prove expansion"
    );
    let result = successful_result(presentation);

    let diff = block_on(resolve_committed_file_diff(&mut artifacts, &call, &result))
        .expect("a committed edit_file call carries a diff");

    let full = diff
        .full
        .expect("resolving the spilled snapshot unlocks the full diff, not just the preview");
    let rendered_a_bytes = full.content().iter().filter(|byte| **byte == b'a').count();
    assert_eq!(
        rendered_a_bytes,
        after.len(),
        "the expanded full diff must carry every byte of the resolved after-content, not a bounded preview"
    );
}

#[test]
fn a_missing_spilled_snapshot_degrades_to_preview_only_without_failing() {
    let mut artifacts = capability();
    let call = edit_call();
    let never_written = CommittedFileContent::spilled(
        "diff-before-deadbeefdeadbeef.txt",
        10,
        trogonai_harness_types::ContentHash::of(b"anything"),
        "preview still here",
    );
    let presentation = presentation_with(Some(never_written), Some(CommittedFileContent::inline("after")));
    let result = successful_result(presentation);

    let diff = block_on(resolve_committed_file_diff(&mut artifacts, &call, &result))
        .expect("resume must still render a bounded preview when expansion fails");

    assert!(
        !diff.preview.is_empty(),
        "the bounded preview keeps rendering even though the full diff could not expand"
    );
}

/// Resolves two different spilled snapshots over the same artifact store
/// one after another and checks each resolution reflects only its own
/// call's content.
///
/// Matches upstream's bound exactly: `preparePersistedFileDiff` keeps no state between calls, so there is no cache at this boundary for a reset or rebind to invalidate.
#[test]
fn resolving_two_different_spilled_snapshots_in_sequence_never_mixes_their_content() {
    let mut artifacts = capability();

    let mut first_turn = spill_turn(1, "first-call", b'p');
    let mut second_turn = spill_turn(2, "second-call", b'q');
    block_on(
        trogonai_harness_session::execution_externalization::externalize_conversation_turn_results(
            &mut first_turn,
            Some(&mut artifacts),
            false,
        ),
    )
    .expect("spilling the first snapshot does not fail");
    block_on(
        trogonai_harness_session::execution_externalization::externalize_conversation_turn_results(
            &mut second_turn,
            Some(&mut artifacts),
            false,
        ),
    )
    .expect("spilling the second snapshot does not fail");

    let (first_call, first_result) = call_and_result(&first_turn);
    let (second_call, second_result) = call_and_result(&second_turn);

    let first_diff = block_on(resolve_committed_file_diff(&mut artifacts, first_call, first_result))
        .and_then(|diff| diff.full)
        .expect("the first call resolves its own full diff");
    let second_diff = block_on(resolve_committed_file_diff(&mut artifacts, second_call, second_result))
        .and_then(|diff| diff.full)
        .expect("the second call resolves its own full diff");

    assert_eq!(
        first_diff.content().iter().filter(|byte| **byte == b'p').count(),
        32 * 1024,
        "the first call's resolution must carry every byte of its own content"
    );
    assert_eq!(
        first_diff.content().iter().filter(|byte| **byte == b'q').count(),
        0,
        "the first call's resolution must carry none of the second call's content"
    );
    assert_eq!(
        second_diff.content().iter().filter(|byte| **byte == b'q').count(),
        32 * 1024,
        "the second call's resolution must carry every byte of its own content"
    );
    assert_eq!(
        second_diff.content().iter().filter(|byte| **byte == b'p').count(),
        0,
        "the second call's resolution must carry none of the first call's content, \
             proving the first resolution was not cached and replayed here"
    );

    let first_diff_again = block_on(resolve_committed_file_diff(&mut artifacts, first_call, first_result))
        .and_then(|diff| diff.full)
        .expect("re-resolving the first call still succeeds");
    assert_eq!(
        first_diff_again.content().iter().filter(|byte| **byte == b'p').count(),
        32 * 1024,
        "re-resolving the first call after resolving a second one still reflects \
             the first call's own content, not whatever was resolved in between"
    );
}

fn spill_turn(turn_number: u64, call_id: &str, byte: u8) -> HistoryTurn {
    let after = String::from_utf8(vec![byte; 32 * 1024]).expect("ascii bytes are valid utf-8");
    let presentation = CommittedFilePresentation {
        review_lines: None,
        path: "src/large.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::addition(1, "changed")],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: Some(CommittedFileContent::inline("before")),
        after_content: Some(CommittedFileContent::inline(after)),
        lifecycle_id: Some(ToolLifecycleId::new(
            TurnId::new(turn_number),
            ToolCallId::new(call_id).expect("a call id"),
        )),
    };
    let mut result = PersistedToolResult::new(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "edited".to_owned(),
    );
    result.memory = trogonai_harness_types::ToolResultMemory::inline(6, 6, false).committing(presentation);
    let call = ToolCall::local(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        r#"{"path":"src/large.rs"}"#.to_owned(),
    );
    let mut turn = trogonai_harness_types::AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("edit"), "");
    turn.execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![call],
            vec![result],
        ));
    HistoryTurn::Assistant(Box::new(turn))
}

fn call_and_result(turn: &HistoryTurn) -> (&ToolCall, &PersistedToolResult) {
    let HistoryTurn::Assistant(assistant) = turn else {
        unreachable!("spill_turn always returns an assistant turn")
    };
    let step = &assistant.execution.tool_steps[0];
    (&step.tool_calls[0], &step.tool_results[0])
}
