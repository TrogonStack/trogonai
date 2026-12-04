use std::sync::Mutex;
use std::time::SystemTime;

use async_trait::async_trait;
use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_contracts::Scope;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter, TraceContext, Tracer};
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::chat::ToolStatus;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{Disposition, ToolCall, ToolCallId, ToolName, TurnId};

use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;

use super::*;

#[derive(Debug, Default)]
struct Recorded {
    finalized: Vec<(TurnId, TurnPresentationOutcome)>,
    propagated: Vec<HistoryTurn>,
}

#[derive(Default)]
struct Sink {
    recorded: Mutex<Recorded>,
}

impl Sink {
    fn recorded(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().expect("an unpoisoned log")
    }
}

#[async_trait(?Send)]
impl TurnClosing for Sink {
    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.recorded().finalized.push((turn, outcome));
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        self.recorded().propagated.push(turn);
        Ok(())
    }

    async fn publish_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        Ok(())
    }
}

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("agent")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn summary() -> TurnSummaryAccumulator {
    TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "read it")
}

fn a_turn_that_read_a_file() -> Vec<Message> {
    vec![
        Message::user("read it"),
        Message::assistant(
            None,
            vec![ToolCall::local(
                ToolCallId::new("c1").expect("a usable call id"),
                ToolName::new("read_file").expect("a usable tool name"),
                r#"{"path":"a.txt"}"#.to_owned(),
            )],
        ),
        Message::ToolResult {
            tool_call_id: ToolCallId::new("c1").expect("a usable call id"),
            tool_name: ToolName::new("read_file").expect("a usable tool name"),
            content: "file contents".to_owned(),
            status: ToolStatus::Success,
            memory: None,
            created_at: None,
        },
    ]
}

#[test]
fn a_turn_that_came_back_without_recording_itself_is_recorded_as_finished() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(3), lifecycle);

    block_on(close_unrecorded_turn(&mut guard, UnrecordedTurn::Completed)).expect("a turn that could be ended");

    assert_eq!(
        sink.recorded().finalized,
        vec![(TurnId::new(3), TurnPresentationOutcome::Completed)]
    );
}

#[test]
fn a_turn_whose_loop_gave_up_without_an_ending_is_recorded_as_failed() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(4), lifecycle);

    block_on(close_unrecorded_turn(&mut guard, UnrecordedTurn::Failed)).expect("a turn that could be ended");

    assert_eq!(
        sink.recorded().finalized,
        vec![(TurnId::new(4), TurnPresentationOutcome::Failed)]
    );
}

#[test]
fn a_turn_that_already_ended_is_not_ended_a_second_time() {
    let sink = Sink::default();
    let (tracer, written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(5), lifecycle);

    block_on(guard.finish(TurnPresentationOutcome::Completed, None, None)).expect("a turn that could be ended");
    block_on(close_unrecorded_turn(&mut guard, UnrecordedTurn::Failed)).expect("a turn that was already over");

    assert_eq!(sink.recorded().finalized.len(), 1);
    assert_eq!(
        sink.recorded().finalized[0].1,
        TurnPresentationOutcome::Completed,
        "the ending the turn chose is the one that stands"
    );
    assert!(
        !written.written().contains("duplicate"),
        "a turn that ended is left alone rather than refused a second ending"
    );
}

#[test]
fn a_failed_turn_ends_on_the_answer_a_person_had_already_read() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(6), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());
    let mut stop = CommonStopState {
        retained_candidate: Some("here is what I found".to_owned()),
        ..CommonStopState::default()
    };

    block_on(settle_abandoned_turn(
        &mut guard,
        &FixedClock::new(),
        &mut stop,
        &summary(),
        &mut finish_trace,
        AbandonedTurn {
            user: UserTurn::new("read it"),
            current_turn_messages: &[],
        },
    ))
    .expect("a turn that could be ended");

    match &sink.recorded().propagated[0] {
        HistoryTurn::Assistant(turn) => {
            assert!(turn.assistant.contains("here is what I found"));
        }
        other => panic!("expected an assistant turn, got {other:?}"),
    }
    assert_eq!(sink.recorded().finalized[0].1, TurnPresentationOutcome::Failed);
}

#[test]
fn a_failed_turn_with_nothing_said_ends_on_what_it_ran() {
    let sink = Sink::default();
    let (tracer, written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());
    let mut stop = CommonStopState::default();

    block_on(settle_abandoned_turn(
        &mut guard,
        &FixedClock::new(),
        &mut stop,
        &summary(),
        &mut finish_trace,
        AbandonedTurn {
            user: UserTurn::new("read it"),
            current_turn_messages: &a_turn_that_read_a_file(),
        },
    ))
    .expect("a turn that could be ended");

    match &sink.recorded().propagated[0] {
        HistoryTurn::Assistant(turn) => {
            assert_eq!(turn.assistant, "", "the model never got to say anything");
            assert_eq!(turn.execution.files[0].path, "a.txt");
        }
        other => panic!("expected an assistant turn, got {other:?}"),
    }
    assert!(
        written.written().contains("outcome_kind=error"),
        "a loop that gave up for no better reason says so"
    );
}

#[test]
fn a_failed_turn_with_nothing_at_all_is_left_for_the_caller_to_end() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(8), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());
    let mut stop = CommonStopState::default();

    block_on(settle_abandoned_turn(
        &mut guard,
        &FixedClock::new(),
        &mut stop,
        &summary(),
        &mut finish_trace,
        AbandonedTurn {
            user: UserTurn::new("read it"),
            current_turn_messages: &[Message::user("read it")],
        },
    ))
    .expect("a turn that could be ended");

    assert!(sink.recorded().finalized.is_empty());
    assert_eq!(guard.state(), FinalizationState::Open);
}

#[test]
fn a_turn_already_building_its_ending_is_left_to_finish_it() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(9), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());
    let mut stop = CommonStopState {
        retained_candidate: Some("here is what I found".to_owned()),
        terminal_materializing: true,
        ..CommonStopState::default()
    };

    block_on(settle_abandoned_turn(
        &mut guard,
        &FixedClock::new(),
        &mut stop,
        &summary(),
        &mut finish_trace,
        AbandonedTurn {
            user: UserTurn::new("read it"),
            current_turn_messages: &a_turn_that_read_a_file(),
        },
    ))
    .expect("a turn left to end itself");

    assert!(sink.recorded().propagated.is_empty());
    assert_eq!(guard.state(), FinalizationState::Open);
}

#[test]
fn a_failure_after_the_turn_already_ended_records_nothing_more() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(10), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());
    block_on(guard.finish(TurnPresentationOutcome::Completed, None, None)).expect("a turn that could be ended");

    block_on(settle_abandoned_turn(
        &mut guard,
        &FixedClock::new(),
        &mut CommonStopState {
            retained_candidate: Some("here is what I found".to_owned()),
            ..CommonStopState::default()
        },
        &summary(),
        &mut finish_trace,
        AbandonedTurn {
            user: UserTurn::new("read it"),
            current_turn_messages: &a_turn_that_read_a_file(),
        },
    ))
    .expect("a turn that was already over");

    assert!(sink.recorded().propagated.is_empty());
    assert_eq!(sink.recorded().finalized.len(), 1);
}
