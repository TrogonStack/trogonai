//! Gateway wire vocabulary that is not transport.
//!
//! Header names and provider-replay selection live here rather than beside the
//! socket, because every crate that builds or interprets a gateway turn needs
//! the same spellings without depending on an HTTP client.

use serde_json::Value;
use trogonai_harness_types::EffortName;
use trogonai_harness_types::chat::{ProviderReplay, ToolCall};
use trogonai_harness_types::provider::ProviderId;

/// The effort tier name the gateway language-model route accepts on the wire.
///
/// The route validates reasoning effort against its own tier names and rejects `"max"`, which
/// the model catalog still advertises for some models, so it is mapped to the highest accepted
/// tier.
#[must_use]
pub fn reasoning_wire_value(effort: &EffortName) -> &str {
    if effort.as_str() == "max" {
        "xhigh"
    } else {
        effort.as_str()
    }
}

/// Provider replay could not be read or did not match the route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProviderReplayError {
    /// The replay came from another route or its parts are not shaped as expected.
    #[error("provider replay is not valid for this route")]
    InvalidProviderState,
    /// The replay exceeds what the runtime is willing to carry.
    #[error("provider replay is too large")]
    ProviderStateTooLarge,
}

/// Keeps only the replay parts one assistant unit needs.
///
/// When a provider-executed turn is split into several assistant messages, each unit carries
/// the text, the reasoning, or the tool calls it still owns, and the provider metadata that
/// belonged to those parts travels with them.
///
/// # Errors
///
/// Returns [`ProviderReplayError`] when the replay is missing, oversized, or
/// not from the gateway route.
pub fn select_replay_parts(
    replay: Option<&ProviderReplay>,
    calls: &[ToolCall],
    include_text: bool,
    include_reasoning: bool,
) -> Result<Option<ProviderReplay>, ProviderReplayError> {
    let Some(source) = replay else {
        return Ok(None);
    };
    if source.source.provider != ProviderId::Gateway {
        return Err(ProviderReplayError::InvalidProviderState);
    }
    if source.parts_json.len() > ProviderReplay::MAX_BYTES {
        return Err(ProviderReplayError::ProviderStateTooLarge);
    }
    let parsed: Value =
        serde_json::from_str(&source.parts_json).map_err(|_| ProviderReplayError::InvalidProviderState)?;
    let Value::Array(parts) = parsed else {
        return Err(ProviderReplayError::InvalidProviderState);
    };

    let selected: Vec<Value> = parts
        .iter()
        .filter_map(|part| {
            let keep = replay_part_kept(part, calls, include_text, include_reasoning).ok()?;
            keep.then(|| part.clone())
        })
        .collect();

    if selected.is_empty() {
        return Ok(None);
    }
    if selected.len() == parts.len() {
        return Ok(Some(source.clone()));
    }
    Ok(Some(ProviderReplay {
        source: source.source.clone(),
        parts_json: serde_json::to_string(&selected).map_err(|_| ProviderReplayError::InvalidProviderState)?,
    }))
}

fn replay_part_kept(
    part: &Value,
    calls: &[ToolCall],
    include_text: bool,
    include_reasoning: bool,
) -> Result<bool, ProviderReplayError> {
    let Value::Object(object) = part else {
        return Err(ProviderReplayError::InvalidProviderState);
    };
    let Some(Value::String(kind)) = object.get("type") else {
        return Err(ProviderReplayError::InvalidProviderState);
    };
    Ok(match kind.as_str() {
        "text" => include_text,
        "reasoning" => include_reasoning,
        "tool-call" => {
            let Some(Value::String(id)) = object.get("toolCallId") else {
                return Err(ProviderReplayError::InvalidProviderState);
            };
            calls.iter().any(|call| call.wire_id().as_str() == id)
        }
        _ => return Err(ProviderReplayError::InvalidProviderState),
    })
}

#[cfg(test)]
mod tests;
