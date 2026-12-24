//! Building one provider prompt from the pieces a gateway request is made of.

use trogonai_harness_types::ProviderPromptProjection;
use trogonai_harness_types::chat::Message;

use crate::prompt::{RESPONSE_LANGUAGE_CONTROL, RESPONSE_LANGUAGE_CORRECTION_CONTROL};

/// One provider request, split into what may be cached and what may not.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderPrompt {
    /// The system messages a provider may cache across steps.
    pub instructions: Vec<Message>,
    /// The conversation in the order a provider must read it.
    pub messages: Vec<Message>,
}

/// Builds one provider prompt from the pieces a gateway request is made of.
#[must_use]
pub fn build_provider_prompt(
    stable_prefix: &[Message],
    ephemeral_overlay: &[Message],
    durable_history: &[Message],
    current_user_message: Message,
    within_turn_suffix: &[Message],
) -> ProviderPrompt {
    let mut instructions = Vec::with_capacity(stable_prefix.len() + ephemeral_overlay.len());
    instructions.extend_from_slice(stable_prefix);
    instructions.extend_from_slice(ephemeral_overlay);
    let mut messages = Vec::with_capacity(durable_history.len() + 1 + within_turn_suffix.len());
    messages.extend_from_slice(durable_history);
    messages.push(current_user_message);
    messages.extend_from_slice(within_turn_suffix);
    ProviderPrompt { instructions, messages }
}

/// Builds a provider prompt when compaction replaces durable history with a handoff.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_provider_prompt_for_compaction_window(
    stable_prefix: &[Message],
    ephemeral_overlay: &[Message],
    durable_history: &[Message],
    current_user_message: Message,
    within_turn_suffix: &[Message],
    handoff: Option<&str>,
    retained_history_tail: &[Message],
    compacted_suffix_len: usize,
) -> ProviderPrompt {
    let Some(handoff) = handoff else {
        return build_provider_prompt(
            stable_prefix,
            ephemeral_overlay,
            durable_history,
            current_user_message,
            within_turn_suffix,
        );
    };
    let mut compacted_history = Vec::with_capacity(1 + retained_history_tail.len());
    compacted_history.push(Message::user(handoff.to_owned()));
    compacted_history.extend_from_slice(retained_history_tail);
    let suffix_start = compacted_suffix_len.min(within_turn_suffix.len());
    build_provider_prompt(
        stable_prefix,
        ephemeral_overlay,
        &compacted_history,
        current_user_message,
        &within_turn_suffix[suffix_start..],
    )
}

/// Builds a provider prompt and splices response-language controls when configured.
///
/// When enforcement is on for a root turn, the ephemeral overlay gains
/// [`RESPONSE_LANGUAGE_CONTROL`] and a failed check may append
/// [`RESPONSE_LANGUAGE_CORRECTION_CONTROL`] after the prompt is assembled.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_provider_prompt_with_response_language_control(
    stable_prefix: &[Message],
    ephemeral_overlay: &[Message],
    durable_history: &[Message],
    current_user_message: Message,
    within_turn_suffix: &[Message],
    origin_is_root: bool,
    enforce_response_language: bool,
    correction_attempted: bool,
    compaction_handoff: Option<&str>,
    compaction_history_tail: &[Message],
    compacted_suffix_len: usize,
) -> ProviderPromptProjection {
    let effective_overlay = if enforce_response_language && origin_is_root {
        let mut projected = Vec::with_capacity(ephemeral_overlay.len() + 1);
        projected.extend_from_slice(ephemeral_overlay);
        projected.push(Message::system(RESPONSE_LANGUAGE_CONTROL.to_owned()));
        projected
    } else {
        ephemeral_overlay.to_vec()
    };
    let mut prompt = build_provider_prompt_for_compaction_window(
        stable_prefix,
        &effective_overlay,
        durable_history,
        current_user_message,
        within_turn_suffix,
        compaction_handoff,
        compaction_history_tail,
        compacted_suffix_len,
    );
    if enforce_response_language && origin_is_root && correction_attempted {
        prompt
            .messages
            .push(Message::user(RESPONSE_LANGUAGE_CORRECTION_CONTROL.to_owned()));
    }
    let current_user_index = if compaction_handoff.is_none() {
        durable_history.len()
    } else {
        1 + compaction_history_tail.len()
    };
    let (messages, current_user_index) =
        trogonai_harness_types::context_projection::project_context_notes(&prompt.messages, current_user_index);
    ProviderPromptProjection {
        instructions: prompt.instructions,
        messages,
        current_user_index,
    }
}

#[cfg(test)]
mod tests;
