use super::*;
use trogonai_harness_types::{ToolName, ToolStatus};

fn call_id(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("a call id")
}

fn tool_name() -> ToolName {
    ToolName::new("web_search").expect("a tool name")
}

fn local(id: &str) -> ToolCall {
    ToolCall::local(call_id(id), tool_name(), "{}".to_owned())
}

fn provider_executed(id: &str) -> ToolCall {
    ToolCall::provider_executed(call_id(id), tool_name(), "{}".to_owned(), "already done".to_owned())
}

fn result(id: &str) -> Message {
    Message::tool_result(call_id(id), tool_name(), "done", ToolStatus::Success)
}

fn provider_saying(id: &str, said: &str) -> ToolCall {
    ToolCall::provider_executed(call_id(id), tool_name(), "{}".to_owned(), said.to_owned())
}

#[test]
fn a_call_trogonai_still_has_to_run_carries_no_result_yet() {
    assert!(provider_executed_result(&local("one")).is_none());
}

#[test]
fn a_call_the_provider_ran_arrives_with_its_answer() {
    let result = provider_executed_result(&provider_saying("one", "three results")).expect("a result");
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(result.model_output, "three results");
}

#[test]
fn a_provider_call_that_failed_in_its_own_words_is_a_failure() {
    let said = r#"{"error":{"type":"tool_execution_failed","tool_name":"web_search","message":"upstream refused"}}"#;
    let result = provider_executed_result(&provider_saying("one", said)).expect("a result");
    assert_eq!(
        result.status,
        ToolExecutionStatus::Failure,
        "the provider reports the outcome in the result or not at all"
    );
    assert_eq!(
        result.model_output, said,
        "the model is told what came back, failure and all"
    );
}

#[test]
fn a_history_answers_only_the_call_it_names() {
    let messages = vec![Message::user("go"), result("one")];
    assert!(has_tool_result(&messages, &call_id("one")));
    assert!(!has_tool_result(&messages, &call_id("two")));
}

#[test]
fn nothing_to_drop_leaves_the_calls_where_they_are() {
    let calls = vec![provider_executed("one"), local("two")];
    let filtered = filter_materialized_provider_calls(&[Message::user("go")], &calls);
    assert_eq!(filtered.removed, 0);
    assert!(matches!(filtered.calls, Cow::Borrowed(_)));
    assert_eq!(filtered.calls.as_ref(), calls.as_slice());
}

#[test]
fn a_recorded_provider_call_is_not_dispatched_again() {
    let calls = vec![provider_executed("one"), provider_executed("two")];
    let filtered = filter_materialized_provider_calls(&[result("one")], &calls);
    assert_eq!(filtered.removed, 1);
    assert_eq!(filtered.calls.as_ref(), &calls[1..]);
}

#[test]
fn a_recorded_local_call_is_left_for_the_dispatcher_to_judge() {
    let calls = vec![local("one")];
    let filtered = filter_materialized_provider_calls(&[result("one")], &calls);
    assert_eq!(filtered.removed, 0);
    assert_eq!(filtered.calls.as_ref(), calls.as_slice());
}

#[test]
fn an_answer_whose_calls_all_already_happened_and_that_said_nothing_is_asked_again() {
    let calls = vec![provider_executed("one")];
    let filtered = filter_materialized_provider_calls(&[result("one")], &calls);

    assert_eq!(
        filtered.leaves(Some(FinishReason::ToolCalls), "  \n\t"),
        RemainingAnswer::NothingNew
    );
}

#[test]
fn an_answer_that_also_said_something_stands_on_what_it_said() {
    let calls = vec![provider_executed("one")];
    let filtered = filter_materialized_provider_calls(&[result("one")], &calls);

    assert_eq!(
        filtered.leaves(Some(FinishReason::ToolCalls), "here is what I found"),
        RemainingAnswer::TextAlone
    );
}

#[test]
fn an_answer_still_asking_for_a_call_stands_as_it_arrived() {
    let calls = vec![provider_executed("one"), local("two")];
    let filtered = filter_materialized_provider_calls(&[result("one")], &calls);

    assert_eq!(
        filtered.leaves(Some(FinishReason::ToolCalls), ""),
        RemainingAnswer::AsSent
    );
}

#[test]
fn an_answer_nothing_was_dropped_from_stands_as_it_arrived() {
    let calls = vec![local("one")];
    let filtered = filter_materialized_provider_calls(&[], &calls);

    assert_eq!(
        filtered.leaves(Some(FinishReason::ToolCalls), ""),
        RemainingAnswer::AsSent
    );
}

#[test]
fn an_answer_that_was_not_waiting_on_calls_stands_as_it_arrived() {
    let calls = vec![provider_executed("one")];
    let filtered = filter_materialized_provider_calls(&[result("one")], &calls);

    assert_eq!(filtered.leaves(Some(FinishReason::Stop), ""), RemainingAnswer::AsSent);
}
