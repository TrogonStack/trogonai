use super::*;

fn message(author: &str, markdown: &str) -> api::Message {
    api::Message {
        author: author.into(),
        content: api::Content {
            markdown: markdown.into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

#[test]
fn prompt_lists_the_thread_oldest_first_and_says_where_the_answer_goes() {
    let thread = api::Thread {
        thread_id: "thr-1".into(),
        channel: "release/docs".into(),
        messages: vec![
            message("alice", "Check the upgrade guide.\n"),
            message("bob", "Look for a Rollback heading."),
        ],
        ..Default::default()
    };
    let prompt = task_prompt(&thread);
    assert!(prompt.contains("thread thr-1, channel release/docs"));
    let first = prompt.find("--- alice:\nCheck the upgrade guide.\n").unwrap();
    let second = prompt.find("--- bob:\nLook for a Rollback heading.\n").unwrap();
    assert!(first < second);
    assert!(prompt.ends_with("posted to the thread as the task's result.\n"));
}
