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

#[test]
fn a_split_summary_replaces_the_first_task_once_and_keeps_recent_tool_pairs() {
    struct Split;
    #[async_trait(?Send)]
    impl HistoryRecovery for Split {
        fn summarizes_first_task(&self) -> bool {
            true
        }

        async fn compact_overflow(&self) -> Option<Vec<Message>> {
            None
        }

        async fn summarize_steps(&self, messages: &[Message]) -> Option<String> {
            assert_eq!(messages, batch(&["old"]));
            Some("older steps".to_owned())
        }

        async fn summarize_first_task(&self, messages: &[Message]) -> Option<String> {
            assert_eq!(messages[0], Message::user("the task"));
            assert_eq!(&messages[1..], batch(&["old"]));
            Some("checkpoint".to_owned())
        }
    }
    let mut state = CompactedHistory::default();
    let mut messages = batch(&["old"]);
    let recent = batch(&["recent"]);
    messages.extend(recent.clone());
    let task = Message::user("the task");
    assert!(futures_executor::block_on(state.compact(
        &Split,
        1,
        &messages,
        None,
        Some(&task)
    )));
    assert_eq!(state.task(&task), &Message::user("checkpoint"));
    assert_eq!(state.suffix(&messages).as_ref(), recent.as_slice());

    let mut later = CompactedHistory::default();
    assert!(futures_executor::block_on(
        later.compact(&Split, 1, &messages, None, None)
    ));
    assert_eq!(later.task(&task), &task);
    let suffix = later.suffix(&messages);
    assert_eq!(
        suffix[0],
        Message::user(format_compacted_continuation_message("older steps"))
    );
    assert_eq!(&suffix[1..], recent.as_slice());
}
