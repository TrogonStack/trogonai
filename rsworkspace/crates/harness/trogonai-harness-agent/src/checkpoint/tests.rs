use std::sync::Arc;

use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_types::{ProviderResultFault, ToolCall, ToolCallId, ToolName};

use super::*;
use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::{CredentialAccountId, CredentialAuthority, CredentialSource, UserTurn};

fn model(name: &str) -> ModelId {
    ModelId::new(name).expect("a valid model id")
}

fn provider_executed_call(result: &str) -> ToolCall {
    ToolCall::provider_executed(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new("web_search").expect("a tool name"),
        "{}".to_owned(),
        result.to_owned(),
    )
}

fn local_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("z-call").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        "{}".to_owned(),
    )
}

#[test]
fn a_stream_that_showed_nothing_can_be_asked_again() {
    assert!(StreamProgress::default().is_replay_safe());
}

#[test]
fn text_somebody_already_read_cannot_be_asked_for_again() {
    let progress = StreamProgress {
        text_bytes: 1,
        ..StreamProgress::default()
    };
    assert!(!progress.is_replay_safe());
}

#[test]
fn a_restored_reply_does_not_make_the_current_attempt_unsafe_to_replay() {
    let progress = StreamProgress {
        text_bytes: 13,
        ..StreamProgress::default()
    };
    assert!(!progress.is_replay_safe());
    assert!(progress.is_attempt_replay_safe());
}

#[test]
fn text_the_current_attempt_streamed_cannot_be_asked_for_again() {
    let progress = StreamProgress {
        text_bytes: 13,
        attempt_text_bytes: 1,
        ..StreamProgress::default()
    };
    assert!(!progress.is_attempt_replay_safe());
}

#[test]
fn a_tool_that_already_started_cannot_be_asked_for_again() {
    let progress = StreamProgress {
        saw_tool_start: true,
        ..StreamProgress::default()
    };
    assert!(!progress.is_replay_safe());
}

#[test]
fn a_provider_tool_alone_does_not_make_the_stream_unsafe_to_replay() {
    let progress = StreamProgress {
        saw_provider_tool_start: true,
        ..StreamProgress::default()
    };
    assert!(progress.is_replay_safe());
}

#[test]
fn a_route_matches_the_selection_it_was_taken_from() {
    let route = RecoveryRoute::new(model("anthropic/claude"), true, true);
    assert!(!route.differs_from(&model("anthropic/claude"), true));
}

#[test]
fn a_selection_that_moved_is_no_longer_the_route_that_failed() {
    let route = RecoveryRoute::new(model("anthropic/claude"), true, true);
    assert!(route.differs_from(&model("openai/gpt"), true));
    assert!(route.differs_from(&model("anthropic/claude"), false));
}

#[test]
fn a_route_trogonai_gave_up_on_still_matches_what_the_person_asked_for() {
    let route = RecoveryRoute::new(model("anthropic/claude-fast"), true, false);
    assert!(!route.differs_from(&model("anthropic/claude-fast"), true));
}

#[test]
fn giving_up_on_the_fast_route_moves_the_turn_to_the_selected_model() {
    let mut route = RecoveryRoute::new(model("anthropic/claude-fast"), true, true);
    let changed = route.fall_back_from_fast(
        &model("anthropic/claude"),
        FailureCause::ProviderUnavailable,
        true,
        &Tracer::disabled(),
        TraceContext::default(),
    );
    assert!(changed);
    assert_eq!(route.model, model("anthropic/claude"));
    assert!(!route.fast_mode);
    assert!(route.requested_fast_mode);
}

#[test]
fn a_route_that_cannot_be_replayed_keeps_its_fast_model() {
    let mut route = RecoveryRoute::new(model("anthropic/claude-fast"), true, true);
    let changed = route.fall_back_from_fast(
        &model("anthropic/claude"),
        FailureCause::ProviderUnavailable,
        false,
        &Tracer::disabled(),
        TraceContext::default(),
    );
    assert!(!changed);
    assert_eq!(route.model, model("anthropic/claude-fast"));
    assert!(route.fast_mode);
}

#[test]
fn the_route_trogonai_left_behind_is_named_in_the_trace() {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    let mut route = RecoveryRoute::new(model("anthropic/claude-fast"), true, true);
    route.fall_back_from_fast(
        &model("anthropic/claude"),
        FailureCause::ProviderUnavailable,
        true,
        &tracer,
        TraceContext::default(),
    );
    let lines = sink.lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("recovery_fast_fallback"));
    assert!(lines[0].contains("failed_route=anthropic/claude-fast"));
    assert!(lines[0].contains("selected_model=anthropic/claude"));
}

#[test]
fn a_request_that_was_in_flight_counts_as_spent() {
    assert_eq!(RecoveryAttempts::new(10, 3).spent(), 3);
    assert_eq!(RecoveryAttempts::new(10, 3).reserving().spent(), 4);
}

#[test]
fn an_in_flight_request_cannot_take_the_budget_past_its_ceiling() {
    assert_eq!(RecoveryAttempts::new(4, 4).reserving().spent(), 4);
}

#[test]
fn a_budget_of_no_requests_still_allows_the_one_being_made() {
    assert_eq!(semantic_attempt_limit(0), 1);
    assert_eq!(semantic_attempt_limit(7), 7);
    assert_eq!(RecoveryAttempts::new(0, 0).restored().limit, 1);
}

#[test]
fn a_restored_budget_is_the_one_the_policy_reads() {
    let restored = RecoveryAttempts::new(6, 2).reserving().restored();
    assert_eq!(restored, AttemptState::new(3).with_limit(6));
    assert_eq!(restored.remaining(), 3);
}

#[test]
fn a_recorded_cause_reads_back_as_the_same_cause() {
    for cause in [
        FailureCause::TransportInterrupted,
        FailureCause::ResponseInterrupted,
        FailureCause::ResponseMalformed,
        FailureCause::ProviderUnavailable,
        FailureCause::RateLimited,
        FailureCause::SystemResumed,
        FailureCause::Authentication,
        FailureCause::RequestLimitReached,
    ] {
        assert_eq!(
            FailureCause::from_recovery_cause(ModelRecoveryCause::from(cause)),
            cause
        );
    }
}

#[test]
fn a_refused_response_is_recorded_as_a_provider_that_would_not_answer() {
    assert_eq!(
        ModelRecoveryCause::from(FailureCause::ContentFilter),
        ModelRecoveryCause::ProviderUnavailable
    );
}

#[test]
fn every_strategy_names_what_trogonai_is_doing_about_it() {
    assert_eq!(
        checkpoint_action(Some(Strategy::RetryRequest)),
        ModelRecoveryAction::RetryingRequest
    );
    assert_eq!(
        checkpoint_action(Some(Strategy::ContinueResponse)),
        ModelRecoveryAction::ContinuingResponse
    );
    assert_eq!(
        checkpoint_action(Some(Strategy::RegenerateTool)),
        ModelRecoveryAction::RegeneratingTool
    );
    assert_eq!(
        checkpoint_action(Some(Strategy::ContinueAfterConfirmedTool)),
        ModelRecoveryAction::ContinuingAfterTool
    );
    assert_eq!(
        checkpoint_action(Some(Strategy::ReconcileTool)),
        ModelRecoveryAction::ReconcilingTool
    );
    assert_eq!(checkpoint_action(Some(Strategy::Pause)), ModelRecoveryAction::Paused);
    assert_eq!(checkpoint_action(Some(Strategy::Stop)), ModelRecoveryAction::Paused);
}

#[test]
fn a_failure_with_no_strategy_yet_is_recorded_as_a_retry() {
    assert_eq!(checkpoint_action(None), ModelRecoveryAction::RetryingRequest);
}

#[test]
fn a_turn_that_said_something_before_it_broke_is_resumed_where_it_stopped() {
    let state = RecoveryState::recorded(
        FailureCause::TransportInterrupted,
        Some(Strategy::ContinueResponse),
        ToolEvidence::None,
        "half an answer",
        RecoveryRoute::new(model("anthropic/claude"), false, false),
        RecoveryAttempts::new(10, 1),
    );
    assert_eq!(state.strategy(), Some(Strategy::ContinueResponse));
    assert_eq!(state.failure_cause(), FailureCause::TransportInterrupted);
}

#[test]
fn a_turn_that_said_nothing_before_it_broke_is_asked_again() {
    let state = RecoveryState::recorded(
        FailureCause::TransportInterrupted,
        Some(Strategy::RetryRequest),
        ToolEvidence::None,
        "",
        RecoveryRoute::new(model("anthropic/claude"), false, false),
        RecoveryAttempts::new(10, 1),
    );
    assert_eq!(state.strategy(), Some(Strategy::RetryRequest));
}

#[test]
fn what_is_known_about_the_tool_decides_how_the_turn_resumes() {
    let of = |tool_state| {
        RecoveryState::recorded(
            FailureCause::TransportInterrupted,
            None,
            tool_state,
            "half an answer",
            RecoveryRoute::new(model("anthropic/claude"), false, false),
            RecoveryAttempts::new(10, 1),
        )
        .strategy()
    };
    assert_eq!(of(ToolEvidence::ProvenUnexecuted), Some(Strategy::RegenerateTool));
    assert_eq!(of(ToolEvidence::Confirmed), Some(Strategy::ContinueAfterConfirmedTool));
    assert_eq!(of(ToolEvidence::Uncertain), Some(Strategy::ReconcileTool));
}

#[test]
fn a_prompt_that_ran_out_of_requests_is_not_resumed() {
    let state = RecoveryState::recorded(
        FailureCause::RequestLimitReached,
        Some(Strategy::Stop),
        ToolEvidence::Confirmed,
        "half an answer",
        RecoveryRoute::new(model("anthropic/claude"), false, false),
        RecoveryAttempts::new(10, 10),
    );
    assert_eq!(state.strategy(), None);
}

#[test]
fn every_action_the_policy_asks_for_has_a_name_a_status_line_can_show() {
    assert_eq!(
        ModelRecoveryRequiredAction::from(RequiredAction::None),
        ModelRecoveryRequiredAction::None
    );
    assert_eq!(
        ModelRecoveryRequiredAction::from(RequiredAction::ContinueLater),
        ModelRecoveryRequiredAction::ContinueLater
    );
    assert_eq!(
        ModelRecoveryRequiredAction::from(RequiredAction::InspectUncertainTool),
        ModelRecoveryRequiredAction::InspectUncertainTool
    );
    assert_eq!(
        ModelRecoveryRequiredAction::from(RequiredAction::ChangeRequest),
        ModelRecoveryRequiredAction::ChangeRequest
    );
}

#[test]
fn a_tool_nobody_can_account_for_is_worth_a_look_before_carrying_on() {
    assert_eq!(
        paused_required_action(ToolEvidence::Uncertain),
        ModelRecoveryRequiredAction::InspectUncertainTool
    );
    for evidence in [
        ToolEvidence::None,
        ToolEvidence::ProvenUnexecuted,
        ToolEvidence::Confirmed,
    ] {
        assert_eq!(
            paused_required_action(evidence),
            ModelRecoveryRequiredAction::ContinueLater
        );
    }
}

#[test]
fn a_provider_run_tool_trogonai_would_have_accepted_is_confirmed() {
    let completion = ProviderCompletion {
        tool_calls: vec![provider_executed_call("done")],
        ..ProviderCompletion::default()
    };
    assert_eq!(
        recovery_tool_evidence(Some(&completion), StreamProgress::default()),
        ToolEvidence::Confirmed
    );
}

#[test]
fn a_provider_run_tool_trogonai_would_have_refused_is_uncertain() {
    let completion = ProviderCompletion {
        tool_calls: vec![provider_executed_call("done")],
        provider_result_fault: Some(ProviderResultFault::DuplicateResult),
        ..ProviderCompletion::default()
    };
    assert_eq!(
        recovery_tool_evidence(Some(&completion), StreamProgress::default()),
        ToolEvidence::Uncertain
    );
}

#[test]
fn a_call_trogonai_never_got_to_run_is_uncertain_once_the_provider_touched_it() {
    let completion = ProviderCompletion {
        tool_calls: vec![local_call(), provider_executed_call("done")],
        ..ProviderCompletion::default()
    };
    assert_eq!(
        recovery_tool_evidence(Some(&completion), StreamProgress::default()),
        ToolEvidence::Uncertain
    );
}

#[test]
fn a_local_tool_that_only_started_streaming_provably_never_ran() {
    let progress = StreamProgress {
        saw_tool_start: true,
        ..StreamProgress::default()
    };
    assert_eq!(recovery_tool_evidence(None, progress), ToolEvidence::ProvenUnexecuted);
}

#[test]
fn a_provider_tool_that_only_started_streaming_is_uncertain() {
    let progress = StreamProgress {
        saw_tool_start: true,
        saw_provider_tool_start: true,
        ..StreamProgress::default()
    };
    assert_eq!(recovery_tool_evidence(None, progress), ToolEvidence::Uncertain);
}

#[test]
fn a_turn_with_no_tools_at_all_has_nothing_to_account_for() {
    assert_eq!(
        recovery_tool_evidence(None, StreamProgress::default()),
        ToolEvidence::None
    );
    assert_eq!(
        recovery_tool_evidence(Some(&ProviderCompletion::default()), StreamProgress::default()),
        ToolEvidence::None
    );
}

#[test]
fn an_attempt_that_saw_nothing_does_not_erase_what_an_earlier_one_proved() {
    assert_eq!(
        effective_recovery_tool_evidence(ToolEvidence::Confirmed, None, StreamProgress::default()),
        ToolEvidence::Confirmed
    );
}

#[test]
fn what_this_attempt_saw_wins_over_what_was_kept() {
    let progress = StreamProgress {
        saw_tool_start: true,
        ..StreamProgress::default()
    };
    assert_eq!(
        effective_recovery_tool_evidence(ToolEvidence::Confirmed, None, progress),
        ToolEvidence::ProvenUnexecuted
    );
}

#[test]
fn only_a_status_that_may_pass_is_worth_another_request() {
    for code in [429, 500, 502, 503, 504] {
        assert!(is_retryable_model_status(HttpStatus::new(code)));
    }
    for code in [200, 400, 401, 403, 404, 422, 501] {
        assert!(!is_retryable_model_status(HttpStatus::new(code)));
    }
}

#[test]
fn a_provider_error_that_delivered_nothing_can_be_asked_again() {
    let completion = ProviderCompletion {
        finish_reason: Some(FinishReason::ProviderError),
        ..ProviderCompletion::default()
    };
    assert!(provider_failure_replay_safe(&completion, StreamProgress::default()));
}

#[test]
fn a_provider_error_that_delivered_something_cannot_be_asked_again() {
    let with_content = ProviderCompletion {
        content: Some("half an answer".to_owned()),
        finish_reason: Some(FinishReason::ProviderError),
        ..ProviderCompletion::default()
    };
    assert!(!provider_failure_replay_safe(&with_content, StreamProgress::default()));

    let with_calls = ProviderCompletion {
        tool_calls: vec![local_call()],
        finish_reason: Some(FinishReason::ProviderError),
        ..ProviderCompletion::default()
    };
    assert!(!provider_failure_replay_safe(&with_calls, StreamProgress::default()));
}

#[test]
fn a_turn_that_did_not_fail_is_not_a_replayable_failure() {
    let completion = ProviderCompletion {
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };
    assert!(!provider_failure_replay_safe(&completion, StreamProgress::default()));
}

#[test]
fn an_answer_the_provider_ran_the_tools_for_is_finished() {
    let completion = ProviderCompletion {
        content: Some("an answer".to_owned()),
        tool_calls: vec![provider_executed_call("done")],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };
    assert!(is_terminal_provider_executed_completion(&completion));
}

#[test]
fn an_answer_with_a_tool_trogonai_still_owes_is_not_finished() {
    let completion = ProviderCompletion {
        content: Some("an answer".to_owned()),
        tool_calls: vec![local_call()],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };
    assert!(!is_terminal_provider_executed_completion(&completion));
}

#[test]
fn a_stop_with_nothing_said_is_not_a_finished_answer() {
    let completion = ProviderCompletion {
        tool_calls: vec![provider_executed_call("done")],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };
    assert!(!is_terminal_provider_executed_completion(&completion));
}

#[test]
fn a_provider_that_said_nothing_about_its_failure_leaves_no_detail() {
    assert_eq!(route_failure_detail(&ProviderCompletion::default()), None);
}

#[test]
fn a_provider_that_explained_itself_at_length_is_cut_to_one_line() {
    let completion = ProviderCompletion {
        provider_failure_detail: Some(format!("upstream said\n{}", "x".repeat(600))),
        ..ProviderCompletion::default()
    };
    let detail = route_failure_detail(&completion).expect("a detail");
    assert_eq!(detail.as_str(), "upstream said");
}

#[test]
fn a_long_single_line_failure_stays_short_enough_for_a_status_line() {
    let completion = ProviderCompletion {
        provider_failure_detail: Some("y".repeat(600)),
        ..ProviderCompletion::default()
    };
    let detail = route_failure_detail(&completion).expect("a detail");
    assert_eq!(detail.as_str().len(), ROUTE_FAILURE_DETAIL_BYTES);
}

#[test]
fn a_resumed_response_is_told_what_it_already_said() {
    let message = network_recovery_instruction(Strategy::ContinueResponse, "half an answer").expect("an instruction");
    let Message::System { content, .. } = message else {
        panic!("the instruction is a system message");
    };
    assert!(content.contains("<partial_assistant>\nhalf an answer\n</partial_assistant>"));
    assert!(content.contains("Do not repeat it"));
}

#[test]
fn a_turn_resuming_a_tool_is_told_trogonai_never_ran_it() {
    let message = network_recovery_instruction(Strategy::RegenerateTool, "").expect("an instruction");
    let Message::System { content, .. } = message else {
        panic!("the instruction is a system message");
    };
    assert!(content.contains("did not execute the incomplete tool call"));
}

#[test]
fn every_resuming_strategy_says_something() {
    for strategy in [
        Strategy::RetryRequest,
        Strategy::ContinueResponse,
        Strategy::RegenerateTool,
        Strategy::ContinueAfterConfirmedTool,
        Strategy::ReconcileTool,
    ] {
        assert!(network_recovery_instruction(strategy, "partial").is_some());
    }
}

#[test]
fn a_turn_that_is_not_resuming_says_nothing() {
    assert!(network_recovery_instruction(Strategy::Pause, "partial").is_none());
    assert!(network_recovery_instruction(Strategy::Stop, "partial").is_none());
}

#[test]
fn potentially_sent_recovery_rejects_missing_or_changed_credential_authority() {
    let account = |raw: &str| CredentialAccountId::parse(raw).expect("a printable account id");
    let identity = CredentialAuthority::derive(CredentialSource::ChatgptSubscription, Some(&account("r-acct")))
        .expect("a subscription names its account");
    let mut checkpoint = RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(1).expect("one"),
        user: UserTurn::new("continue"),
        assistant_source: DurableBytes::new("partial"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::ResponseInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::None,
        authority: {
            let mut authority = TurnAuthority::new(ProviderId::Codex, model("gpt-5.4"));
            authority.credential_source = Some(CredentialSource::ChatgptSubscription);
            authority.credential_identity = Some(identity);
            authority
        },
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 1, false)
            .expect("one spent of three"),
    };

    assert!(!should_reject_recovery_authority(
        &checkpoint,
        Some(CredentialSource::ChatgptSubscription),
        Some(&account("r-acct")),
    ));
    assert!(should_reject_recovery_authority(
        &checkpoint,
        Some(CredentialSource::ChatgptSubscription),
        Some(&account("s-acct")),
    ));

    checkpoint.authority.credential_source = None;
    checkpoint.authority.credential_identity = None;
    assert!(should_reject_recovery_authority(
        &checkpoint,
        Some(CredentialSource::ChatgptSubscription),
        Some(&account("r-acct")),
    ));

    let gateway_identity = CredentialAuthority::derive(CredentialSource::AiGatewayApiKey, None).expect("a slot");
    checkpoint.authority = {
        let mut authority = TurnAuthority::new(ProviderId::Codex, model("gpt-5.4"));
        authority.credential_source = Some(CredentialSource::AiGatewayApiKey);
        authority.credential_identity = Some(gateway_identity);
        authority
    };
    assert!(!should_reject_recovery_authority(
        &checkpoint,
        Some(CredentialSource::AiGatewayApiKey),
        None,
    ));
    assert!(should_reject_recovery_authority(
        &checkpoint,
        Some(CredentialSource::StoredKey),
        None,
    ));

    checkpoint.authority.credential_source = None;
    checkpoint.authority.credential_identity = None;
    checkpoint.attempts = ProviderAttempts::new(NonZeroUsize::new(3).expect("three"));
    assert!(!should_reject_recovery_authority(
        &checkpoint,
        Some(CredentialSource::ChatgptSubscription),
        Some(&account("r-acct")),
    ));

    checkpoint.disposition = RecoveryCheckpointDisposition::HistoryOnly;
    assert!(should_reject_recovery_authority(
        &checkpoint,
        Some(CredentialSource::ChatgptSubscription),
        Some(&account("r-acct")),
    ));
    assert!(should_reject_recovery_authority(&checkpoint, None, None));
}

#[derive(Default)]
struct Kept {
    checkpoints: Mutex<Vec<RecoveryCheckpoint>>,
}

impl Kept {
    fn only(&self) -> RecoveryCheckpoint {
        let kept = self.checkpoints.lock().expect("nothing else holds this");
        assert_eq!(kept.len(), 1, "one checkpoint");
        kept[0].clone()
    }
}

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Kept {
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        self.checkpoints
            .lock()
            .expect("nothing else holds this")
            .push(checkpoint);
        Ok(())
    }
}

struct FullDisk;

#[async_trait(?Send)]
impl RecoveryCheckpointStore for FullDisk {
    async fn set(&self, _checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        Err(CheckpointNotKeptError::new("no room left"))
    }
}

fn interrupted_turn() -> InterruptedTurn<'static> {
    InterruptedTurn {
        turn_id: NonZeroU64::new(7).expect("seven"),
        user: UserTurn::new("keep going"),
        current_turn_messages: &[],
    }
}

fn a_decision() -> RecoveryDecision {
    RecoveryDecision {
        cause: FailureCause::ProviderUnavailable,
        strategy: Some(Strategy::ContinueResponse),
        tool_state: ToolEvidence::Uncertain,
        assistant_source: "as far as it got".to_owned(),
        route: RecoveryRoute::new(model("anthropic/claude"), true, false),
        attempts: RecoveryAttempts::new(10, 1).reserving(),
    }
}

fn checkpoint_tracer() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(AGENT_TRACE_SCOPE)))
        .with_sink(sink.clone());
    (tracer, sink)
}

#[test]
fn a_host_with_nowhere_to_keep_a_turn_leaves_it_where_it_stopped() {
    let (tracer, sink) = checkpoint_tracer();

    block_on(persist_recovery_checkpoint(
        None,
        &FixedClock::new(),
        interrupted_turn(),
        a_decision(),
        &tracer,
        TraceContext::default(),
    ))
    .expect("a host that keeps nothing is not a failure");

    assert!(sink.written().is_empty(), "{}", sink.written());
}

#[test]
fn an_interrupted_turn_is_written_down_as_the_policy_decided_it() {
    let store = Kept::default();
    let (tracer, _sink) = checkpoint_tracer();

    block_on(persist_recovery_checkpoint(
        Some(&store),
        &FixedClock::new(),
        interrupted_turn(),
        a_decision(),
        &tracer,
        TraceContext::default(),
    ))
    .expect("a checkpoint that was kept");

    let kept = store.only();
    assert_eq!(kept.turn_id.get(), 7);
    assert_eq!(kept.user.text, "keep going");
    assert_eq!(kept.assistant_source.as_str(), Some("as far as it got"));
    assert_eq!(kept.cause, ModelRecoveryCause::ProviderUnavailable);
    assert_eq!(kept.action, ModelRecoveryAction::ContinuingResponse);
    assert_eq!(kept.tool_state, RecoveryToolState::Uncertain);
    assert_eq!(kept.route_model().as_str(), "anthropic/claude");
    assert!(kept.requested_fast_mode);
    assert!(!kept.fast_mode);
    assert_eq!(kept.attempts.consumed(), 1);
    assert!(kept.attempts.outstanding_reservation());
}

#[test]
fn a_written_checkpoint_says_what_the_policy_called_it() {
    let store = Kept::default();
    let (tracer, sink) = checkpoint_tracer();

    block_on(persist_recovery_checkpoint(
        Some(&store),
        &FixedClock::new(),
        interrupted_turn(),
        RecoveryDecision {
            cause: FailureCause::ContentFilter,
            strategy: None,
            ..a_decision()
        },
        &tracer,
        TraceContext::default(),
    ))
    .expect("a checkpoint that was kept");

    let written = sink.written();
    assert!(
        written.contains("provider_attempts=1/10 outstanding=true cause=content_filter action=retry_request"),
        "{written}"
    );
    assert_eq!(store.only().cause, ModelRecoveryCause::ProviderUnavailable);
}

#[test]
fn a_turn_the_host_would_not_keep_says_so() {
    let (tracer, sink) = checkpoint_tracer();

    let refused = block_on(persist_recovery_checkpoint(
        Some(&FullDisk),
        &FixedClock::new(),
        interrupted_turn(),
        a_decision(),
        &tracer,
        TraceContext::default(),
    ))
    .expect_err("a host with no room");

    assert!(matches!(refused, CheckpointNotWrittenError::NotKept(_)));
    assert!(sink.written().is_empty(), "{}", sink.written());
}

#[test]
fn a_budget_no_turn_could_have_spent_is_not_written_down() {
    let store = Kept::default();
    let (tracer, _sink) = checkpoint_tracer();

    let refused = block_on(persist_recovery_checkpoint(
        Some(&store),
        &FixedClock::new(),
        interrupted_turn(),
        RecoveryDecision {
            attempts: RecoveryAttempts::new(4, 4).reserving(),
            ..a_decision()
        },
        &tracer,
        TraceContext::default(),
    ))
    .expect_err("a budget that contradicts itself");

    assert!(matches!(
        refused,
        CheckpointNotWrittenError::ImpossibleBudget { consumed: 4, limit: 4 }
    ));
    assert!(store.checkpoints.lock().expect("nothing else holds this").is_empty());
}

#[test]
fn a_prompt_allowed_nothing_is_still_allowed_one_attempt() {
    let attempts = RecoveryAttempts::new(0, 0).durable().expect("a budget of one");
    assert_eq!(attempts.max().get(), 1);
    assert_eq!(attempts.consumed(), 0);
}

#[test]
fn what_a_checkpoint_keeps_about_a_tool_is_what_the_policy_knew() {
    for evidence in [
        ToolEvidence::None,
        ToolEvidence::ProvenUnexecuted,
        ToolEvidence::Confirmed,
        ToolEvidence::Uncertain,
    ] {
        assert_eq!(ToolEvidence::from(RecoveryToolState::from(evidence)), evidence);
    }
}
