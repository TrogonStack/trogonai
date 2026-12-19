//! A Responses edit describes past conversation. It cannot grant file access,
//! introduce instructions or ask the host to execute a call.

use std::collections::BTreeMap;

use serde_json::Value;
use trogonai_harness_contracts::VerifiedAttachments;
use trogonai_harness_images::{MAX_ENCODED_IMAGE_BYTES, MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES, VerifiedSnapshot};
use trogonai_harness_text::base64;
use trogonai_harness_types::{ContentHash, ImageAttachment, Message, ToolCall, ToolCallId, ToolName, ToolStatus};

#[derive(Default)]
pub(super) struct Edit {
    pub(super) messages: Vec<Message>,
    pub(super) imported: Imported,
    count: usize,
    encoded: usize,
}

#[derive(Default)]
pub(super) struct Imported {
    pub(super) images: VerifiedAttachments,
    pub(super) calls: Vec<ToolCall>,
}

impl Edit {
    pub(super) fn native(messages: Vec<Message>) -> Self {
        Self {
            messages,
            ..Self::default()
        }
    }

    pub(super) fn read(items: &[Value], assembled: &[Message]) -> Option<Self> {
        let mut edit = Self::default();
        edit.messages.extend(
            assembled
                .iter()
                .take_while(|m| matches!(m, Message::System { .. }))
                .cloned(),
        );
        let mut calls = BTreeMap::new();
        for item in items {
            let message = match item.get("type")?.as_str()? {
                "function_call" => {
                    let id = ToolCallId::new(item.get("call_id")?.as_str()?).ok()?;
                    let name = ToolName::new(item.get("name")?.as_str()?).ok()?;
                    if calls.insert(id.clone(), name.clone()).is_some() {
                        return None;
                    }
                    let arguments = item.get("arguments")?.as_str()?.to_owned();
                    Message::assistant(None, vec![ToolCall::local(id, name, arguments)])
                }
                "function_call_output" => {
                    let id = ToolCallId::new(item.get("call_id")?.as_str()?).ok()?;
                    let name = calls.remove(&id)?;
                    Message::tool_result(id, name, item.get("output")?.as_str()?, ToolStatus::Success)
                }
                "message" if item.get("role")?.as_str()? == "user" => edit.user(item.get("content")?)?,
                _ => return None,
            };
            edit.messages.push(message);
        }
        edit.imported.calls = edit
            .messages
            .iter()
            .flat_map(Message::tool_calls)
            .filter(|call| calls.contains_key(&call.id))
            .cloned()
            .collect();
        Some(edit)
    }

    fn user(&mut self, parts: &Value) -> Option<Message> {
        if let Some(text) = parts.as_str() {
            return Some(Message::user(text));
        }
        let mut content = String::new();
        let mut images = Vec::new();
        for part in parts.as_array()? {
            match part.get("type")?.as_str()? {
                "input_text" => content.push_str(part.get("text")?.as_str()?),
                "input_image" => images.push(self.image(part.get("image_url")?.as_str()?)?),
                _ => return None,
            }
        }
        Some(Message::User { content, images })
    }

    fn image(&mut self, url: &str) -> Option<ImageAttachment> {
        let (mime, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
        self.count += 1;
        self.encoded = self.encoded.checked_add(data.len())?;
        if self.count > MAX_TOOL_IMAGES || self.encoded > MAX_RESULT_FRAME_BYTES || data.len() > MAX_ENCODED_IMAGE_BYTES
        {
            return None;
        }
        let bytes = base64::decode(data).ok()?;
        let hash = ContentHash::of(&bytes).to_string();
        // This is an in-memory snapshot handle. Neither the source nor a path
        // supplied by the edit is ever read from the host.
        let handle = format!("inline-image:{hash}");
        let attachment = ImageAttachment {
            id: 0,
            path: handle.clone(),
            media_type: mime.to_owned(),
            snapshot_path: Some(handle),
            snapshot_sha256: Some(hash),
        };
        let verified = VerifiedSnapshot::verify(&attachment, bytes).ok()?;
        self.imported.images.hold(attachment.clone(), verified);
        Some(attachment)
    }
}

pub(super) fn referenced(messages: &[Message], attachment: &ImageAttachment) -> bool {
    messages
        .iter()
        .any(|m| matches!(m, Message::User {images, ..} if images.contains(attachment)))
}
