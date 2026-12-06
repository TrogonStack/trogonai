//! Turning a stored conversation into the messages a model is sent.
//!
//! The leading summaries are the one piece of ordering that matters. A
//! conversation that has been compacted opens with a summary, and while that
//! summary is still the first thing in the list it is framed as instructions
//! rather than as something the person said. Once anything else has been shown,
//! a later summary is the person recapping, so it is framed as their message.

use trogonai_harness_types::chat::{Message, ToolStatus};
use trogonai_harness_types::execution::{ExecutionMemory, PersistedSteering, UserTurn};
use trogonai_harness_types::history::{CONTEXT_HANDOFF_OPEN, HistoryTurn, InterruptedChatProjection};
use trogonai_harness_types::persisted_result::PersistedToolStatus;

use crate::compaction::{estimate_history_turn_tokens, format_budget_trimmed_history_context};
use crate::history_context::{
    format_compacted_continuation_message, format_execution_file_context, format_interrupted_assistant_closed_content,
    format_interrupted_assistant_tool_content,
};
use crate::turn::INTERRUPTED_TURN_CONTEXT;

/// How much of a conversation a request may carry.
///
/// Absence is absence here, and the sentinel is read in one place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryBudget(Option<usize>);

impl HistoryBudget {
    /// A request that carries the whole conversation.
    pub const UNLIMITED: Self = Self(None);

    /// A request that carries at most `max_tokens` of it.
    #[must_use]
    pub const fn of_tokens(max_tokens: usize) -> Self {
        if max_tokens == 0 {
            Self(None)
        } else {
            Self(Some(max_tokens))
        }
    }

    /// The ceiling, when there is one.
    #[must_use]
    pub const fn max_tokens(self) -> Option<usize> {
        self.0
    }
}

/// Adds the whole conversation to the messages a model is sent.
pub fn append_history_messages(messages: &mut Vec<Message>, history: &[HistoryTurn]) {
    append_history_messages_with_trailing_projection(messages, history, InterruptedChatProjection::Closed);
}

/// Whether a summary turn is the current compaction checkpoint.
#[must_use]
pub fn is_current_compaction_checkpoint(turn: &HistoryTurn) -> bool {
    match turn {
        HistoryTurn::CompactedSummary(entry) => entry.summary.starts_with(CONTEXT_HANDOFF_OPEN),
        _ => false,
    }
}

/// Adds as much of the conversation as the budget allows.
///
/// The most recent turns are kept, because they are what the next answer
/// follows from. The first turn is kept whatever it costs: a request carrying
/// no conversation at all asks the model to answer nothing.
///
/// What was left out is not silently gone. A system message goes in ahead of
/// the kept turns saying what the dropped ones did, so the model knows the
/// conversation is longer than what it can see.
pub fn append_history_messages_budgeted(messages: &mut Vec<Message>, history: &[HistoryTurn], budget: HistoryBudget) {
    append_history_messages_budgeted_with_steering(messages, history, budget, plain_steering);
}

/// The same, with the caller choosing how retained guidance is shown.
pub fn append_history_messages_budgeted_with_steering(
    messages: &mut Vec<Message>,
    history: &[HistoryTurn],
    budget: HistoryBudget,
    steering: SteeringMessage,
) {
    let Some(keep) = select_budgeted_history_turns(history, budget) else {
        append_history_messages_with_trailing_projection_and_steering(
            messages,
            history,
            InterruptedChatProjection::Closed,
            steering,
        );
        return;
    };

    messages.push(Message::system(format_budget_trimmed_history_context(history, &keep)));

    let mut in_leading_summary_prefix = true;
    for (index, turn) in history.iter().enumerate() {
        if keep[index] {
            in_leading_summary_prefix = append_history_messages_impl_with_steering(
                messages,
                &history[index..=index],
                in_leading_summary_prefix,
                InterruptedChatProjection::Closed,
                steering,
            );
        } else {
            in_leading_summary_prefix = continues_leading_summary_prefix(in_leading_summary_prefix, turn);
        }
    }
}

/// How one piece of retained guidance is shown to a model.
pub type SteeringMessage = fn(&PersistedSteering) -> Message;

fn plain_steering(item: &PersistedSteering) -> Message {
    Message::user(item.text.clone())
}

/// Adds what a turn did on the way to its answer.
///
/// A round that asked for nothing is skipped: an assistant message with neither
/// text nor calls says nothing to a model.
pub fn append_execution_memory_messages(messages: &mut Vec<Message>, execution: &ExecutionMemory) {
    append_execution_memory_messages_with_steering(messages, execution, plain_steering);
}

/// Replays execution with a caller-selected representation of retained guidance.
pub fn append_execution_memory_messages_with_steering(
    messages: &mut Vec<Message>,
    execution: &ExecutionMemory,
    mut guidance_message: impl FnMut(&PersistedSteering) -> Message,
) {
    if let Some(snapshot) = &execution.initial_runtime_context {
        messages.push(Message::ContextSnapshot {
            snapshot: snapshot.clone(),
        });
    }
    let mut steering = execution.steering.iter().peekable();
    let mut notes = execution.context_notes.iter().peekable();
    let mut external = execution.external_observations.iter().peekable();
    for (step_index, step) in execution.tool_steps.iter().enumerate() {
        // Notes recorded before any round were sent beside the prompt; placed
        // after this round's results they would join a tool result instead.
        while let Some(entry) = notes.next_if(|note| note.after_tool_steps <= step_index) {
            messages.push(Message::ContextNote {
                note: entry.note.clone(),
            });
        }
        while external
            .peek()
            .is_some_and(|entry| entry.after_tool_steps <= step_index)
        {
            messages.push(Message::ExternalObservation {
                observation: external.next().expect("peeked external data").observation.clone(),
            });
        }
        while steering.peek().is_some_and(|item| item.after_tool_steps == step_index) {
            append_steering_messages(
                messages,
                steering.next().expect("the item was peeked"),
                &mut guidance_message,
            );
        }
        if step.tool_calls.is_empty() && step.provider_replay.is_none() {
            continue;
        }
        messages.push(Message::Assistant {
            content: step.assistant.clone(),
            tool_calls: step.tool_calls.clone(),
            provider_replay: step.provider_replay.clone(),
            standalone_response: false,
        });
        for result in &step.tool_results {
            messages.push(
                Message::tool_result(
                    result.call.clone(),
                    result.tool_name.clone(),
                    result.output.clone(),
                    message_status(result.status),
                )
                .remembering(result.memory.clone())
                .created_at(result.created_at),
            );
        }
        while notes.peek().is_some_and(|note| note.after_tool_steps <= step_index + 1) {
            messages.push(Message::ContextNote {
                note: notes.next().expect("peeked note").note.clone(),
            });
        }
        for result in &step.tool_results {
            for feedback in &result.permission_feedback {
                messages.push(Message::permission_feedback(feedback.clone()));
            }
        }
    }
    for entry in external {
        messages.push(Message::ExternalObservation {
            observation: entry.observation.clone(),
        });
    }
    for note in notes {
        messages.push(Message::ContextNote {
            note: note.note.clone(),
        });
    }
    if !execution.files.is_empty() {
        messages.push(Message::user(format_execution_file_context(&execution.files)));
    }
    for item in steering {
        append_steering_messages(messages, item, &mut guidance_message);
    }
}

fn append_steering_messages(
    messages: &mut Vec<Message>,
    steering: &PersistedSteering,
    guidance_message: &mut impl FnMut(&PersistedSteering) -> Message,
) {
    if let Some(prefix) = &steering.assistant_prefix
        && !prefix.is_empty()
    {
        messages.push(Message::assistant(Some(prefix.clone()), Vec::new()));
    }
    if !steering.text.is_empty() {
        messages.push(guidance_message(steering));
    }
}

/// Projects compaction history and returns the message count before uncertain turns.
pub fn append_compaction_history_messages(
    messages: &mut Vec<Message>,
    history: &[HistoryTurn],
    uncertain_history_count: usize,
) -> usize {
    let checkpoint_index = history
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, turn)| is_current_compaction_checkpoint(turn).then_some(index));
    if let Some(start) = checkpoint_index {
        let boundary = start.max(uncertain_history_count.min(history.len()));
        append_history_messages_with_trailing_projection(
            messages,
            &history[start..boundary],
            InterruptedChatProjection::Closed,
        );
        let uncertain_message_count = messages.len();
        append_history_messages_with_trailing_projection(
            messages,
            &history[boundary..],
            InterruptedChatProjection::Closed,
        );
        return uncertain_message_count;
    }

    let boundary = uncertain_history_count.min(history.len());
    for (index, turn) in history.iter().enumerate().take(boundary) {
        if matches!(turn, HistoryTurn::CompactedSummary(_)) {
            continue;
        }
        append_history_messages_with_trailing_projection(
            messages,
            &history[index..=index],
            InterruptedChatProjection::Closed,
        );
    }
    let uncertain_message_count = messages.len();
    for (index, turn) in history.iter().enumerate().skip(boundary) {
        if matches!(turn, HistoryTurn::CompactedSummary(_)) {
            continue;
        }
        append_history_messages_with_trailing_projection(
            messages,
            &history[index..=index],
            InterruptedChatProjection::Closed,
        );
    }
    uncertain_message_count
}

fn append_history_messages_with_trailing_projection(
    messages: &mut Vec<Message>,
    history: &[HistoryTurn],
    trailing_interrupted_projection: InterruptedChatProjection,
) {
    append_history_messages_with_trailing_projection_and_steering(
        messages,
        history,
        trailing_interrupted_projection,
        plain_steering,
    );
}

fn append_history_messages_with_trailing_projection_and_steering(
    messages: &mut Vec<Message>,
    history: &[HistoryTurn],
    trailing_interrupted_projection: InterruptedChatProjection,
    steering: SteeringMessage,
) {
    if history.is_empty() || trailing_interrupted_projection == InterruptedChatProjection::Closed {
        let _ = append_history_messages_impl_with_steering(
            messages,
            history,
            true,
            InterruptedChatProjection::Closed,
            steering,
        );
        return;
    }

    if history.len() > 1 {
        let _ = append_history_messages_impl_with_steering(
            messages,
            &history[..history.len() - 1],
            true,
            InterruptedChatProjection::Closed,
            steering,
        );
    }
    let _ = append_history_messages_impl_with_steering(
        messages,
        &history[history.len() - 1..],
        history.len() > 1,
        trailing_interrupted_projection,
        steering,
    );
}

fn append_history_messages_impl_with_steering(
    messages: &mut Vec<Message>,
    history: &[HistoryTurn],
    starts_in_leading_summary_prefix: bool,
    interrupted_projection: InterruptedChatProjection,
    steering: SteeringMessage,
) -> bool {
    let mut in_leading_summary_prefix = starts_in_leading_summary_prefix;
    for turn in history {
        let summary_is_system = in_leading_summary_prefix;
        in_leading_summary_prefix = continues_leading_summary_prefix(in_leading_summary_prefix, turn);

        match turn {
            HistoryTurn::CompactedSummary(entry) => {
                let text = format_compacted_continuation_message(&entry.summary);
                messages.push(if summary_is_system {
                    Message::system(text)
                } else {
                    Message::user(text)
                });
            }
            HistoryTurn::Assistant(entry) => {
                messages.push(user_message(&entry.user));
                append_execution_memory_messages_with_steering(messages, &entry.execution, steering);
                if !entry.assistant.is_empty() || entry.provider_replay.is_some() {
                    messages.push(Message::Assistant {
                        content: (!entry.assistant.is_empty()).then(|| entry.assistant.clone()),
                        tool_calls: Vec::new(),
                        provider_replay: entry.provider_replay.clone(),
                        standalone_response: false,
                    });
                }
            }
            HistoryTurn::Interrupted(entry) => {
                messages.push(user_message(&entry.user));
                append_execution_memory_messages_with_steering(messages, &entry.execution, steering);
                if let Some(tool_call) = entry.in_flight_call() {
                    messages.push(Message::assistant(
                        format_interrupted_assistant_tool_content(entry),
                        vec![tool_call.clone()],
                    ));
                    messages.push(Message::tool_result(
                        tool_call.id.clone(),
                        tool_call.name.clone(),
                        crate::turn::format_interrupted_tool_output(entry),
                        ToolStatus::Error,
                    ));
                } else {
                    messages.push(Message::assistant(
                        Some(format_interrupted_assistant_closed_content(entry)),
                        Vec::new(),
                    ));
                }
                if interrupted_projection == InterruptedChatProjection::Closed {
                    messages.push(Message::user(INTERRUPTED_TURN_CONTEXT));
                }
            }
        }
    }
    in_leading_summary_prefix
}

/// Whether the run of summaries a compacted conversation opens with goes on.
fn continues_leading_summary_prefix(in_leading_summary_prefix: bool, turn: &HistoryTurn) -> bool {
    in_leading_summary_prefix && matches!(turn, HistoryTurn::CompactedSummary(_))
}

/// Which turns fit under the budget, or nothing when they all do.
///
/// Walked newest first, so what is dropped is the oldest. The newest turn is
/// taken whatever it costs.
fn select_budgeted_history_turns(history: &[HistoryTurn], budget: HistoryBudget) -> Option<Vec<bool>> {
    let max_tokens = budget.max_tokens()?;
    if history.is_empty() {
        return None;
    }

    let mut keep = vec![false; history.len()];
    let mut used_tokens = 0usize;
    let mut kept_count = 0usize;
    for (index, turn) in history.iter().enumerate().rev() {
        let cost = estimate_history_turn_tokens(turn);
        if kept_count == 0 || used_tokens + cost <= max_tokens {
            keep[index] = true;
            used_tokens += cost;
            kept_count += 1;
        }
    }

    (kept_count != history.len()).then_some(keep)
}

/// What the person asked, with whatever they attached to it.
fn user_message(user: &UserTurn) -> Message {
    Message::User {
        content: user.text.clone(),
        images: user.images.clone(),
    }
}

/// The outcome a stored result is shown to the model under.
///
/// Explicit denials keep their provenance. Legacy failures have no recorded
/// cause and remain errors; cancellation belongs to the interrupted turn.
const fn message_status(status: PersistedToolStatus) -> ToolStatus {
    match status {
        PersistedToolStatus::Success => ToolStatus::Success,
        PersistedToolStatus::Failure => ToolStatus::Error,
        PersistedToolStatus::Denied => ToolStatus::Denied,
    }
}

#[cfg(test)]
#[path = "history_messages_tests.rs"]
mod tests;
