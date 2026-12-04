use std::sync::Mutex;
use std::time::SystemTime;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::Scope;
use trogonai_harness_gateway::capabilities::GatewayMetadata;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{Disposition, ToolCall, ToolCallId, ToolName, ToolStatus, TurnId};

use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;

use super::*;

#[derive(Default)]
struct Closed {
    propagated: Mutex<Vec<HistoryTurn>>,
    finalized: Mutex<Vec<TurnPresentationOutcome>>,
}

#[async_trait(?Send)]
impl TurnClosing for Closed {
    async fn finalize_turn(
        &self,
        _turn: TurnId,
        outcome: TurnPresentationOutcome,
        _disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.finalized.lock().expect("nothing else holds this").push(outcome);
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

#[derive(Default)]
struct Shown {
    refusals: Mutex<Vec<(HttpStatus, String, Option<CredentialSource>)>>,
}

#[async_trait(?Send)]
impl HttpFailureSink for Shown {
    async fn push_http_error(&self, status: HttpStatus, detail: &str, credential: Option<CredentialSource>) {
        self.refusals
            .lock()
            .expect("nothing else holds this")
            .push((status, detail.to_owned(), credential));
    }
}

struct Harness {
    closing: Closed,
    shown: Shown,
    clock: FixedClock,
    tracer: Tracer,
    view: HookRuntimeView,
    scope: Scope,
    summary: TurnSummaryAccumulator,
    capabilities: Capabilities,
}

impl Harness {
    fn new() -> Self {
        Self {
            closing: Closed::default(),
            shown: Shown::default(),
            clock: FixedClock::new(),
            tracer: Tracer::disabled(),
            view: HookRuntimeView::empty(),
            scope: Scope::interactive("/workspace"),
            summary: TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "read it"),
            capabilities: Capabilities::resolve(
                "provider/large-model",
                Some(&GatewayMetadata {
                    context_window: std::num::NonZeroU32::new(1_000_000),
                    ..GatewayMetadata::default()
                }),
            ),
        }
    }
}

fn a_turn_that_did_something() -> Vec<Message> {
    vec![
        Message::user("read it"),
        Message::assistant(
            Some("reading".to_owned()),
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

struct Refusal<'a> {
    status: HttpStatus,
    body: Option<&'a str>,
    streamed_text: &'a str,
    answer_content: Option<&'a str>,
    messages: &'a [Message],
}

impl Default for Refusal<'_> {
    fn default() -> Self {
        Self {
            status: HttpStatus::new(500),
            body: Some("upstream fell over"),
            streamed_text: "",
            answer_content: None,
            messages: &[],
        }
    }
}

fn end(harness: &Harness, stop: &mut CommonStopState, refusal: Refusal<'_>) {
    let lifecycle = LifecycleContext::new(&harness.view, &harness.scope);
    let mut finalization = TurnFinalizationGuard::new(&harness.closing, &harness.tracer, TurnId::new(7), lifecycle);
    let mut finish_trace = PromptFinishTrace::new(&harness.tracer, TraceContext::default());

    block_on(end_on_http_refusal(
        HttpFailureSeams {
            clock: &harness.clock,
            errors: &harness.shown,
            finalization: &mut finalization,
            stop_state: stop,
            summary: &harness.summary,
            finish_trace: &mut finish_trace,
        },
        RefusedRequest {
            status: refusal.status,
            body: refusal.body,
            model: "provider/large-model",
            capabilities: &harness.capabilities,
            credential: Some(CredentialSource::TrogonaiLogin),
            user: UserTurn::new("read it"),
            current_turn_messages: refusal.messages,
            streamed_text: refusal.streamed_text,
            answer_content: refusal.answer_content,
        },
    ))
    .expect("a refusal the turn could end on");

    assert!(finish_trace.emitted(), "the ending is written down");
}

fn assistant_text(harness: &Harness) -> String {
    match &harness.closing.propagated.lock().expect("the log")[0] {
        HistoryTurn::Assistant(turn) => turn.assistant.clone(),
        other => panic!("expected an assistant turn, got {other:?}"),
    }
}

#[test]
fn a_refusal_is_put_in_front_of_the_person_before_the_turn_ends() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();

    end(&harness, &mut stop, Refusal::default());

    let refusals = harness.shown.refusals.lock().expect("the log");
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].0, HttpStatus::new(500));
    assert_eq!(refusals[0].1, "upstream fell over");
    assert_eq!(refusals[0].2, Some(CredentialSource::TrogonaiLogin));
}

#[test]
fn a_body_that_is_all_whitespace_leaves_the_refusal_speaking_for_itself() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();

    end(
        &harness,
        &mut stop,
        Refusal {
            body: Some("  \r\n\t "),
            ..Refusal::default()
        },
    );

    assert_eq!(harness.shown.refusals.lock().expect("the log")[0].1, "");
}

#[test]
fn a_prompt_refused_for_its_size_says_what_the_model_would_have_taken() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();

    end(
        &harness,
        &mut stop,
        Refusal {
            status: HttpStatus::new(413),
            body: None,
            ..Refusal::default()
        },
    );

    let detail = harness.shown.refusals.lock().expect("the log")[0].1.clone();
    assert!(detail.contains("model=provider/large-model"));
    assert!(detail.contains("context_window_tokens=1000000"));
}

#[test]
fn a_turn_that_had_settled_on_an_answer_ends_on_it() {
    let harness = Harness::new();
    let mut stop = CommonStopState {
        retained_candidate: Some("here is what I found".to_owned()),
        latest_partial: Some("and then".to_owned()),
        ..CommonStopState::default()
    };

    end(
        &harness,
        &mut stop,
        Refusal {
            streamed_text: "ignored while an answer stands",
            ..Refusal::default()
        },
    );

    let said = assistant_text(&harness);
    assert!(said.contains("here is what I found"));
    assert!(said.contains("and then"));
    assert!(!said.contains("ignored while an answer stands"));
    assert!(stop.terminal_materializing);
}

#[test]
fn a_turn_that_had_only_a_fragment_ends_on_the_fragment() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();

    end(
        &harness,
        &mut stop,
        Refusal {
            streamed_text: "half an answer",
            answer_content: Some("never reached"),
            ..Refusal::default()
        },
    );

    assert_eq!(assistant_text(&harness), "half an answer");
    assert!(stop.terminal_materializing);
}

#[test]
fn a_turn_whose_answer_never_reached_the_stream_ends_on_what_the_answer_carried() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();

    end(
        &harness,
        &mut stop,
        Refusal {
            answer_content: Some("all of it at once"),
            ..Refusal::default()
        },
    );

    assert_eq!(assistant_text(&harness), "all of it at once");
}

#[test]
fn a_turn_that_said_nothing_but_ran_something_ends_on_what_it_ran() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();
    let messages = a_turn_that_did_something();

    end(
        &harness,
        &mut stop,
        Refusal {
            streamed_text: "  \n ",
            messages: &messages,
            ..Refusal::default()
        },
    );

    assert_eq!(assistant_text(&harness), "", "the model never got to say anything");
    match &harness.closing.propagated.lock().expect("the log")[0] {
        HistoryTurn::Assistant(turn) => assert_eq!(turn.execution.files.len(), 1),
        other => panic!("expected an assistant turn, got {other:?}"),
    }
    assert!(stop.terminal_materializing);
}

fn captured_context() -> trogonai_harness_types::context_note::CapturedRuntimeContext {
    trogonai_harness_types::context_note::CapturedRuntimeContext {
        fixed: vec!["trusted fixed instructions".into()],
        current: vec!["current workspace context".into()],
    }
}

#[test]
fn an_initial_context_snapshot_does_not_turn_a_refused_prompt_into_history() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();
    let messages = [
        Message::ContextSnapshot {
            snapshot: captured_context(),
        },
        Message::user("read it"),
    ];

    end(
        &harness,
        &mut stop,
        Refusal {
            status: HttpStatus::new(400),
            messages: &messages,
            ..Refusal::default()
        },
    );

    assert!(harness.closing.propagated.lock().unwrap().is_empty());
    assert_eq!(
        *harness.closing.finalized.lock().unwrap(),
        [TurnPresentationOutcome::Failed]
    );
    assert!(!stop.terminal_materializing);
}

#[test]
fn a_failed_turn_keeps_its_initial_context_when_tools_did_run() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();
    let snapshot = captured_context();
    let mut messages = a_turn_that_did_something();
    messages.insert(
        0,
        Message::ContextSnapshot {
            snapshot: snapshot.clone(),
        },
    );

    end(
        &harness,
        &mut stop,
        Refusal {
            status: HttpStatus::new(400),
            messages: &messages,
            ..Refusal::default()
        },
    );

    let history = harness.closing.propagated.lock().unwrap();
    let [HistoryTurn::Assistant(turn)] = history.as_slice() else {
        panic!("the work must be retained");
    };
    assert_eq!(turn.execution.initial_runtime_context.as_ref(), Some(&snapshot));
    assert_eq!(turn.execution.files.len(), 1);
    assert_eq!(turn.assistant, "");
    assert_eq!(
        *harness.closing.finalized.lock().unwrap(),
        [TurnPresentationOutcome::Failed]
    );
}

#[test]
fn a_turn_that_neither_said_nor_did_anything_ends_on_the_refusal_alone() {
    let harness = Harness::new();
    let mut stop = CommonStopState::default();

    end(&harness, &mut stop, Refusal::default());

    assert!(
        harness.closing.propagated.lock().expect("the log").is_empty(),
        "there is nothing to keep"
    );
    assert_eq!(
        *harness.closing.finalized.lock().expect("the log"),
        vec![TurnPresentationOutcome::Failed]
    );
    assert!(!stop.terminal_materializing);
}
