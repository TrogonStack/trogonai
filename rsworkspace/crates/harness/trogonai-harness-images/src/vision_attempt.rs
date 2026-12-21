//! Which vision calls settle a turn's pending images, and when a provider
//! refusal is the post-vision assistant-prefill case.

use trogonai_harness_types::{ImageAttachment, Message, Provenance, ToolCall};

use crate::catalog::resolve_authorized_images;

mod constants;
use constants::VISION_TOOL_NAME;

/// Records the ids a vision call settled, reporting whether it was one.
///
/// Ids already recorded are not recorded twice, so a model that asks about the
/// same image in two calls does not make the turn think it is waiting on fewer
/// images than it is.
#[must_use]
pub fn append_authorized_vision_attempt_ids(
    settled_ids: &mut Vec<usize>,
    call: &ToolCall,
    catalog: &[ImageAttachment],
) -> bool {
    if call.name.as_str() != VISION_TOOL_NAME
        || !call.arguments_are_wellformed()
        || call.provenance != Provenance::Local
    {
        return false;
    }
    let Some(image_ids) = vision_catalog_image_ids(&call.arguments_json) else {
        return false;
    };
    if resolve_authorized_images(catalog, &image_ids).is_err() {
        return false;
    }

    for image_id in image_ids {
        if !settled_ids.contains(&image_id) {
            settled_ids.push(image_id);
        }
    }
    true
}

/// Whether a vision call names paths rather than catalog ids.
#[must_use]
pub fn vision_call_uses_paths(call: &ToolCall) -> bool {
    vision_catalog_image_ids(&call.arguments_json).is_none()
        && serde_json::from_str::<serde_json::Value>(&call.arguments_json)
            .ok()
            .and_then(|value| value.as_object().cloned())
            .is_some_and(|object| object.contains_key("paths"))
}

/// Whether a provider rejected the request because a vision tool result was
/// followed by assistant prefill the route does not support.
#[must_use]
pub fn is_post_vision_assistant_prefill_rejection(http_status: u16, detail: &str, messages: &[Message]) -> bool {
    if http_status != 400 || messages.is_empty() {
        return false;
    }
    let Some(Message::ToolResult { tool_name, .. }) = messages.last() else {
        return false;
    };
    if tool_name.as_str() != VISION_TOOL_NAME {
        return false;
    }
    detail.contains("does not support assistant message prefill") && detail.contains("must end with a user message")
}

/// The catalog ids a local vision call names, when it names ids rather than paths.
fn vision_catalog_image_ids(arguments_json: &str) -> Option<Vec<usize>> {
    let value: serde_json::Value = serde_json::from_str(arguments_json).ok()?;
    let object = value.as_object()?;
    if object.contains_key("paths") {
        return None;
    }
    let ids = object.get("image_ids")?.as_array()?;
    let mut image_ids = Vec::with_capacity(ids.len());
    for item in ids {
        let id = item.as_u64()? as usize;
        if id == 0 || image_ids.contains(&id) {
            return None;
        }
        image_ids.push(id);
    }
    (!image_ids.is_empty()).then_some(image_ids)
}

#[cfg(test)]
mod tests;
