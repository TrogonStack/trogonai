//! Messages generation and token counting use the exact model selected in the Session plan.

pub(crate) mod stream;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_gateway::{PRIMARY_MAX_OUTPUT_TOKENS, PRIMARY_MAX_TEXT_BYTES};
use trogonai_harness_types::{FinishReason, ProviderCompletion, ProviderUsage};

use super::model_date;

fn version(part: &str) -> Option<u8> {
    if part.starts_with('0') || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn snapshot(date: &str) -> bool {
    date.len() == 8
        && date.bytes().all(|b| b.is_ascii_digit())
        && model_date::valid(&date[..4], &date[4..6], &date[6..])
}

// Before Claude 4.6 the short version is a moving alias. Starting with
// 4.6 the version itself pins the release, including major-only releases.
pub(crate) fn valid_model(model: &str) -> bool {
    let mut parts = model.split('-');
    if parts.next() != Some("claude") || !matches!(parts.next(), Some("sonnet" | "opus" | "haiku" | "fable")) {
        return false;
    }
    let Some(major) = parts.next().and_then(version) else {
        return false;
    };
    match (major, parts.next(), parts.next(), parts.next()) {
        (4, Some(date), None, None) if snapshot(date) => true,
        (4, Some(minor), Some(date), None) => version(minor).is_some_and(|n| n < 6) && snapshot(date),
        (4, Some(minor), None, None) => version(minor).is_some_and(|n| n >= 6),
        (5.., None, None, None) => true,
        (5.., Some(minor), None, None) => version(minor).is_some(),
        _ => false,
    }
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    messages: [Message<'a>; 1],
    stream: bool,
    max_tokens: u64,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct CountRequest<'a> {
    model: &'a str,
    messages: [Message<'a>; 1],
}

pub(crate) fn encode_count(model: &str, text: &str) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&CountRequest {
        model,
        messages: [Message {
            role: "user",
            content: text,
        }],
    })
}

pub(crate) fn request_body(model: &str, text: &str) -> serde_json::Result<Vec<u8>> {
    encode(model, text, false)
}

pub(crate) fn encode(model: &str, text: &str, stream: bool) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&Request {
        model,
        messages: [Message {
            role: "user",
            content: text,
        }],
        stream,
        max_tokens: PRIMARY_MAX_OUTPUT_TOKENS,
    })
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

fn usage(value: &Value) -> Option<ProviderUsage> {
    if !value.is_object() {
        return None;
    }
    let counts = Usage::deserialize(value).ok()?;
    let input = counts
        .input_tokens
        .checked_add(counts.cache_creation_input_tokens.unwrap_or(0))?
        .checked_add(counts.cache_read_input_tokens.unwrap_or(0))?;
    if input == 0 || !(1..=PRIMARY_MAX_OUTPUT_TOKENS).contains(&counts.output_tokens) {
        return None;
    }
    Some(ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(counts.output_tokens),
        cache_read_tokens: counts.cache_read_input_tokens,
        cache_write_tokens: counts.cache_creation_input_tokens,
        ..Default::default()
    })
}

pub(crate) fn decode_response(response: &Value, model: &str) -> Option<ProviderCompletion> {
    let [block] = response["content"].as_array()?.as_slice() else {
        return None;
    };
    let text = block["text"].as_str()?;
    if response["type"] != "message"
        || response["role"] != "assistant"
        || response["model"] != model
        || response["stop_reason"] != "end_turn"
        || !response["stop_sequence"].is_null()
        || !response["error"].is_null()
        || block["type"] != "text"
        || text.trim().is_empty()
        || text.len() > PRIMARY_MAX_TEXT_BYTES
    {
        return None;
    }
    Some(ProviderCompletion {
        content: Some(text.to_owned()),
        finish_reason: Some(FinishReason::Stop),
        usage: usage(&response["usage"])?,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests;
