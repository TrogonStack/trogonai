//! Compact older history from inside a turn that the agent crate cannot summarize itself.

use std::borrow::Cow;

use async_trait::async_trait;
use trogonai_harness_session::history_context::format_compacted_continuation_message;
use trogonai_harness_types::Message;
use trogonai_harness_types::context_note::ContextNoteKind;

/// Compacts a summarizing or fallback session's older history and returns the
/// durable messages the next request should carry.
///
/// A turn that has no such session leaves this unset, so an overflow under
/// those strategies still ends the turn, and a later model call of the same
/// turn still carries the history it opened on.
#[async_trait(?Send)]
pub trait HistoryRecovery {
    /// Compact older history after an eligible overflow, keeping the in-turn
    /// suffix for the retry. `None` means nothing older could be compacted.
    async fn compact_overflow(&self) -> Option<Vec<Message>>;

    /// Whether active compaction supplies its own continuation for the first task.
    fn summarizes_first_task(&self) -> bool {
        false
    }

    /// Summarize completed steps without replacing the journal of the open turn.
    async fn summarize_steps(&self, messages: &[Message]) -> Option<String>;

    /// Summarize the opening task and any steps that precede the retained region.
    async fn summarize_first_task(&self, messages: &[Message]) -> Option<String> {
        self.summarize_steps(messages).await
    }
}

/// A summary changes the provider's view, never the source used for replay,
/// accounting, tool progress, or recovery checkpoints.
#[derive(Debug, Default)]
pub(crate) struct CompactedHistory {
    earlier_turns: Option<Vec<Message>>,
    active: Option<StepSummary>,
}

#[derive(Debug)]
struct StepSummary {
    end: usize,
    handoff: Message,
    includes_task: bool,
}

impl CompactedHistory {
    pub(crate) fn history<'a>(&'a self, original: &'a [Message]) -> &'a [Message] {
        self.earlier_turns.as_deref().unwrap_or(original)
    }

    pub(crate) fn task<'a>(&'a self, original: &'a Message) -> &'a Message {
        match &self.active {
            Some(summary) if summary.includes_task => &summary.handoff,
            _ => original,
        }
    }

    pub(crate) fn suffix<'a>(&self, messages: &'a [Message]) -> Cow<'a, [Message]> {
        if let Some(summary) = &self.active
            && let Some(recent) = messages.get(summary.end..)
        {
            if summary.includes_task {
                return Cow::Borrowed(recent);
            }
            let mut projected = vec![summary.handoff.clone()];
            projected.extend_from_slice(recent);
            return Cow::Owned(projected);
        }
        Cow::Borrowed(messages)
    }

    pub(crate) async fn compact(
        &mut self,
        recovery: &dyn HistoryRecovery,
        keep_recent: u32,
        messages: &[Message],
        listing: Option<&Message>,
        first_task: Option<&Message>,
    ) -> bool {
        let start = self.active.as_ref().map_or(0, |summary| summary.end);
        // A fallback cut can fall immediately before the first assistant
        // step. Only a text task may be replaced by its summary.
        let task = first_task.filter(|message| matches!(message, Message::User { images, .. } if images.is_empty()));
        let include_task = self
            .active
            .as_ref()
            .map_or(task.is_some(), |summary| summary.includes_task);
        if let Some(older) = messages.get(start..).and_then(|steps| older_steps(steps, keep_recent))
            && (!older.is_empty() || (self.active.is_none() && include_task))
        {
            let mut source = Vec::new();
            if let Some(previous) = &self.active {
                source.push(previous.handoff.clone());
            } else if let Some(task) = task {
                source.push(task.clone());
            }
            source.extend_from_slice(older);
            let handoff = if include_task && recovery.summarizes_first_task() {
                recovery.summarize_first_task(&source).await
            } else {
                recovery
                    .summarize_steps(&source)
                    .await
                    .map(|summary| format_compacted_continuation_message(&summary))
            };
            let Some(handoff) = handoff else {
                return false;
            };
            self.active = Some(StepSummary {
                end: start + older.len(),
                includes_task: include_task,
                handoff: Message::user(handoff),
            });
            return true;
        }
        let Some(mut history) = recovery.compact_overflow().await else {
            return false;
        };
        if let Some(listing) = listing
            && !history.contains(listing)
        {
            history.push(listing.clone());
        }
        self.earlier_turns = Some(history);
        true
    }
}

/// Keep the newest whole exchanges covering the requested token region.
/// Never cut through a parallel batch, user steering or an incomplete result.
fn older_steps(messages: &[Message], keep_recent: u32) -> Option<&[Message]> {
    let mut steps = Vec::new();
    let mut index = 0;
    while let Some(message) = messages.get(index) {
        let Message::Assistant { tool_calls, .. } = message else {
            return None;
        };
        if tool_calls.is_empty() {
            return None;
        }
        let start = index;
        index += 1;
        for call in tool_calls {
            let Message::ToolResult {
                tool_call_id,
                tool_name,
                ..
            } = messages.get(index)?
            else {
                return None;
            };
            if *tool_call_id != call.id || *tool_name != call.name {
                return None;
            }
            index += 1;
        }
        if matches!(messages.get(index), Some(Message::ContextNote { note }) if note.kind == ContextNoteKind::StepStatus)
        {
            index += 1;
        }
        steps.push((start, index));
    }
    let mut characters = 0usize;
    for (start, end) in steps.into_iter().rev() {
        for message in messages.get(start..end)? {
            characters = characters.saturating_add(message.content().map_or(0, |text| text.chars().count()));
            if let Message::Assistant { tool_calls, .. } = message {
                for call in tool_calls {
                    characters = characters.saturating_add(call.arguments_json.chars().count());
                }
            }
        }
        if characters.div_ceil(4) >= keep_recent as usize {
            return Some(&messages[..start]);
        }
    }
    None
}

#[cfg(test)]
mod tests;
