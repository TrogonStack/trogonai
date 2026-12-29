use std::cell::RefCell;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::provider::{Delivery, NetworkFailureCause};
use trogonai_harness_contracts::{NetworkFailure, PermissionMode, ProviderError, Scope};
use trogonai_harness_gateway::{NetworkCallKind, TracedNetworkCall};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_permissions::classification::ReviewOrigin;
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{
    Credential, Disposition, ModelId, RouteRecoveryStatus, ToolLifecycleEvent, TurnPresentationOutcome,
};

use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute};
use crate::recovery::Strategy;
use crate::runtime_deps::CheckpointNotKeptError;

use super::*;
use crate::tool_presentation::ProvisionalToolStatuses;

#[derive(Default)]
struct Kept {
    checkpoints: Mutex<Vec<RecoveryCheckpoint>>,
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

#[derive(Default)]
struct Closed {
    endings: Mutex<Vec<TurnPresentationOutcome>>,
    history: Mutex<Vec<HistoryTurn>>,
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

struct Harness {
    store: Kept,
    closing: Closed,
    clock: FixedClock,
    timer: FixedTimer,
    tracer: Tracer,
    screen: Screen,
    lifecycle: Rows,
    registry: Registry,
    view: HookRuntimeView,
    scope: Scope,
}

impl Harness {
    fn new() -> Self {
        Self {
            store: Kept::default(),
            closing: Closed::default(),
            clock: FixedClock::new(),
            timer: FixedTimer::default(),
            tracer: Tracer::disabled(),
            screen: Screen::default(),
            lifecycle: Rows::default(),
            registry: Registry::new(),
            view: HookRuntimeView::empty(),
            scope: Scope::interactive("/workspace"),
        }
    }
}

/// Everything the turn carries from one attempt into the next.
struct Carried {
    messages: Vec<Message>,
    source: String,
    progress: StreamProgress,
    record: InterruptionRecord,
    line: RouteRecoveryLine,
    stop_state: CommonStopState,
    plan: TurnRecoveryPlan,
    abandoned: AbandonedToolStart,
    held: Held,
}

impl Carried {
    fn new() -> Self {
        Self {
            messages: Vec::new(),
            source: "as far as I got".to_owned(),
            progress: StreamProgress::default(),
            record: InterruptionRecord::new(),
            line: RouteRecoveryLine::new(),
            stop_state: CommonStopState::default(),
            plan: TurnRecoveryPlan::fresh(false, 4),
            abandoned: AbandonedToolStart::default(),
            held: Held::default(),
        }
    }
}

fn a_transport_failure() -> AttemptFailureError {
    AttemptFailureError::Provider {
        error: ProviderError::Transport {
            message: "the connection went".to_owned(),
            failure: NetworkFailure {
                cause: NetworkFailureCause::TransportInterrupted,
                delivery: Delivery::DefinitelyUnsent,
            },
        },
        metric: Box::new(TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(1),
        )),
    }
}

fn run(
    harness: &Harness,
    carried: &mut Carried,
    pause: Option<&CancelToken>,
    cancel: &CancelToken,
) -> Result<AfterFailedAttempt, FailedAttemptError> {
    run_failure(harness, carried, pause, cancel, a_transport_failure())
}

fn run_failure(
    harness: &Harness,
    carried: &mut Carried,
    pause: Option<&CancelToken>,
    cancel: &CancelToken,
    failure: AttemptFailureError,
) -> Result<AfterFailedAttempt, FailedAttemptError> {
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&harness.tracer, TraceContext::default());
    let user = UserTurn::new("do it");
    let route = RecoveryRoute::new(ModelId::new("a-model").expect("a usable model id"), false, false);

    let queued = QueuedPrompt::new(
        "do it",
        PromptRoute {
            model: ModelId::new("a-model").expect("a usable model id"),
            authorization: Credential::new("secret").expect("credential").into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: PermissionMode::Auto,
        },
    );

    let summary = crate::telemetry::TurnSummaryAccumulator::new(harness.clock.now(), "do it");
    block_on(settle_failed_attempt(
        FailedAttemptSeams {
            checkpoints: Some(&harness.store),
            failed_prompt_restorer: None,
            job: &queued,
            origin: ReviewOrigin::Root,
            clock: &harness.clock,
            timer: &harness.timer,
            tracer: &harness.tracer,
            context: TraceContext::default(),
            pause,
            cancel,
            answer: &mut carried.held,
            recovery_line: &mut carried.line,
            statuses: &harness.screen,
            lifecycle: &harness.lifecycle,
            registry: &harness.registry,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
            record: &mut carried.record,
            stop_state: &mut carried.stop_state,
            summary: &summary,
            plan: &mut carried.plan,
            abandoned: &mut carried.abandoned,
        },
        FailedAttemptFacts {
            failure: &failure,
            exhausted: None,
            progress: carried.progress,
            assistant_source: &carried.source,
            turn_id: NonZeroU64::new(7).expect("seven"),
            user: &user,
            current_turn_messages: &carried.messages,
            completed_tool_names: &[],
            route: &route,
        },
    ))
}

#[test]
fn an_attempt_that_can_be_asked_again_is_asked_again() {
    let harness = Harness::new();
    let mut carried = Carried::new();
    let cancel = CancelToken::new();

    let next = run(&harness, &mut carried, None, &cancel).expect("a failure that settles");

    assert_eq!(next, AfterFailedAttempt::Retry);
    assert_eq!(carried.plan.strategy, Some(Strategy::RetryRequest));
    assert_eq!(carried.plan.attempt, 1);
    assert_eq!(harness.screen.shown.lock().expect("nothing else holds this").len(), 1);
}

#[test]
fn repeated_stream_timeouts_keep_a_terminal_answer_in_history() {
    assert_stalled_history("as far as I got");
}

#[test]
fn repeated_stream_timeouts_keep_tool_only_work_in_history() {
    assert_stalled_history("");
}

fn assert_stalled_history(source: &str) {
    let harness = Harness::new();
    let mut carried = Carried::new();
    carried.source = source.to_owned();
    let call = trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("completed").unwrap(),
        ToolName::new("read_file").unwrap(),
        "{}".to_owned(),
    );
    carried.messages = vec![
        Message::assistant(None, vec![call.clone()]),
        Message::tool_result(
            call.id,
            call.name,
            "completed evidence".to_owned(),
            trogonai_harness_types::ToolStatus::Success,
        ),
    ];
    let failure = || {
        let mut failure = a_transport_failure();
        let AttemptFailureError::Provider {
            error: ProviderError::Transport { failure: network, .. },
            ..
        } = &mut failure
        else {
            unreachable!()
        };
        network.cause = NetworkFailureCause::StreamStalled;
        failure
    };
    let cancel = CancelToken::new();
    for _ in 0..3 {
        assert_eq!(
            run_failure(&harness, &mut carried, None, &cancel, failure()).unwrap(),
            AfterFailedAttempt::Retry
        );
    }
    harness.clock.advance(Duration::from_secs(61));
    assert_eq!(
        run_failure(&harness, &mut carried, None, &cancel, failure()).unwrap(),
        AfterFailedAttempt::Over
    );
    let history = harness.closing.history.lock().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].user().unwrap().text, "do it");
    let execution = history[0].execution().unwrap();
    assert_eq!(execution.tool_steps[0].tool_results[0].output, "completed evidence");
    assert_eq!(
        trogonai_harness_session::parse_durable_execution(&trogonai_harness_session::durable_execution_json(execution))
            .unwrap(),
        *execution
    );
    assert_eq!(
        *harness.closing.endings.lock().unwrap(),
        [TurnPresentationOutcome::Failed]
    );
}

#[test]
fn a_retry_is_written_down_before_the_backoff_rather_than_after_it() {
    let harness = Harness::new();
    let mut carried = Carried::new();
    let cancel = CancelToken::new();

    run(&harness, &mut carried, None, &cancel).expect("a failure that settles");

    let kept = harness.store.checkpoints.lock().expect("nothing else holds this");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].assistant_source.as_str(), Some("as far as I got"));
}

#[test]
fn a_turn_asked_to_hold_holds_without_consulting_the_policy() {
    let harness = Harness::new();
    let mut carried = Carried::new();
    let cancel = CancelToken::new();
    let pause = CancelToken::new();
    pause.cancel();

    let next = run(&harness, &mut carried, Some(&pause), &cancel).expect("a failure that settles");

    assert_eq!(next, AfterFailedAttempt::Over);
    assert_eq!(carried.held.flushes, 1);
    assert_eq!(
        harness.closing.endings.lock().expect("nothing else holds this")[..],
        [TurnPresentationOutcome::Paused]
    );
}

#[test]
fn a_turn_somebody_stopped_ends_stopped_rather_than_retrying() {
    let harness = Harness::new();
    let mut carried = Carried::new();
    let cancel = CancelToken::new();
    cancel.cancel();

    let next = run(&harness, &mut carried, None, &cancel).expect("a failure that settles");

    assert_eq!(next, AfterFailedAttempt::Over);
    assert_eq!(
        harness.closing.endings.lock().expect("nothing else holds this")[..],
        [TurnPresentationOutcome::Interrupted]
    );
}

#[test]
fn a_spent_budget_returns_to_admission_without_waiting() {
    let harness = Harness::new();
    let mut carried = Carried::new();
    carried.plan.attempt = carried.plan.attempt_limit - 1;
    let cancel = CancelToken::new();

    let next = run(&harness, &mut carried, None, &cancel).expect("a failure that settles");

    assert_eq!(next, AfterFailedAttempt::Retry);
    assert_eq!(carried.plan.attempt, carried.plan.attempt_limit);
    assert_eq!(harness.timer.clock().elapsed(), std::time::Duration::ZERO);
    assert_eq!(harness.screen.shown.lock().expect("nothing else holds this").len(), 0);
}

#[test]
fn a_connection_lost_after_output_is_recorded_and_continued_as_an_interruption() {
    let harness = Harness::new();
    let mut carried = Carried::new();
    carried.progress = StreamProgress {
        text_bytes: carried.source.len(),
        attempt_text_bytes: carried.source.len(),
        ..StreamProgress::default()
    };
    let mut failure = a_transport_failure();
    let AttemptFailureError::Provider {
        error: ProviderError::Transport { failure: network, .. },
        ..
    } = &mut failure
    else {
        unreachable!()
    };
    network.cause = NetworkFailureCause::ConnectivityLost;

    let next = run_failure(&harness, &mut carried, None, &CancelToken::new(), failure).expect("a failure that settles");

    assert_eq!(next, AfterFailedAttempt::Retry);
    assert_eq!(carried.plan.cause, FailureCause::TransportInterrupted);
    assert_eq!(carried.plan.strategy, Some(Strategy::ContinueResponse));
    assert_eq!(carried.plan.attempt, 1);
}
