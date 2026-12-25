//! Exact wire boundary for the reviewed Google Gemini `generateContent` driver.
//!
//! The driver is intentionally limited to Google's public Generative Language
//! endpoint. Vertex `rawPredict`, alternate hosts and query-key authentication
//! remain outside this route until they receive their own reviewed rows. The
//! separate `GoogleGenerateContent` and `GoogleRawPredict` protocol enums do
//! not currently carry an approved Vertex project, location, model catalog,
//! request/response or credential contract, so they must not reuse this wire
//! boundary.

use axum::http::Uri;
use serde::{Deserialize, Serialize};

pub const BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

fn valid_model(model: &str) -> bool {
    model.starts_with("gemini-")
        && model.len() > "gemini-".len()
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

#[derive(Deserialize)]
struct CandidatePart {
    text: Option<String>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(rename = "promptTokenCount")]
    prompt_tokens: u32,
    #[serde(rename = "candidatesTokenCount")]
    candidate_tokens: u32,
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
    serde_json::from_slice::<ProbeResponse>(bytes)
        .ok()
        .and_then(|response| {
            let [candidate] = response.candidates.as_slice() else {
                return None;
            };
            let [part] = candidate.content.parts.as_slice() else {
                return None;
            };
            if candidate.content.role != "model" {
                return None;
            }
            let text = part.text.as_deref()?.trim();
            if candidate.finish_reason != "STOP"
                || response.usage.prompt_tokens == 0
                || response.usage.candidate_tokens == 0
                || u64::from(response.usage.candidate_tokens) > max_output_tokens
                || text.is_empty()
            {
                return None;
            }
            Some(Reply {
                text: text.to_owned(),
                input_tokens: response.usage.prompt_tokens,
                output_tokens: response.usage.candidate_tokens,
            })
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
    !contents.is_empty()
        && contents.iter().all(|content| {
            content
                .get("parts")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|parts| {
                    !parts.is_empty()
                        && parts
                            .iter()
                            .all(|part| part.get("text").and_then(serde_json::Value::as_str).is_some())
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_only_the_reviewed_generate_content_endpoints() {
        assert_eq!(
            generate_content_uri(BASE_URL, "gemini-2.5-flash").unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
                .parse::<Uri>()
                .unwrap()
        );
        assert_eq!(
            stream_generate_content_uri(BASE_URL, "gemini-2.5-flash").unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
                .parse::<Uri>()
                .unwrap()
        );
        for (base_url, model) in [
            ("https://generativelanguage.googleapis.com", "gemini-2.5-flash"),
            (BASE_URL, "gemini/other"),
            (BASE_URL, "other-model"),
        ] {
            assert!(generate_content_uri(base_url, model).is_none());
            assert!(stream_generate_content_uri(base_url, model).is_none());
        }
    }

    #[test]
    fn bounds_the_probe_and_rejects_unproven_responses() {
        let body: serde_json::Value = serde_json::from_slice(&probe_request(16).unwrap()).unwrap();
        assert_eq!(body["contents"][0]["role"], "user");
        assert_eq!(body["contents"][0]["parts"][0]["text"], "Reply with OK.");
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 16);

        let valid = serde_json::json!({
            "candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}
        });
        assert!(verify_probe(&serde_json::to_vec(&valid).unwrap(), 16));
        for invalid in [
            serde_json::json!({"candidates":[],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}}),
            serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}}),
            serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":17}}),
        ] {
            assert!(!verify_probe(&serde_json::to_vec(&invalid).unwrap(), 16));
        }
    }

    #[test]
    fn admits_only_content_parts_with_text() {
        assert!(validate_request(br#"{"contents":[{"parts":[{"text":"hello"}]}]}"#));
        assert!(!validate_request(br#"{}"#));
        assert!(!validate_request(br#"{"contents":[]}"#));
        assert!(!validate_request(br#"{"contents":[{"parts":[{"inlineData":"bad"}]}]}"#));
    }
}
