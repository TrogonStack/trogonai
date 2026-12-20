//! Giving every call of a turn an id of its own.
//!
//! The id is what the turn knows a call by: its journal, a resumed turn's account of what already
//! ran and an MCP server's idempotency key all name the call by it. Some model servers number
//! their calls per response instead, so the second step of a turn asks for `call_0` again. Such a
//! call is renamed as its answer arrives, before anything is written down, and keeps the
//! provider's id in [`ToolCall::issued_as`] for the requests that go back to that provider.
//!
//! A call the provider ran can also be one already written down, sent again. It is that same call
//! when a recorded one has the provider's id, the tool, the arguments and the result it has now.
//! The result may differ when the recorded call belongs to an earlier attempt of the step still in
//! progress, because asking again for an answer that broke off can make the provider run its tools
//! again. A repeated call goes by the recorded call's id. Anything else is a new call.

use std::collections::HashSet;

use trogonai_harness_text::serialized_equal;
use trogonai_harness_types::{
    IssuedCallId, MAX_CONVERSATION_IDENTITY_BYTES, Message, Provenance, ProviderSelection, ToolCall, ToolCallId,
    ToolName,
};

/// The call ids a turn has already answered.
#[derive(Debug, Clone, Default)]
pub struct TurnCallIds {
    taken: HashSet<ToolCallId>,
    /// What the provider ran so far in the turn.
    recorded: Vec<ToolCall>,
    /// What the provider ran for earlier attempts of the step in progress.
    attempted: Vec<ToolCall>,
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
            recorded: messages
                .iter()
                .flat_map(Message::tool_calls)
                .filter(|call| matches!(call.provenance, Provenance::ProviderExecuted { .. }))
                .cloned()
                .collect(),
            attempted: Vec::new(),
        }
    }

    /// The same ids, for an answer that may repeat `attempted`, the calls the provider ran for
    /// earlier attempts of the step.
    #[must_use]
    pub fn retrying(mut self, attempted: &[ToolCall]) -> Self {
        self.attempted = attempted.to_vec();
        self
    }

    /// The id a call still streaming in gets its row under.
    ///
    /// Its arguments are not known yet, so the id and tool of a recorded call are enough here.
    #[must_use]
    pub fn announced(&self, id: &ToolCallId, name: &ToolName) -> ToolCallId {
        self.attempted
            .iter()
            .find(|earlier| earlier.wire_id() == id && earlier.name == *name)
            .map(|earlier| earlier.id.clone())
            .or_else(|| self.renamed(id))
            .unwrap_or_else(|| id.clone())
    }

    /// The recorded call that `call` is again, if it is one.
    fn repeated(&self, call: &ToolCall) -> Option<&ToolCall> {
        if !matches!(call.provenance, Provenance::ProviderExecuted { .. }) {
            return None;
        }
        let asks_the_same = |earlier: &&ToolCall| {
            earlier.wire_id() == &call.id
                && earlier.name == call.name
                && serialized_equal(&earlier.arguments_json, &call.arguments_json)
        };
        self.attempted.iter().find(asks_the_same).or_else(|| {
            self.recorded
                .iter()
                .filter(|earlier| earlier.provenance == call.provenance)
                .find(asks_the_same)
        })
    }

    /// The id a new call the provider named `id` goes by, when `id` is taken.
    ///
    /// It depends only on the turn so far, so a row opened while the call streams and the call
    /// itself get the same name. Two calls of one answer that share an id still share one
    /// afterwards, and are refused for it.
    #[must_use]
    fn renamed(&self, id: &ToolCallId) -> Option<ToolCallId> {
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
    /// A call the provider ran that repeats a recorded one gets the recorded call's id instead.
    /// One that shares its id with another call of the answer does not, so that the two still
    /// share an id and are refused for it.
    pub fn claim(&self, calls: &mut [ToolCall], source: &ProviderSelection) {
        let mut seen = HashSet::new();
        let shared: HashSet<ToolCallId> = calls
            .iter()
            .filter(|call| !seen.insert(&call.id))
            .map(|call| call.id.clone())
            .collect();
        for call in calls {
            if let Some(announced) = &mut call.provisional_id {
                *announced = self.announced(announced, &call.name);
            }
            if !shared.contains(&call.id)
                && let Some(earlier) = self.repeated(call)
            {
                call.id.clone_from(&earlier.id);
                call.issued_as.clone_from(&earlier.issued_as);
                continue;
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
