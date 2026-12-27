//! The managed Bedrock routes support one text turn and a fixed model ID.
//! Both APIs identify the model in the request path, not in the response.
//! `InvokeModel` bodies are model-specific, so only the reviewed Nova Micro
//! `messages-v1` schema is encoded here. Its finite response has the same
//! message, stop reason and usage members as Converse.

mod constants;

use axum::http::Uri;
use serde::{Deserialize, Serialize};

pub use super::constants::{BEDROCK_BASE_URL as BASE_URL, BEDROCK_MODEL as MODEL, BEDROCK_MODELS as MODELS};
use constants::NOVA_SCHEMA_VERSION;

pub fn base_url(region: &str) -> Option<&'static str> {
    match region {
        "us-east-1" => Some(BASE_URL),
        _ => None,
    }
}

pub fn converse_uri(base_url: &str, model: &str) -> Option<Uri> {
    runtime_uri(base_url, model, "converse")
}

pub fn invoke_model_uri(base_url: &str, model: &str) -> Option<Uri> {
    runtime_uri(base_url, model, "invoke")
}

pub fn is_supported_model(model: &str) -> bool {
    MODELS.contains(&model)
}

fn runtime_uri(base_url: &str, model: &str, operation: &str) -> Option<Uri> {
    if base_url != BASE_URL || !is_supported_model(model) {
        return None;
    }
    format!("{base_url}/model/{}/{operation}", model.replace(':', "%3A"))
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
struct NovaInvokeRequest<'a> {
    schema_version: &'static str,
    messages: [Message<&'a str>; 1],
    inference_config: InferenceConfig,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InferenceConfig {
    max_tokens: u32,
}

fn user_turn(text: &str) -> [Message<&str>; 1] {
    [Message {
        role: "user",
        content: [Text { text }],
    }]
}

pub(crate) fn request_body(text: &str, max_tokens: u32) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&ConverseRequest {
        messages: user_turn(text),
        inference_config: InferenceConfig { max_tokens },
    })
}

pub(crate) fn invoke_request_body(text: &str, max_tokens: u32) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&NovaInvokeRequest {
        schema_version: NOVA_SCHEMA_VERSION,
        messages: user_turn(text),
        inference_config: InferenceConfig { max_tokens },
    })
}

pub(crate) struct Reply {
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

pub(crate) fn decode_response(bytes: &[u8]) -> Option<Reply> {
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
    Some(Reply {
        text,
        input_tokens,
        output_tokens,
    })
}

#[cfg(test)]
mod tests;
