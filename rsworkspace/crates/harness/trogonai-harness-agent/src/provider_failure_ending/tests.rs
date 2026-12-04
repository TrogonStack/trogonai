use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_types::{Attempt, RouteRecoveryKind, RouteRecoveryStatus, RouteRecoveryUnsafeReason};

use crate::checkpoint::StreamProgress;
use crate::route_status::ProviderFailureInput;

use super::*;

#[derive(Default)]
struct Screen {
    shown: Mutex<Vec<RouteRecoveryStatus>>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.shown.lock().expect("nothing else holds this").push(status);
    }

    async fn clear(&self) {}
}

struct Advises {
    decision: RouteRecoveryDecision,
    asked: Mutex<Vec<RouteRecoveryRequest>>,
}

impl Advises {
    fn saying(decision: RouteRecoveryDecision) -> Self {
        Self {
            decision,
            asked: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait(?Send)]
impl RouteRecoveryAdvisor for Advises {
    async fn advise(&self, failure: RouteRecoveryRequest) -> RouteRecoveryDecision {
        self.asked.lock().expect("nothing else holds this").push(failure);
        self.decision
    }
}

fn a_failed_answer(finish: FinishReason, content: Option<&str>) -> ProviderCompletion {
    ProviderCompletion {
        content: content.map(Into::into),
        finish_reason: Some(finish),
        provider_failure_detail: Some("the provider said no".to_owned()),
        ..ProviderCompletion::default()
    }
}

fn a_failure(answer: &ProviderCompletion) -> ProviderFailure {
    ProviderFailure::of(
        answer,
        None,
        ProviderFailureInput {
            progress: StreamProgress::default(),
            attempt: Attempt::new(2, 5),
        },
    )
    .expect("the provider failed this answer")
}

struct Ending<'a> {
    screen: &'a Screen,
    advisor: Option<&'a Advises>,
    answer: &'a ProviderCompletion,
}

fn end(ending: Ending<'_>) -> (ProviderFailureEndError, bool) {
    let tracer = Tracer::disabled();
    let context = TraceContext::default();
    let mut line = RouteRecoveryLine::new();
    let mut finish_trace = PromptFinishTrace::new(&tracer, context);
    let route = RecoveryRoute::new(ModelId::new("fast-model").expect("a usable model id"), true, true);
    let selected = ModelId::new("chosen-model").expect("a usable model id");
    let failure = a_failure(ending.answer);

    let over = block_on(end_on_provider_failure(
        ProviderFailureSeams {
            tracer: &tracer,
            context,
            recovery_line: &mut line,
            statuses: ending.screen,
            advisor: ending.advisor.map(|advisor| advisor as &dyn RouteRecoveryAdvisor),
            finish_trace: &mut finish_trace,
        },
        &failure,
        FailedRoute {
            selected_model: &selected,
            route: &route,
            attempts: 3,
            completion: ending.answer,
        },
    ));

    assert!(finish_trace.emitted(), "the turn said how it ended");
    (over, line.shown())
}

#[test]
fn a_provider_that_broke_is_not_put_to_whoever_decides_routes() {
    let answer = a_failed_answer(FinishReason::ProviderError, None);
    let screen = Screen::default();
    let advisor = Advises::saying(RouteRecoveryDecision::Cancel);

    let (over, shown) = end(Ending {
        screen: &screen,
        advisor: Some(&advisor),
        answer: &answer,
    });

    assert_eq!(over, ProviderFailureEndError::ModelFailed);
    assert!(shown);
    assert!(advisor.asked.lock().expect("nothing else holds this").is_empty());
}

#[test]
fn a_provider_that_broke_partway_through_shows_which_half_stopped_it() {
    let answer = a_failed_answer(FinishReason::ProviderError, Some("half an answer"));
    let screen = Screen::default();

    let (over, _) = end(Ending {
        screen: &screen,
        advisor: None,
        answer: &answer,
    });

    assert_eq!(over, ProviderFailureEndError::ModelFailed);
    let shown = screen.shown.lock().expect("nothing else holds this");
    assert!(matches!(
        shown.as_slice(),
        [RouteRecoveryStatus {
            kind: RouteRecoveryKind::Unsafe {
                reason: RouteRecoveryUnsafeReason::AssistantOutput,
                ..
            },
            ..
        }]
    ));
}

#[test]
fn a_refusal_with_nobody_to_ask_about_the_route_just_ends_the_turn() {
    let answer = a_failed_answer(FinishReason::ContentFilter, None);
    let screen = Screen::default();

    let (over, shown) = end(Ending {
        screen: &screen,
        advisor: None,
        answer: &answer,
    });

    assert_eq!(over, ProviderFailureEndError::ModelFailed);
    assert!(shown);
}

#[test]
fn a_refusal_the_route_can_still_be_asked_about_leaves_the_failure_standing() {
    let answer = a_failed_answer(FinishReason::ContentFilter, None);
    let screen = Screen::default();
    let advisor = Advises::saying(RouteRecoveryDecision::DisableFast);

    let (over, _) = end(Ending {
        screen: &screen,
        advisor: Some(&advisor),
        answer: &answer,
    });

    assert_eq!(over, ProviderFailureEndError::ModelFailed);
    let asked = advisor.asked.lock().expect("nothing else holds this");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].finish_reason, FinishReason::ContentFilter);
    assert_eq!(asked[0].semantic_attempts, 3);
    assert!(!asked[0].replay_safe);
    assert_eq!(
        asked[0].provider_failure_detail.as_deref(),
        Some("the provider said no")
    );
}

#[test]
fn a_route_somebody_gave_up_on_ends_the_turn_on_the_route_rather_than_the_model() {
    for decision in [RouteRecoveryDecision::SwitchModel, RouteRecoveryDecision::Cancel] {
        let answer = a_failed_answer(FinishReason::ContentFilter, None);
        let screen = Screen::default();
        let advisor = Advises::saying(decision);

        let (over, shown) = end(Ending {
            screen: &screen,
            advisor: Some(&advisor),
            answer: &answer,
        });

        assert_eq!(over, ProviderFailureEndError::RouteAbandoned);
        assert!(shown, "the person is shown the line before the turn ends");
    }
}
