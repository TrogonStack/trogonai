use std::cell::RefCell;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::Scope;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{Attempt, Disposition, RouteRecoveryStatus, ToolLifecycleEvent, TurnPresentationOutcome};

use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;
use crate::tool_presentation::ProvisionalRow;

use super::*;

#[derive(Default)]
struct Closed {
    propagated: Mutex<Vec<HistoryTurn>>,
}

#[async_trait(?Send)]
impl TurnClosing for Closed {
    async fn finalize_turn(
        &self,
        _turn: TurnId,
        _outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        self.propagated.lock().expect("nothing else holds this").push(turn);
        Ok(())
    }

    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }
}

#[derive(Debug, Default)]
struct Screen {
    drawn: Mutex<usize>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, _status: RouteRecoveryStatus) {
        *self.drawn.lock().expect("nothing else holds this") += 1;
    }

    async fn clear(&self) {}
}

#[derive(Default)]
struct Rows {
    events: RefCell<Vec<ToolLifecycleEvent>>,
}

impl ToolLifecycleSink for Rows {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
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
            ProvisionalRow {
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

fn a_failure() -> TerminalFailure {
    TerminalFailure {
        ending: crate::route_status::TerminalEnding::GaveUp,
        transport_diagnosed: true,
        replay_safe: true,
        progress: StreamProgress::default(),
        attempt: Attempt::new(1, 3),
        diagnostic: None,
    }
}

struct Harness {
    closing: Closed,
    screen: Screen,
    rows: Rows,
    registry: Registry,
    clock: FixedClock,
    tracer: Tracer,
    view: HookRuntimeView,
    scope: Scope,
}

impl Harness {
    fn new() -> Self {
        Self {
            closing: Closed::default(),
            screen: Screen::default(),
            rows: Rows::default(),
            registry: Registry::new(),
            clock: FixedClock::new(),
            tracer: Tracer::disabled(),
            view: HookRuntimeView::empty(),
            scope: Scope::interactive("/workspace"),
        }
    }
}

fn a_stranded_start() -> StreamProgress {
    StreamProgress {
        saw_tool_start: true,
        saw_provider_tool_start: false,
        ..StreamProgress::default()
    }
}

#[test]
fn a_turn_that_said_something_before_it_failed_keeps_what_it_said() {
    let harness = Harness::new();
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    let mut stop_state = CommonStopState::default();
    let mut rows = ProvisionalToolStatuses::new();
    let user = UserTurn::new("do it");

    let materialized = block_on(settle_failed_turn(
        FailedTurnSeams {
            clock: &harness.clock,
            tracer: &harness.tracer,
            context: TraceContext::default(),
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &harness.screen,
            rows: &mut rows,
            lifecycle: &harness.rows,
            registry: &harness.registry,
            finalization: &mut finalization,
            record: &mut record,
            stop_state: &mut stop_state,
        },
        &a_failure(),
        FailedAttempt {
            assistant_source: "half an answer",
            progress: StreamProgress::default(),
            abandoned: AbandonedToolStart::default(),
            user: &user,
            current_turn_messages: &[],
        },
    ))
    .expect("a failure that could be settled");

    assert!(materialized);
    assert_eq!(*harness.screen.drawn.lock().expect("the count"), 1);
    assert_eq!(
        harness
            .closing
            .propagated
            .lock()
            .expect("nothing else holds this")
            .len(),
        1
    );
}

#[test]
fn a_turn_that_said_nothing_writes_nothing_down() {
    let harness = Harness::new();
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    let mut stop_state = CommonStopState::default();
    let mut rows = ProvisionalToolStatuses::new();
    let user = UserTurn::new("do it");

    let materialized = block_on(settle_failed_turn(
        FailedTurnSeams {
            clock: &harness.clock,
            tracer: &harness.tracer,
            context: TraceContext::default(),
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &harness.screen,
            rows: &mut rows,
            lifecycle: &harness.rows,
            registry: &harness.registry,
            finalization: &mut finalization,
            record: &mut record,
            stop_state: &mut stop_state,
        },
        &a_failure(),
        FailedAttempt {
            assistant_source: "  \n ",
            progress: StreamProgress::default(),
            abandoned: AbandonedToolStart::default(),
            user: &user,
            current_turn_messages: &[],
        },
    ))
    .expect("a failure that could be settled");

    assert!(!materialized);
    assert!(
        harness
            .closing
            .propagated
            .lock()
            .expect("nothing else holds this")
            .is_empty()
    );
}

#[test]
fn a_turn_holding_an_answer_keeps_the_fragment_beside_it() {
    let harness = Harness::new();
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    let mut stop_state = CommonStopState {
        retained_candidate: Some("the answer".to_owned()),
        ..CommonStopState::default()
    };
    let mut rows = ProvisionalToolStatuses::new();
    let user = UserTurn::new("do it");

    let materialized = block_on(settle_failed_turn(
        FailedTurnSeams {
            clock: &harness.clock,
            tracer: &harness.tracer,
            context: TraceContext::default(),
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &harness.screen,
            rows: &mut rows,
            lifecycle: &harness.rows,
            registry: &harness.registry,
            finalization: &mut finalization,
            record: &mut record,
            stop_state: &mut stop_state,
        },
        &a_failure(),
        FailedAttempt {
            assistant_source: "and then",
            progress: StreamProgress::default(),
            abandoned: AbandonedToolStart::default(),
            user: &user,
            current_turn_messages: &[],
        },
    ))
    .expect("a failure that could be settled");

    assert!(!materialized);
    assert_eq!(stop_state.latest_partial.as_deref(), Some("and then"));
    assert!(
        harness
            .closing
            .propagated
            .lock()
            .expect("nothing else holds this")
            .is_empty()
    );
}

#[test]
fn a_row_the_provider_never_confirmed_is_closed() {
    let harness = Harness::new();
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    let mut stop_state = CommonStopState::default();
    let mut rows = a_started_row(&harness.rows);
    let user = UserTurn::new("do it");

    block_on(settle_failed_turn(
        FailedTurnSeams {
            clock: &harness.clock,
            tracer: &harness.tracer,
            context: TraceContext::default(),
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &harness.screen,
            rows: &mut rows,
            lifecycle: &harness.rows,
            registry: &harness.registry,
            finalization: &mut finalization,
            record: &mut record,
            stop_state: &mut stop_state,
        },
        &a_failure(),
        FailedAttempt {
            assistant_source: "",
            progress: a_stranded_start(),
            abandoned: AbandonedToolStart::default(),
            user: &user,
            current_turn_messages: &[],
        },
    ))
    .expect("a failure that could be settled");

    assert!(!harness.rows.events.borrow().is_empty());
}

#[test]
fn a_row_recovery_already_accounted_for_is_left_for_the_step_to_close() {
    let harness = Harness::new();
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    let mut stop_state = CommonStopState::default();
    let mut rows = a_started_row(&harness.rows);
    let user = UserTurn::new("do it");
    let mut abandoned = AbandonedToolStart::default();
    abandoned.opened();

    block_on(settle_failed_turn(
        FailedTurnSeams {
            clock: &harness.clock,
            tracer: &harness.tracer,
            context: TraceContext::default(),
            turn: TurnId::new(7),
            recovery_line: &mut line,
            statuses: &harness.screen,
            rows: &mut rows,
            lifecycle: &harness.rows,
            registry: &harness.registry,
            finalization: &mut finalization,
            record: &mut record,
            stop_state: &mut stop_state,
        },
        &a_failure(),
        FailedAttempt {
            assistant_source: "",
            progress: a_stranded_start(),
            abandoned,
            user: &user,
            current_turn_messages: &[],
        },
    ))
    .expect("a failure that could be settled");

    assert!(harness.rows.events.borrow().is_empty());
}
