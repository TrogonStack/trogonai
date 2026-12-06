//! Rendering what a server's non-tool features handed back, for the model.
//!
//! Everything a server says arrives as somebody else's words, so every one of
//! these renderings opens by saying so: the envelope names the trust, says the
//! text carries no authority, and names what was asked of whom. What follows
//! is the answer, and nothing in the answer can reach back out of it.

use std::fmt::Write as _;

use serde_json::Value;

use crate::features::common::{ResourceContent, ResourceData};
use crate::runtime::{FeatureAction, FeatureRequest};
use crate::server_runtime::catalog::{
    CompletionResult, PromptCatalogResult, PromptGetResult, ResourceCatalogResult, ResourceReadResult,
};
use crate::tool_image::{project_media_for_text, supported_media_type};

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// Renders a resource catalog as the model is shown it.
#[must_use]
pub fn render_resource_catalog(action: FeatureAction, server_name: &str, result: &ResourceCatalogResult) -> String {
    let mut out = envelope_start(action, server_name);
    out.push_str(",\"items\":[");
    for (index, item) in result.items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"server\":");
        push_json_string(&mut out, &item.server_name);
        out.push_str(",\"identity\":");
        push_json_string(&mut out, &item.uri);
        out.push_str(",\"name\":");
        push_json_string(&mut out, &item.name);
        push_optional(&mut out, "title", item.title.as_deref());
        push_optional(&mut out, "description", item.description.as_deref());
        push_optional(&mut out, "mimeType", item.mime_type.as_deref());
        out.push_str(",\"template\":");
        out.push_str(boolean(item.is_template));
        out.push('}');
    }
    out.push_str("]}");
    out
}

/// Renders what reading one resource handed over, as the model is shown it.
#[must_use]
pub fn render_resource_read(result: &ResourceReadResult) -> String {
    let mut out = envelope_start(FeatureAction::ResourceRead, &result.server_name);
    out.push_str(",\"identity\":");
    push_json_string(&mut out, &result.uri);
    out.push_str(",\"contents\":[");
    for (index, content) in result.contents.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_content(&mut out, content);
    }
    out.push_str("]}");
    out
}

/// Renders a prompt catalog as the model is shown it.
#[must_use]
pub fn render_prompt_catalog(server_name: &str, result: &PromptCatalogResult) -> String {
    let mut out = envelope_start(FeatureAction::PromptList, server_name);
    out.push_str(",\"items\":[");
    for (index, item) in result.items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"server\":");
        push_json_string(&mut out, &item.server_name);
        out.push_str(",\"identity\":");
        push_json_string(&mut out, &item.name);
        push_optional(&mut out, "title", item.title.as_deref());
        push_optional(&mut out, "description", item.description.as_deref());
        out.push_str(",\"arguments\":[");
        for (argument_index, argument) in item.arguments.iter().enumerate() {
            if argument_index > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            push_json_string(&mut out, &argument.name);
            out.push_str(",\"required\":");
            out.push_str(boolean(argument.required));
            push_optional(&mut out, "description", argument.description.as_deref());
            out.push('}');
        }
        out.push_str("]}");
    }
    out.push_str("]}");
    out
}

/// Renders what fetching one prompt handed over, as the model is shown it.
#[must_use]
pub fn render_prompt_get(result: &PromptGetResult) -> String {
    let mut out = envelope_start(FeatureAction::PromptGet, &result.server_name);
    out.push_str(",\"identity\":");
    push_json_string(&mut out, &result.name);
    push_optional(&mut out, "description", result.description.as_deref());
    out.push_str(",\"messages\":[");
    for (index, message) in result.messages.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"role\":");
        push_json_string(&mut out, message.role.label());
        out.push_str(",\"contentKind\":");
        push_json_string(&mut out, message.content_kind.label());
        out.push_str(",\"content\":");
        out.push_str(&projected_content_json(&message.content_json));
        out.push('}');
    }
    out.push_str("]}");
    out
}

/// Renders what a server offered to complete an argument with.
#[must_use]
pub fn render_completion(action: FeatureAction, request: &FeatureRequest<'_>, result: &CompletionResult) -> String {
    let mut out = envelope_start(action, &result.server_name);
    out.push_str(",\"identity\":");
    push_json_string(&mut out, request.identity);
    out.push_str(",\"argument\":");
    push_json_string(&mut out, request.argument_name);
    out.push_str(",\"values\":[");
    for (index, value) in result.values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_json_string(&mut out, value);
    }
    out.push(']');
    if let Some(total) = result.total {
        write!(&mut out, ",\"total\":{total}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(has_more) = result.has_more {
        out.push_str(",\"hasMore\":");
        out.push_str(boolean(has_more));
    }
    out.push('}');
    out
}

/// Opens the envelope every rendering of a server's words is wrapped in.
///
/// What comes back is unfinished on purpose: each rendering closes it once it
/// has written what it has to say.
#[must_use]
pub fn envelope_start(action: FeatureAction, server_name: &str) -> String {
    let mut out = String::from("{\"trust\":\"untrusted_external\",\"authority\":\"none\",\"action\":");
    push_json_string(&mut out, action.label());
    out.push_str(",\"server\":");
    push_json_string(&mut out, server_name);
    out
}

fn push_content(out: &mut String, content: &ResourceContent) {
    out.push_str("{\"uri\":");
    push_json_string(out, &content.uri);
    push_optional(out, "mimeType", content.mime_type.as_deref());
    push_raw_optional(out, "annotations", content.annotations_json.as_deref());
    push_raw_optional(out, "_meta", content.metadata_json.as_deref());
    match &content.data {
        ResourceData::Text(value) => {
            out.push_str(",\"type\":\"text\",\"text\":");
            push_json_string(out, value);
        }
        ResourceData::Blob(value) => {
            let _ = value;
            out.push_str(",\"type\":\"blob\",\"delivery\":");
            push_json_string(
                out,
                if content.mime_type.as_deref().is_some_and(supported_media_type) {
                    "image content"
                } else {
                    "binary resource content was not sent to the model"
                },
            );
        }
    }
    out.push('}');
}

fn projected_content_json(content_json: &str) -> String {
    let Ok(mut content) = serde_json::from_str(content_json) else {
        return content_json.to_owned();
    };
    project_media_for_text(&mut content);
    serde_json::to_string(&content).expect("serializing parsed JSON cannot fail")
}

fn push_optional(out: &mut String, key: &str, value: Option<&str>) {
    let Some(value) = value else {
        return;
    };
    out.push(',');
    push_json_string(out, key);
    out.push(':');
    push_json_string(out, value);
}

fn push_raw_optional(out: &mut String, key: &str, value: Option<&str>) {
    let Some(value) = value else {
        return;
    };
    out.push(',');
    push_json_string(out, key);
    out.push(':');
    out.push_str(value);
}

fn push_json_string(out: &mut String, value: &str) {
    let encoded = Value::String(value.to_owned());
    write!(out, "{encoded}").expect(WRITE_CANNOT_FAIL);
}

const fn boolean(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

#[cfg(test)]
mod tests;
