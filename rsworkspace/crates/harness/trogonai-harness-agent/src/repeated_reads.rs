//! Leaving out the copies of a read the model asked for several times at once.
//!
//! Some models answer one step with dozens of identical calls: the same tool, the same
//! arguments, side by side. Each copy runs and each answer is kept, so every later request
//! carries every pair again, and a model shown its own burst tends to repeat it. A read asked
//! for twice in one step with the same answer says nothing the first copy does not, so the
//! request keeps the first and a note of how many times it was asked.
//!
//! Only reads are folded: two identical writes are two writes, and the model must see both.
//! A copy whose answer differs from the first is kept, as is any call whose answer has not
//! come back. The journal is untouched; this shapes only what a request sends.

use std::collections::HashMap;
use std::fmt::Write as _;

use trogonai_harness_types::{Message, ToolCall, ToolCallId};

/// Folds repeated identical reads within each assistant message, in place.
///
/// `only_reads` says whether a call cannot change anything, so running it again could not
/// have told the model something new; the runtime answers that with
/// [`crate::parallel_execution::only_reads`], the same test that lets reads run side by side.
pub fn collapse_repeated_reads(messages: &mut Vec<Message>, only_reads: impl Fn(&ToolCall) -> bool) {
    let mut candidates: Vec<(&ToolCall, &ToolCall)> = Vec::new();
    for message in messages.iter() {
        let Message::Assistant {
            tool_calls,
            provider_replay,
            ..
        } = message
        else {
            continue;
        };
        if tool_calls.len() < 2 {
            continue;
        }
        let mut first_of: HashMap<(&str, &str), &ToolCall> = HashMap::new();
        for call in tool_calls {
            let key = (call.name.as_str(), call.arguments_json.as_str());
            match first_of.get(&key) {
                None => {
                    first_of.insert(key, call);
                }
                Some(first) => {
                    let named_by_provider = provider_replay
                        .as_ref()
                        .is_some_and(|replay| replay.parts_json.contains(call.wire_id().as_str()));
                    if !named_by_provider && only_reads(call) {
                        candidates.push((first, call));
                    }
                }
            }
        }
    }
    if candidates.is_empty() {
        return;
    }

    let answers: HashMap<&ToolCallId, (&str, _)> = messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult {
                tool_call_id,
                content,
                status,
                ..
            } => Some((tool_call_id, (content.as_str(), *status))),
            _ => None,
        })
        .collect();
    let folded_into: HashMap<ToolCallId, ToolCallId> = candidates
        .into_iter()
        .filter(|(first, copy)| {
            answers
                .get(&copy.id)
                .is_some_and(|answer| answers.get(&first.id) == Some(answer))
        })
        .map(|(first, copy)| (copy.id.clone(), first.id.clone()))
        .collect();
    if folded_into.is_empty() {
        return;
    }
    let mut copies: HashMap<ToolCallId, usize> = HashMap::new();
    for kept in folded_into.values() {
        *copies.entry(kept.clone()).or_default() += 1;
    }

    messages.retain_mut(|message| match message {
        Message::Assistant { tool_calls, .. } => {
            tool_calls.retain(|call| !folded_into.contains_key(&call.id));
            true
        }
        Message::ToolResult {
            tool_call_id, content, ..
        } => {
            if folded_into.contains_key(tool_call_id) {
                return false;
            }
            if let Some(copies) = copies.get(tool_call_id) {
                let _ = write!(
                    content,
                    "\n\n[This call was asked {} times at once with the same arguments and got the same result \
                     each time; the {copies} copies are left out.]",
                    copies + 1
                );
            }
            true
        }
        _ => true,
    });
}

#[cfg(test)]
mod tests;
