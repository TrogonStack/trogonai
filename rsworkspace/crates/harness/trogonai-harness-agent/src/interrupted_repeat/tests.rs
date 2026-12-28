use trogonai_harness_mcp::runtime::{not_selected_output, stale_definition_output};
use trogonai_harness_session::{AWAITING_APPROVAL_TOOL_OUTPUT, INTERRUPTED_TOOL_OUTPUT};
use trogonai_harness_tooling::mcp_registry::{CallOperation, unsupported_tool_message};
use trogonai_harness_types::{Message, ToolCall, ToolCallId, ToolName, ToolStatus};

use super::{interrupted_runs_of, operation_of};

const TOOL: &str = "mcp_docs_write";

fn id(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("a call id")
}

fn call_with(call: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        id(call),
        ToolName::new(TOOL).expect("a tool name"),
        arguments.to_owned(),
    )
}

fn call(call: &str) -> ToolCall {
    call_with(call, r#"{"path":"a","mode":1}"#)
}

fn asked(calls: &[ToolCall]) -> Message {
    Message::assistant(None, calls.to_vec())
}

fn answered(call: &str, content: &str, status: ToolStatus) -> Message {
    Message::tool_result(id(call), ToolName::new(TOOL).expect("a tool name"), content, status)
}

fn interrupted(call: &str) -> Message {
    answered(call, INTERRUPTED_TOOL_OUTPUT, ToolStatus::Error)
}

fn own(call: &str) -> CallOperation {
    CallOperation {
        call: id(call),
        repeats: false,
    }
}

fn repeat_of(call: &str) -> CallOperation {
    CallOperation {
        call: id(call),
        repeats: true,
    }
}

#[test]
fn the_first_equal_call_after_an_interruption_repeats_it_and_the_next_one_does_not() {
    let mut turn = vec![asked(&[call("a")]), interrupted("a")];
    // Key order and spacing are the model's, not the action's.
    let again = call_with("b", r#"{ "mode": 1, "path": "a" }"#);
    turn.push(asked(std::slice::from_ref(&again)));
    assert_eq!(operation_of(&turn, &again), repeat_of("a"));

    turn.push(answered("b", "written", ToolStatus::Success));
    turn.push(asked(&[call("c")]));
    assert_eq!(operation_of(&turn, &call("c")), own("c"));
}

#[test]
fn a_call_that_differs_or_follows_a_finished_call_is_its_own() {
    let other = call_with("b", r#"{"path":"b","mode":1}"#);
    let turn = [
        asked(&[call("a")]),
        interrupted("a"),
        asked(std::slice::from_ref(&other)),
    ];
    assert_eq!(operation_of(&turn, &other), own("b"));

    let mut other_tool = call("b");
    other_tool.name = ToolName::new("mcp_docs_append").expect("a tool name");
    let turn = [
        asked(&[call("a")]),
        interrupted("a"),
        asked(std::slice::from_ref(&other_tool)),
    ];
    assert_eq!(operation_of(&turn, &other_tool), own("b"));

    for (content, status) in [("written", ToolStatus::Success), ("refused", ToolStatus::Error)] {
        let turn = [asked(&[call("a")]), answered("a", content, status), asked(&[call("b")])];
        assert_eq!(operation_of(&turn, &call("b")), own("b"), "{content}");
    }
}

#[test]
fn an_interrupted_repeat_leaves_the_first_operation_to_be_repeated_again() {
    let turn = [
        asked(&[call("a")]),
        interrupted("a"),
        asked(&[call("b")]),
        interrupted("b"),
        asked(&[call("c")]),
    ];
    assert_eq!(operation_of(&turn, &call("c")), repeat_of("a"));
}

#[test]
fn equal_calls_in_one_answer_each_repeat_a_different_interrupted_call() {
    let turn = [
        asked(&[call("a"), call("b")]),
        interrupted("a"),
        interrupted("b"),
        asked(&[call("c"), call("d"), call("e")]),
    ];
    assert_eq!(operation_of(&turn, &call("c")), repeat_of("a"));
    assert_eq!(operation_of(&turn, &call("d")), repeat_of("b"));
    assert_eq!(operation_of(&turn, &call("e")), own("e"));
}

#[test]
fn a_repeat_that_never_reached_the_server_does_not_use_up_the_operation() {
    for (content, status) in [
        ("denied by a rule".to_owned(), ToolStatus::Denied),
        (AWAITING_APPROVAL_TOOL_OUTPUT.to_owned(), ToolStatus::Error),
        (not_selected_output(TOOL), ToolStatus::Error),
        (stale_definition_output(TOOL), ToolStatus::Error),
        (unsupported_tool_message(TOOL), ToolStatus::Error),
    ] {
        let turn = [
            asked(&[call("a")]),
            interrupted("a"),
            asked(&[call("b")]),
            answered("b", &content, status),
            asked(&[call("c")]),
        ];
        assert_eq!(operation_of(&turn, &call("c")), repeat_of("a"), "{content}");
    }
}

/// The second identical refusal is stored with a note the first one does not have.
#[test]
fn a_repeat_refused_twice_before_reaching_the_server_does_not_use_up_the_operation() {
    let refused = stale_definition_output(TOOL);
    let escalated = crate::tool_admission::append_identical_failure_escalation(&refused, 2);
    let turn = [
        asked(&[call("a")]),
        interrupted("a"),
        asked(&[call("b")]),
        answered("b", &refused, ToolStatus::Error),
        asked(&[call("c")]),
        answered("c", &escalated, ToolStatus::Error),
        asked(&[call("d")]),
    ];
    assert_eq!(operation_of(&turn, &call("d")), repeat_of("a"));
}

#[test]
fn a_call_that_only_awaited_approval_has_nothing_to_repeat() {
    let turn = [
        asked(&[call("a")]),
        answered("a", AWAITING_APPROVAL_TOOL_OUTPUT, ToolStatus::Error),
        asked(&[call("b")]),
    ];
    assert_eq!(operation_of(&turn, &call("b")), own("b"));
}

/// The journal's own rerun keeps the call id, so it is the same call and not a repeat of it.
#[test]
fn a_rerun_under_the_same_id_keeps_its_own_operation() {
    let turn = [asked(&[call("a")]), interrupted("a"), asked(&[call("a")])];
    assert_eq!(operation_of(&turn, &call("a")), own("a"));
}

/// An id that looks like a credential is kept as a digest, and both calls must agree on it.
#[test]
fn a_repeat_matches_the_first_calls_operation_when_the_stored_id_was_rewritten() {
    let first = call("sk-abcdefghijklmnopqrstuvwx");
    let sent = operation_of(&[asked(std::slice::from_ref(&first))], &first);
    let stored = crate::execution_memory::persisted_tool_call(&first);
    assert_ne!(stored.id, first.id, "the fixture id must be one that is rewritten");

    let turn = [
        asked(std::slice::from_ref(&stored)),
        interrupted(stored.id.as_str()),
        asked(&[call("b")]),
    ];
    assert_eq!(operation_of(&turn, &call("b")).call, sent.call);
}

#[test]
fn a_script_interrupted_under_its_retired_name_is_repeated_under_the_new_one() {
    let named = |id: &str, name: &'static str| {
        let mut call = call_with(id, r#"{"code":"return 1"}"#);
        call.name = ToolName::from_static(name);
        call
    };
    let (old, again) = (named("a", "mcp_run_script"), named("b", "run_script"));
    let turn = [asked(&[old]), interrupted("a"), asked(std::slice::from_ref(&again))];
    assert_eq!(operation_of(&turn, &again), repeat_of("a"));

    let another = named("b", "mcp_docs_write");
    assert_eq!(operation_of(&turn, &another), own("b"), "only scripts share two names");
}

#[test]
fn a_repeat_that_was_interrupted_too_is_one_operation_and_a_run_of_its_own() {
    let turn = [
        asked(&[call("a")]),
        interrupted("a"),
        asked(&[call("b")]),
        interrupted("b"),
        asked(&[call("c")]),
    ];
    assert_eq!(operation_of(&turn, &call("c")), repeat_of("a"));
    assert_eq!(interrupted_runs_of(&turn, &call("c")), [id("a"), id("b")]);
    assert!(interrupted_runs_of(&turn, &call("a")).is_empty());
}
