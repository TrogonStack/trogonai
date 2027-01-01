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

/// How conservatively repeated reads may be folded.
///
/// The default keeps the existing behavior: two identical reads with the same completed answer
/// fold to one. A host can require more identical copies or disable folding, and can disable the
/// loop classifier's idempotent skip for tools whose replay policy is uncertain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DuplicateReadPolicy {
    coalesce: bool,
    minimum_copies: usize,
    allow_idempotent_skip: bool,
}

impl DuplicateReadPolicy {
    /// The default policy, which preserves the existing coalescing behavior.
    pub const DEFAULT: Self = Self {
        coalesce: true,
        minimum_copies: 2,
        allow_idempotent_skip: true,
    };

    /// Disables folding repeated reads while leaving idempotent-skip behavior unchanged.
    #[must_use]
    pub const fn without_coalescing(mut self) -> Self {
        self.coalesce = false;
        self
    }

    /// Requires at least this many identical completed reads before any are folded.
    ///
    /// Values below two are treated as two, because one copy is never a duplicate.
    #[must_use]
    pub const fn with_minimum_copies(mut self, minimum_copies: usize) -> Self {
        self.minimum_copies = if minimum_copies < 2 { 2 } else { minimum_copies };
        self
    }

    /// Whether a loop classifier may report an already-made read as skipped.
    #[must_use]
    pub const fn with_idempotent_skip(mut self, allow: bool) -> Self {
        self.allow_idempotent_skip = allow;
        self
    }

    /// Whether identical completed reads may be folded.
    #[must_use]
    pub const fn coalesces(self) -> bool {
        self.coalesce
    }

    /// The number of identical completed reads required before folding.
    #[must_use]
    pub const fn minimum_copies(self) -> usize {
        self.minimum_copies
    }

    /// Whether an idempotent skip from a loop classifier is allowed.
    #[must_use]
    pub const fn allows_idempotent_skip(self) -> bool {
        self.allow_idempotent_skip
    }
}

impl Default for DuplicateReadPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Folds repeated identical reads within each assistant message, in place.
///
/// `only_reads` says whether a call cannot change anything, so running it again could not
/// have told the model something new; the runtime answers that with
/// [`crate::parallel_execution::only_reads`], the same test that lets reads run side by side.
pub fn collapse_repeated_reads(messages: &mut Vec<Message>, only_reads: impl Fn(&ToolCall) -> bool) {
    collapse_repeated_reads_with_policy(messages, only_reads, DuplicateReadPolicy::DEFAULT);
}

/// Folds repeated identical reads under an explicit host policy.
///
/// Folding remains conservative regardless of the policy: a copy is folded only when the first
/// call and the copy have completed answers with identical content and status, the call is not
/// named in provider replay, and `only_reads` accepts it. A call whose result is missing or
/// differs from the first is always kept.
pub fn collapse_repeated_reads_with_policy(
    messages: &mut Vec<Message>,
    only_reads: impl Fn(&ToolCall) -> bool,
    policy: DuplicateReadPolicy,
) {
    if !policy.coalesces() {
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

    let mut folded_into: HashMap<ToolCallId, ToolCallId> = HashMap::new();
    for message in messages.iter() {
        let Message::Assistant {
            tool_calls,
            provider_replay,
            ..
        } = message
        else {
            continue;
        };
        if tool_calls.len() < policy.minimum_copies() {
            continue;
        }
        let mut groups: Vec<Vec<&ToolCall>> = Vec::new();
        let mut by_key: HashMap<(&str, &str), usize> = HashMap::new();
        for call in tool_calls {
            let key = (call.name.as_str(), call.arguments_json.as_str());
            if let Some(index) = by_key.get(&key) {
                groups[*index].push(call);
            } else {
                by_key.insert(key, groups.len());
                groups.push(vec![call]);
            }
        }

        for group in groups {
            if group.len() < policy.minimum_copies() {
                continue;
            }
            let first = group[0];
            if !only_reads(first) {
                continue;
            }
            let Some(first_answer) = answers.get(&first.id) else {
                continue;
            };
            let mut foldable = Vec::new();
            for &copy in &group[1..] {
                let named_by_provider = provider_replay
                    .as_ref()
                    .is_some_and(|replay| replay.parts_json.contains(copy.wire_id().as_str()));
                if named_by_provider || !only_reads(copy) {
                    continue;
                }
                if answers.get(&copy.id) == Some(first_answer) {
                    foldable.push(copy);
                }
            }
            if foldable.len() + 1 < policy.minimum_copies() {
                continue;
            }
            for copy in foldable {
                folded_into.insert(copy.id.clone(), first.id.clone());
            }
        }
    }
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
