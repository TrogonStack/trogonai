use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{HandlerError, HandlerName, Hook, PostTurnEndHandler, PostTurnEndInput, Scope};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_tooling::{HookRuntime, HookRuntimeView};
use trogonai_harness_types::chat::ToolStatus;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

use super::*;

#[derive(Debug, Default)]
struct Recorded {
    finalized: Vec<(TurnId, TurnPresentationOutcome, Option<Disposition>)>,
    propagated: Vec<HistoryTurn>,
    /// How many stops the closer had heard each time the history was offered a turn.
    stops_heard_when_propagated: Vec<usize>,
    published: Vec<FinishedPrompt>,
    stops: Vec<PromptOutcome>,
}

#[derive(Default)]
struct Sink {
    recorded: Mutex<Recorded>,
    refuse_finalize: bool,
    refuse_propagate: bool,
    refuse_publish: bool,
}

impl Sink {
    fn recorded(&self) -> std::sync::MutexGuard<'_, Recorded> {
        self.recorded.lock().expect("an unpoisoned log")
    }
}

#[async_trait(?Send)]
impl TurnClosing for Sink {
    fn record_stop(&self, outcome: PromptOutcome) {
        self.recorded().stops.push(outcome);
    }

    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        if self.refuse_finalize {
            return Err(TurnClosingError::new("the turn store is gone"));
        }
        self.recorded().finalized.push((turn, outcome, disposition));
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        if self.refuse_propagate {
            return Err(TurnClosingError::new("the history would not take it"));
        }
        let mut recorded = self.recorded();
        let heard = recorded.stops.len();
        recorded.stops_heard_when_propagated.push(heard);
        recorded.propagated.push(turn);
        Ok(())
    }

    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        if self.refuse_publish {
            return Err(TurnClosingError::new("nobody is listening"));
        }
        self.recorded().published.push(finished);
        Ok(())
    }
}

struct Watching {
    name: HandlerName,
    seen: Mutex<Vec<TurnPresentationOutcome>>,
}

impl Watching {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            name: HandlerName::new("watching").expect("a usable handler name"),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn firings(&self) -> Vec<TurnPresentationOutcome> {
        self.seen.lock().expect("an unpoisoned log").clone()
    }
}

impl Hook for Watching {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PostTurnEndHandler for Watching {
    async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError> {
        self.seen.lock().expect("an unpoisoned log").push(input.outcome);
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

fn scope() -> Scope {
    Scope::interactive("/workspace")
}

fn call(id: &str, name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a usable call id"),
        ToolName::new(name).expect("a usable tool name"),
        arguments_json.to_owned(),
    )
}

fn a_turn_that_did_something() -> Vec<Message> {
    vec![
        Message::user("read it"),
        Message::assistant(
            Some("reading".to_owned()),
            vec![call("c1", "read_file", r#"{"path":"a.txt"}"#)],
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

fn summary() -> TurnSummaryAccumulator {
    TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "read it")
}

#[derive(Default)]
struct Said {
    emitted: Mutex<Vec<TextEmission>>,
}

impl Said {
    fn emitted(&self) -> Vec<TextEmission> {
        self.emitted.lock().expect("an unpoisoned log").clone()
    }
}

#[async_trait(?Send)]
impl TextEmitter for Said {
    async fn push_text(&self, emission: TextEmission) {
        self.emitted.lock().expect("an unpoisoned log").push(emission);
    }
}

fn finished_for(text: &str) -> FinishedPrompt {
    FinishedPrompt::new(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("do the thing"),
        text,
    ))))
}

#[test]
fn a_paused_recovery_ends_the_turn_and_says_it_is_waiting() {
    let sink = Sink::default();
    let (tracer, written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());

    block_on(finish_recovery_paused(&mut guard, &mut finish_trace)).expect("a turn that could be ended");

    assert_eq!(
        sink.recorded().finalized,
        vec![(TurnId::new(7), TurnPresentationOutcome::Paused, None)]
    );
    assert!(sink.recorded().published.is_empty());
    assert!(finish_trace.emitted());
    assert!(written.written().contains("outcome_kind=recovery_paused"));
}

#[test]
fn a_pause_that_could_not_be_recorded_is_not_traced_as_an_ending() {
    let sink = Sink {
        refuse_finalize: true,
        ..Sink::default()
    };
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());

    block_on(finish_recovery_paused(&mut guard, &mut finish_trace)).expect_err("a turn that could not be ended");

    assert!(!finish_trace.emitted());
    assert_eq!(guard.state(), FinalizationState::Fatal);
}

#[test]
fn a_failed_turn_says_why_and_keeps_what_it_had_already_shown() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(5), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default()).reporting_to(&sink);
    let said = Said::default();
    let clock = FixedClock::new();
    let mut stop = CommonStopState {
        retained_candidate: Some("here is what I found".to_owned()),
        ..CommonStopState::default()
    };
    let messages = a_turn_that_did_something();

    block_on(finish_failed_turn_with_notice(
        &mut guard,
        &clock,
        &said,
        &mut stop,
        &summary(),
        &mut finish_trace,
        FailedTurnNotice {
            user: UserTurn::new("read it"),
            current_turn_messages: &messages,
            notice: "trogonai-agent ran out of steps",
            trace_outcome: PromptOutcome::StepLimit,
        },
    ))
    .expect("a turn that could be ended");

    assert_eq!(
        said.emitted(),
        vec![TextEmission::Operational(
            "trogonai-agent ran out of steps\n".to_owned()
        )],
        "the person reads the reason once, on its own line"
    );
    assert!(stop.terminal_materializing);
    let recorded = sink.recorded();
    let HistoryTurn::Assistant(turn) = &recorded.propagated[0] else {
        panic!("the history was offered {:?}", recorded.propagated);
    };
    assert_eq!(turn.assistant, "here is what I found\ntrogonai-agent ran out of steps");
    assert!(!turn.execution.is_empty(), "what the turn did before it failed is kept");
    assert_eq!(
        recorded.stops_heard_when_propagated,
        vec![1],
        "the closer hears why the turn stopped before the history keeps it"
    );
    assert_eq!(
        recorded.finalized,
        vec![(TurnId::new(5), TurnPresentationOutcome::Failed, None)]
    );
}

#[test]
fn the_closer_hears_the_first_stop_reason_and_only_that_one() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default()).reporting_to(&sink);

    finish_trace.finish(PromptOutcome::StepLimit);
    finish_trace.finish(PromptOutcome::Error);

    assert_eq!(sink.recorded().stops, vec![PromptOutcome::StepLimit]);
}

#[test]
fn a_trace_nobody_asked_to_report_tells_no_closer() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());

    finish_trace.finish(PromptOutcome::StepLimit);

    assert!(sink.recorded().stops.is_empty());
}

#[test]
fn a_failed_turn_that_had_shown_nothing_ends_on_the_reason_alone() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(5), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::default());
    let said = Said::default();
    let clock = FixedClock::new();
    let mut stop = CommonStopState::default();

    block_on(finish_failed_turn_with_notice(
        &mut guard,
        &clock,
        &said,
        &mut stop,
        &summary(),
        &mut finish_trace,
        FailedTurnNotice {
            user: UserTurn::new("read it"),
            current_turn_messages: &[],
            notice: "trogonai-agent ran out of steps",
            trace_outcome: PromptOutcome::StepLimit,
        },
    ))
    .expect("a turn that could be ended");

    assert!(!stop.terminal_materializing);
    let recorded = sink.recorded();
    let HistoryTurn::Assistant(turn) = &recorded.propagated[0] else {
        panic!("the history was offered {:?}", recorded.propagated);
    };
    assert_eq!(turn.assistant, "trogonai-agent ran out of steps");
}

#[test]
fn a_turn_ends_once_and_says_how() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(1), lifecycle);

    block_on(guard.finish(
        TurnPresentationOutcome::Completed,
        Some(Disposition::Completed),
        Some(finished_for("done")),
    ))
    .expect("a turn that could be ended");

    let recorded = sink.recorded();
    assert_eq!(
        recorded.finalized,
        vec![(
            TurnId::new(1),
            TurnPresentationOutcome::Completed,
            Some(Disposition::Completed)
        )]
    );
    assert_eq!(recorded.published.len(), 1);
    assert_eq!(
        recorded.published[0].terminal_outcome,
        Some(TurnPresentationOutcome::Completed),
        "the published turn carries the outcome it ended on"
    );
    assert_eq!(guard.state(), FinalizationState::Emitted);
}

#[test]
fn a_second_ending_changes_nothing_and_is_written_down() {
    let sink = Sink::default();
    let (tracer, written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(4), lifecycle);

    block_on(guard.finish(TurnPresentationOutcome::Completed, None, None)).expect("a turn that could be ended");
    block_on(guard.finish(
        TurnPresentationOutcome::Failed,
        None,
        Some(finished_for("a later path found its own reason")),
    ))
    .expect("a second ending is not an error");

    let recorded = sink.recorded();
    assert_eq!(recorded.finalized.len(), 1, "the turn ended once");
    assert!(
        recorded.published.is_empty(),
        "a turn that already ended does not publish a second answer"
    );
    let log = written.written();
    assert!(
        log.contains("duplicate turn finalization ignored turn_id=4 state=emitted"),
        "log was {log}"
    );
}

#[test]
fn a_turn_that_could_not_be_ended_publishes_nothing_and_may_not_try_again() {
    let sink = Sink {
        refuse_finalize: true,
        ..Sink::default()
    };
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(2), lifecycle);

    let refused = block_on(guard.finish(TurnPresentationOutcome::Completed, None, Some(finished_for("done"))));

    assert!(refused.is_err());
    assert_eq!(guard.state(), FinalizationState::Fatal);
    assert!(sink.recorded().published.is_empty());

    block_on(guard.finish(TurnPresentationOutcome::Failed, None, None))
        .expect("a turn already past ending is not an error");
    assert!(
        sink.recorded().finalized.is_empty(),
        "a fatal guard does not go back and try the store again"
    );
}

#[test]
fn the_post_turn_end_hook_hears_about_a_turn_whose_answer_could_not_be_published() {
    let sink = Sink {
        refuse_publish: true,
        ..Sink::default()
    };
    let (tracer, _written) = traced();
    let handler = Watching::new();
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime
        .register_post_turn_end(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(3), lifecycle);

    let published = block_on(guard.finish(TurnPresentationOutcome::Completed, None, Some(finished_for("done"))));

    assert!(published.is_err(), "the caller is told publishing failed");
    assert_eq!(
        handler.firings(),
        vec![TurnPresentationOutcome::Completed],
        "the turn ended, so whoever watches endings hears about it either way"
    );
}

#[test]
fn the_post_turn_end_hook_hears_about_a_turn_that_ended_normally() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let handler = Watching::new();
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime
        .register_post_turn_end(handler.clone())
        .expect("a free handler name");
    let view = runtime.freeze();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(3), lifecycle);

    block_on(guard.finish(TurnPresentationOutcome::Completed, None, None)).expect("a turn that could be ended");

    assert_eq!(handler.firings(), vec![TurnPresentationOutcome::Completed]);
}

#[test]
fn a_turn_is_offered_to_the_history_and_ended_even_when_the_history_refuses() {
    let sink = Sink {
        refuse_propagate: true,
        ..Sink::default()
    };
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(5), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());

    let refused = block_on(finish_assistant_terminal(
        &mut guard,
        AssistantTerminal {
            user: UserTurn::new("do the thing"),
            assistant_text: "done".to_owned(),
            provider_replay: None,
            execution: ExecutionMemory::default(),
            summary: None,
            outcome: TurnPresentationOutcome::Completed,
            disposition: None,
            trace_outcome: PromptOutcome::Error,
        },
        &mut finish_trace,
    ));

    assert!(refused.is_err(), "the caller hears the history refused");
    assert_eq!(
        sink.recorded().finalized.len(),
        1,
        "a history that will not take the turn is still a turn that ended"
    );
    assert_eq!(sink.recorded().published.len(), 1);
    assert!(finish_trace.emitted(), "the turn still said how it ended");
}

#[test]
fn what_the_model_said_reaches_the_history_beside_what_the_person_asked() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(6), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());

    block_on(finish_assistant_terminal(
        &mut guard,
        AssistantTerminal {
            user: UserTurn::new("do the thing"),
            assistant_text: "did the thing".to_owned(),
            provider_replay: None,
            execution: ExecutionMemory::default(),
            summary: None,
            outcome: TurnPresentationOutcome::Completed,
            disposition: None,
            trace_outcome: PromptOutcome::Background,
        },
        &mut finish_trace,
    ))
    .expect("a turn that could be ended");

    let recorded = sink.recorded();
    match &recorded.propagated[0] {
        HistoryTurn::Assistant(turn) => {
            assert_eq!(turn.user.text, "do the thing");
            assert_eq!(turn.assistant, "did the thing");
        }
        other => panic!("expected an assistant turn, got {other:?}"),
    }
    assert_eq!(
        recorded.propagated[0], recorded.published[0].turn,
        "the history and the surface are shown the same turn"
    );
}

#[test]
fn a_turn_that_only_ran_tools_still_ends_on_what_it_did() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());

    let mut stop = CommonStopState::default();
    let materialized = block_on(finish_execution_only_failure_if_needed(
        &mut guard,
        &FixedClock::new(),
        &mut stop,
        &summary(),
        &mut finish_trace,
        FailedAnswer {
            user: UserTurn::new("read it"),
            assistant_text: String::new(),
            current_turn_messages: &a_turn_that_did_something(),
            trace_outcome: PromptOutcome::StreamInterrupted,
        },
    ))
    .expect("a turn whose work could be read back");

    assert!(materialized);
    assert!(stop.terminal_materializing);
    let recorded = sink.recorded();
    match &recorded.propagated[0] {
        HistoryTurn::Assistant(turn) => {
            assert_eq!(turn.assistant, "", "the model never got to say anything");
            assert_eq!(turn.execution.files.len(), 1);
            assert_eq!(turn.execution.files[0].path, "a.txt");
        }
        other => panic!("expected an assistant turn, got {other:?}"),
    }
    assert_eq!(
        recorded.finalized[0].1,
        TurnPresentationOutcome::Failed,
        "a turn that only ran tools and stopped did not succeed"
    );
}

#[test]
fn a_turn_that_did_nothing_is_left_for_the_caller_to_end_its_own_way() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(8), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());

    let mut stop = CommonStopState::default();
    let materialized = block_on(finish_execution_only_failure_if_needed(
        &mut guard,
        &FixedClock::new(),
        &mut stop,
        &summary(),
        &mut finish_trace,
        FailedAnswer {
            user: UserTurn::new("read it"),
            assistant_text: String::new(),
            current_turn_messages: &[Message::user("read it")],
            trace_outcome: PromptOutcome::StreamInterrupted,
        },
    ))
    .expect("a turn whose work could be read back");

    assert!(!materialized);
    assert!(
        !stop.terminal_materializing,
        "a turn that showed nothing is not building an ending"
    );
    assert!(sink.recorded().finalized.is_empty());
    assert!(!finish_trace.emitted());
}

#[test]
fn a_failed_turn_keeps_what_the_person_had_already_read() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(9), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());

    let mut stop = CommonStopState {
        retained_candidate: Some("here is what I found".to_owned()),
        latest_partial: Some("and then".to_owned()),
        ..CommonStopState::default()
    };
    block_on(finalize_retained_candidate_failure(
        &mut guard,
        &FixedClock::new(),
        &mut stop,
        &summary(),
        &mut finish_trace,
        UserTurn::new("read it"),
        &[],
    ))
    .expect("a turn that could be ended");

    assert!(stop.terminal_materializing);

    match &sink.recorded().propagated[0] {
        HistoryTurn::Assistant(turn) => {
            assert!(turn.assistant.contains("here is what I found"));
            assert!(turn.assistant.contains("and then"));
        }
        other => panic!("expected an assistant turn, got {other:?}"),
    }
    assert_eq!(sink.recorded().finalized[0].1, TurnPresentationOutcome::Failed);
}

#[test]
fn a_failure_with_nothing_shown_yet_ends_on_an_empty_answer() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard = TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(10), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());

    block_on(finalize_retained_candidate_failure(
        &mut guard,
        &FixedClock::new(),
        &mut CommonStopState::default(),
        &summary(),
        &mut finish_trace,
        UserTurn::new("read it"),
        &[],
    ))
    .expect("a turn that could be ended");

    match &sink.recorded().propagated[0] {
        HistoryTurn::Assistant(turn) => assert_eq!(turn.assistant, ""),
        other => panic!("expected an assistant turn, got {other:?}"),
    }
}

#[test]
fn the_first_path_to_say_how_the_turn_ended_is_the_one_recorded() {
    let (tracer, written) = traced();
    let mut finish_trace = PromptFinishTrace::new(&tracer, TraceContext::new());

    finish_trace.finish(PromptOutcome::StepLimit);
    finish_trace.finish(PromptOutcome::Error);

    let log = written.written();
    assert!(log.contains("outcome_kind=step_limit"), "log was {log}");
    assert!(
        !log.contains("outcome_kind=error"),
        "a later path describes the state the first one left, log was {log}"
    );
}

#[test]
fn every_way_a_turn_can_end_has_a_name_of_its_own() {
    let outcomes = [
        PromptOutcome::Background,
        PromptOutcome::Cancelled,
        PromptOutcome::ContentFilter,
        PromptOutcome::DuplicateToolIdentity,
        PromptOutcome::EmptyResponse,
        PromptOutcome::ToolProgressStalled,
        PromptOutcome::LiveOperationWaitExceeded,
        PromptOutcome::Error,
        PromptOutcome::HttpError,
        PromptOutcome::Interrupted,
        PromptOutcome::InvalidToolFinish,
        PromptOutcome::MalformedProviderResult,
        PromptOutcome::MalformedProviderToolArguments,
        PromptOutcome::MalformedToolIdentity,
        PromptOutcome::PermissionRecoveryFallback,
        PromptOutcome::ProviderError,
        PromptOutcome::ProviderOutcomeUnknown,
        PromptOutcome::ProviderLength,
        PromptOutcome::RecoveryPaused,
        PromptOutcome::RequiredVisionCallMissing,
        PromptOutcome::RouteRecoveryStopped,
        PromptOutcome::StepLimit,
        PromptOutcome::StreamInterrupted,
    ];

    let names: std::collections::BTreeSet<&str> = outcomes.iter().map(|outcome| outcome.label()).collect();

    assert_eq!(names.len(), outcomes.len());
}

#[test]
fn a_turn_that_had_settled_on_an_answer_ends_on_it() {
    let ending = FailedTurnEnding::of(ShownAnswer {
        retained_candidate: Some("here is what I found"),
        latest_partial: Some("and then"),
        streamed_text: "ignored",
        answer_content: Some("ignored too"),
    });

    assert_eq!(
        ending,
        FailedTurnEnding::Retained(RetainedAnswer {
            candidate: Some("here is what I found"),
            latest_partial: Some("and then"),
        })
    );
    assert!(ending.materializes());
}

#[test]
fn a_turn_that_had_only_started_speaking_ends_on_what_it_said() {
    let ending = FailedTurnEnding::of(ShownAnswer {
        streamed_text: "I was about to",
        answer_content: Some("never read"),
        ..ShownAnswer::default()
    });

    assert_eq!(ending, FailedTurnEnding::Partial("I was about to"));
    assert!(ending.materializes());
}

#[test]
fn a_turn_that_streamed_nothing_falls_back_to_what_the_answer_carried() {
    let ending = FailedTurnEnding::of(ShownAnswer {
        answer_content: Some("all at once"),
        ..ShownAnswer::default()
    });

    assert_eq!(ending, FailedTurnEnding::Partial("all at once"));
}

#[test]
fn a_turn_whose_only_words_were_blank_counts_as_having_said_nothing() {
    let ending = FailedTurnEnding::of(ShownAnswer {
        streamed_text: " \t\r\n",
        ..ShownAnswer::default()
    });

    assert_eq!(ending, FailedTurnEnding::WhatItDid);
    assert!(!ending.materializes());
}

#[test]
fn a_turn_that_never_said_anything_ends_on_what_it_did() {
    let ending = FailedTurnEnding::of(ShownAnswer::default());

    assert_eq!(ending, FailedTurnEnding::WhatItDid);
    assert!(!ending.materializes());
}

#[test]
fn a_stopped_turn_keeps_history_and_presentation_apart() {
    let terminal = stop_terminal_text(Some("kept answer"), Some("still streaming"));
    assert_eq!(terminal.history, "still streaming");
    assert_eq!(terminal.presentation.as_deref(), Some("kept answer\nstill streaming"));
}

#[derive(Default)]
struct Leases {
    released: Mutex<Vec<String>>,
    fail: bool,
}

#[async_trait(?Send)]
impl AgentTerminalLeaseReleaser for Leases {
    async fn release_agent_terminal_lease(&self, session_id: &str) -> Result<(), TurnClosingError> {
        if self.fail {
            return Err(TurnClosingError::new("the lease store is gone"));
        }
        self.released
            .lock()
            .expect("an unpoisoned log")
            .push(session_id.to_owned());
        Ok(())
    }
}

#[test]
fn terminal_leases_are_released_when_the_turn_ends() {
    let sink = Sink::default();
    let (tracer, _written) = traced();
    let leases = Leases::default();
    let view = HookRuntimeView::empty();
    let scope = scope();
    let lifecycle = LifecycleContext::new(&view, &scope);
    let mut guard =
        TurnFinalizationGuard::new(&sink, &tracer, TurnId::new(11), lifecycle).with_terminal_leases(&leases);
    guard.track_agent_terminal_lease("session-a");
    guard.track_agent_terminal_lease("session-b");
    guard.remove_agent_terminal_lease("session-a");

    block_on(guard.finish(TurnPresentationOutcome::Completed, None, None)).expect("a turn that could be ended");

    assert_eq!(
        *leases.released.lock().expect("an unpoisoned log"),
        vec!["session-b".to_owned()]
    );
}
