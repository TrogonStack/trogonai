use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::Scope;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{
    Disposition, ModelId, ModelRecoveryAction, ModelRecoveryCause, RouteRecoveryStatus, TurnId, TurnPresentationOutcome,
};

use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;
use crate::runtime_deps::CheckpointNotKeptError;
use crate::tool_presentation::ProvisionalToolStatuses;

use super::*;

#[derive(Default)]
struct Kept {
    checkpoints: Mutex<Vec<RecoveryCheckpoint>>,
    full: bool,
}

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Kept {
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        if self.full {
            return Err(CheckpointNotKeptError::new("no room left"));
        }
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

    async fn propagate_history_turn(&self, _turn: HistoryTurn) -> Result<(), TurnClosingError> {
        Ok(())
    }

    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }
}

/// An answer holding rendering back until somebody asks for it.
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

/// Whatever the turn is showing in place of its stream.
#[derive(Default)]
struct Screen {
    shown: Mutex<Vec<RouteRecoveryStatus>>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, status: RouteRecoveryStatus) {
        self.shown.lock().expect("nothing else holds this").push(status);
    }

    async fn clear(&self) {
        unreachable!("a turn that has ended does not take its own line down");
    }
}

fn a_route() -> RecoveryRoute {
    RecoveryRoute::new(ModelId::new("a-model").expect("a usable model id"), false, false)
}

fn a_pause() -> PausedTurn {
    PausedTurn {
        cause: FailureCause::ProviderUnavailable,
        tool_state: ToolEvidence::None,
        assistant_source: "as far as I got".to_owned(),
        route: a_route(),
        attempts: RecoveryAttempts::new(4, 2).reserving(),
        required_action: ModelRecoveryRequiredAction::ContinueLater,
        diagnostic: None,
    }
}

fn a_turn() -> InterruptedTurn<'static> {
    InterruptedTurn {
        turn_id: NonZeroU64::new(7).expect("seven"),
        user: UserTurn::new("keep going"),
        current_turn_messages: &[],
    }
}

#[test]
fn a_stopped_turn_is_written_down_before_it_is_ended() {
    let store = Kept::default();
    let closing = Closed::default();
    let clock = FixedClock::new();
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("agent")))
        .with_sink(sink.clone());
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut held = Held::default();
    let mut line = RouteRecoveryLine::new();
    let screen = Screen::default();

    block_on(pause_turn(
        PauseSeams {
            checkpoints: Some(&store),
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            answer: &mut held,
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
        },
        a_turn(),
        a_pause(),
    ))
    .expect("a turn that could stop");

    let kept = store.checkpoints.lock().expect("nothing else holds this");
    let checkpoint = kept.first().expect("one checkpoint");
    assert_eq!(checkpoint.cause, ModelRecoveryCause::ProviderUnavailable);
    assert_eq!(checkpoint.action, ModelRecoveryAction::Paused);
    assert_eq!(
        closing.endings.lock().expect("nothing else holds this")[..],
        [TurnPresentationOutcome::Paused]
    );
}

#[test]
fn a_turn_that_has_stopped_is_not_holding_a_request_open() {
    let store = Kept::default();
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut held = Held::default();
    let mut line = RouteRecoveryLine::new();
    let screen = Screen::default();

    block_on(pause_turn(
        PauseSeams {
            checkpoints: Some(&store),
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            answer: &mut held,
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
        },
        a_turn(),
        a_pause(),
    ))
    .expect("a turn that could stop");

    let kept = store.checkpoints.lock().expect("nothing else holds this");
    let checkpoint = kept.first().expect("one checkpoint");
    assert!(!checkpoint.attempts.outstanding_reservation());
}

#[test]
fn a_turn_whose_stop_could_not_be_written_down_does_not_end() {
    let store = Kept {
        full: true,
        ..Kept::default()
    };
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut held = Held::default();
    let mut line = RouteRecoveryLine::new();
    let screen = Screen::default();

    let failed = block_on(pause_turn(
        PauseSeams {
            checkpoints: Some(&store),
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            answer: &mut held,
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
        },
        a_turn(),
        a_pause(),
    ))
    .expect_err("a stop nobody could keep");

    assert!(matches!(failed, PauseFailedError::NotWritten(_)));
    assert!(closing.endings.lock().expect("nothing else holds this").is_empty());
    assert!(!finish_trace.emitted());
}

#[test]
fn a_paused_turn_shows_what_it_had_rendered_and_then_says_it_is_holding() {
    let store = Kept::default();
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut held = Held::default();
    let mut line = RouteRecoveryLine::new();
    let screen = Screen::default();

    block_on(pause_turn(
        PauseSeams {
            checkpoints: Some(&store),
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            answer: &mut held,
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
        },
        a_turn(),
        a_pause(),
    ))
    .expect("a turn that could stop");

    assert_eq!(
        held.flushes, 1,
        "a person reading a paused turn should see everything it had rendered"
    );
    assert_eq!(screen.shown.lock().expect("nothing else holds this").len(), 1);
    assert!(
        line.shown(),
        "the line has to be recorded as up or an ending would try to take it down again"
    );
}

#[test]
fn a_stop_nobody_could_write_down_shows_nothing_either() {
    let store = Kept {
        full: true,
        ..Kept::default()
    };
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut held = Held::default();
    let mut line = RouteRecoveryLine::new();
    let screen = Screen::default();

    block_on(pause_turn(
        PauseSeams {
            checkpoints: Some(&store),
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            answer: &mut held,
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
        },
        a_turn(),
        a_pause(),
    ))
    .expect_err("a stop nobody could keep");

    assert_eq!(
        held.flushes, 0,
        "a turn that is not stopping should not be shown as though it had"
    );
    assert!(screen.shown.lock().expect("nothing else holds this").is_empty());
}

#[test]
fn a_host_with_nowhere_to_keep_a_stop_still_ends_the_turn() {
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut held = Held::default();
    let mut line = RouteRecoveryLine::new();
    let screen = Screen::default();

    block_on(pause_turn(
        PauseSeams {
            checkpoints: None,
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            answer: &mut held,
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
        },
        a_turn(),
        a_pause(),
    ))
    .expect("a turn that could stop");

    assert_eq!(
        closing.endings.lock().expect("nothing else holds this")[..],
        [TurnPresentationOutcome::Paused]
    );
}
