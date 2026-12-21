use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_auth::CredentialError;
use trogonai_harness_types::{Credential, CredentialSource, FinishReason, ModelId, ToolCall, ToolCallId, ToolName};

use crate::recovery::RetryPacing;

use crate::recovery::FailureCause;

use super::*;

fn a_plan() -> TurnRecoveryPlan {
    TurnRecoveryPlan {
        strategy: Some(Strategy::RetryRequest),
        cause: FailureCause::ProviderUnavailable,
        ..TurnRecoveryPlan::fresh(false, 4)
    }
}

fn a_route() -> RecoveryRoute {
    RecoveryRoute::new(ModelId::new("the-model").expect("a usable model id"), false, false)
}

fn an_answer_asking_for(name: &str) -> ProviderCompletion {
    ProviderCompletion {
        finish_reason: Some(FinishReason::ToolCalls),
        tool_calls: vec![ToolCall::local(
            ToolCallId::new("q-call").expect("a usable call id"),
            ToolName::new(name).expect("a usable tool name"),
            "{}".to_owned(),
        )],
        ..ProviderCompletion::default()
    }
}

fn a_settled_stream(answer: Option<&ProviderCompletion>) -> SettledStream<'_> {
    SettledStream {
        answer,
        progress: StreamProgress::default(),
        route: a_route(),
        assistant_source: "as far as it got".to_owned(),
    }
}

#[test]
fn an_attempt_whose_stream_ended_is_written_down_as_spent() {
    let mut plan = a_plan();
    plan.attempt = 2;

    let written = settled_checkpoint(&plan, a_settled_stream(None));

    assert_eq!(written.attempts.consumed, 3);
    assert_eq!(written.attempts.limit, plan.attempt_limit);
    assert_eq!(written.cause, FailureCause::ProviderUnavailable);
    assert_eq!(written.strategy, Some(Strategy::RetryRequest));
    assert_eq!(written.assistant_source, "as far as it got");
}

#[test]
fn a_stream_that_started_a_call_is_written_down_as_having_started_one() {
    let plan = a_plan();

    let written = settled_checkpoint(
        &plan,
        SettledStream {
            progress: StreamProgress {
                saw_tool_start: true,
                ..StreamProgress::default()
            },
            ..a_settled_stream(None)
        },
    );

    assert_eq!(written.tool_state, ToolEvidence::ProvenUnexecuted);
}

#[test]
fn only_a_turn_the_provider_cut_short_leaves_its_own_work_to_write_down() {
    assert!(materializes_provider_tools(Disposition::Interrupted));
    assert!(materializes_provider_tools(Disposition::ProviderFailure));
    assert!(!materializes_provider_tools(Disposition::Completed));
    assert!(!materializes_provider_tools(Disposition::LengthLimited));
    assert!(!materializes_provider_tools(Disposition::InvalidCompletion));
}

#[test]
fn an_attempt_that_was_not_accounting_for_a_call_is_not_stopped_for_one() {
    let plan = a_plan();
    let answer = an_answer_asking_for("read_file");

    let paused = uncertain_tool_pause(
        &plan,
        a_settled_stream(Some(&answer)),
        &Tracer::disabled(),
        TraceContext::default(),
    );

    assert!(paused.is_none());
}

#[test]
fn an_accounting_attempt_that_came_back_quietly_carries_on() {
    let mut plan = a_plan();
    plan.strategy = Some(Strategy::ReconcileTool);
    let answer = ProviderCompletion::default();

    let paused = uncertain_tool_pause(
        &plan,
        a_settled_stream(Some(&answer)),
        &Tracer::disabled(),
        TraceContext::default(),
    );

    assert!(paused.is_none());
}

#[test]
fn an_accounting_attempt_that_asked_for_a_call_anyway_stops_for_a_person() {
    let mut plan = a_plan();
    plan.strategy = Some(Strategy::ReconcileTool);
    plan.attempt = 1;
    let answer = an_answer_asking_for("read_file");

    let paused = uncertain_tool_pause(
        &plan,
        a_settled_stream(Some(&answer)),
        &Tracer::disabled(),
        TraceContext::default(),
    )
    .expect("a turn nobody can account for");

    assert_eq!(paused.tool_state, ToolEvidence::Uncertain);
    assert_eq!(
        paused.required_action,
        ModelRecoveryRequiredAction::InspectUncertainTool
    );
    assert_eq!(paused.attempts.consumed, 2);
    assert_eq!(
        paused.diagnostic,
        Some(ModelFailureDiagnostic::new(UNEXPECTED_TOOL_CALL))
    );
}

#[test]
fn an_accounting_attempt_that_only_began_a_call_stops_for_a_person_too() {
    let mut plan = a_plan();
    plan.strategy = Some(Strategy::ReconcileTool);
    let answer = ProviderCompletion::default();

    let paused = uncertain_tool_pause(
        &plan,
        SettledStream {
            progress: StreamProgress {
                saw_tool_start: true,
                ..StreamProgress::default()
            },
            ..a_settled_stream(Some(&answer))
        },
        &Tracer::disabled(),
        TraceContext::default(),
    );

    assert!(paused.is_some());
}

struct Renewal {
    asked: AtomicUsize,
}

impl Renewal {
    fn new() -> Self {
        Self {
            asked: AtomicUsize::new(0),
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

#[async_trait(?Send)]
impl GatewayCredentialRefresher for Renewal {
    async fn refresh(
        &self,
        _source: CredentialSource,
        _mode: CredentialRefreshMode,
    ) -> Result<Option<Credential>, CredentialError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Credential::new("fresh").expect("a non-empty credential")))
    }
}

fn signed_in(active: &Credential) -> RunningCredential<'_> {
    RunningCredential {
        source: Some(CredentialSource::TrogonaiLogin),
        active,
    }
}

fn renew(plan: &mut TurnRecoveryPlan, renewal: &Renewal, already: bool) -> bool {
    let active = Credential::new("live").expect("a non-empty credential");
    block_on(renew_after_refusal(
        plan,
        Some(renewal),
        signed_in(&active),
        already,
        &Tracer::disabled(),
        TraceContext::default(),
    ))
    .is_some()
}

#[test]
fn a_refused_attempt_carries_the_turn_on_with_a_renewed_credential() {
    let mut plan = a_plan();
    let renewal = Renewal::new();

    assert!(renew(&mut plan, &renewal, false));
    assert_eq!(renewal.asked(), 1);
    assert_eq!(plan.attempt, 1);
    assert_eq!(plan.strategy, Some(Strategy::RetryRequest));
    assert_eq!(plan.cause, FailureCause::Authentication);
    assert_eq!(plan.pacing, RetryPacing::Idle);
}

#[test]
fn a_turn_that_already_renewed_is_not_asked_to_renew_again() {
    let mut plan = a_plan();
    let renewal = Renewal::new();

    assert!(!renew(&mut plan, &renewal, true));
    assert_eq!(renewal.asked(), 0);
    assert_eq!(plan.attempt, 0);
}

#[test]
fn a_turn_with_no_request_left_to_spend_is_not_asked_to_renew() {
    let mut plan = a_plan();
    plan.attempt = plan.attempt_limit - 1;
    let renewal = Renewal::new();

    assert!(!renew(&mut plan, &renewal, false));
    assert_eq!(renewal.asked(), 0);
}

#[test]
fn a_turn_with_nobody_to_renew_with_keeps_the_credential_it_has() {
    let mut plan = a_plan();
    let active = Credential::new("live").expect("a non-empty credential");

    let renewed = block_on(renew_after_refusal(
        &mut plan,
        None,
        signed_in(&active),
        false,
        &Tracer::disabled(),
        TraceContext::default(),
    ));

    assert!(renewed.is_none());
    assert_eq!(plan.attempt, 0);
}

#[test]
fn what_reached_the_stream_is_what_the_assistant_wrote() {
    let answer = ProviderCompletion {
        content: Some("the whole answer".to_owned()),
        ..ProviderCompletion::default()
    };

    assert_eq!(assistant_so_far("half an answer", Some(&answer)), "half an answer");
    assert_eq!(assistant_so_far("", Some(&answer)), "the whole answer");
    assert_eq!(assistant_so_far("", Some(&ProviderCompletion::default())), "");
    assert_eq!(assistant_so_far("", None), "");
}
