//! Giving every call of a turn an id of its own.
//!
//! The id is what the turn knows a call by: its journal, a resumed turn's account of what already
//! ran and an MCP server's idempotency key all name the call by it. Some model servers number
//! their calls per response instead, so the second step of a turn asks for `call_0` again. Such a
//! call is renamed as its answer arrives, before anything is written down, and keeps the
//! provider's id in [`ToolCall::issued_as`] for the requests that go back to that provider.

use std::collections::HashSet;

use trogonai_harness_types::{
    IssuedCallId, MAX_CONVERSATION_IDENTITY_BYTES, Message, Provenance, ProviderSelection, ToolCall, ToolCallId,
};

/// The call ids a turn has already answered.
#[derive(Debug, Clone, Default)]
pub struct TurnCallIds {
    taken: HashSet<ToolCallId>,
}

impl TurnCallIds {
    /// The ids `messages`, the turn so far, hold a result for.
    #[must_use]
    pub fn of(messages: &[Message]) -> Self {
        Self {
            taken: messages
                .iter()
                .filter_map(|message| match message {
                    Message::ToolResult { tool_call_id, .. } => Some(tool_call_id.clone()),
                    _ => None,
                })
                .collect(),
        }
    }

    /// The id a new call the provider named `id` goes by, when `id` is taken.
    ///
    /// It depends only on the turn so far, so a row opened while the call streams and the call
    /// itself get the same name. Two calls of one answer that share an id still share one
    /// afterwards, and are refused for it.
    #[must_use]
    pub fn renamed(&self, id: &ToolCallId) -> Option<ToolCallId> {
        // An id no record can hold is refused for that, not shortened into one that fits.
        if !self.taken.contains(id) || id.as_str().len() > MAX_CONVERSATION_IDENTITY_BYTES {
            return None;
        }
        (2_u64..)
            .filter_map(|occurrence| {
                let suffix = format!("-r{occurrence}");
                let room = MAX_CONVERSATION_IDENTITY_BYTES.saturating_sub(suffix.len());
                let base = id.as_str();
                let base = (0..=room.min(base.len())).rev().find_map(|end| base.get(..end))?;
                ToolCallId::new(format!("{base}{suffix}")).ok()
            })
            .find(|candidate| !self.taken.contains(candidate))
    }

    /// Renames the calls of an answer from `source` whose ids are taken.
    ///
    /// A call the provider ran keeps its id: meeting it again is how a retried answer is
    /// recognised as work already recorded.
    pub fn claim(&self, calls: &mut [ToolCall], source: &ProviderSelection) {
        for call in calls {
            if !matches!(call.provenance, Provenance::Local) {
                continue;
            }
            if let Some(announced) = call.provisional_id.as_ref().and_then(|id| self.renamed(id)) {
                call.provisional_id = Some(announced);
            }
            if let Some(id) = self.renamed(&call.id) {
                call.issued_as = Some(IssuedCallId {
                    id: std::mem::replace(&mut call.id, id),
                    source: source.clone(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests;
