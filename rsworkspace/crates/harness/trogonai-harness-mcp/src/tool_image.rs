//! Images carried by MCP tool and feature results.

use serde_json::Value;
use trogonai_harness_types::ToolImage;

mod constants;
pub use constants::{MAX_ENCODED_IMAGE_BYTES, MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES};

/// Extracts supported, well-formed images from MCP content blocks.
#[must_use]
pub fn extract(content: &[Value]) -> Vec<ToolImage> {
    let mut images = Vec::new();
    let mut encoded_bytes = 0usize;
    for item in content {
        if images.len() >= MAX_TOOL_IMAGES {
            break;
        }
        let Some((data, mime_type)) = image_fields(item) else {
            continue;
        };
        let Some(next_bytes) = encoded_bytes.checked_add(data.len()) else {
            break;
        };
        if next_bytes > MAX_RESULT_FRAME_BYTES || !valid_image(data, mime_type) {
            continue;
        }
        images.push(ToolImage {
            data: data.to_owned(),
            mime_type: mime_type.to_owned(),
        });
        encoded_bytes = next_bytes;
    }
    images
}

/// Replaces MCP binary fields with delivery notes before text serialization.
pub fn project_media_for_text(content: &mut Value) {
    match content {
        Value::Array(items) => {
            for item in items {
                project_block(item);
            }
        }
        item => project_block(item),
    }
}

/// Whether this media type can be delivered as a model image.
#[must_use]
pub fn supported_media_type(mime_type: &str) -> bool {
    matches!(mime_type, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
}

/// Whether base64 data contains the image type it declares.
#[must_use]
pub fn valid_image(data: &str, mime_type: &str) -> bool {
    if data.is_empty() || data.len() > MAX_ENCODED_IMAGE_BYTES {
        return false;
    }
    let Ok(bytes) = trogonai_harness_text::base64::decode(data) else {
        return false;
    };
    detected_media_type(&bytes) == Some(mime_type)
}

fn image_fields(item: &Value) -> Option<(&str, &str)> {
    let object = item.as_object()?;
    match object.get("type")?.as_str()? {
        "image" => Some((object.get("data")?.as_str()?, object.get("mimeType")?.as_str()?)),
        "resource" => {
            let resource = object.get("resource")?.as_object()?;
            Some((resource.get("blob")?.as_str()?, resource.get("mimeType")?.as_str()?))
        }
        _ => None,
    }
}

fn project_block(item: &mut Value) {
    let Some(object) = item.as_object_mut() else {
        return;
    };
    let Some(kind) = object.get("type").and_then(Value::as_str) else {
        return;
    };
    let kind = kind.to_owned();
    match kind.as_str() {
        "image" | "audio" => {
            object.remove("data");
            let supported = kind == "image"
                && object
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .is_some_and(supported_media_type);
            object.insert(
                "delivery".to_owned(),
                Value::String(
                    if supported {
                        "image content"
                    } else {
                        "unsupported media; content was not sent to the model"
                    }
                    .to_owned(),
                ),
            );
        }
        "resource" => {
            let Some(resource) = object.get_mut("resource").and_then(Value::as_object_mut) else {
                return;
            };
            if resource.remove("blob").is_none() {
                return;
            }
            let supported = resource
                .get("mimeType")
                .and_then(Value::as_str)
                .is_some_and(supported_media_type);
            resource.insert(
                "delivery".to_owned(),
                Value::String(
                    if supported {
                        "image content"
                    } else {
                        "binary resource content was not sent to the model"
                    }
                    .to_owned(),
                ),
            );
        }
        _ => {}
    }
}

fn detected_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
