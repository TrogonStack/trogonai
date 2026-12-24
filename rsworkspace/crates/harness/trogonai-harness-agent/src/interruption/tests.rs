use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::Scope;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_tooling::HookRuntimeView;
use trogonai_harness_types::chat::ToolStatus;
use trogonai_harness_types::{ToolCallId, TurnId};

use super::*;
use crate::finalization::{TurnClosing, TurnClosingError};
use crate::lifecycle::LifecycleContext;

#[derive(Default)]
struct Sink {
    propagated: Mutex<Vec<HistoryTurn>>,
    published: Mutex<Vec<FinishedPrompt>>,
    finalized: Mutex<Vec<TurnPresentationOutcome>>,
    refuse_propagate: bool,
}

#[async_trait(?Send)]
impl TurnClosing for Sink {
    async fn finalize_turn(
        &self,
        _turn: TurnId,
        outcome: TurnPresentationOutcome,
        _disposition: Option<trogonai_harness_types::Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.finalized.lock().expect("an unpoisoned log").push(outcome);
        Ok(())
    }

    async fn propagate_history_turn(&self, turn: HistoryTurn) -> Result<(), TurnClosingError> {
        if self.refuse_propagate {
            return Err(TurnClosingError::new("the history would not take it"));
        }
        self.propagated.lock().expect("an unpoisoned log").push(turn);
        Ok(())
    }

    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        self.published.lock().expect("an unpoisoned log").push(finished);
        Ok(())
    }
}

impl Sink {
    fn only_interrupted(&self) -> InterruptedHistoryTurn {
        let propagated = self.propagated.lock().expect("an unpoisoned log");
        assert_eq!(propagated.len(), 1, "one stop, one record");
        match &propagated[0] {
            HistoryTurn::Interrupted(turn) => (**turn).clone(),
            other => panic!("expected an interrupted turn, got {other:?}"),
        }
    }
}

fn traced(scopes: &str) -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(scopes)))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a usable tool name")
}

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a usable call id"),
        tool(name),
        r#"{"path":"a.txt"}"#.to_owned(),
    )
}

fn a_turn_that_read_a_file() -> Vec<Message> {
    vec![
        Message::user("read it"),
        Message::assistant(Some("reading".to_owned()), vec![call("c1", "read_file")]),
        Message::ToolResult {
            tool_call_id: ToolCallId::new("c1").expect("a usable call id"),
            tool_name: tool("read_file"),
            content: "file contents".to_owned(),
            status: ToolStatus::Success,
            memory: None,
            created_at: None,
        },
    ]
}

struct Fixture {
    sink: Sink,
    clock: FixedClock,
    tracer: Tracer,
    written: Arc<CapturingTraceSink>,
    view: HookRuntimeView,
    scope: Scope,
    user: UserTurn,
}

impl Fixture {
    fn new(scopes: &str) -> Self {
        let (tracer, written) = traced(scopes);
        Self {
            sink: Sink::default(),
            clock: FixedClock::new(),
            tracer,
            written,
            view: HookRuntimeView::empty(),
            scope: Scope::interactive("/workspace"),
            user: UserTurn::new("do the thing"),
        }
    }

    fn refusing_history(scopes: &str) -> Self {
        let mut fixture = Self::new(scopes);
        fixture.sink.refuse_propagate = true;
        fixture
    }

    fn guard(&self) -> TurnFinalizationGuard<'_> {
        TurnFinalizationGuard::new(
            &self.sink,
            &self.tracer,
            TurnId::new(1),
            LifecycleContext::new(&self.view, &self.scope),
        )
    }

    fn runtime(&self) -> InterruptionRuntime<'_> {
        InterruptionRuntime {
            clock: &self.clock,
            tracer: &self.tracer,
            trace_context: TraceContext::new(),
        }
    }
}

#[test]
fn a_stop_records_what_was_said_what_was_running_and_what_had_come_back() {
    let fixture = Fixture::new("interrupt");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();
    let active = call("c9", "run_command");
    let messages = a_turn_that_read_a_file();

    let materialized = block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: Some("I was saying"),
            active_tool_call: Some(&active),
            completed_tool_names: &[tool("read_file")],
            current_turn_messages: &messages,
            retained_candidate: None,
        },
    ))
    .expect("a stop that could be written down");

    assert!(materialized);
    let turn = fixture.sink.only_interrupted();
    assert_eq!(turn.assistant.as_deref(), Some("I was saying"));
    assert_eq!(
        turn.tool_call.as_ref().map(|call| call.name.as_str()),
        Some("run_command")
    );
    assert_eq!(turn.completed_tool_names, vec![tool("read_file")]);
    assert_eq!(
        turn.terminal_reason,
        InterruptedTerminalReason::Cancelled,
        "a stop is a cancellation until something says otherwise"
    );
    assert_eq!(
        *fixture.sink.finalized.lock().expect("an unpoisoned log"),
        vec![TurnPresentationOutcome::Interrupted]
    );
}

#[test]
fn only_the_calls_that_came_back_are_kept_as_what_the_turn_did() {
    let fixture = Fixture::new("interrupt");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();
    let messages = a_turn_that_read_a_file();

    block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: None,
            active_tool_call: None,
            completed_tool_names: &[],
            current_turn_messages: &messages,
            retained_candidate: None,
        },
    ))
    .expect("a stop that could be written down");

    let turn = fixture.sink.only_interrupted();
    assert_eq!(turn.execution.tool_steps.len(), 1);
    assert_eq!(turn.execution.files.len(), 1);
    assert_eq!(turn.execution.files[0].path, "a.txt");
}

#[test]
fn a_second_path_noticing_the_same_stop_writes_nothing_further() {
    let fixture = Fixture::new("interrupt");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    let first = block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: Some("first"),
            active_tool_call: None,
            completed_tool_names: &[],
            current_turn_messages: &[],
            retained_candidate: None,
        },
    ))
    .expect("a stop that could be written down");
    let second = block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: Some("second"),
            active_tool_call: None,
            completed_tool_names: &[],
            current_turn_messages: &[],
            retained_candidate: None,
        },
    ))
    .expect("a second noticing is not an error");

    assert!(first);
    assert!(!second);
    assert!(record.persisted());
    assert_eq!(fixture.sink.only_interrupted().assistant.as_deref(), Some("first"));
}

#[test]
fn a_stream_that_died_after_a_stop_was_recorded_adds_no_second_turn() {
    let fixture = Fixture::new("gateway");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: Some("stopped"),
            active_tool_call: None,
            completed_tool_names: &[],
            current_turn_messages: &[],
            retained_candidate: None,
        },
    ))
    .expect("a stop that could be written down");

    let later = block_on(record.persist_failed_partial_once(
        &mut guard,
        &fixture.runtime(),
        &fixture.user,
        "and then the stream died",
        &[],
    ))
    .expect("a later failure is not an error");

    assert!(!later);
    assert_eq!(fixture.sink.only_interrupted().assistant.as_deref(), Some("stopped"));
}

#[test]
fn the_answer_the_turn_had_settled_on_is_joined_to_what_arrived_after_it() {
    let fixture = Fixture::new("interrupt");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: Some("and then"),
            active_tool_call: None,
            completed_tool_names: &[],
            current_turn_messages: &[],
            retained_candidate: Some("here is what I found"),
        },
    ))
    .expect("a stop that could be written down");

    let turn = fixture.sink.only_interrupted();
    assert_eq!(turn.assistant.as_deref(), Some("and then"));

    let published = fixture.sink.published.lock().expect("an unpoisoned log");
    assert_eq!(
        published[0].terminal_projection,
        FinishedPromptProjection::AssistantText,
        "a turn shown as its own text is kept that way"
    );
    let presentation = published[0]
        .presentation_text
        .as_deref()
        .expect("what the person read is kept apart from history");
    assert!(presentation.contains("here is what I found"));
    assert!(presentation.contains("and then"));
}

#[test]
fn a_stop_that_caught_nothing_at_all_records_no_answer_rather_than_an_empty_one() {
    let fixture = Fixture::new("interrupt");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: Some(""),
            active_tool_call: None,
            completed_tool_names: &[],
            current_turn_messages: &[],
            retained_candidate: None,
        },
    ))
    .expect("a stop that could be written down");

    assert_eq!(fixture.sink.only_interrupted().assistant, None);
    let published = fixture.sink.published.lock().expect("an unpoisoned log");
    assert_eq!(
        published[0].terminal_projection,
        FinishedPromptProjection::HistoryDefault
    );
}

#[test]
fn a_stop_the_history_refuses_is_still_a_turn_that_ended() {
    let fixture = Fixture::refusing_history("interrupt");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    let refused = block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: Some("stopped"),
            active_tool_call: None,
            completed_tool_names: &[],
            current_turn_messages: &[],
            retained_candidate: None,
        },
    ));

    assert!(refused.is_err(), "the caller hears the history refused");
    assert_eq!(
        *fixture.sink.finalized.lock().expect("an unpoisoned log"),
        vec![TurnPresentationOutcome::Interrupted]
    );
    assert!(record.persisted(), "the stop is not recorded twice over it");
}

#[test]
fn a_stream_that_died_partway_through_an_answer_keeps_what_was_said() {
    let fixture = Fixture::new("gateway");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    let materialized = block_on(record.persist_failed_partial_once(
        &mut guard,
        &fixture.runtime(),
        &fixture.user,
        "half an answer",
        &[],
    ))
    .expect("a failure that could be written down");

    assert!(materialized);
    let turn = fixture.sink.only_interrupted();
    assert_eq!(turn.assistant.as_deref(), Some("half an answer"));
    assert_eq!(turn.terminal_reason, InterruptedTerminalReason::Failed);
    assert_eq!(
        *fixture.sink.finalized.lock().expect("an unpoisoned log"),
        vec![TurnPresentationOutcome::Failed]
    );
    let written = fixture.written.written();
    assert!(
        written.contains("prompt_bytes=12 partial_assistant_bytes=14"),
        "{written}"
    );
}

#[test]
fn a_stream_that_died_having_said_nothing_leaves_the_turn_to_the_caller() {
    let fixture = Fixture::new("gateway");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    let materialized =
        block_on(record.persist_failed_partial_once(&mut guard, &fixture.runtime(), &fixture.user, "", &[]))
            .expect("nothing to write down is not an error");

    assert!(!materialized);
    assert!(!record.persisted());
    assert!(fixture.sink.finalized.lock().expect("an unpoisoned log").is_empty());
}

#[test]
fn a_stopped_call_is_written_down_without_the_credential_that_named_it() {
    let fixture = Fixture::new("interrupt,agent");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();
    let active = call("sk-abcdefghijklmnopqrstuvwx", "run_command");

    block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: None,
            active_tool_call: Some(&active),
            completed_tool_names: &[],
            current_turn_messages: &[],
            retained_candidate: None,
        },
    ))
    .expect("a stop that could be written down");

    let kept = fixture
        .sink
        .only_interrupted()
        .tool_call
        .expect("the call that was running");
    assert!(kept.id.as_str().starts_with("redacted-"), "{}", kept.id);

    let written = fixture.written.written();
    assert!(
        !written.contains("sk-abcdefghijkl"),
        "the trace names the call by its secret, {written}"
    );
    assert!(written.contains("aborted_tool_persisted"), "{written}");
}

#[test]
fn why_the_stop_was_worth_recording_is_written_down() {
    for (turn, expected) in [
        ("active", "active_tool_call_present"),
        ("completed", "completed_tools_present"),
        ("partial", "partial_assistant_only"),
        ("nothing", "no_assistant_output"),
    ] {
        let fixture = Fixture::new("interrupt");
        let mut guard = fixture.guard();
        let mut record = InterruptionRecord::new();
        let active = call("c1", "run_command");
        let completed = [tool("read_file")];

        block_on(record.persist_interrupted_once(
            &mut guard,
            &fixture.runtime(),
            InterruptedTurn {
                user: &fixture.user,
                partial_assistant: (turn == "partial").then_some("said something"),
                active_tool_call: (turn == "active").then_some(&active),
                completed_tool_names: if turn == "completed" { &completed } else { &[] },
                current_turn_messages: &[],
                retained_candidate: None,
            },
        ))
        .expect("a stop that could be written down");

        let written = fixture.written.written();
        assert!(
            written.contains(&format!("active_tool_reason={expected}")),
            "for {turn}, wrote {written}"
        );
    }
}

#[test]
fn the_names_of_the_calls_that_came_back_are_listed_or_said_to_be_none() {
    let fixture = Fixture::new("interrupt");
    let mut guard = fixture.guard();
    let mut record = InterruptionRecord::new();

    block_on(record.persist_interrupted_once(
        &mut guard,
        &fixture.runtime(),
        InterruptedTurn {
            user: &fixture.user,
            partial_assistant: None,
            active_tool_call: None,
            completed_tool_names: &[tool("read_file"), tool("write_file")],
            current_turn_messages: &[],
            retained_candidate: None,
        },
    ))
    .expect("a stop that could be written down");

    let written = fixture.written.written();
    assert!(
        written.contains("completed_tool_count=2 completed_tool_names=read_file,write_file"),
        "{written}"
    );
}

#[test]
fn a_history_says_how_many_of_its_turns_were_stopped() {
    let history = vec![
        HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new("one")))),
        HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new("two")))),
    ];

    assert_eq!(interrupted_history_count(&history), 2);
    assert_eq!(interrupted_history_count(&[]), 0);
}

#[test]
fn a_stop_holding_only_an_unfinished_sentence_is_counted_apart() {
    let mut text_only = InterruptedHistoryTurn::cancelled(UserTurn::new("one"));
    text_only.assistant = Some("half a sentence".to_owned());
    let mut with_a_call = InterruptedHistoryTurn::cancelled(UserTurn::new("two"));
    with_a_call.assistant = Some("half a sentence".to_owned());
    with_a_call.tool_call = Some(call("c1", "read_file"));
    let mut with_completed = InterruptedHistoryTurn::cancelled(UserTurn::new("three"));
    with_completed.assistant = Some("half a sentence".to_owned());
    with_completed.completed_tool_names = vec![tool("read_file")];
    let empty = InterruptedHistoryTurn::cancelled(UserTurn::new("four"));

    let history = vec![
        HistoryTurn::Interrupted(Box::new(text_only)),
        HistoryTurn::Interrupted(Box::new(with_a_call)),
        HistoryTurn::Interrupted(Box::new(with_completed)),
        HistoryTurn::Interrupted(Box::new(empty)),
    ];

    assert_eq!(partial_text_interrupted_closures(&history), 1);
}
