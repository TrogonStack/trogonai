use super::*;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};

fn batch(ids: &[&str]) -> Vec<Message> {
    let calls = ids
        .iter()
        .map(|id| {
            ToolCall::local(
                ToolCallId::new(*id).unwrap(),
                ToolName::from_static("bash"),
                "{}".to_owned(),
            )
        })
        .collect::<Vec<_>>();
    let mut messages = vec![Message::assistant(None, calls.clone())];
    for call in calls {
        messages.push(Message::tool_result(call.id, call.name, "ok", ToolStatus::Success));
    }
    messages
}

#[test]
fn the_recent_region_keeps_an_entire_parallel_batch_at_the_boundary() {
    let first = batch(&["a"]);
    let mut messages = first.clone();
    messages.extend(batch(&["b", "c"]));
    // Each exchange has two argument characters and two result characters.
    assert_eq!(older_steps(&messages, 2), Some(first.as_slice()));
    assert_eq!(older_steps(&messages, 1), Some(first.as_slice()));
    assert!(older_steps(&messages, 4).is_none());
}

#[test]
fn steering_and_unpaired_results_prevent_a_cut() {
    let mut messages = batch(&["a"]);
    messages.extend(batch(&["b", "c"]));
    assert!(older_steps(&messages[..4], 1).is_none());
    messages.swap(3, 4);
    assert!(older_steps(&messages, 1).is_none());
    messages.swap(3, 4);
    messages.insert(2, Message::user("new instructions"));
    assert!(older_steps(&messages, 1).is_none());
}
