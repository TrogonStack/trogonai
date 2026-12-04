//! The model turn a call came from, as an automatic reviewer is shown it.
//!
//! The permission ladder puts a call nothing else settles to a reviewer, and a
//! reviewer judges the call against the turn that asked for it: what the person
//! asked for, the assistant message the call is part of, and what the turn has
//! seen so far. This is that turn, gathered once per step and handed to each of
//! its calls.

use trogonai_harness_permissions::assistant_boundary;
use trogonai_harness_permissions::classification::{ReviewTurnContext, RootRequestSource};
use trogonai_harness_permissions::review_calls::ReviewCalls;
use trogonai_harness_types::{Message, ModelId, ToolCall};

/// What a turn's reviews are weighed against, the same for every call in it.
#[derive(Debug, Clone, Copy)]
pub struct ReviewRoot<'a> {
    /// Whose words this turn's reviews are weighed against.
    pub source: RootRequestSource<'a>,
    /// This turn's own prompt, which is what the person asked for when the
    /// source says so.
    pub current_prompt: &'a str,
    /// What the person asked for, in the canonical form a contextual review
    /// is trusted with. Empty when the turn carries none, which a contextual
    /// review refuses to be asked without.
    pub trusted_root_context: &'a str,
    /// Where the model calls this turn's reviews make are written down.
    pub calls: ReviewCalls<'a>,
}

/// One step's calls, as a reviewer would be shown them.
#[derive(Debug, Clone, Copy)]
pub struct StepReviewTurn<'a> {
    /// What every review this turn is weighed against.
    pub root: ReviewRoot<'a>,
    /// The model that asked for the calls.
    pub model: &'a ModelId,
    /// This turn's messages, up to and including the assistant message the
    /// step's calls were requested in.
    pub messages: &'a [Message],
}

impl<'a> StepReviewTurn<'a> {
    /// The turn as a reviewer is shown it for `call`.
    ///
    /// `None` when no assistant message in the turn asked for `call`, as for a
    /// call a running tool makes in turn: a reviewer is only shown a call
    /// alongside the message that requested it, so such a call is left for a
    /// person.
    #[must_use]
    pub fn for_call(&self, call: &ToolCall) -> Option<ReviewTurnContext<'a>> {
        let pending_assistant = &self.messages[assistant_boundary(self.messages, &call.id)?];
        let Message::Assistant { tool_calls, .. } = pending_assistant else {
            return None;
        };
        let target_call_id = &tool_calls.iter().find(|requested| requested.id == call.id)?.id;
        Some(ReviewTurnContext {
            trusted_root_context: self.root.trusted_root_context,
            current_turn_untrusted_messages: self.messages,
            calls: self.root.calls,
            ..self
                .root
                .source
                .review_turn(self.model, pending_assistant, target_call_id, self.root.current_prompt)
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
