use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_contracts::Scope;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{Disposition, RouteRecoveryKind, RouteRecoveryStatus, TurnPresentationOutcome};

use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;
use trogonai_harness_types::TurnId;

use super::*;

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

#[derive(Debug, Default)]
struct Screen {
    drawn: Mutex<Vec<String>>,
}

#[async_trait(?Send)]
impl RouteRecoverySink for Screen {
    async fn show(&self, _status: RouteRecoveryStatus) {
        self.drawn
            .lock()
            .expect("nothing else holds this")
            .push("shown".to_owned());
    }

    async fn clear(&self) {
        self.drawn
            .lock()
            .expect("nothing else holds this")
            .push("cleared".to_owned());
    }
}

fn a_stopped_turn(user: &UserTurn) -> InterruptedTurn<'_> {
    InterruptedTurn {
        user,
        partial_assistant: None,
        active_tool_call: None,
        completed_tool_names: &[],
        current_turn_messages: &[],
        retained_candidate: None,
    }
}

#[test]
fn a_stopped_turn_takes_its_line_down_and_ends_once() {
    let closing = Closed::default();
    let screen = Screen::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(3), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    block_on(line.show(
        &screen,
        RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast),
    ));
    let user = UserTurn::new("stop");

    let first = block_on(interrupt_turn(
        InterruptSeams {
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
            record: &mut record,
        },
        a_stopped_turn(&user),
    ))
    .expect("a turn that could stop");

    assert!(first);
    assert_eq!(
        screen.drawn.lock().expect("nothing else holds this")[..],
        ["shown".to_owned(), "cleared".to_owned()]
    );
    assert_eq!(
        closing.endings.lock().expect("nothing else holds this")[..],
        [TurnPresentationOutcome::Interrupted]
    );
    assert!(finish_trace.emitted());
}

#[test]
fn a_second_path_finding_the_same_stop_does_not_end_the_turn_again() {
    let closing = Closed::default();
    let screen = Screen::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(3), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    let user = UserTurn::new("stop");

    for _ in 0..2 {
        block_on(interrupt_turn(
            InterruptSeams {
                clock: &clock,
                tracer: &tracer,
                context: TraceContext::default(),
                recovery_line: &mut line,
                statuses: &screen,
                finalization: &mut finalization,
                finish_trace: &mut finish_trace,
                record: &mut record,
            },
            a_stopped_turn(&user),
        ))
        .expect("a turn that could stop");
    }

    assert_eq!(closing.endings.lock().expect("nothing else holds this").len(), 1);
}

#[test]
fn a_stop_the_turn_noticed_says_whether_a_call_was_running() {
    let closing = Closed::default();
    let screen = Screen::default();
    let clock = FixedClock::new();
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("interrupt")))
        .with_sink(sink.clone());
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut finalization = TurnFinalizationGuard::new(&closing, &tracer, TurnId::new(3), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let mut record = InterruptionRecord::new();
    let mut line = RouteRecoveryLine::new();
    let user = UserTurn::new("stop");

    block_on(interrupt_turn(
        InterruptSeams {
            clock: &clock,
            tracer: &tracer,
            context: TraceContext::default(),
            recovery_line: &mut line,
            statuses: &screen,
            finalization: &mut finalization,
            finish_trace: &mut finish_trace,
            record: &mut record,
        },
        a_stopped_turn(&user),
    ))
    .expect("a turn that could stop");

    assert!(sink.written().contains("active_tool_known=false"));
}
