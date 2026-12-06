#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

use serde::{Deserialize, Serialize};

pub mod constants;

pub use constants::*;

/// Builds a JSON object from key/value pairs without the `json!` macro.
pub fn json_object(entries: impl IntoIterator<Item = (&'static str, serde_json::Value)>) -> serde_json::Value {
    serde_json::Value::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

/// Inserts an optional account-ID namespace into an LLM subject.
/// `"llm.request.prompt.anthropic"` → `"llm.ws1.request.prompt.anthropic"`
pub fn llm_subject_for_account(subject: &str, account_id: Option<&str>) -> String {
    match account_id.filter(|id| !id.is_empty()) {
        Some(id) => {
            if let Some(rest) = subject.strip_prefix("llm.") {
                format!("llm.{id}.{rest}")
            } else {
                subject.to_string()
            }
        }
        None => subject.to_string(),
    }
}

// ── Message types ─────────────────────────────────────────────────────────────

/// A single conversation turn sent to the LLM worker.
/// `content` follows the Anthropic wire format: a plain JSON string for
/// text-only messages, or a JSON array of content blocks for multimodal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmMessage {
    pub role: String,
    /// Either `Value::String("…")` or `Value::Array([{type,source/text}, …])`.
    pub content: serde_json::Value,
}

// ── Request / response ────────────────────────────────────────────────────────

/// Published by an agent to `llm.request.prompt.anthropic`.
/// The worker streams `LlmStreamChunk` messages to `stream_inbox`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmPromptRequest {
    pub messages: Vec<LlmMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// Model override. Worker uses its configured default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub max_tokens: u32,
    /// NATS subject where the worker publishes `LlmStreamChunk` messages.
    /// The agent subscribes to this inbox before publishing the request.
    pub stream_inbox: String,
}

/// Streaming chunk published by the worker to `LlmPromptRequest::stream_inbox`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmStreamChunk {
    /// Incremental text delta (empty string on the final `done` message).
    #[serde(default)]
    pub text: String,
    /// `true` on the last message of the stream.
    pub done: bool,
    /// Full accumulated text — only present when `done = true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_text: Option<String>,
    /// Set when the worker encounters an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
