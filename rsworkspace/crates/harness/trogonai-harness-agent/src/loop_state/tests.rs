use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_session::TurnAuthority;
use trogonai_harness_session::durable_state::RecoveryCheckpointDisposition;
use trogonai_harness_types::ProviderId;

use super::*;
use crate::recovery::{AttemptState, Delivery as RecoveryDelivery, Evidence, decide};
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_types::{ToolCallId, ToolName};

fn ack(delivery_id: &str) -> ParentTurnDeliveryAck {
    ParentTurnDeliveryAck {
        child_id: "child".to_owned(),
        target_session_id: "session".to_owned(),
        through_sequence: 1,
        delivery_id: delivery_id.to_owned(),
        start_offset: 0,
        end_offset: 8,
        total_bytes: 8,
        discovery_start_offset: None,
        discovery_next_offset: None,
    }
}

fn a_retry(delivery: RecoveryDelivery, tool: ToolEvidence) -> Decision {
    decide(Evidence::new(FailureCause::TransportInterrupted, delivery, AttemptState::new(0)).with_tool(tool))
}

#[test]
fn a_retried_turn_carries_forward_everything_the_failure_settled() {
    let mut plan = TurnRecoveryPlan::fresh(false, 5);
    let decision = a_retry(RecoveryDelivery::DefinitelyUnsent, ToolEvidence::None);
    plan.retrying(decision, FailureCause::ProviderUnavailable, ToolEvidence::Uncertain);
    assert_eq!(plan.attempt, 1);
    assert_eq!(plan.strategy, Some(decision.strategy));
    assert_eq!(plan.cause, FailureCause::ProviderUnavailable);
    assert_eq!(plan.pacing, decision.next_pacing);
    assert_eq!(plan.tool_evidence, ToolEvidence::Uncertain);
    assert!(!plan.abandons_started_tool());
}

#[test]
fn a_turn_asked_to_produce_the_call_again_leaves_the_row_it_opened() {
    let mut plan = TurnRecoveryPlan::fresh(false, 5);
    let decision = a_retry(RecoveryDelivery::PossiblySent, ToolEvidence::ProvenUnexecuted);
    assert_eq!(decision.strategy, Strategy::RegenerateTool);
    plan.retrying(
        decision,
        FailureCause::TransportInterrupted,
        ToolEvidence::ProvenUnexecuted,
    );
    assert!(plan.abandons_started_tool());
}

#[test]
fn an_attempt_that_finally_worked_leaves_nothing_of_the_ones_that_did_not() {
    let mut plan = TurnRecoveryPlan::fresh(false, 5);
    plan.retrying(
        a_retry(RecoveryDelivery::PossiblySent, ToolEvidence::Uncertain),
        FailureCause::Authentication,
        ToolEvidence::Uncertain,
    );

    plan.recovered();

    assert_eq!(plan.strategy, None);
    assert_eq!(plan.cause, FailureCause::TransportInterrupted);
    assert_eq!(
        plan.pacing,
        RetryPacing::Idle,
        "a turn that got its answer is not still waiting out the failure"
    );
    assert_eq!(plan.tool_evidence, ToolEvidence::None);
    assert_eq!(plan.attempt, 1, "what the turn already spent is still spent");
}

#[test]
fn nothing_written_is_the_same_state_as_nobody_having_looked() {
    let mut state = CommonStopState {
        latest_partial: Some("earlier".to_owned()),
        ..CommonStopState::default()
    };
    state.record_latest_partial("");
    assert!(state.latest_partial.is_none());
}

#[test]
fn a_checkpoint_without_a_stop_hook_is_the_attempt_alone() {
    let state = CommonStopState::default();
    assert_eq!(state.checkpoint_assistant_source("half an answer"), "half an answer");
}

#[test]
fn a_checkpoint_holds_the_stop_hook_and_the_attempt_it_interrupted() {
    let state = CommonStopState {
        retained_candidate: Some("from the hook".to_owned()),
        ..CommonStopState::default()
    };
    let source = state.checkpoint_assistant_source("half an answer");
    assert!(source.starts_with("from the hook"));
    assert!(source.ends_with("half an answer"));
}

#[test]
fn deliveries_are_acknowledged_once_and_not_again() {
    let mut state = ParentTurnDeliveryState::new(vec![ack("d1")]);
    assert_eq!(state.pending().len(), 1);
    assert_eq!(state.take_pending().map(<[ParentTurnDeliveryAck]>::len), Some(1));
    assert!(state.is_acknowledged());
    assert!(state.pending().is_empty());
    assert!(
        state.take_pending().is_none(),
        "acknowledging twice would deliver the same parent context twice"
    );
}

#[test]
fn a_request_that_never_left_leaves_its_deliveries_for_the_next_turn() {
    let mut state = ParentTurnDeliveryState::new(vec![ack("d1")]);
    assert!(state.observe_delivery(Delivery::DefinitelyUnsent).is_none());
    assert!(!state.is_acknowledged());
    assert_eq!(state.pending().len(), 1);
}

#[test]
fn a_request_that_may_have_arrived_acknowledges_what_it_carried() {
    let mut state = ParentTurnDeliveryState::new(vec![ack("d1")]);
    assert_eq!(
        state
            .observe_delivery(Delivery::PossiblySent)
            .map(<[ParentTurnDeliveryAck]>::len),
        Some(1)
    );
    assert!(state.is_acknowledged());
    assert!(state.observe_delivery(Delivery::PossiblySent).is_none());
}

#[test]
fn a_turn_that_carried_no_parent_context_has_nothing_to_acknowledge() {
    let mut state = ParentTurnDeliveryState::default();
    assert!(state.take_pending().is_none());
    assert!(
        !state.is_acknowledged(),
        "there was nothing to acknowledge, which is not the same as having done it"
    );
}

fn a_model() -> ModelId {
    ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id")
}

fn a_config() -> RuntimeConfig {
    RuntimeConfig::new(
        crate::runtime_config::GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        trogonai_harness_host::CancelToken::new(),
    )
}

fn a_job() -> QueuedPrompt {
    QueuedPrompt::new(
        "rename the file",
        crate::prompt_queue::PromptRoute {
            model: a_model(),
            authorization: trogonai_harness_types::Credential::new("secret")
                .expect("a well-formed credential")
                .into(),
            credential_source: None,
        },
        crate::prompt_queue::PermissionSnapshot {
            mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        },
    )
}

fn an_image(id: usize) -> trogonai_harness_types::chat::ImageAttachment {
    trogonai_harness_types::chat::ImageAttachment {
        id,
        path: "shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn a_checkpoint(consumed: usize, outstanding: bool) -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(41).expect("a turn is never zero"),
        user: trogonai_harness_types::UserTurn::new("rename the file"),
        assistant_source: trogonai_harness_session::DurableBytes::new("half an answer"),
        execution: trogonai_harness_types::execution::ExecutionMemory::default(),
        cause: trogonai_harness_types::recovery::ModelRecoveryCause::NetworkInterrupted,
        action: trogonai_harness_types::recovery::ModelRecoveryAction::Paused,
        tool_state: trogonai_harness_session::RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, a_model()),
        requested_fast_mode: false,
        fast_mode: true,
        attempts: trogonai_harness_session::ProviderAttempts::restored(
            NonZeroUsize::new(3).expect("a provider is allowed at least one attempt"),
            consumed,
            outstanding,
        )
        .expect("a budget that does not contradict itself"),
    }
}

fn begun(config: &RuntimeConfig, job: &QueuedPrompt) -> TurnLoopState {
    TurnLoopState::begin(TurnLoopStart {
        config,
        job,
        context_enabled: false,
        turn_context: TraceContext::default(),
        stable_prefix: &[],
        history_messages: &[],
        project_notes: None,
    })
    .expect("a prompt that can be run")
}

#[test]
fn a_turn_resuming_nothing_starts_the_budget_unspent() {
    let plan = TurnRecoveryPlan::fresh(false, 5);

    assert_eq!(plan.attempt, 0);
    assert_eq!(plan.attempt_limit, 5);
    assert!(plan.strategy.is_none());
    assert!(!plan.restore_source);
}

#[test]
fn a_resumed_turn_carries_on_from_what_the_failed_one_spent() {
    let plan = TurnRecoveryPlan::resuming(&a_checkpoint(1, false), &a_model(), false, 5);

    assert_eq!(plan.attempt, 1);
    assert_eq!(plan.attempt_limit, 3);
    assert!(plan.restore_source);
}

#[test]
fn a_request_that_was_in_flight_is_counted_as_spent() {
    let plan = TurnRecoveryPlan::resuming(&a_checkpoint(1, true), &a_model(), false, 5);

    assert_eq!(
        plan.attempt, 2,
        "a prompt cannot buy an extra request by dying while one is out"
    );
}

#[test]
fn a_resumed_turn_keeps_the_speed_the_failed_request_ran_at() {
    let plan = TurnRecoveryPlan::resuming(&a_checkpoint(1, false), &a_model(), false, 5);

    assert!(
        plan.route_fast_mode,
        "the failed request had already fallen onto the fast route"
    );
}

#[test]
fn a_turn_whose_model_moved_under_it_starts_the_budget_over() {
    let elsewhere = ModelId::new("openai/gpt-6").expect("a well-formed model id");

    let plan = TurnRecoveryPlan::resuming(&a_checkpoint(3, false), &elsewhere, false, 5);

    assert_eq!(plan.attempt, 0);
    assert_eq!(plan.attempt_limit, 5);
    assert!(
        !plan.route_fast_mode,
        "a new selection is not routed by what the old one fell back to"
    );
    assert!(
        plan.restore_source,
        "the failed turn's answer is still restored, whatever the budget does"
    );
}

#[test]
fn a_resumed_turn_that_had_spent_everything_starts_the_budget_over() {
    let plan = TurnRecoveryPlan::resuming(&a_checkpoint(3, false), &a_model(), false, 5);

    assert_eq!(plan.attempt, 0);
    assert_eq!(plan.attempt_limit, 5);
}

#[test]
fn a_resumed_turn_remembers_why_the_failed_one_stopped() {
    let plan = TurnRecoveryPlan::resuming(&a_checkpoint(1, false), &a_model(), false, 5);

    assert_eq!(plan.cause, FailureCause::TransportInterrupted);
    assert_eq!(plan.tool_evidence, ToolEvidence::None);
    assert_eq!(
        plan.strategy,
        Some(Strategy::ContinueResponse),
        "an answer had escaped, so the model is asked to carry on rather than start again"
    );
}

#[test]
fn a_turn_starts_owing_nothing_to_a_step_that_has_not_run() {
    let state = begun(&a_config(), &a_job());

    assert_eq!(state.current_step_index, 0);
    assert!(state.last_tool_call.is_none());
    assert!(state.presentation_group.is_none());
    assert_eq!(
        state.first_call_tool_choice.applying_to(VisionMode::Optional),
        Some(ToolChoice::Auto),
    );
    assert!(state.selected_dynamic_tools.is_empty());
}

#[test]
fn the_first_request_carries_the_prompt_after_everything_it_was_told() {
    let config = a_config();
    let job = a_job();
    let prefix = [Message::system("be helpful")];
    let history = [
        Message::user("earlier"),
        Message::assistant(Some("answered".to_owned()), Vec::new()),
    ];

    let state = TurnLoopState::begin(TurnLoopStart {
        config: &config,
        job: &job,
        context_enabled: false,
        turn_context: TraceContext::default(),
        stable_prefix: &prefix,
        history_messages: &history,
        project_notes: None,
    })
    .expect("a prompt that can be run");

    assert_eq!(state.last_gateway_message_count, 4);
}

#[test]
fn a_prompt_attaching_the_same_image_twice_cannot_start() {
    let config = a_config();
    let mut job = a_job();
    job.images = vec![an_image(1), an_image(1)];

    let started = TurnLoopState::begin(TurnLoopStart {
        config: &config,
        job: &job,
        context_enabled: false,
        turn_context: TraceContext::default(),
        stable_prefix: &[],
        history_messages: &[],
        project_notes: None,
    });

    assert_eq!(started.err(), Some(TurnLoopStartError::Images(ImageIdError::Duplicate)));
}

#[test]
fn a_turn_that_got_its_answer_stops_reporting_the_failure_before_it() {
    let mut state = begun(&a_config(), &a_job());
    state.latest_recovery_diagnostic = Some(ModelFailureDiagnostic::new("StreamInterrupted"));
    state.recovery.retrying(
        a_retry(RecoveryDelivery::PossiblySent, ToolEvidence::Uncertain),
        FailureCause::ProviderUnavailable,
        ToolEvidence::Uncertain,
    );

    state.recovered();

    assert!(state.latest_recovery_diagnostic.is_none());
    assert_eq!(state.recovery.strategy, None);
    assert_eq!(state.recovery.pacing, RetryPacing::Idle);
}

#[test]
fn a_prompt_attaching_nothing_asks_the_catalog_nothing() {
    let state = begun(&a_config(), &a_job());

    assert!(
        state.pending_image_ids.is_empty(),
        "an empty list is not a list of ids the catalog would refuse"
    );
}

#[test]
fn a_childs_turn_answers_to_the_authority_it_was_handed() {
    let handed = RootUserContext::from_history("what the person asked", &[]).expect("a request to write down");
    let mut config = a_config();
    config.authority.origin = ReviewOrigin::Subagent;
    config.authority.context = Some(handed.clone());
    let mut job = a_job();
    job.prompt = "what the child was told to do".to_owned();

    let state = begun(&config, &job);

    assert_eq!(state.root_intent, Some(handed));
}

#[test]
fn a_root_turn_writes_down_what_the_person_asked() {
    let state = begun(&a_config(), &a_job());

    let intent = state.root_intent.expect("a root turn has an intent");
    assert!(intent.as_str().contains("rename the file"), "{intent}");
}

#[test]
fn a_root_turn_keeps_the_intent_it_was_queued_with() {
    let queued = RootUserContext::from_history("what was queued", &[]).expect("a request to write down");
    let mut job = a_job();
    job.root_user_intent_context = Some(queued.clone());

    let state = begun(&a_config(), &job);

    assert_eq!(state.root_intent, Some(queued));
}

const DENIED: &str = r#"{"error":{"type":"tool_permission_denied","reason":"auto_denied"}}"#;

fn denied_round(id: &str) -> Vec<Message> {
    let call_id = ToolCallId::new(id).expect("a call id");
    let name = ToolName::new("run_command").expect("a tool name");
    vec![
        Message::assistant(
            None,
            vec![ToolCall::local(call_id.clone(), name.clone(), "{}".to_owned())],
        ),
        Message::tool_result(call_id, name, DENIED, trogonai_harness_types::ToolStatus::Error),
    ]
}

#[test]
fn a_step_is_numbered_from_one_however_the_loop_counts() {
    let config = a_config();
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);

    state.begin_step(&config, TurnId::new(7), 0, false, &[], &tracer);

    assert_eq!(state.current_step_index, 1);
}

#[test]
fn every_step_of_a_turn_is_drawn_under_the_group_the_first_one_opened() {
    let config = a_config();
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);
    let turn = TurnId::new(7);

    let first = state.begin_step(&config, turn, 0, false, &[], &tracer);
    state.presentation_group = Some(first.presentation_group);
    let second = state.begin_step(&config, turn, 1, false, &[], &tracer);

    assert_eq!(second.presentation_group, first.presentation_group);
    assert_ne!(
        second.context, first.context,
        "the group is the turn's, the trace context is the step's"
    );
}

#[test]
fn an_ordinary_step_may_still_call_tools() {
    let config = a_config();
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);

    let opening = state.begin_step(&config, TurnId::new(7), 0, false, &[], &tracer);

    assert_eq!(opening.last_word, None);
}

#[test]
fn a_wrapping_up_turn_spends_its_last_allowed_step_without_tools() {
    let mut config = a_config();
    config.steps =
        crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(3)).wrapping_up();
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);

    let second = state.begin_step(&config, TurnId::new(7), 1, false, &[], &tracer);
    let last = state.begin_step(&config, TurnId::new(7), 2, false, &[], &tracer);

    assert_eq!(second.last_word, None);
    assert_eq!(last.last_word, Some(LastWord::StepLimitWrapUp));
    assert!(last.withholds_tools());
}

#[test]
fn a_turn_that_fails_at_its_limit_keeps_its_tools_on_the_last_step() {
    let mut config = a_config();
    config.steps = crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(3));
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);

    let last = state.begin_step(&config, TurnId::new(7), 2, false, &[], &tracer);

    assert_eq!(last.last_word, None);
}

#[test]
fn a_wrap_up_that_goes_wrong_ends_as_the_step_limit_would_have() {
    let budget = crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(3));

    let ending = LastWord::StepLimitWrapUp.fallback(&budget);

    assert_eq!(ending.notice, budget.notice);
    assert_eq!(ending.trace_outcome, PromptOutcome::StepLimit);
}

#[test]
fn a_step_after_recovery_ran_out_of_ideas_gets_one_last_word_and_no_tools() {
    let config = a_config();
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);
    let mut suffix: Vec<Message> = Vec::new();
    for id in ["one", "two", "three"] {
        suffix.extend(denied_round(id));
    }

    let opening = state.begin_step(&config, TurnId::new(7), 0, false, &suffix, &tracer);

    assert_eq!(opening.last_word, Some(LastWord::PermissionRecovery));
}

#[test]
fn a_step_remembers_the_context_its_last_line_was_written_under() {
    let config = a_config();
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);

    let opening = state.begin_step(&config, TurnId::new(7), 0, false, &[], &tracer);

    assert_eq!(state.last_step_context, opening.context);
}

fn a_settled_attempt() -> SettledAttempt {
    SettledAttempt {
        request_messages: vec![Message::user("rename the file")],
        recovery_source_messages: Vec::new(),
        model: a_model(),
        vision_route: VisionRoute::NativeImages,
        vision_mode: VisionMode::Unavailable,
        recovery_strategy: None,
    }
}

#[test]
fn an_attempt_that_carried_no_recovery_is_the_answer_itself() {
    let attempt = a_settled_attempt();

    assert!(!attempt.is_recovery_continuation());
    assert!(!attempt.requires_vision());
    assert!(!attempt.sent_ids_only());
}

#[test]
fn an_attempt_carrying_a_recovery_is_continuing_an_earlier_answer() {
    let attempt = SettledAttempt {
        recovery_strategy: Some(Strategy::ContinueResponse),
        ..a_settled_attempt()
    };

    assert!(attempt.is_recovery_continuation());
}

#[test]
fn an_attempt_that_handed_over_ids_owes_the_model_a_look() {
    let attempt = SettledAttempt {
        vision_route: VisionRoute::TextOnly,
        vision_mode: VisionMode::Required,
        ..a_settled_attempt()
    };

    assert!(attempt.sent_ids_only());
    assert!(attempt.requires_vision());
}

fn a_prompt_message() -> Message {
    Message::user("what is left")
}

#[test]
fn a_step_remembers_how_much_its_request_carried() {
    let config = a_config();
    let job = a_job();
    let mut state = begun(&config, &job);
    let prompt = a_prompt_message();
    let request = state.open_request(
        &config,
        &StepOverlay::default(),
        StepRequestInput {
            stable_prefix: &[Message::system("the rules".to_owned())],
            durable_history: &[Message::system("what happened".to_owned())],
            current_user_message: &prompt,
            within_turn_suffix: &[],
        },
        &Tracer::disabled(),
    );
    assert_eq!(request.messages().len(), 3);
    assert_eq!(state.last_gateway_message_count, 3);
}

#[test]
fn a_later_step_carries_everything_the_turn_has_produced_since() {
    let config = a_config();
    let job = a_job();
    let mut state = begun(&config, &job);
    let prompt = a_prompt_message();
    let request = state.open_request(
        &config,
        &StepOverlay::default(),
        StepRequestInput {
            stable_prefix: &[],
            durable_history: &[],
            current_user_message: &prompt,
            within_turn_suffix: &[Message::assistant(Some("working".to_owned()), Vec::new())],
        },
        &Tracer::disabled(),
    );
    assert_eq!(request.current_user_message_index(), 0);
    assert_eq!(state.last_gateway_message_count, 2);
}

#[derive(Default)]
struct Rows {
    events: std::cell::RefCell<Vec<trogonai_harness_types::ToolLifecycleEvent>>,
}

impl ToolLifecycleSink for Rows {
    fn push(&self, event: trogonai_harness_types::ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        self.events.borrow_mut().push(event);
        Ok(())
    }
}

fn a_started_row(rows: &Rows) -> ProvisionalToolStatuses {
    let mut statuses = ProvisionalToolStatuses::new();
    statuses
        .publish(
            rows,
            &Tracer::disabled(),
            TurnId::new(7),
            crate::tool_presentation::ProvisionalRow {
                tool_id: "q-call",
                tool_name: &trogonai_harness_types::ToolName::new("read_file").expect("a well-formed name"),
                activity_kind: trogonai_harness_types::ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("the row publishes");
    rows.events.borrow_mut().clear();
    statuses
}

fn endings(rows: &Rows) -> Vec<String> {
    rows.events
        .borrow()
        .iter()
        .filter_map(|event| match event {
            trogonai_harness_types::ToolLifecycleEvent::Terminal(finished) => Some(finished.outcome.summary.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn an_attempt_asks_for_a_fresh_credential_before_it_sends() {
    let mut policy = CredentialRefreshPolicy::default();
    assert!(policy.preflight_refresh());
    assert!(policy.may_re_authenticate());
}

#[test]
fn the_attempt_after_a_re_authentication_does_not_ask_again() {
    let mut policy = CredentialRefreshPolicy::default();
    policy.re_authenticated();
    assert!(!policy.preflight_refresh());
    assert!(policy.preflight_refresh());
}

#[test]
fn a_turn_re_authenticates_once_however_often_it_is_refused() {
    let mut policy = CredentialRefreshPolicy::default();
    policy.re_authenticated();
    assert!(!policy.may_re_authenticate());
}

#[test]
fn a_step_that_abandoned_nothing_closes_nothing() {
    let rows = Rows::default();
    let mut statuses = a_started_row(&rows);
    AbandonedToolStart::default()
        .settle(
            &mut statuses,
            &rows,
            &Registry::new(),
            TurnId::new(7),
            StepExit::Abandoned,
        )
        .expect("nothing to publish");
    assert!(endings(&rows).is_empty());
}

#[test]
fn a_call_a_regenerated_attempt_left_behind_is_closed_as_never_having_run() {
    let rows = Rows::default();
    let mut statuses = a_started_row(&rows);
    let mut abandoned = AbandonedToolStart::default();
    abandoned.opened();
    abandoned
        .settle(
            &mut statuses,
            &rows,
            &Registry::new(),
            TurnId::new(7),
            StepExit::Abandoned,
        )
        .expect("the ending publishes");
    assert_eq!(
        endings(&rows),
        vec!["Connection interrupted before read_file ran".to_owned()]
    );
}

#[test]
fn a_call_left_behind_by_a_stopped_turn_is_closed_as_cancelled() {
    let rows = Rows::default();
    let mut statuses = a_started_row(&rows);
    let mut abandoned = AbandonedToolStart::default();
    abandoned.opened();
    abandoned
        .settle(
            &mut statuses,
            &rows,
            &Registry::new(),
            TurnId::new(7),
            StepExit::Cancelled,
        )
        .expect("the ending publishes");
    assert_eq!(endings(&rows), vec!["Cancelled read_file".to_owned()]);
}

#[test]
fn an_attempt_nothing_stands_in_the_way_of_is_made() {
    assert_eq!(attempt_refusal(None, RecoveryAttempts::new(3, 1)), None);
}

#[test]
fn a_turn_a_person_paused_makes_no_further_attempt() {
    let pause = CancelToken::new();
    pause.cancel();
    assert_eq!(
        attempt_refusal(Some(&pause), RecoveryAttempts::new(3, 1)),
        Some(AttemptRefused::PauseRequested)
    );
}

#[test]
fn a_turn_that_has_spent_its_budget_makes_no_further_attempt() {
    assert_eq!(
        attempt_refusal(None, RecoveryAttempts::new(3, 3)),
        Some(AttemptRefused::BudgetSpent)
    );
}

#[test]
fn a_person_who_stopped_an_exhausted_turn_is_told_they_stopped_it() {
    let pause = CancelToken::new();
    pause.cancel();
    assert_eq!(
        attempt_refusal(Some(&pause), RecoveryAttempts::new(3, 3)),
        Some(AttemptRefused::PauseRequested)
    );
}

#[test]
fn a_paused_turn_stopped_for_whatever_it_was_already_dealing_with() {
    assert_eq!(
        AttemptRefused::PauseRequested.cause(FailureCause::RateLimited),
        FailureCause::RateLimited
    );
    assert_eq!(
        AttemptRefused::BudgetSpent.cause(FailureCause::RateLimited),
        FailureCause::RequestLimitReached
    );
}

#[test]
fn a_turn_that_ran_out_says_so_even_when_nothing_was_learned() {
    assert!(AttemptRefused::PauseRequested.diagnostic(None).is_none());
    assert!(AttemptRefused::BudgetSpent.diagnostic(None).is_some());
}

#[test]
fn a_turn_that_has_only_just_started_is_not_asked_to_summarize() {
    let mut silent = SilentSteps::new();
    silent.stepped(false);

    assert_eq!(silent.run(), 1);
    assert!(!silent.asks_for_a_summary(true, false));
}

#[test]
fn a_turn_that_has_run_tools_twice_without_a_word_is_asked_to_say_what_it_did() {
    let mut silent = SilentSteps::new();
    silent.stepped(false);
    silent.stepped(false);

    assert_eq!(silent.run(), 2);
    assert!(silent.asks_for_a_summary(true, false));
}

#[test]
fn a_turn_is_only_ever_asked_once() {
    let mut silent = SilentSteps::new();
    silent.stepped(false);
    silent.stepped(false);

    assert!(silent.asks_for_a_summary(true, false));
    silent.stepped(false);
    assert!(!silent.asks_for_a_summary(true, false));
}

#[test]
fn a_step_the_model_spoke_in_starts_the_count_over() {
    let mut silent = SilentSteps::new();
    silent.stepped(false);
    silent.stepped(false);
    silent.stepped(true);

    assert_eq!(silent.run(), 0);
    assert!(!silent.asks_for_a_summary(true, false));
}

#[test]
fn a_step_that_ended_with_an_answer_is_not_a_step_to_ask_about() {
    let mut silent = SilentSteps::new();
    silent.stepped(false);
    silent.stepped(false);

    assert!(!silent.asks_for_a_summary(true, true));
}

#[test]
fn a_step_that_never_completed_is_not_a_step_to_ask_about_either() {
    let mut silent = SilentSteps::new();
    silent.stepped(false);
    silent.stepped(false);

    assert!(!silent.asks_for_a_summary(false, false));
    assert!(silent.asks_for_a_summary(true, false));
}

#[test]
fn a_turn_with_nobody_left_to_ask_ends_on_what_it_said() {
    let mut state = CommonStopState::default();

    let handover = state.hand_over(false, "the answer");

    assert_eq!(handover, AnswerHandover::Ends("the answer".to_owned()));
    assert!(!state.terminal_materializing);
}

#[test]
fn a_turn_a_hook_contributed_to_ends_on_both_pieces() {
    let mut state = CommonStopState {
        retained_candidate: Some("from the hook".to_owned()),
        ..CommonStopState::default()
    };

    let handover = state.hand_over(false, "the answer");

    assert_eq!(handover, AnswerHandover::Ends("from the hook\nthe answer".to_owned()));
    assert!(state.terminal_materializing);
}

#[test]
fn a_turn_that_can_still_ask_offers_its_whole_answer_and_drops_the_fragment() {
    let mut state = CommonStopState {
        retained_candidate: Some("earlier".to_owned()),
        latest_partial: Some("the ans".to_owned()),
        ..CommonStopState::default()
    };

    let handover = state.hand_over(true, "the answer");

    assert_eq!(handover, AnswerHandover::Consults);
    assert_eq!(state.retained_candidate.as_deref(), Some("the answer"));
    assert!(state.latest_partial.is_none());
    assert!(!state.terminal_materializing);
}

#[test]
fn a_handler_that_let_the_turn_finish_is_not_asked_again() {
    let mut state = CommonStopState::default();

    state.stop_answered(&StopAction::Allow);

    assert!(state.dispatched);
    assert!(state.terminal_materializing);
}

#[test]
fn a_handler_that_asked_for_one_more_step_is_not_asked_again_either() {
    let mut state = CommonStopState::default();

    state.stop_answered(&StopAction::ContinueOnce {
        context: "keep going".to_owned(),
    });

    assert!(state.dispatched);
    assert!(!state.terminal_materializing);
}

fn a_calibration(serialized_bytes: usize, exact_input_tokens: usize) -> RequestTokenCalibration {
    RequestTokenCalibration {
        request: crate::prompt_context::RequestCost {
            serialized_bytes,
            text_tokens: serialized_bytes,
            image_identity: None,
            estimated_input_tokens: serialized_bytes,
        },
        exact_input_tokens,
    }
}

#[test]
fn a_request_byte_limit_only_falls_and_follows_the_model_that_taught_it() {
    let mut state = begun(&a_config(), &a_job());
    let other_model = ModelId::new("provider/a-different-model").expect("a model slug");
    let limit = RequestByteLimit::new;

    assert_eq!(state.request_byte_limit_for(&a_model()), None);
    state.lower_request_byte_limit(a_model(), limit(4000));
    state.lower_request_byte_limit(a_model(), limit(9000));
    assert_eq!(state.request_byte_limit_for(&a_model()), Some(limit(4000)));
    assert_eq!(state.request_byte_limit_for(&other_model), None);

    state.lower_request_byte_limit(other_model.clone(), limit(7000));
    assert_eq!(state.request_byte_limit_for(&other_model), Some(limit(7000)));
    assert_eq!(state.request_byte_limit_for(&a_model()), None);
}

#[test]
fn a_turn_holds_no_calibration_until_a_request_settles_one() {
    let state = begun(&a_config(), &a_job());

    assert_eq!(state.request_token_calibration_for(&a_model()), None);
}

#[test]
fn a_calibration_applies_only_to_the_model_it_was_measured_against() {
    let mut state = begun(&a_config(), &a_job());
    let other_model = ModelId::new("provider/a-different-model").expect("a model slug");

    state.calibrate_request_tokens(a_model(), a_calibration(1_000, 240));

    assert_eq!(
        state.request_token_calibration_for(&a_model()),
        Some(a_calibration(1_000, 240))
    );
    assert_eq!(state.request_token_calibration_for(&other_model), None);
}

#[test]
fn a_later_settlement_replaces_what_an_earlier_one_calibrated() {
    let mut state = begun(&a_config(), &a_job());

    state.calibrate_request_tokens(a_model(), a_calibration(1_000, 240));
    state.calibrate_request_tokens(a_model(), a_calibration(2_000, 512));

    assert_eq!(
        state.request_token_calibration_for(&a_model()),
        Some(a_calibration(2_000, 512))
    );
}

#[test]
fn compaction_that_replaces_the_history_a_calibration_was_measured_against_resets_it() {
    let mut state = begun(&a_config(), &a_job());
    state.calibrate_request_tokens(a_model(), a_calibration(1_000, 240));

    state.invalidate_request_token_calibration();

    assert_eq!(state.request_token_calibration_for(&a_model()), None);
}

#[test]
fn a_subagent_whose_report_is_due_spends_its_next_step_reporting_without_tools() {
    let config = a_config();
    let job = a_job();
    let tracer = Tracer::disabled();
    let mut state = begun(&config, &job);

    let first = state.begin_step(&config, TurnId::new(7), 0, true, &[], &tracer);
    let next = state.begin_step(&config, TurnId::new(7), 1, true, &[], &tracer);

    assert_eq!(first.last_word, None, "a first step has nothing to report yet");
    assert_eq!(next.last_word, Some(LastWord::ReportDue));
    assert!(next.withholds_tools());
}

#[test]
fn a_failure_that_tracks_no_progress_still_starts_the_recovery_clock() {
    let started = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
    let mut watchdog = RecoveryWatchdog::new(StallPolicy::DEFAULT);
    assert_eq!(watchdog.recovery_elapsed(started), None);

    let progress = watchdog.observe_failure(started, false, 0);

    assert_eq!(progress, Progress::Unknown, "an untracked failure is never a stall");
    let later = started + std::time::Duration::from_secs(90);
    assert_eq!(
        watchdog.recovery_elapsed(later),
        Some(std::time::Duration::from_secs(90)),
        "a run of rate limits is timed even though it tracks no progress"
    );
    watchdog.reset();
    assert_eq!(watchdog.recovery_elapsed(later), None);
}
