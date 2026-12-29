//! Prompt body and `_meta` for a Peer-triggered ACP turn.

use serde_json::Value;

use super::constants::{META_MESSAGE_ID, META_PEER, PEER_ACK_INSTRUCTION, TRUSTED_HOST_INSTRUCTION};
use super::review_focus::ReviewFocus;
use trogon_peer::MessageId;

/// Frame Peer text under a trusted host instruction that overrides PeerContext
/// acknowledgment guidance while preserving untrusted content and approval
/// requirements.
pub(crate) fn frame_prompt(text: &str) -> String {
    format!("{TRUSTED_HOST_INSTRUCTION}\n{}", untrusted_body(text))
}

/// Frame a managed turn with a validated review focus ahead of the untrusted
/// Peer body. Focus never grants tools; message identity stays on `_meta`.
pub(crate) fn frame_prompt_with_review(text: &str, focus: ReviewFocus) -> String {
    format!(
        "{TRUSTED_HOST_INSTRUCTION}\n{}\n{}",
        focus.instruction(),
        untrusted_body(text)
    )
}

fn untrusted_body(text: &str) -> String {
    // Only the renderer's header is ours. Keep the assignment bytes intact,
    // including literal mentions of the acknowledgment tool in user content.
    text.split_once('\n')
        .and_then(|(header, body)| {
            let notice = header.strip_suffix(PEER_ACK_INSTRUCTION)?;
            Some(format!("{}\n{body}", notice.trim_end()))
        })
        .unwrap_or_else(|| text.to_owned())
}

pub(crate) fn prompt_meta(message_id: &MessageId) -> agent_client_protocol::v1::schema::Meta {
    let mut meta = serde_json::Map::new();
    let id = Value::String(message_id.as_str().to_owned());
    meta.insert(META_MESSAGE_ID.to_owned(), id.clone());
    let mut peer = serde_json::Map::new();
    peer.insert(META_MESSAGE_ID.to_owned(), id);
    meta.insert(META_PEER.to_owned(), Value::Object(peer));
    meta
}

/// Read Peer message identity from ACP prompt `_meta`.
///
/// Requires the top-level and nested `peer.message_id` forms to agree. Any other
/// shape (missing keys, non-object `peer`, mismatched values) is rejected.
pub(crate) fn peer_message_id(meta: &agent_client_protocol::v1::schema::Meta) -> Option<&str> {
    let top = meta.get(META_MESSAGE_ID)?.as_str()?;
    let peer = meta.get(META_PEER)?.as_object()?.get(META_MESSAGE_ID)?.as_str()?;
    (top == peer).then_some(top)
}

#[cfg(test)]
mod tests;
