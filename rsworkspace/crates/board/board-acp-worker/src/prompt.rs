#[cfg(test)]
mod tests;

use std::fmt::Write as _;

use board_client::trogonai::board::v1alpha1 as api;

/// The prompt for a claimed task: its thread, oldest message first, and how
/// the answer will be used.
pub fn task_prompt(thread: &api::Thread) -> String {
    let mut prompt = format!(
        "You are working on a Board task (thread {}, channel {}).\n\nThe task and its discussion so far, oldest first:\n",
        thread.thread_id, thread.channel
    );
    for message in &thread.messages {
        let text = message
            .content
            .as_option()
            .map_or("", |content| content.markdown.as_str());
        let _ = write!(prompt, "\n--- {}:\n{}\n", message.author, text.trim_end());
    }
    prompt.push_str(
        "\nDo the task. Finish with a short answer for the people who will read it in the task's thread: \
         what you did, what you found, and anything left open. That answer is posted to the thread as the \
         task's result.\n",
    );
    prompt
}
