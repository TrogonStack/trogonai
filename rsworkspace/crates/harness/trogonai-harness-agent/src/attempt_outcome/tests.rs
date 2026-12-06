use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::Scope;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{Disposition, RouteRecoveryStatus, ToolLifecycleEvent, TurnId, TurnPresentationOutcome};

use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;
use crate::runtime_deps::{CheckpointNotKeptError, DiffMarkerStyles};
use crate::tool_presentation::{ToolActionDescriber, ToolLifecycleSink};

use super::*;
use crate::tool_presentation::ProvisionalToolStatuses;

#[derive(Default)]
struct Kept {
    checkpoints: Mutex<Vec<RecoveryCheckpoint>>,
    events: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Kept {
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        if checkpoint.disposition == trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly {
            self.events.lock().unwrap().push("retire");
        }
        self.checkpoints
            .lock()
            .expect("nothing else holds this")
            .push(checkpoint);
        Ok(())
    }

    async fn clear(&self) -> Result<(), CheckpointNotKeptError> {
        self.events.lock().unwrap().push("clear");
        Ok(())
    }
}

#[derive(Default)]
struct Closed {
    endings: Mutex<Vec<TurnPresentationOutcome>>,
    history: Mutex<Vec<HistoryTurn>>,
    events: Arc<Mutex<Vec<&'static str>>>,
    history_fails: bool,
}

#[async_trait(?Send)]
impl TurnClosing for Closed {
    async fn finalize_turn(
        &self,
        _turn: TurnId,
        outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.endings.lock().expect("nothing else holds this").push(outcome);
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        self.events.lock().unwrap().push("history");
        if self.history_fails {
            return Err(TurnClosingError::new("storage refused"));
        }
        self.history.lock().unwrap().push(turn);
        Ok(())
    }

    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }
}

#[derive(Default)]
struct Held {
    flushes: usize,
    rows: ProvisionalToolStatuses,
}

#[async_trait(?Send)]
impl PendingAnswer for Held {
    async fn flush(&mut self) {
        self.flushes += 1;
    }

    fn rows(&mut self) -> &mut ProvisionalToolStatuses {
        &mut self.rows
    }
}

#[derive(Default)]
struct Screen {
    shown: Mutex<Vec<RouteRecoveryStatus>>,
    cleared: Mutex<usize>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.shown.lock().expect("nothing else holds this").push(status);
    }

    async fn clear(&self) {
        *self.cleared.lock().expect("nothing else holds this") += 1;
    }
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

struct Words;

impl ToolActionDescriber for Words {
    fn describe(
        &self,
        call: &ToolCall,
        _file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("doing {}", call.name.as_str())
    }

    fn describe_completed(
        &self,
        call: &ToolCall,
        _file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("did {}", call.name.as_str())
    }

    fn describe_denied(
        &self,
        call: &ToolCall,
        _file_display_path: Option<&str>,
        label: &str,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("{label} {}", call.name.as_str())
    }
}

/// A timer that stops the turn the moment it is asked to wait.
struct Interrupts {
    clock: FixedClock,
    cancel: CancelToken,
}

#[async_trait]
impl Timer for Interrupts {
    async fn sleep(&self, duration: Duration) {
        self.clock.advance(duration);
        self.cancel.cancel();
    }
}

struct Harness {
    store: Kept,
    closing: Closed,
    clock: FixedClock,
    tracer: Tracer,
    screen: Screen,
    lifecycle: Rows,
    registry: Registry,
    markers: DiffMarkerStyles,
    view: HookRuntimeView,
    scope: Scope,
}

impl Harness {
    fn new() -> Self {
        let events = Arc::default();
        Self {
            store: Kept {
                events: Arc::clone(&events),
                ..Kept::default()
            },
            closing: Closed {
                events,
                ..Closed::default()
            },
            clock: FixedClock::new(),
            tracer: Tracer::disabled(),
            screen: Screen::default(),
            lifecycle: Rows::default(),
            registry: Registry::new(),
            markers: DiffMarkerStyles::default(),
            view: HookRuntimeView::empty(),
            scope: Scope::interactive("/workspace"),
        }
    }
}

/// Everything the turn carries from one attempt into the next.
struct Carried {
    record: InterruptionRecord,
    line: RouteRecoveryLine,
    stop_state: CommonStopState,
    plan: TurnRecoveryPlan,
    abandoned: AbandonedToolStart,
    held: Held,
    route: RecoveryRoute,
}

impl Carried {
    fn new(fast_mode: bool) -> Self {
        Self {
            record: InterruptionRecord::new(),
            line: RouteRecoveryLine::new(),
            stop_state: CommonStopState::default(),
            plan: TurnRecoveryPlan::fresh(fast_mode, 4),
            abandoned: AbandonedToolStart::default(),
            held: Held::default(),
            route: RecoveryRoute::new(
                ModelId::new("fast-model").expect("a usable model id"),
                fast_mode,
                fast_mode,
            ),
        }
    }
}

fn run(
    harness: &Harness,
    carried: &mut Carried,
    timer: &dyn Timer,
    cancel: &CancelToken,
    cause: FailureCause,
) -> Result<AfterRecoveredAttempt, RecoveredAttemptError> {
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&harness.tracer, TraceContext::default());
    let user = UserTurn::new("do it");
    let selected = ModelId::new("chosen-model").expect("a usable model id");
    let row_context = StatusRowContext {
        sink: &harness.lifecycle,
        describer: &Words,
        registry: &harness.registry,
        turn: TurnId::new(7),
        advertised_dynamic_tool_names: &[],
        diff_markers: &harness.markers,
        subagent_status_renderer: None,
    };

    let queued = QueuedPrompt::new(
        "do it",
        crate::prompt_queue::PromptRoute {
            model: ModelId::new("a-model").expect("a usable model id"),
            authorization: trogonai_harness_types::Credential::new("secret")
                .expect("credential")
                .into(),
            credential_source: None,
        },
        crate::prompt_queue::PermissionSnapshot {
            mode: trogonai_harness_contracts::PermissionMode::Auto,
        },
    );

    block_on(settle_recovered_attempt(
        RecoveredSeams {
            checkpoints: Some(&harness.store),
            failed_prompt_restorer: None,
            job: &queued,
            origin: ReviewOrigin::Root,
            clock: &harness.clock,
            timer,
            tracer: &harness.tracer,
            context: TraceContext::default(),
            cancel,
            answer: &mut carried.held,
            recovery_line: &mut carried.line,
            statuses: &harness.screen,
            row_context: &row_context,
            preparation: OutputPreparation {
                store_available: false,
                limit: trogonai_harness_tooling::OutputLimit::default(),
            },
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
            record: &mut carried.record,
            stop_state: &mut carried.stop_state,
            plan: &mut carried.plan,
            abandoned: &mut carried.abandoned,
            route: &mut carried.route,
        },
        RecoveredFailure {
            cause,
            diagnostic: ModelFailureDiagnostic::new("the provider was away"),
            tool: ToolEvidence::None,
            retry_after: None,
            replay_safe: true,
            assistant_source: "as far as I got",
            tool_calls: &[],
            answered: None,
            selected_model: &selected,
            turn_id: NonZeroU64::new(7).expect("seven"),
            user: &user,
            current_turn_messages: &[],
            completed_tool_names: &[],
        },
    ))
}

#[test]
fn an_answer_worth_asking_about_again_is_asked_about_again() {
    let harness = Harness::new();
    let mut carried = Carried::new(false);
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();

    let next = run(
        &harness,
        &mut carried,
        &timer,
        &cancel,
        FailureCause::ProviderUnavailable,
    )
    .expect("an answer that settles");

    assert_eq!(next, AfterRecoveredAttempt::Retry);
    assert_eq!(carried.plan.attempt, 1);
    assert_eq!(harness.screen.shown.lock().expect("nothing else holds this").len(), 1);
}

#[test]
fn a_spent_budget_returns_to_admission_without_waiting() {
    let harness = Harness::new();
    let mut carried = Carried::new(false);
    carried.plan.attempt = carried.plan.attempt_limit - 1;
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();

    let next = run(
        &harness,
        &mut carried,
        &timer,
        &cancel,
        FailureCause::ProviderUnavailable,
    )
    .expect("an answer that settles");

    assert_eq!(next, AfterRecoveredAttempt::Retry);
    assert_eq!(carried.plan.attempt, carried.plan.attempt_limit);
    assert_eq!(timer.clock().elapsed(), Duration::ZERO);
    assert!(harness.screen.shown.lock().unwrap().is_empty());
}

#[test]
fn a_failure_nothing_can_be_done_about_is_left_to_the_caller() {
    let harness = Harness::new();
    let mut carried = Carried::new(false);
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();

    let next =
        run(&harness, &mut carried, &timer, &cancel, FailureCause::ContentFilter).expect("an answer that settles");

    assert_eq!(next, AfterRecoveredAttempt::CarryOn);
    assert!(harness.screen.shown.lock().expect("nothing else holds this").is_empty());
}

#[test]
fn a_turn_stopped_during_the_backoff_ends_stopped() {
    let harness = Harness::new();
    let mut carried = Carried::new(false);
    let cancel = CancelToken::new();
    let timer = Interrupts {
        clock: FixedClock::new(),
        cancel: cancel.clone(),
    };

    let next = run(
        &harness,
        &mut carried,
        &timer,
        &cancel,
        FailureCause::ProviderUnavailable,
    )
    .expect("an answer that settles");

    assert_eq!(next, AfterRecoveredAttempt::Over);
    assert_eq!(
        harness.closing.endings.lock().expect("nothing else holds this")[..],
        [TurnPresentationOutcome::Interrupted]
    );
}

#[test]
fn cancellation_persists_the_terminal_turn_before_clearing_recovery() {
    let harness = Harness::new();
    let mut carried = Carried::new(false);
    let cancel = CancelToken::new();
    let timer = Interrupts {
        clock: FixedClock::new(),
        cancel: cancel.clone(),
    };
    assert_eq!(
        run(
            &harness,
            &mut carried,
            &timer,
            &cancel,
            FailureCause::ProviderUnavailable
        )
        .unwrap(),
        AfterRecoveredAttempt::Over
    );
    assert_eq!(*harness.store.events.lock().unwrap(), ["retire", "history", "clear"]);
}

#[test]
fn refused_terminal_history_keeps_a_noncontinuable_checkpoint() {
    let mut harness = Harness::new();
    harness.closing.history_fails = true;
    let mut carried = Carried::new(false);
    let cancel = CancelToken::new();
    let timer = Interrupts {
        clock: FixedClock::new(),
        cancel: cancel.clone(),
    };
    assert!(
        run(
            &harness,
            &mut carried,
            &timer,
            &cancel,
            FailureCause::ProviderUnavailable
        )
        .is_err()
    );
    assert_eq!(*harness.store.events.lock().unwrap(), ["retire", "history"]);
    let checkpoints = harness.store.checkpoints.lock().unwrap();
    let checkpoint = checkpoints.last().unwrap();
    assert_eq!(
        checkpoint.disposition,
        trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
    );
    assert_eq!(checkpoint.turn_id.get(), 7);
    assert_eq!(
        *harness.closing.endings.lock().unwrap(),
        [TurnPresentationOutcome::Interrupted]
    );
}

#[test]
fn giving_up_on_the_fast_route_is_written_down_before_the_next_attempt() {
    let harness = Harness::new();
    let mut carried = Carried::new(true);
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();

    let next = run(
        &harness,
        &mut carried,
        &timer,
        &cancel,
        FailureCause::ProviderUnavailable,
    )
    .expect("an answer that settles");

    assert_eq!(next, AfterRecoveredAttempt::Retry);
    assert!(!carried.route.fast_mode);
    assert_eq!(carried.route.model.as_str(), "chosen-model");
    let kept = harness.store.checkpoints.lock().expect("nothing else holds this");
    assert_eq!(kept.len(), 1);
}

#[test]
fn a_route_that_did_not_move_is_not_written_down_before_the_next_attempt() {
    let harness = Harness::new();
    let mut carried = Carried::new(false);
    let timer = FixedTimer::default();
    let cancel = CancelToken::new();

    run(
        &harness,
        &mut carried,
        &timer,
        &cancel,
        FailureCause::ProviderUnavailable,
    )
    .expect("an answer that settles");

    assert!(
        harness
            .store
            .checkpoints
            .lock()
            .expect("nothing else holds this")
            .is_empty()
    );
}
