use trogonai_harness_host::CancelToken;
use trogonai_harness_types::lifecycle::FinishedTool;
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{ToolCallId, ToolLifecycleEvent, ToolName};

use super::*;
use crate::lifecycle::PreparedToolBlockKind;
use crate::tool_batch::tests::{Rows, call, markers, preparation, registry, rows};
use crate::tool_preparation::PreparedCalls;
use crate::tool_preparation::tests::{configured, workspace};
use crate::tool_preparation::{NoClassification, PreparationConfig};

fn ending(sink: &Rows) -> FinishedTool {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .find_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.clone()),
            _ => None,
        })
        .expect("a row that closed")
}

fn endings(sink: &Rows) -> Vec<ToolOutcomeKind> {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.outcome.kind),
            _ => None,
        })
        .collect()
}

fn provider_call(id: &str, result: &str) -> ToolCall {
    ToolCall::provider_executed(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new("read_file").expect("a static tool name"),
        "{}".to_owned(),
        result.to_owned(),
    )
}

fn closed(calls: &[CancelledCall], sink: &Rows) {
    let registry = registry();
    let styles = markers();
    let rows = rows(sink, &registry, &styles);
    let mut statuses = ProvisionalToolStatuses::new();
    finish_cancelled_calls(&mut statuses, &rows, preparation(), calls).expect("a sink that accepts everything");
}

fn classified<T>(run: impl FnOnce(&PreparationConfig<'_>) -> T) -> T {
    let files = workspace();
    let cancel = CancelToken::new();
    configured(&files, &[], &NoClassification, &cancel, run)
}

#[test]
fn a_call_that_never_ran_is_closed_as_cancelled() {
    let sink = Rows::default();

    closed(&[CancelledCall::pending(&call("a-call", "read_file"))], &sink);

    let finished = ending(&sink);
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Cancelled);
    assert_eq!(finished.outcome.summary, "Cancelled read_file");
}

#[test]
fn a_call_the_provider_had_already_answered_is_closed_with_its_answer() {
    let sink = Rows::default();

    closed(
        &[CancelledCall::pending(&provider_call("a-call", "the file says hello"))],
        &sink,
    );

    let finished = ending(&sink);
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Completed);
    assert_eq!(finished.result.as_deref(), Some("the file says hello"));
}

#[test]
fn a_row_the_step_already_closed_is_left_standing_alone() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let rows = rows(&sink, &registry, &styles);
    let mut statuses = ProvisionalToolStatuses::new();
    let one = call("a-call", "read_file");

    finish_pending_parallel_cancelled(
        &mut statuses,
        &rows,
        preparation(),
        &[BatchCall {
            call: &one,
            precomputed: None,
            start: AuthoritativeStart::Withheld,
            settled: true,
        }],
    )
    .expect("a sink that accepts everything");

    assert!(sink.events.lock().expect("no panic held the rows").is_empty());
}

#[test]
fn a_call_the_turn_refused_shows_the_model_what_it_was_told() {
    let sink = Rows::default();
    let refused = PreparedToolCall::blocked(
        call("a-call", "read_file"),
        PreparedToolBlockKind::LifecycleBlock,
        "a hook said no".to_owned(),
    );

    closed(&cancelled_prepared_calls(&[refused], None), &sink);

    let finished = ending(&sink);
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Failed);
    assert_eq!(finished.result.as_deref(), Some("a hook said no"));
}

#[test]
fn a_call_that_was_already_over_is_closed_with_what_said_so() {
    let sink = Rows::default();
    let unknown = call("a-call", "no_such_tool");
    let mut preparations = PreparedCalls::of(1);
    classified(|config| {
        futures_executor::block_on(preparations.prepare(0, &unknown, config)).expect("a call that classifies");
    });

    closed(
        &cancelled_prepared_calls(&[PreparedToolCall::Ready(unknown)], Some(&preparations)),
        &sink,
    );

    let finished = ending(&sink);
    assert_eq!(finished.result.as_deref(), Some("Unsupported tool: no_such_tool"));
}

#[test]
fn a_call_still_waiting_to_be_tried_is_closed_as_cancelled() {
    let sink = Rows::default();
    let one = call("a-call", "read_file");
    let mut preparations = PreparedCalls::of(1);
    classified(|config| {
        futures_executor::block_on(preparations.prepare(0, &one, config)).expect("a call that classifies");
    });

    closed(
        &cancelled_prepared_calls(&[PreparedToolCall::Ready(one)], Some(&preparations)),
        &sink,
    );

    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Cancelled]);
}

#[test]
fn a_batch_stopped_before_anything_was_classified_closes_every_row_as_cancelled() {
    let sink = Rows::default();
    let prepared = [
        PreparedToolCall::Ready(call("a-call", "read_file")),
        PreparedToolCall::Ready(call("b-call", "read_file")),
    ];

    closed(&cancelled_prepared_calls(&prepared, None), &sink);

    assert_eq!(endings(&sink), vec![ToolOutcomeKind::Cancelled; 2]);
}
