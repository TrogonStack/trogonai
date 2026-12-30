//! Request-local wire ids for tool calls the gateway will not accept as-is.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use thiserror::Error;
use trogonai_harness_types::chat::{Message, Provenance};

mod constants;
use constants::MAX_ID_BYTES;

/// Why a projection could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ToolCallIdError {
    /// A tool message or call named an empty or unpaired id.
    #[error("invalid tool call id")]
    InvalidToolCallId,
    /// A non-portable id is protected from rewriting.
    #[error("protected tool call id")]
    ProtectedToolCallId,
    /// Every alias candidate collided with an existing id.
    #[error("tool call id mapping exhausted")]
    ToolCallIdMappingExhausted,
}

#[derive(Debug)]
struct Entry {
    wire: String,
    protected: bool,
}

fn replay_protects_ids(message: &Message) -> bool {
    let Message::Assistant {
        provider_replay: Some(replay),
        content,
        ..
    } = message
    else {
        return false;
    };
    // Hosted Responses restores a text phase without any provider IDs. Treat
    // extra fields or parts as opaque since they may bind a call to its ID.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TextSpan<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        phase: &'a str,
        offset: usize,
        length: usize,
    }
    !matches!(
        serde_json::from_str::<[TextSpan<'_>; 1]>(&replay.parts_json),
        Ok([TextSpan {
            kind: "message",
            phase: "commentary" | "final_answer",
            offset: 0,
            length,
        }]) if length > 0 && content.as_ref().is_some_and(|text| text.len() == length)
    )
}

/// Request-local wire ids. Source ids remain borrowed and unchanged; generated
/// ids are owned until drop. Portable requests allocate nothing.
#[derive(Debug, Default)]
pub struct ToolCallProjection {
    ids: HashMap<String, Entry>,
    owned: Vec<String>,
}

impl ToolCallProjection {
    /// Builds a projection for `messages`, or an empty one when every id is
    /// already portable.
    pub fn new(messages: &[Message]) -> Result<Self, ToolCallIdError> {
        let mut needed = false;
        for message in messages {
            if let Message::ToolResult { tool_call_id, .. } = message {
                if tool_call_id.as_str().is_empty() {
                    return Err(ToolCallIdError::InvalidToolCallId);
                }
                needed |= !portable(tool_call_id.as_str());
            }
            if let Message::Assistant { tool_calls, .. } = message {
                for call in tool_calls {
                    if call.id.as_str().is_empty() {
                        return Err(ToolCallIdError::InvalidToolCallId);
                    }
                    if !portable(call.id.as_str()) {
                        needed = true;
                    }
                }
            }
        }
        if !needed {
            return Ok(Self::default());
        }

        let mut projection = Self::default();
        let mut opaque_history = false;
        for message in messages {
            if let Message::Assistant { tool_calls, .. } = message {
                let message_protected = replay_protects_ids(message);
                opaque_history |= message_protected;
                for call in tool_calls {
                    let entry = projection
                        .ids
                        .entry(call.id.as_str().to_owned())
                        .or_insert_with(|| Entry {
                            wire: call.id.as_str().to_owned(),
                            protected: false,
                        });
                    entry.protected |=
                        matches!(call.provenance, Provenance::ProviderExecuted { .. }) || message_protected;
                }
            }
            if let Message::ToolResult { tool_call_id, .. } = message {
                projection
                    .ids
                    .entry(tool_call_id.as_str().to_owned())
                    .or_insert_with(|| Entry {
                        wire: tool_call_id.as_str().to_owned(),
                        protected: false,
                    });
            }
        }

        for message in messages {
            let Message::Assistant { tool_calls, .. } = message else {
                continue;
            };
            let message_protected = replay_protects_ids(message);
            for call in tool_calls {
                let source = call.id.as_str();
                if portable(projection.resolve(source)) {
                    continue;
                }
                if matches!(call.provenance, Provenance::ProviderExecuted { .. }) || message_protected {
                    continue;
                }
                if projection.ids.get(source).is_some_and(|entry| entry.protected) {
                    return Err(ToolCallIdError::ProtectedToolCallId);
                }

                let mut digest = Sha256::new();
                digest.update(source.as_bytes());
                let hash = digest.finalize();
                let hex = trogonai_harness_types::hex::encode(&hash[..20]);
                let attempts = projection.ids.len().saturating_add(1);
                let mut alias = None;
                for attempt in 0..attempts {
                    let candidate = format!("trogonai_{hex}_{attempt}");
                    if projection.ids.contains_key(&candidate) {
                        if opaque_history {
                            return Err(ToolCallIdError::ProtectedToolCallId);
                        }
                        continue;
                    }
                    alias = Some(candidate);
                    break;
                }
                let alias = alias.ok_or(ToolCallIdError::ToolCallIdMappingExhausted)?;
                projection.ids.insert(
                    alias.clone(),
                    Entry {
                        wire: alias.clone(),
                        protected: false,
                    },
                );
                if let Some(entry) = projection.ids.get_mut(source) {
                    entry.wire = alias.clone();
                }
                projection.owned.push(alias);
            }
        }

        for message in messages {
            if let Message::ToolResult { tool_call_id, .. } = message {
                let entry = projection
                    .ids
                    .get(tool_call_id.as_str())
                    .ok_or(ToolCallIdError::InvalidToolCallId)?;
                if !entry.protected && !portable(&entry.wire) {
                    return Err(ToolCallIdError::InvalidToolCallId);
                }
            }
        }

        Ok(projection)
    }

    /// The wire id for `source`, borrowing either the source or this
    /// projection's storage.
    #[must_use]
    pub fn resolve<'a>(&'a self, source: &'a str) -> &'a str {
        self.ids.get(source).map(|entry| entry.wire.as_str()).unwrap_or(source)
    }
}

/// Whether `id` is safe to send on the wire without rewriting.
#[must_use]
pub fn portable(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ID_BYTES {
        return false;
    }
    id.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[cfg(test)]
mod tests;
