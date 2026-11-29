use trogonai_harness_types::{ToolCallId, ToolName, ToolStatus};

use super::*;

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("an id"),
        ToolName::new(name).expect("a name"),
        "{}".to_owned(),
    )
}

fn asked(calls: Vec<ToolCall>) -> Message {
    Message::assistant(None, calls)
}

fn answered(id: &str, name: &str) -> Message {
    Message::ToolResult {
        tool_call_id: ToolCallId::new(id).expect("an id"),
        tool_name: ToolName::new(name).expect("a name"),
        content: "done".to_owned(),
        status: ToolStatus::Success,
        memory: None,
        created_at: None,
    }
}

fn said(content: &str) -> Message {
    Message::User {
        content: content.to_owned(),
        images: Vec::new(),
    }
}

#[test]
fn a_conversation_where_every_call_was_answered_is_one_a_provider_will_take() {
    let history = vec![
        said("read both files"),
        asked(vec![call("a", "read_file"), call("b", "read_file")]),
        answered("b", "read_file"),
        answered("a", "read_file"),
        said("thanks"),
    ];

    assert_eq!(validate_tool_message_history(&history), Ok(()));
}

#[test]
fn a_conversation_with_no_tools_in_it_is_nothing_to_check() {
    assert_eq!(
        validate_tool_message_history(&[said("hello"), asked(Vec::new())]),
        Ok(())
    );
}

#[test]
fn a_result_nobody_asked_for_is_named_rather_than_sent() {
    assert_eq!(
        validate_tool_message_history(&[said("hello"), answered("a", "read_file")]),
        Err(BrokenHistoryError::UnexpectedResult { id: "a".to_owned() })
    );
}

#[test]
fn a_turn_that_ended_before_its_tools_did_is_not_sent_back_unfinished() {
    let history = vec![
        asked(vec![call("a", "read_file"), call("b", "read_file")]),
        answered("a", "read_file"),
    ];

    assert_eq!(
        validate_tool_message_history(&history),
        Err(BrokenHistoryError::UnansweredCalls { missing: 1 })
    );
}

#[test]
fn nothing_may_come_between_a_call_and_the_result_that_answers_it() {
    let history = vec![
        asked(vec![call("a", "read_file")]),
        said("actually, never mind"),
        answered("a", "read_file"),
    ];

    assert_eq!(
        validate_tool_message_history(&history),
        Err(BrokenHistoryError::UnansweredCalls { missing: 1 })
    );
}

#[test]
fn a_result_that_answers_a_call_that_was_never_made_is_refused() {
    let history = vec![asked(vec![call("a", "read_file")]), answered("z", "read_file")];

    assert_eq!(
        validate_tool_message_history(&history),
        Err(BrokenHistoryError::UnknownResult { id: "z".to_owned() })
    );
}

#[test]
fn one_call_answered_twice_leaves_another_call_unanswered() {
    let history = vec![
        asked(vec![call("a", "read_file"), call("b", "read_file")]),
        answered("a", "read_file"),
        answered("a", "read_file"),
    ];

    assert_eq!(
        validate_tool_message_history(&history),
        Err(BrokenHistoryError::RepeatedResult { id: "a".to_owned() })
    );
}

#[test]
fn a_result_from_a_different_tool_than_the_one_that_was_called_is_refused() {
    let history = vec![asked(vec![call("a", "read_file")]), answered("a", "write_file")];

    assert_eq!(
        validate_tool_message_history(&history),
        Err(BrokenHistoryError::MismatchedTool {
            id: "a".to_owned(),
            called: "read_file".to_owned(),
            answered: "write_file".to_owned(),
        })
    );
}

#[test]
fn an_answer_that_made_the_same_call_twice_cannot_have_both_answered() {
    let history = vec![
        asked(vec![call("a", "read_file"), call("a", "read_file")]),
        answered("a", "read_file"),
        answered("a", "read_file"),
    ];

    assert_eq!(
        validate_tool_message_history(&history),
        Err(BrokenHistoryError::RepeatedCall { id: "a".to_owned() })
    );
}

#[test]
fn a_call_whose_arguments_are_not_json_is_caught_before_the_round_trip() {
    let mut broken = call("a", "read_file");
    broken.arguments_json = "{\"path\":".to_owned();

    assert_eq!(
        validate_tool_message_history(&[asked(vec![broken]), answered("a", "read_file")]),
        Err(BrokenHistoryError::UnreadableArguments {
            id: "a".to_owned(),
            name: "read_file".to_owned(),
        })
    );
}

#[test]
fn two_answers_that_each_called_tools_are_each_checked_against_their_own_results() {
    let history = vec![
        asked(vec![call("a", "read_file")]),
        answered("a", "read_file"),
        asked(vec![call("b", "write_file")]),
        answered("b", "read_file"),
    ];

    assert_eq!(
        validate_tool_message_history(&history),
        Err(BrokenHistoryError::MismatchedTool {
            id: "b".to_owned(),
            called: "write_file".to_owned(),
            answered: "read_file".to_owned(),
        })
    );
}

fn instructed(content: &str) -> Message {
    Message::System {
        content: content.to_owned(),
    }
}

fn id(raw: &str) -> ToolCallId {
    ToolCallId::new(raw).expect("an id")
}

#[test]
fn every_call_waiting_on_a_review_is_answered_the_same_way() {
    let reviewed = pending_tool_review_history(
        &[
            said("delete the build directory"),
            asked(vec![call("q-call", "bash"), call("z-call", "read_file")]),
            instructed("decide whether this is safe"),
        ],
        &id("q-call"),
    )
    .expect("a turn a reviewer can be asked about");

    assert_eq!(reviewed.len(), 5);
    assert!(matches!(reviewed[1], Message::Assistant { .. }));
    for (index, name) in [(2, "bash"), (3, "read_file")] {
        let Message::ToolResult { tool_name, content, .. } = &reviewed[index] else {
            panic!("a standing result for every call");
        };
        assert_eq!(tool_name.as_str(), name);
        assert_eq!(content, PENDING_TOOL_REVIEW_RESULT);
    }
    assert!(matches!(reviewed[4], Message::System { .. }));
    validate_tool_message_history(&reviewed).expect("a conversation a provider will take");
}

#[test]
fn a_review_of_a_call_that_answer_never_made_is_refused() {
    let outcome = pending_tool_review_history(
        &[
            asked(vec![call("q-call", "bash")]),
            instructed("decide whether this is safe"),
        ],
        &id("call-9"),
    );

    assert_eq!(
        outcome,
        Err(UnreviewableTurnError::UnknownTarget {
            id: "call-9".to_owned()
        })
    );
}

#[test]
fn a_review_needs_something_to_review_and_something_asking_for_it() {
    assert_eq!(
        pending_tool_review_history(&[instructed("decide")], &id("q-call")),
        Err(UnreviewableTurnError::TooShort)
    );
    assert_eq!(
        pending_tool_review_history(&[said("hello"), instructed("decide")], &id("q-call")),
        Err(UnreviewableTurnError::NothingToReview)
    );
    assert_eq!(
        pending_tool_review_history(&[asked(Vec::new()), instructed("decide")], &id("q-call")),
        Err(UnreviewableTurnError::NothingToReview)
    );
    assert_eq!(
        pending_tool_review_history(&[asked(vec![call("q-call", "bash")]), said("go on")], &id("q-call")),
        Err(UnreviewableTurnError::NoInstruction)
    );
}

#[test]
fn a_review_is_not_asked_about_a_conversation_a_provider_would_refuse() {
    let outcome = pending_tool_review_history(
        &[
            asked(vec![call("call-0", "bash")]),
            said("never answered that"),
            asked(vec![call("q-call", "bash")]),
            instructed("decide whether this is safe"),
        ],
        &id("q-call"),
    );

    assert_eq!(
        outcome,
        Err(UnreviewableTurnError::Broken(BrokenHistoryError::UnansweredCalls {
            missing: 1
        }))
    );
}

#[test]
fn an_answer_that_asked_for_the_same_call_twice_is_refused_before_the_target_is_looked_for() {
    let outcome = pending_tool_review_history(
        &[
            asked(vec![call("q-call", "bash"), call("q-call", "bash")]),
            instructed("decide whether this is safe"),
        ],
        &id("q-call"),
    );

    assert_eq!(
        outcome,
        Err(UnreviewableTurnError::Broken(BrokenHistoryError::RepeatedCall {
            id: "q-call".to_owned()
        }))
    );
}
