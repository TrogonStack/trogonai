//! Exact wire boundary for the reviewed Google Gemini `generateContent` driver.
//!
//! The driver is intentionally limited to Google's public Generative Language
//! endpoint. Vertex `rawPredict`, alternate hosts and query-key authentication
//! remain outside this route until they receive their own reviewed rows. The
//! separate `GoogleGenerateContent` and `GoogleRawPredict` protocol enums do
//! not currently carry an approved Vertex project, location, model catalog,
//! request/response or credential contract, so they must not reuse this wire
//! boundary.

mod constants;

use axum::http::Uri;
use serde::{Deserialize, Serialize};
use trogonai_harness_gateway::PRIMARY_MAX_OUTPUT_TOKENS;

pub use constants::BASE_URL;
use constants::MAX_RAW_EVENT_BYTES;

pub(crate) fn valid_model(model: &str) -> bool {
    model.starts_with("gemini-")
        && model.len() > "gemini-".len()
        && !model.ends_with("-latest")
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
}

fn model_uri(base_url: &str, model: &str, suffix: &str) -> Option<Uri> {
    if base_url != BASE_URL || !valid_model(model) {
        return None;
    }
    format!("{BASE_URL}/models/{model}:{suffix}").parse().ok()
}

/// Derive the finite validation endpoint from the enrolled base URL and model.
pub fn generate_content_uri(base_url: &str, model: &str) -> Option<Uri> {
    model_uri(base_url, model, "generateContent")
}

/// Derive the streaming inference endpoint from the same reviewed origin.
pub fn stream_generate_content_uri(base_url: &str, model: &str) -> Option<Uri> {
    let uri = model_uri(base_url, model, "streamGenerateContent")?;
    format!("{uri}?alt=sse").parse().ok()
}

#[derive(Serialize)]
struct ProbePart<'a> {
    text: &'a str,
}

#[derive(Serialize)]
struct ProbeContent<'a> {
    role: &'static str,
    parts: [ProbePart<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerationConfig {
    max_output_tokens: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProbeRequest<'a> {
    contents: [ProbeContent<'a>; 1],
    generation_config: GenerationConfig,
}

pub fn probe_request(max_output_tokens: u8) -> serde_json::Result<Vec<u8>> {
    request_body("Reply with OK.", u64::from(max_output_tokens))
}

pub fn request_body(text: &str, max_output_tokens: u64) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&ProbeRequest {
        contents: [ProbeContent {
            role: "user",
            parts: [ProbePart { text }],
        }],
        generation_config: GenerationConfig { max_output_tokens },
    })
}

#[derive(Deserialize)]
struct ProbeResponse {
    candidates: Vec<Candidate>,
    #[serde(rename = "usageMetadata")]
    usage: Usage,
}

#[derive(Deserialize)]
struct Candidate {
    content: CandidateContent,
    #[serde(rename = "finishReason")]
    finish_reason: String,
}

#[derive(Deserialize)]
struct CandidateContent {
    role: String,
    parts: Vec<CandidatePart>,
}

/// One text part. Any other member means the reply carries something this
/// driver cannot record, such as a function call.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CandidatePart {
    text: String,
    thought: Option<bool>,
    #[serde(rename = "thoughtSignature")]
    _thought_signature: Option<String>,
}

impl CandidatePart {
    fn answer(&self) -> Option<&str> {
        if self.thought == Some(true) {
            return None;
        }
        Some(&self.text)
    }
}

/// A reply that carries an error or a prompt block is not a completion.
fn reports_failure(response: &serde_json::Value) -> bool {
    !response["error"].is_null() || !response["promptFeedback"]["blockReason"].is_null()
}

#[derive(Deserialize)]
struct Usage {
    #[serde(rename = "promptTokenCount")]
    prompt_tokens: u32,
    #[serde(rename = "candidatesTokenCount")]
    candidate_tokens: u32,
    #[serde(rename = "thoughtsTokenCount")]
    thoughts_tokens: Option<u32>,
}

/// Verify the bounded finite response from the exact `generateContent` call.
pub fn verify_probe(bytes: &[u8], max_output_tokens: u8) -> bool {
    decode_response(bytes, u64::from(max_output_tokens)).is_some()
}

pub struct Reply {
    pub text: String,
    pub input_tokens: u32,
    pub output_tokens: u32,
}

pub fn decode_response(bytes: &[u8], max_output_tokens: u64) -> Option<Reply> {
    // Serde also accepts positional arrays for structs. Require the object
    // shape as well as the typed decode, which rejects duplicate fields.
    let document: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if reports_failure(&document) {
        return None;
    }
    if !document["candidates"][0]["content"]["parts"][0].is_object() || !document["usageMetadata"].is_object() {
        return None;
    }
    let response: ProbeResponse = serde_json::from_slice(bytes).ok()?;
    let [candidate] = response.candidates.as_slice() else {
        return None;
    };
    let [part] = candidate.content.parts.as_slice() else {
        return None;
    };
    if candidate.content.role != "model" {
        return None;
    }
    let output_tokens = response
        .usage
        .candidate_tokens
        .checked_add(response.usage.thoughts_tokens.unwrap_or(0))?;
    let text = part.answer()?;
    if candidate.finish_reason != "STOP"
        || response.usage.prompt_tokens == 0
        || output_tokens == 0
        || u64::from(output_tokens) > max_output_tokens
        || text.trim().is_empty()
    {
        return None;
    }
    Some(Reply {
        text: text.to_owned(),
        input_tokens: response.usage.prompt_tokens,
        output_tokens,
    })
}

/// Require a bounded Gemini request body. The model is carried in the pinned
/// endpoint path, so callers cannot select a different model in the body.
pub fn validate_request(bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    let Some(contents) = value.get("contents").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let [content] = contents.as_slice() else {
        return false;
    };
    let Some(parts) = content.get("parts").and_then(serde_json::Value::as_array) else {
        return false;
    };
    let [part] = parts.as_slice() else {
        return false;
    };
    let Some(text) = part.get("text").and_then(serde_json::Value::as_str) else {
        return false;
    };
    !text.trim().is_empty()
        && text.len() <= crate::provider_connection::constants::MAX_TURN_PROMPT_BYTES
        && request_body(text, PRIMARY_MAX_OUTPUT_TOKENS).is_ok_and(|canonical| canonical == bytes)
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StreamError {
    #[error("the Gemini stream has invalid SSE framing")]
    Framing,
    #[error("the Gemini stream has invalid event data")]
    Event,
    #[error("the Gemini stream ended before a successful candidate completed")]
    Incomplete,
}

/// Validate the bounded SSE envelope returned by Gemini's streaming endpoint.
/// Text is relayed unchanged, so this validator only retains framing and
/// completion state while rejecting malformed or unsuccessful candidates.
pub struct StreamValidator {
    pending: Vec<u8>,
    started: bool,
    text_seen: bool,
    terminal: bool,
}

impl StreamValidator {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            started: false,
            text_seen: false,
            terminal: false,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<(), StreamError> {
        let mut bytes = bytes;
        loop {
            while let Some((end, delimiter_len)) = event_end(&self.pending) {
                let event_len = end + delimiter_len;
                if event_len > MAX_RAW_EVENT_BYTES {
                    return Err(StreamError::Framing);
                }
                let raw = self.pending.drain(..event_len).collect::<Vec<_>>();
                self.parse_event(raw)?;
            }
            if bytes.is_empty() {
                return Ok(());
            }
            let remaining = MAX_RAW_EVENT_BYTES.saturating_sub(self.pending.len());
            if remaining == 0 {
                return Err(StreamError::Framing);
            }
            let take = bytes.len().min(remaining);
            self.pending.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
        }
    }

    pub fn finish(&self) -> Result<(), StreamError> {
        if !self.pending.is_empty() || !self.started || !self.text_seen || !self.terminal {
            return Err(StreamError::Incomplete);
        }
        Ok(())
    }

    fn parse_event(&mut self, raw: Vec<u8>) -> Result<(), StreamError> {
        if self.terminal {
            return Err(StreamError::Event);
        }
        let text = std::str::from_utf8(&raw).map_err(|_| StreamError::Framing)?;
        let mut data = None;
        let mut comment = false;
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            // SSE also ends a line at a bare CR, so a consumer would read more lines than this.
            if line.contains('\r') {
                return Err(StreamError::Framing);
            }
            if line.is_empty() {
                continue;
            }
            if line.starts_with(':') {
                comment = true;
                continue;
            }
            let Some(value) = line.strip_prefix("data:") else {
                return Err(StreamError::Framing);
            };
            if data.is_some() {
                return Err(StreamError::Framing);
            }
            data = Some(value.strip_prefix(' ').unwrap_or(value));
        }
        let Some(data) = data else {
            return comment.then_some(()).ok_or(StreamError::Framing);
        };
        let value: serde_json::Value = serde_json::from_str(data).map_err(|_| StreamError::Event)?;
        if reports_failure(&value) {
            return Err(StreamError::Event);
        }
        let candidates = value["candidates"].as_array().ok_or(StreamError::Event)?;
        let [candidate] = candidates.as_slice() else {
            return Err(StreamError::Event);
        };
        if !candidate.is_object() {
            return Err(StreamError::Event);
        }
        if let Some(content) = candidate.get("content") {
            if content["role"] != "model" {
                return Err(StreamError::Event);
            }
            let parts = content["parts"].as_array().ok_or(StreamError::Event)?;
            for part in parts {
                if !part.is_object() {
                    return Err(StreamError::Event);
                }
                let part = CandidatePart::deserialize(part).map_err(|_| StreamError::Event)?;
                let text = part.answer().ok_or(StreamError::Event)?;
                self.text_seen |= !text.is_empty();
            }
        }
        self.started = true;
        if let Some(reason) = candidate.get("finishReason").filter(|reason| !reason.is_null()) {
            let Some(reason) = reason.as_str() else {
                return Err(StreamError::Event);
            };
            if reason != "STOP" {
                return Err(StreamError::Event);
            }
            self.terminal = true;
        }
        Ok(())
    }
}

impl Default for StreamValidator {
    fn default() -> Self {
        Self::new()
    }
}

fn event_end(bytes: &[u8]) -> Option<(usize, usize)> {
    let lf = bytes.windows(2).position(|window| window == b"\n\n");
    let crlf = bytes.windows(4).position(|window| window == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(lf), Some(crlf)) if crlf <= lf => Some((crlf, 4)),
        (Some(lf), _) => Some((lf, 2)),
        (None, Some(crlf)) => Some((crlf, 4)),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests;
