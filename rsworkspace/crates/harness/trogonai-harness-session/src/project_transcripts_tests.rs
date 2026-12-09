use std::num::{NonZeroU64, NonZeroUsize};

use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::execution::{PersistedSteering, ToolExecutionStep};
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::id::{ToolCallId, ToolName};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{ModelId, ModelRecoveryAction, ModelRecoveryCause, ProviderId};

use super::*;
use crate::durable::DurableBytes;
use crate::durable_state::{
    DurableHistory, DurableSessionPreferences, ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState,
};
use crate::layout::WorkspaceRoot;
use crate::turn_authority::TurnAuthority;

fn call_id(raw: &str) -> ToolCallId {
    ToolCallId::new(raw).expect("a call id")
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

fn state(history: Vec<HistoryTurn>) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new("earlier").expect("a session name"),
        WorkspaceRoot::new("/projects/ledger").expect("an absolute root"),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences::new(ModelId::new("some/model").expect("a model name")),
    );
    state.history = DurableHistory::new(history);
    state
}

fn ran_tests() -> ExecutionMemory {
    ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: Some("Running the tests.".to_owned()),
            tool_calls: vec![ToolCall::local(
                call_id("c1"),
                tool("run_command"),
                r#"{"command":"pytest"}"#.to_owned(),
            )],
            tool_results: vec![PersistedToolResult::new(
                call_id("c1"),
                tool("run_command"),
                PersistedToolStatus::Success,
                "3 passed",
            )],
            ..ToolExecutionStep::default()
        }],
        steering: vec![PersistedSteering::new("also keep misc last", 1)],
        ..ExecutionMemory::default()
    }
}

fn checkpoint(user: &str, said: &str) -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(2).expect("two"),
        user: UserTurn::new(user),
        assistant_source: DurableBytes::new(said),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::RetryingRequest,
        tool_state: RecoveryToolState::Uncertain,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("some/model").expect("a model name")),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 0, false)
            .expect("a budget that adds up"),
    }
}

fn said(turn: &TranscriptTurn) -> Vec<(Speaker, &str)> {
    turn.entries
        .iter()
        .map(|entry| (entry.speaker.clone(), entry.text.as_str()))
        .collect()
}

#[test]
fn an_answered_turn_keeps_the_users_words_the_work_and_the_answer_in_order() {
    let mut answered = AssistantHistoryTurn::new(UserTurn::new("Exit with 3 on user errors."), "Done.");
    answered.execution = ran_tests();

    let transcript = transcript_of(&state(vec![HistoryTurn::from(answered)]));

    assert_eq!(transcript.id.as_str(), "earlier");
    assert_eq!(transcript.turns.len(), 1);
    assert!(!transcript.turns[0].cut_off);
    assert_eq!(
        said(&transcript.turns[0]),
        vec![
            (Speaker::User, "Exit with 3 on user errors."),
            (Speaker::Assistant, "Running the tests."),
            (Speaker::ToolCall("run_command".to_owned()), r#"{"command":"pytest"}"#),
            (Speaker::ToolResult("run_command".to_owned()), "3 passed"),
            (Speaker::User, "also keep misc last"),
            (Speaker::Assistant, "Done."),
        ]
    );
    assert_eq!(
        transcript.turns[0].user_words().collect::<Vec<_>>(),
        vec!["Exit with 3 on user errors.", "also keep misc last"]
    );
}

#[test]
fn a_turn_the_session_died_in_is_kept_from_its_last_checkpoint() {
    let mut state = state(vec![HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new("first"),
        "ok",
    ))]);
    state.recovery_checkpoint = Some(checkpoint("My accountant is Priya.", "Noted, starting"));

    let transcript = transcript_of(&state);

    assert_eq!(transcript.turns.len(), 2);
    assert!(transcript.turns[1].cut_off);
    assert_eq!(
        said(&transcript.turns[1]),
        vec![
            (Speaker::User, "My accountant is Priya."),
            (Speaker::Assistant, "Noted, starting"),
        ]
    );
}

#[test]
fn a_stopped_turn_is_marked_cut_off_and_keeps_what_the_user_asked() {
    let stopped = InterruptedHistoryTurn::cancelled(UserTurn::new("never edit legacy/"));

    let transcript = transcript_of(&state(vec![HistoryTurn::from(stopped)]));

    assert!(transcript.turns[0].cut_off);
    assert_eq!(said(&transcript.turns[0]), vec![(Speaker::User, "never edit legacy/")]);
}

#[test]
fn empty_words_are_left_out() {
    let state = state(vec![HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new("hi"),
        "  ",
    ))]);

    assert_eq!(said(&transcript_of(&state).turns[0]), vec![(Speaker::User, "hi")]);
}

#[test]
fn a_transcript_carries_when_the_session_was_last_written() {
    let mut state = state(vec![HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new("hi"),
        "ok",
    ))]);
    state.updated_at = UnixMillis::new(1_700_000_500_000);

    let transcript = transcript_of(&state);

    assert_eq!(transcript.created_at, UnixMillis::new(1_700_000_000_000));
    assert_eq!(transcript.updated_at, UnixMillis::new(1_700_000_500_000));
}
