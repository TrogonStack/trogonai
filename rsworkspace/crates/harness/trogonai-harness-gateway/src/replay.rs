//! Assembling provider replay state from streamed events.

use serde_json::{Map, Value};
use trogonai_harness_contracts::gateway::ProviderReplayError;
use trogonai_harness_types::MAX_CONVERSATION_IDENTITY_BYTES;
use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::chat::ToolCall;

/// Whether the message separator ends where an event's text would begin.
///
/// The separator belongs to no part, so a part's first text may follow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextBoundary {
    /// The text continues the content as it stood.
    Joined,
    /// A message separator was written just before the text.
    Separated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartKind {
    Text,
    Reasoning,
    ToolCall,
}

#[derive(Debug)]
struct Part {
    kind: PartKind,
    id: String,
    text: String,
    offset: usize,
    length: usize,
    metadata: Option<String>,
    has_provider_metadata: bool,
    ended: bool,
}

/// Accumulates replay parts while a gateway stream is read.
#[derive(Debug, Default)]
pub struct ReplayBuilder {
    parts: Vec<Part>,
    retained_bytes: usize,
    needed: bool,
}

impl ReplayBuilder {
    /// Starts with nothing observed yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn reserve(&mut self, bytes: usize) -> Result<(), ProviderReplayError> {
        let next = self
            .retained_bytes
            .checked_add(bytes)
            .ok_or(ProviderReplayError::ProviderStateTooLarge)?;
        if next > ProviderReplay::MAX_BYTES {
            return Err(ProviderReplayError::ProviderStateTooLarge);
        }
        self.retained_bytes = next;
        Ok(())
    }

    fn find_part(&self, kind: PartKind, id: &str, starts_segment: bool) -> Option<usize> {
        let len = self.parts.len();
        for offset in 0..len {
            let index = if kind == PartKind::ToolCall {
                offset
            } else {
                len - 1 - offset
            };
            let part = &self.parts[index];
            if part.kind != kind || part.id != id {
                continue;
            }
            if kind != PartKind::ToolCall && starts_segment && part.ended {
                return None;
            }
            return Some(index);
        }
        None
    }

    /// Records one SSE event that may contribute to replay.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderReplayError`] when the event contradicts what was seen
    /// before or would exceed the replay ceiling.
    pub fn observe(
        &mut self,
        root: &Map<String, Value>,
        content_offset: usize,
        boundary: TextBoundary,
    ) -> Result<(), ProviderReplayError> {
        let Some(event) = root.get("type").and_then(Value::as_str) else {
            return Ok(());
        };
        let kind = if event.starts_with("reasoning-") {
            PartKind::Reasoning
        } else if event.starts_with("text-") {
            PartKind::Text
        } else if event.starts_with("tool-input-") || event == "tool-call" {
            PartKind::ToolCall
        } else {
            return Ok(());
        };
        if kind == PartKind::Reasoning
            && event != "reasoning-start"
            && event != "reasoning-delta"
            && event != "reasoning-end"
        {
            return Ok(());
        }

        let id = if event == "tool-call" {
            root.get("toolCallId")
        } else {
            root.get("id")
        }
        .and_then(Value::as_str)
        .unwrap_or_default();
        if kind == PartKind::ToolCall && invalid_identity(id).is_some() {
            return Ok(());
        }
        if id.len() > MAX_CONVERSATION_IDENTITY_BYTES {
            return Err(ProviderReplayError::ProviderStateTooLarge);
        }

        let starts_segment = event == "text-start" || event == "reasoning-start";
        let part_index = if let Some(index) = self.find_part(kind, id, starts_segment) {
            index
        } else {
            self.reserve(std::mem::size_of::<Part>() + id.len())?;
            self.parts.push(Part {
                kind,
                id: id.to_owned(),
                text: String::new(),
                offset: content_offset,
                length: 0,
                metadata: None,
                has_provider_metadata: false,
                ended: false,
            });
            self.parts.len() - 1
        };

        if kind == PartKind::Reasoning {
            self.needed = true;
        }

        if event.ends_with("-delta") && kind != PartKind::ToolCall {
            let Some(delta) = root.get("delta") else {
                return Ok(());
            };
            let Value::String(delta) = delta else {
                return Err(ProviderReplayError::InvalidProviderState);
            };
            if self.parts[part_index].ended {
                return Err(ProviderReplayError::InvalidProviderState);
            }
            if kind == PartKind::Reasoning {
                self.reserve(delta.len())?;
                self.parts[part_index].text.push_str(delta);
            } else {
                let part = &mut self.parts[part_index];
                let end = part
                    .offset
                    .checked_add(part.length)
                    .ok_or(ProviderReplayError::ProviderStateTooLarge)?;
                let opened_before_separator = boundary == TextBoundary::Separated
                    && part.length == 0
                    && content_offset.checked_sub(ProviderReplay::MESSAGE_SEPARATOR.len()) == Some(end);
                if opened_before_separator {
                    part.offset = content_offset;
                } else if content_offset != end {
                    return Err(ProviderReplayError::InvalidProviderState);
                }
                part.length = part
                    .length
                    .checked_add(delta.len())
                    .ok_or(ProviderReplayError::ProviderStateTooLarge)?;
            }
        }

        if event.ends_with("-end") || event == "tool-call" {
            self.parts[part_index].ended = true;
        }

        if let Some(metadata) = root.get("providerMetadata") {
            let Value::Object(metadata) = metadata else {
                return Err(ProviderReplayError::InvalidProviderState);
            };
            for value in metadata.values() {
                if !value.is_object() {
                    return Err(ProviderReplayError::InvalidProviderState);
                }
            }
            for key in metadata.keys() {
                if key != "gateway" {
                    self.needed = true;
                    self.parts[part_index].has_provider_metadata = true;
                }
            }
            if self.parts[part_index].has_provider_metadata && id.is_empty() {
                return Err(ProviderReplayError::InvalidProviderState);
            }
            let merged = merge_replay_metadata(self.parts[part_index].metadata.as_deref(), metadata)?;
            let previous_len = self.parts[part_index].metadata.as_ref().map_or(0, String::len);
            if merged.len() > previous_len {
                self.reserve(merged.len() - previous_len)?;
            } else if merged.len() < previous_len {
                self.retained_bytes -= previous_len - merged.len();
            }
            self.parts[part_index].metadata = Some(merged);
        }
        Ok(())
    }

    /// Serializes the replay when anything worth carrying was observed.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderReplayError`] when parts do not line up with the
    /// settled content or tool calls.
    pub fn finish(&self, content: &str, calls: &[ToolCall]) -> Result<Option<String>, ProviderReplayError> {
        if !self.needed {
            return Ok(None);
        }
        let mut out: Vec<Value> = Vec::new();
        for (index, part) in self.parts.iter().enumerate() {
            let mut merged_metadata = part.metadata.clone();
            let mut canonical_call: Option<&ToolCall> = None;
            if part.kind == PartKind::ToolCall {
                canonical_call = calls.iter().find(|call| part_matches_call(part, call));
                let Some(call) = canonical_call else {
                    if part.has_provider_metadata {
                        return Err(ProviderReplayError::InvalidProviderState);
                    }
                    continue;
                };
                if self.parts[..index].iter().any(|prior| part_matches_call(prior, call)) {
                    continue;
                }
                for later in &self.parts[index + 1..] {
                    if !part_matches_call(later, call) {
                        continue;
                    }
                    let Some(next) = later.metadata.as_deref() else {
                        continue;
                    };
                    let parsed: Value =
                        serde_json::from_str(next).map_err(|_| ProviderReplayError::InvalidProviderState)?;
                    merged_metadata = Some(merge_replay_metadata(
                        merged_metadata.as_deref(),
                        parsed.as_object().ok_or(ProviderReplayError::InvalidProviderState)?,
                    )?);
                }
            }
            let metadata = merged_metadata.as_deref();

            let value = match part.kind {
                PartKind::Reasoning => {
                    if !part.ended && part.metadata.is_some() {
                        return Err(ProviderReplayError::InvalidProviderState);
                    }
                    let mut object = Map::new();
                    object.insert("type".to_owned(), Value::from("reasoning"));
                    object.insert("text".to_owned(), Value::from(part.text.as_str()));
                    append_metadata(&mut object, metadata)?;
                    Value::Object(object)
                }
                PartKind::Text => {
                    if part.offset > content.len() || part.length > content.len() - part.offset {
                        return Err(ProviderReplayError::InvalidProviderState);
                    }
                    let mut object = Map::new();
                    object.insert("type".to_owned(), Value::from("text"));
                    object.insert("offset".to_owned(), Value::from(part.offset));
                    object.insert("length".to_owned(), Value::from(part.length));
                    append_metadata(&mut object, metadata)?;
                    Value::Object(object)
                }
                PartKind::ToolCall => {
                    let Some(call) = canonical_call else {
                        return Err(ProviderReplayError::InvalidProviderState);
                    };
                    let mut object = Map::new();
                    object.insert("type".to_owned(), Value::from("tool-call"));
                    object.insert("toolCallId".to_owned(), Value::from(call.id.as_str()));
                    append_metadata(&mut object, metadata)?;
                    Value::Object(object)
                }
            };
            out.push(value);
            let serialized = serde_json::to_string(&out).map_err(|_| ProviderReplayError::InvalidProviderState)?;
            if serialized.len() > ProviderReplay::MAX_BYTES {
                return Err(ProviderReplayError::ProviderStateTooLarge);
            }
        }
        if out.is_empty() {
            return Ok(None);
        }
        serde_json::to_string(&out)
            .map(Some)
            .map_err(|_| ProviderReplayError::InvalidProviderState)
    }
}

fn append_metadata(object: &mut Map<String, Value>, metadata: Option<&str>) -> Result<(), ProviderReplayError> {
    let Some(metadata) = metadata else {
        return Ok(());
    };
    let parsed: Value = serde_json::from_str(metadata).map_err(|_| ProviderReplayError::InvalidProviderState)?;
    object.insert("providerOptions".to_owned(), parsed);
    Ok(())
}

fn part_matches_call(part: &Part, call: &ToolCall) -> bool {
    if part.kind != PartKind::ToolCall {
        return false;
    }
    part.id == call.id.as_str() || call.provisional_id.as_ref().is_some_and(|id| part.id == id.as_str())
}

fn invalid_identity(value: &str) -> Option<&'static str> {
    if value.is_empty() {
        return Some("empty");
    }
    if value.len() > MAX_CONVERSATION_IDENTITY_BYTES {
        return Some("too_long");
    }
    if std::str::from_utf8(value.as_bytes()).is_err() {
        return Some("invalid_utf8");
    }
    None
}

fn merge_replay_metadata(previous: Option<&str>, next: &Map<String, Value>) -> Result<String, ProviderReplayError> {
    let mut merged = if let Some(bytes) = previous {
        serde_json::from_str(bytes).map_err(|_| ProviderReplayError::InvalidProviderState)?
    } else {
        Value::Object(Map::new())
    };
    merge_replay_object(&mut merged, &Value::Object(next.clone()))?;
    serde_json::to_string(&merged).map_err(|_| ProviderReplayError::InvalidProviderState)
}

fn merge_replay_object(target: &mut Value, source: &Value) -> Result<(), ProviderReplayError> {
    match (target, source) {
        (Value::Object(target), Value::Object(source)) => {
            for (key, value) in source {
                match target.get_mut(key) {
                    Some(existing) => merge_replay_object(existing, value)?,
                    None => {
                        target.insert(key.clone(), value.clone());
                    }
                }
            }
            Ok(())
        }
        (slot, value) => {
            *slot = value.clone();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
