//! The saved replay document an Anthropic Messages turn writes.

use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};
use serde_json::Value;

use crate::chat_completions_protocol::ASSOCIATION_FIELD;

mod constants;
pub use constants::REPLAY_FIELD;

/// Writes the replay document for one settled assistant turn.
///
/// `blocks` are `thinking`, `redacted_thinking`, `text`, `fallback`, tool search
/// (`server_tool_use` and `tool_search_tool_result`) and `tool_use` reference blocks in wire
/// order. A turn that produced no thinking and ran no tool search saves an empty document: there
/// is nothing to send back, but the record that nothing was lost keeps later turns' thinking
/// sendable.
#[must_use]
pub(crate) fn write_replay(blocks: Vec<Value>, ids: &[String]) -> String {
    let only_replay_carries = blocks.iter().any(|block| {
        matches!(
            block.get("type").and_then(Value::as_str),
            Some("thinking" | "redacted_thinking" | "server_tool_use" | "tool_search_tool_result")
        )
    });
    let kept: &[Value] = if only_replay_carries { &blocks } else { &[] };
    #[expect(
        clippy::expect_used,
        reason = "JSON values and strings under string keys always serialize as JSON"
    )]
    let encoded = serde_json::to_string(&SavedReplay { blocks: kept, ids }).expect("a replay document serializes");
    encoded
}

/// The saved document: the blocks under this route's key and the call ids beside them, under keys
/// the constants name.
struct SavedReplay<'a> {
    blocks: &'a [Value],
    ids: &'a [String],
}

#[derive(Serialize)]
struct ReplayContent<'a> {
    content: &'a [Value],
}

impl Serialize for SavedReplay<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut document = serializer.serialize_map(Some(2))?;
        document.serialize_entry(REPLAY_FIELD, &ReplayContent { content: self.blocks })?;
        document.serialize_entry(ASSOCIATION_FIELD, self.ids)?;
        document.end()
    }
}
