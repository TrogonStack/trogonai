//! Reducing what a server published to a fixed number of bytes, so a refresh
//! that changed nothing can be recognized as such.
//!
//! A digest here is never a shortcut for equality of the wire text. It is taken
//! over the parsed fields, in a fixed order, with every field's length written
//! before the field itself. The lengths matter: without them a tool named `ab`
//! described as `c` and one named `a` described as `bc` would hash the same,
//! and a server able to choose both names could make one catalog look like
//! another.

use sha2::{Digest as _, Sha256};
use trogonai_harness_types::ContentHash;

use crate::contract::HttpHeader;
use crate::feature_cache::{self, Digest};
use crate::features::common::{ResourceContent, ResourceData};
use crate::features::prompts;
use crate::features::resources;

use super::catalog::{McpTool, PromptSummary, ResourceSummary};

/// Feeds one field in, length first.
///
/// The length is written as eight big-endian bytes rather than as digits, so
/// that no field's contents can be mistaken for the frame around the next one.
fn hash_field(hasher: &mut Sha256, value: &str) {
    let length = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(length.to_be_bytes());
    hasher.update(value.as_bytes());
}

/// Feeds one field in that may be absent.
///
/// Presence is written before the value, so an absent field and a present empty
/// one are not the same thing to the digest.
fn hash_optional_field(hasher: &mut Sha256, value: Option<&str>) {
    hasher.update([u8::from(value.is_some())]);
    if let Some(bytes) = value {
        hash_field(hasher, bytes);
    }
}

/// Feeds one number in that may be absent.
fn hash_optional_u64_field(hasher: &mut Sha256, value: Option<u64>) {
    hasher.update([u8::from(value.is_some())]);
    if let Some(number) = value {
        hasher.update(number.to_be_bytes());
    }
}

fn finish(hasher: Sha256) -> Digest {
    hasher.finalize().into()
}

/// Reduces a tool catalog to the bytes that say whether it changed.
#[must_use]
pub fn digest_mcp_tools(tools: &[McpTool]) -> Digest {
    let mut hasher = Sha256::new();
    for tool in tools {
        hash_field(&mut hasher, &tool.original_name);
        hash_field(&mut hasher, &tool.prefixed_name);
        hash_optional_field(&mut hasher, tool.title.as_deref());
        hash_field(&mut hasher, &tool.description);
        hash_field(&mut hasher, &tool.input_schema_json);
        hash_optional_field(&mut hasher, tool.output_schema_json.as_deref());
        hash_optional_field(&mut hasher, tool.icons_json.as_deref());
        hash_optional_field(&mut hasher, tool.annotations_json.as_deref());
        hash_optional_field(&mut hasher, tool.metadata_json.as_deref());
        for tag in &tool.tags {
            hash_field(&mut hasher, tag);
        }
    }
    finish(hasher)
}

/// The digest that says whether one advertised tool definition still matches.
///
/// The tool's own fields and the server's instructions are hashed separately,
/// so a reworded instruction is a new advertisement even when the tool schema
/// did not move.
#[must_use]
pub fn digest_tool_binding_definition(tool: &McpTool, instructions: Option<&str>) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(digest_mcp_tools(std::slice::from_ref(tool)));
    hash_optional_field(&mut hasher, instructions);
    ContentHash::from_bytes(hasher.finalize().into())
}

/// Reduces a resource listing to the bytes that say whether it changed.
#[must_use]
pub fn digest_resources(items: &[resources::Descriptor]) -> Digest {
    let mut hasher = Sha256::new();
    for item in items {
        hash_field(&mut hasher, &item.uri);
        hash_field(&mut hasher, &item.name);
        hash_optional_field(&mut hasher, item.title.as_deref());
        hash_optional_field(&mut hasher, item.description.as_deref());
        hash_optional_field(&mut hasher, item.mime_type.as_deref());
        hash_optional_u64_field(&mut hasher, item.size);
        hash_optional_field(&mut hasher, item.icons_json.as_deref());
        hash_optional_field(&mut hasher, item.annotations_json.as_deref());
        hash_optional_field(&mut hasher, item.metadata_json.as_deref());
    }
    finish(hasher)
}

/// Reduces a resource template listing to the bytes that say whether it
/// changed.
#[must_use]
pub fn digest_resource_templates(items: &[resources::Template]) -> Digest {
    let mut hasher = Sha256::new();
    for item in items {
        hash_field(&mut hasher, &item.uri_template);
        hash_field(&mut hasher, &item.name);
        hash_optional_field(&mut hasher, item.title.as_deref());
        hash_optional_field(&mut hasher, item.description.as_deref());
        hash_optional_field(&mut hasher, item.mime_type.as_deref());
        hash_optional_field(&mut hasher, item.icons_json.as_deref());
        hash_optional_field(&mut hasher, item.annotations_json.as_deref());
        hash_optional_field(&mut hasher, item.metadata_json.as_deref());
    }
    finish(hasher)
}

/// Reduces a prompt listing to the bytes that say whether it changed.
#[must_use]
pub fn digest_prompts(items: &[prompts::Prompt]) -> Digest {
    let mut hasher = Sha256::new();
    for item in items {
        hash_field(&mut hasher, &item.name);
        hash_optional_field(&mut hasher, item.title.as_deref());
        hash_optional_field(&mut hasher, item.description.as_deref());
        hash_optional_field(&mut hasher, item.icons_json.as_deref());
        for argument in &item.arguments {
            hash_field(&mut hasher, &argument.name);
            hash_optional_field(&mut hasher, argument.description.as_deref());
            hasher.update([u8::from(argument.required)]);
        }
        hash_optional_field(&mut hasher, item.metadata_json.as_deref());
    }
    finish(hasher)
}

/// Reduces the contents of one resource read to the bytes that say whether it
/// changed.
///
/// Which of the two ways the bytes were carried is hashed before the bytes themselves.
#[must_use]
pub fn digest_resource_contents(items: &[ResourceContent]) -> Digest {
    let mut hasher = Sha256::new();
    for item in items {
        hash_field(&mut hasher, &item.uri);
        hash_optional_field(&mut hasher, item.mime_type.as_deref());
        hash_optional_field(&mut hasher, item.annotations_json.as_deref());
        hash_optional_field(&mut hasher, item.metadata_json.as_deref());
        match &item.data {
            ResourceData::Text(value) => {
                hasher.update([0u8]);
                hash_field(&mut hasher, value);
            }
            ResourceData::Blob(value) => {
                hasher.update([1u8]);
                hash_field(&mut hasher, value);
            }
        }
    }
    finish(hasher)
}

/// The authenticated identity the resolved headers add up to.
///
/// A cached answer belongs to whoever the headers said the runtime was. Two callers with
/// different credentials therefore land in different partitions of the cache,
/// and neither is ever handed the other's answer.
#[must_use]
pub fn auth_identity_for_headers(resolved: &[HttpHeader]) -> Digest {
    let headers: Vec<feature_cache::Header<'_>> = resolved
        .iter()
        .map(|header| feature_cache::Header {
            name: &header.name,
            value: &header.value,
        })
        .collect();
    feature_cache::auth_identity(&headers)
}

impl ResourceSummary {
    /// Describes one resource a server published, as a caller sees it.
    #[must_use]
    pub fn from_descriptor(server_name: &str, resource: &resources::Descriptor) -> Self {
        Self {
            server_name: server_name.to_owned(),
            uri: resource.uri.clone(),
            name: resource.name.clone(),
            title: resource.title.clone(),
            description: resource.description.clone(),
            mime_type: resource.mime_type.clone(),
            is_template: false,
        }
    }

    /// Describes one resource template a server published, as a caller sees it.
    ///
    /// The template's URI takes the place of a resource's URI, and the summary
    /// says so: a caller handed a template that it took for a resource would
    /// ask to read a URI that names nothing.
    #[must_use]
    pub fn from_template(server_name: &str, template: &resources::Template) -> Self {
        Self {
            server_name: server_name.to_owned(),
            uri: template.uri_template.clone(),
            name: template.name.clone(),
            title: template.title.clone(),
            description: template.description.clone(),
            mime_type: template.mime_type.clone(),
            is_template: true,
        }
    }
}

impl PromptSummary {
    /// Describes one prompt a server published, as a caller sees it.
    #[must_use]
    pub fn from_prompt(server_name: &str, prompt: &prompts::Prompt) -> Self {
        Self {
            server_name: server_name.to_owned(),
            name: prompt.name.clone(),
            title: prompt.title.clone(),
            description: prompt.description.clone(),
            arguments: prompt.arguments.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
