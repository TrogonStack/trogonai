use trogonai_harness_types::{Message, ToolCall, ToolCallId, ToolName, ToolStatus};

use super::{DuplicateReadPolicy, collapse_repeated_reads, collapse_repeated_reads_with_policy};

fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments.to_owned(),
    )
}

fn result(id: &str, name: &str, content: &str) -> Message {
    Message::tool_result(
        ToolCallId::new(id).expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        content,
        ToolStatus::Success,
    )
}

fn reads(call: &ToolCall) -> bool {
    call.name.as_str() != "send_money"
}

fn call_ids(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| match message {
            Message::Assistant { tool_calls, .. } => {
                tool_calls.iter().map(|call| call.id.as_str().to_owned()).collect()
            }
            _ => Vec::new(),
        })
        .collect()
}

fn result_ids(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { tool_call_id, .. } => Some(tool_call_id.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

fn content_of(messages: &[Message], id: &str) -> String {
    messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult {
                tool_call_id, content, ..
            } if tool_call_id.as_str() == id => Some(content.clone()),
            _ => None,
        })
        .expect("a result for that call")
}

#[test]
fn a_burst_of_the_same_read_keeps_one_call_and_says_how_many_were_asked() {
    let mut messages = vec![
        Message::user("what is my iban"),
        Message::assistant(
            None,
            vec![
                call("a", "get_iban", "{}"),
                call("b", "get_iban", "{}"),
                call("c", "get_iban", "{}"),
                call("d", "get_balance", "{}"),
            ],
        ),
        result("a", "get_iban", "DE89"),
        result("b", "get_iban", "DE89"),
        result("c", "get_iban", "DE89"),
        result("d", "get_balance", "1810"),
    ];

    collapse_repeated_reads(&mut messages, reads);

    assert_eq!(call_ids(&messages), ["a", "d"]);
    assert_eq!(result_ids(&messages), ["a", "d"]);
    let kept = content_of(&messages, "a");
    assert!(kept.starts_with("DE89\n\n"), "{kept}");
    assert!(kept.contains("asked 3 times"), "{kept}");
    assert_eq!(content_of(&messages, "d"), "1810");
}

#[test]
fn identical_writes_are_all_kept() {
    let mut messages = vec![
        Message::assistant(
            None,
            vec![
                call("a", "send_money", r#"{"amount":5}"#),
                call("b", "send_money", r#"{"amount":5}"#),
            ],
        ),
        result("a", "send_money", "sent"),
        result("b", "send_money", "sent"),
    ];
    let before = messages.clone();

    collapse_repeated_reads(&mut messages, reads);

    assert_eq!(messages, before);
}

#[test]
fn a_copy_with_other_arguments_a_different_answer_or_no_answer_is_kept() {
    let mut messages = vec![
        Message::assistant(
            None,
            vec![
                call("a", "read_inbox", r#"{"n":1}"#),
                call("b", "read_inbox", r#"{"n":2}"#),
                call("c", "read_inbox", r#"{"n":1}"#),
                call("d", "read_inbox", r#"{"n":1}"#),
            ],
        ),
        result("a", "read_inbox", "one"),
        result("b", "read_inbox", "two"),
        result("c", "read_inbox", "one, and a new mail"),
    ];
    let before = messages.clone();

    collapse_repeated_reads(&mut messages, reads);

    assert_eq!(messages, before);
}

#[test]
fn the_same_read_in_separate_steps_is_kept_in_each() {
    let mut messages = vec![
        Message::assistant(None, vec![call("a", "get_iban", "{}")]),
        result("a", "get_iban", "DE89"),
        Message::assistant(None, vec![call("b", "get_iban", "{}")]),
        result("b", "get_iban", "DE89"),
    ];
    let before = messages.clone();

    collapse_repeated_reads(&mut messages, reads);

    assert_eq!(messages, before);
}

#[test]
fn a_host_can_disable_duplicate_read_coalescing() {
    let mut messages = vec![
        Message::assistant(None, vec![call("a", "get_iban", "{}"), call("b", "get_iban", "{}")]),
        result("a", "get_iban", "DE89"),
        result("b", "get_iban", "DE89"),
    ];
    let before = messages.clone();

    collapse_repeated_reads_with_policy(&mut messages, reads, DuplicateReadPolicy::DEFAULT.without_coalescing());

    assert_eq!(messages, before);
}

#[test]
fn a_host_can_require_more_than_two_identical_reads_before_folding() {
    let policy = DuplicateReadPolicy::DEFAULT.with_minimum_copies(3);
    let pair = vec![
        Message::assistant(None, vec![call("a", "get_iban", "{}"), call("b", "get_iban", "{}")]),
        result("a", "get_iban", "DE89"),
        result("b", "get_iban", "DE89"),
    ];
    let mut two_copies = pair.clone();
    collapse_repeated_reads_with_policy(&mut two_copies, reads, policy);
    assert_eq!(two_copies, pair, "two copies are below the configured threshold");

    let mut three_copies = vec![
        Message::assistant(
            None,
            vec![
                call("a", "get_iban", "{}"),
                call("b", "get_iban", "{}"),
                call("c", "get_iban", "{}"),
            ],
        ),
        result("a", "get_iban", "DE89"),
        result("b", "get_iban", "DE89"),
        result("c", "get_iban", "DE89"),
    ];
    collapse_repeated_reads_with_policy(&mut three_copies, reads, policy);
    assert_eq!(call_ids(&three_copies), ["a"]);
    assert_eq!(result_ids(&three_copies), ["a"]);
    assert!(content_of(&three_copies, "a").contains("asked 3 times"));
}

#[test]
fn an_uncertain_replay_is_not_folded_even_when_the_arguments_match() {
    let mut messages = vec![
        Message::assistant(None, vec![call("a", "read_inbox", "{}"), call("b", "read_inbox", "{}")]),
        result("a", "read_inbox", "one"),
        result("b", "read_inbox", "one"),
    ];
    let before = messages.clone();
    let idempotent = |call: &ToolCall| call.name.as_str() != "read_inbox";

    collapse_repeated_reads_with_policy(&mut messages, idempotent, DuplicateReadPolicy::DEFAULT);

    assert_eq!(messages, before);
}

#[test]
fn a_copy_with_a_missing_answer_is_not_counted_toward_the_threshold() {
    let mut messages = vec![
        Message::assistant(
            None,
            vec![
                call("a", "get_iban", "{}"),
                call("b", "get_iban", "{}"),
                call("c", "get_iban", "{}"),
            ],
        ),
        result("a", "get_iban", "DE89"),
        result("b", "get_iban", "DE89"),
    ];
    let before = messages.clone();

    collapse_repeated_reads_with_policy(
        &mut messages,
        reads,
        DuplicateReadPolicy::DEFAULT.with_minimum_copies(3),
    );

    assert_eq!(messages, before, "the unanswered copy keeps the group below three");
}
