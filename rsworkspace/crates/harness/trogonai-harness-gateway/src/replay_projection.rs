//! Provider-owned replay slicing the turn loop consults after streaming.

use trogonai_harness_contracts::gateway::{ProviderReplayError, select_replay_parts as select_gateway_replay};
use trogonai_harness_types::ProviderCompletion;
use trogonai_harness_types::chat::{Message, ProviderReplay, ToolCall};
use trogonai_harness_types::provider::{ProviderId, ProviderSelection};

use crate::responses_protocol::{ResponsesInputError, select_replay_parts as select_responses_replay};

/// Keeps only the replay parts one route needs for the assistant units it still owns.
///
/// # Errors
///
/// Returns [`ProviderReplayError`] when the replay is missing, oversized, or
/// not shaped for the route about to be asked.
pub fn project_replay_for_route(
    replay: Option<&ProviderReplay>,
    calls: &[ToolCall],
    include_text: bool,
    include_reasoning: bool,
) -> Result<Option<ProviderReplay>, ProviderReplayError> {
    let Some(source) = replay else {
        return Ok(None);
    };
    match source.source.provider {
        ProviderId::Gateway => select_gateway_replay(replay, calls, include_text, include_reasoning),
        ProviderId::Configured(_) => {
            crate::chat_completions::project_configured_replay(replay, calls, include_text, include_reasoning).map_err(
                |error| match error {
                    crate::chat_completions_protocol::ChatCompletionsProtocolError::ReplayTooLarge => {
                        ProviderReplayError::ProviderStateTooLarge
                    }
                    _ => ProviderReplayError::InvalidProviderState,
                },
            )
        }
        ProviderId::Codex | ProviderId::Grok => {
            select_responses_replay(replay, include_text, include_reasoning).map_err(map_responses_replay_error)
        }
    }
}

fn map_responses_replay_error(error: ResponsesInputError) -> ProviderReplayError {
    match error {
        ResponsesInputError::ProviderStateTooLarge => ProviderReplayError::ProviderStateTooLarge,
        ResponsesInputError::InvalidProviderState => ProviderReplayError::InvalidProviderState,
        _ => ProviderReplayError::InvalidProviderState,
    }
}

/// Projects empty assistant history onto the replay the next request needs.
///
/// # Errors
///
/// Returns [`ProviderReplayError`] when a message's replay cannot be sliced for
/// `selection`.
pub fn project_empty_history_replay(
    messages: &mut [Message],
    selection: &ProviderSelection,
) -> Result<(), ProviderReplayError> {
    for message in messages.iter_mut() {
        let Message::Assistant {
            content,
            tool_calls,
            provider_replay,
            ..
        } = message
        else {
            continue;
        };
        if content.as_ref().is_some_and(|text| !text.is_empty()) {
            continue;
        }
        let Some(replay) = provider_replay.as_ref() else {
            continue;
        };
        if !replay.matches(selection) {
            continue;
        }
        let selected = project_replay_for_route(Some(replay), tool_calls, false, true)?;
        if selected.as_ref() == Some(replay) {
            continue;
        }
        *provider_replay = selected;
    }
    Ok(())
}

/// Drops assistant prose while keeping the provider replay the next request needs.
///
/// # Errors
///
/// Returns [`ProviderReplayError`] when the completion's replay cannot be
/// projected for `selection`.
pub fn discard_completion_prose(
    completion: &mut ProviderCompletion,
    selection: &ProviderSelection,
) -> Result<(), ProviderReplayError> {
    let prior = completion.clone();
    let replay = prior.provider_state_json.as_ref().map(|parts| ProviderReplay {
        source: selection.clone(),
        parts_json: parts.clone(),
    });
    let selected = project_replay_for_route(replay.as_ref(), &prior.tool_calls, false, true)?;
    completion.content = None;
    completion.provider_state_json = selected.map(|value| value.parts_json);
    Ok(())
}

#[cfg(test)]
mod tests;
