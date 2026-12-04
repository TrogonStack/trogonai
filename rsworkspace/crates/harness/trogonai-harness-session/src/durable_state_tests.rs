use std::num::{NonZeroU64, NonZeroUsize};

use trogonai_harness_types::ExecutionMemory;

use super::*;

fn model() -> ModelId {
    ModelId::new("anthropic/claude-opus-4").expect("a model name")
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn state() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("01HZ").expect("a session name"),
        root(),
        UnixMillis::new(1_700_000_000_000),
        DurableSessionPreferences::new(model()),
    )
}

fn turn(text: &str) -> HistoryTurn {
    HistoryTurn::from(trogonai_harness_types::AssistantHistoryTurn::new(
        UserTurn::new(text),
        "answered",
    ))
}

fn checkpoint() -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(4).expect("a turn id"),
        user: UserTurn::new("keep going"),
        assistant_source: DurableBytes::new("as far as it got"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::Uncertain,
        authority: crate::turn_authority::TurnAuthority::new(trogonai_harness_types::ProviderId::Gateway, model()),
        requested_fast_mode: true,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("three")),
    }
}

#[test]
fn a_cut_off_turn_borrows_only_the_user_and_partial_response() {
    let interrupted = checkpoint().interrupted_turn();
    let HistoryTurn::Interrupted(entry) = interrupted else {
        panic!("a checkpoint becomes an interrupted turn");
    };
    assert_eq!(entry.user.text, "keep going");
    assert_eq!(entry.assistant.as_deref(), Some("as far as it got"));
    assert_eq!(entry.terminal_reason, InterruptedTerminalReason::Failed);
    assert!(entry.tool_call.is_none());
}

#[test]
fn a_cut_off_turn_with_no_partial_response_borrows_the_user_alone() {
    let mut checkpoint = checkpoint();
    checkpoint.assistant_source = DurableBytes::default();
    let HistoryTurn::Interrupted(entry) = checkpoint.interrupted_turn() else {
        panic!("a checkpoint becomes an interrupted turn");
    };
    assert!(entry.assistant.is_none());
}

#[test]
fn a_superseded_turn_keeps_the_prompt_and_answers_the_call_that_was_running() {
    let mut checkpoint = checkpoint();
    let call = trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("call-1").expect("a call id"),
        trogonai_harness_types::ToolName::new("shell").expect("a tool name"),
        "{}".to_owned(),
    );
    checkpoint
        .execution
        .tool_steps
        .push(trogonai_harness_types::ToolExecutionStep::new(vec![call], Vec::new()).said("Running it."));
    let HistoryTurn::Interrupted(entry) = checkpoint.superseded_turn() else {
        panic!("a superseded checkpoint becomes an interrupted turn");
    };
    assert_eq!(entry.user.text, "keep going");
    assert_eq!(entry.terminal_reason, InterruptedTerminalReason::Failed);
    let step = &entry.execution.tool_steps[0];
    assert_eq!(step.assistant.as_deref(), Some("Running it."));
    let result = step
        .result_for(&trogonai_harness_types::ToolCallId::new("call-1").expect("a call id"))
        .expect("the running call is answered");
    assert_eq!(result.output, crate::turn::INTERRUPTED_TOOL_OUTPUT);
    assert_eq!(result.status, trogonai_harness_types::PersistedToolStatus::Failure);
}

#[test]
fn a_superseded_turn_leaves_out_text_the_model_only_partly_streamed() {
    let HistoryTurn::Interrupted(entry) = checkpoint().superseded_turn() else {
        panic!("a superseded checkpoint becomes an interrupted turn");
    };
    assert!(entry.assistant.is_none());
    assert!(entry.tool_call.is_none());
}

#[test]
fn a_superseded_turn_keeps_a_result_the_call_already_recorded() {
    let mut checkpoint = checkpoint();
    let id = trogonai_harness_types::ToolCallId::new("call-1").expect("a call id");
    let name = trogonai_harness_types::ToolName::new("read").expect("a tool name");
    checkpoint
        .execution
        .tool_steps
        .push(trogonai_harness_types::ToolExecutionStep::new(
            vec![trogonai_harness_types::ToolCall::local(
                id.clone(),
                name.clone(),
                "{}".to_owned(),
            )],
            vec![trogonai_harness_types::PersistedToolResult::new(
                id.clone(),
                name,
                trogonai_harness_types::PersistedToolStatus::Success,
                "contents",
            )],
        ));
    let HistoryTurn::Interrupted(entry) = checkpoint.superseded_turn() else {
        panic!("a superseded checkpoint becomes an interrupted turn");
    };
    let step = &entry.execution.tool_steps[0];
    assert_eq!(step.tool_results.len(), 1);
    assert_eq!(step.result_for(&id).expect("recorded").output, "contents");
}

#[test]
fn a_session_starts_in_the_project_it_was_started_in() {
    let state = state();
    assert_eq!(state.origin_workspace_root, state.workspace_root);
    assert_eq!(state.created_at, state.updated_at);
    assert!(state.history.is_empty());
    assert!(state.validate().is_ok());
}

#[test]
fn a_session_stamped_before_the_epoch_is_not_a_session_trogonai_wrote() {
    let mut started_before = state();
    started_before.created_at = UnixMillis::new(-1);
    assert_eq!(started_before.validate(), Err(SessionFormatError::Malformed));

    let mut written_before = state();
    written_before.updated_at = UnixMillis::new(-1);
    assert_eq!(written_before.validate(), Err(SessionFormatError::Malformed));
}

#[test]
fn a_model_name_that_could_not_be_sent_as_it_is_spelled_is_refused() {
    let mut state = state();
    state.preferences.model = ModelId::new(" anthropic/claude-opus-4").expect("a model name");
    assert_eq!(state.validate(), Err(SessionFormatError::Malformed));
}

#[test]
fn the_model_a_cut_off_turn_was_routed_to_is_held_to_the_same_spelling() {
    let mut state = state();
    state.recovery_checkpoint = Some(RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::MIN,
        user: UserTurn::new("hello"),
        assistant_source: DurableBytes::new("partial"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::ResponseInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::None,
        authority: crate::turn_authority::TurnAuthority::new(
            trogonai_harness_types::ProviderId::Gateway,
            trogonai_harness_types::ModelId::new("anthropic/claude-opus-4\n").expect("a model name"),
        ),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::MIN),
    });
    assert_eq!(state.validate(), Err(SessionFormatError::Malformed));
}

#[test]
fn a_turn_cannot_be_written_down_as_having_spent_more_attempts_than_it_had() {
    let two = NonZeroUsize::new(2).expect("two");
    assert!(ProviderAttempts::restored(two, 3, false).is_none());
    assert!(ProviderAttempts::restored(two, 2, false).is_some());
}

#[test]
fn an_attempt_cannot_be_held_out_when_there_is_none_left_to_spend() {
    let two = NonZeroUsize::new(2).expect("two");
    assert!(ProviderAttempts::restored(two, 2, true).is_none());
    assert!(ProviderAttempts::restored(two, 1, true).is_some());
}

#[test]
fn a_fresh_budget_has_spent_nothing_and_holds_nothing_out() {
    let attempts = ProviderAttempts::new(NonZeroUsize::new(3).expect("three"));
    assert_eq!(attempts.consumed(), 0);
    assert_eq!(attempts.remaining(), 3);
    assert!(!attempts.outstanding_reservation());
    assert_eq!(attempts.max().get(), 3);
}

#[test]
fn a_compaction_moves_what_the_model_sees_without_dropping_what_was_said() {
    let mut history = DurableHistory::new(vec![turn("first"), turn("second")]);
    assert_eq!(history.context().len(), 2);
    assert!(history.start_context_at(1));
    assert_eq!(history.len(), 2);
    assert_eq!(history.context().len(), 1);
    assert_eq!(history.context_start(), 1);
}

#[test]
fn the_model_cannot_be_shown_a_view_that_starts_after_the_last_turn() {
    let mut history = DurableHistory::new(vec![turn("first")]);
    assert!(!history.start_context_at(2));
    assert_eq!(history.context_start(), 0);
    assert!(history.start_context_at(1));
    assert!(history.context().is_empty());
    assert!(DurableHistory::restored(vec![turn("first")], 2).is_none());
    assert!(DurableHistory::restored(vec![turn("first")], 1).is_some());
}

#[test]
fn a_turn_recorded_after_a_compaction_is_one_the_model_sees() {
    let mut history = DurableHistory::new(vec![turn("first")]);
    assert!(history.start_context_at(1));
    history.push(turn("second"));
    assert_eq!(history.context().len(), 1);
    assert_eq!(history.into_turns().len(), 2);
}

#[test]
fn what_was_written_is_measured_by_its_length_and_its_digest() {
    let summary = EncodeSummary::of(b"{\"id\":\"01HZ\"}");
    assert_eq!(summary.encoded_bytes, 13);
    assert_eq!(summary.digest, ContentHash::of(b"{\"id\":\"01HZ\"}"));
    assert_ne!(summary.digest, ContentHash::of(b""));
}

#[test]
fn nothing_is_left_out_of_a_read_unless_a_caller_says_so() {
    let limits = DecodeLimits::default();
    assert_eq!(limits.max_history_turns, usize::MAX);
    assert_eq!(limits.max_value_bytes, usize::MAX / 2);
}
