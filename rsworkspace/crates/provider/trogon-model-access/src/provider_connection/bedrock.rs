//! The managed Bedrock route supports one text turn and a fixed model ID.
//! Converse identifies the model in the request path, not in its response.

use axum::http::Uri;
use serde::{Deserialize, Serialize};

pub use super::constants::{BEDROCK_BASE_URL as BASE_URL, BEDROCK_MODEL as MODEL};

pub fn base_url(region: &str) -> Option<&'static str> {
    match region {
        "us-east-1" => Some(BASE_URL),
        _ => None,
    }
}

pub fn converse_uri(base_url: &str, model: &str) -> Option<Uri> {
    if base_url != BASE_URL || model != MODEL {
        return None;
    }
    format!("{base_url}/model/{}/converse", model.replace(':', "%3A"))
        .parse()
        .ok()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConverseRequest<'a> {
    messages: [Message<&'a str>; 1],
    inference_config: InferenceConfig,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InferenceConfig {
    max_tokens: u32,
}

pub(crate) fn request_body(text: &str, max_tokens: u32) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&ConverseRequest {
        messages: [Message {
            role: "user",
            content: [Text { text }],
        }],
        inference_config: InferenceConfig { max_tokens },
    })
}

pub(crate) struct ConverseReply {
    pub(crate) text: String,
    pub(crate) input_tokens: u32,
    pub(crate) output_tokens: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    stop_reason: String,
    output: Output,
    usage: Usage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    message: Message<String>,
}

#[derive(Deserialize, Serialize)]
struct Message<T> {
    role: T,
    content: [Text<T>; 1],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Text<T> {
    text: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    input_tokens: u32,
    output_tokens: u32,
    total_tokens: u32,
}

pub(crate) fn decode_response(bytes: &[u8]) -> Option<ConverseReply> {
    // Serde also accepts positional arrays for structs. Require the object
    // shape as well as the typed decode, which rejects duplicate fields.
    let document: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if !document["output"]["message"]["content"][0].is_object() || !document["usage"].is_object() {
        return None;
    }
    let response: Response = serde_json::from_slice(bytes).ok()?;
    let Message {
        role,
        content: [Text { text }],
    } = response.output.message;
    let Usage {
        input_tokens,
        output_tokens,
        total_tokens,
    } = response.usage;
    if response.stop_reason != "end_turn"
        || role != "assistant"
        || text.trim().is_empty()
        || input_tokens == 0
        || output_tokens == 0
        || input_tokens.checked_add(output_tokens)? != total_tokens
    {
        return None;
    }
    Some(ConverseReply {
        text,
        input_tokens,
        output_tokens,
    })
}

#[cfg(test)]
mod tests;
