//! Exact wire boundary for the managed Anthropic Messages driver.
//!
//! Credential release remains separate. The model-access release layer injects
//! the admitted `x-api-key`; this module owns only the reviewed endpoint,
//! provider-required version header and request-shape checks.

use axum::http::header::{ACCEPT, CONTENT_TYPE, HeaderName, HeaderValue};
use axum::http::{HeaderMap, Uri};
use serde::{Deserialize, Serialize};

pub const BASE_URL: &str = "https://api.anthropic.com";
pub const VERSION: &str = "2023-06-01";

/// Derive the only reviewed Messages endpoint from the enrolled base URL, for
/// a model the Messages validator treats as a pinned release.
pub fn messages_uri(base_url: &str, model: &str) -> Option<Uri> {
    if base_url != BASE_URL || !super::messages::valid_model(model) {
        return None;
    }
    format!("{BASE_URL}/v1/messages").parse().ok()
}

/// Headers owned by the Messages protocol. The credential release layer adds
/// `x-api-key` after this map is constructed and rejects caller conflicts.
pub fn request_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.insert(
        HeaderName::from_static("anthropic-version"),
        HeaderValue::from_static(VERSION),
    );
    headers
}

/// Headers for the bounded finite validation probe. The managed request path
/// uses `request_headers` for streaming inference.
pub fn probe_headers() -> HeaderMap {
    let mut headers = request_headers();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers
}

#[derive(Serialize)]
struct ProbeMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct ProbeRequest<'a> {
    model: &'a str,
    max_tokens: u8,
    messages: [ProbeMessage<'a>; 1],
    stream: bool,
}

pub fn probe_request(model: &str, max_tokens: u8) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&ProbeRequest {
        model,
        max_tokens,
        messages: [ProbeMessage {
            role: "user",
            content: "Reply with OK.",
        }],
        stream: false,
    })
}

#[derive(Deserialize)]
struct ProbeResponse {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    role: String,
    model: String,
    stop_reason: Option<String>,
    stop_sequence: Option<String>,
    content: Vec<ProbeContent>,
    usage: ProbeUsage,
}

#[derive(Deserialize)]
struct ProbeContent {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

#[derive(Deserialize)]
struct ProbeUsage {
    input_tokens: u32,
    output_tokens: u32,
}

pub fn verify_probe(bytes: &[u8], expected_model: &str, max_output_tokens: u8) -> bool {
    serde_json::from_slice::<ProbeResponse>(bytes).is_ok_and(|response| {
        !response.id.is_empty()
            && response.kind == "message"
            && response.role == "assistant"
            && response.model == expected_model
            && response.stop_reason.as_deref() == Some("end_turn")
            && response.stop_sequence.is_none()
            && response.usage.input_tokens > 0
            && response.usage.output_tokens > 0
            && response.usage.output_tokens <= u32::from(max_output_tokens)
            && response.content.len() == 1
            && response.content[0].kind == "text"
            && response.content[0]
                .text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
    })
}

#[derive(Deserialize)]
struct MessagesRequest {
    model: String,
    stream: bool,
    messages: Vec<serde_json::Value>,
    max_tokens: u64,
}

/// Require the fields that make an operator request a streaming Messages call.
/// Other provider-supported fields remain available to the upstream API.
pub fn validate_request(bytes: &[u8], model: &str) -> bool {
    serde_json::from_slice::<MessagesRequest>(bytes).is_ok_and(|request| {
        request.model == model && request.stream && !request.messages.is_empty() && request.max_tokens > 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_only_the_reviewed_messages_endpoint() {
        assert_eq!(
            messages_uri(BASE_URL, "claude-sonnet-4-6").unwrap(),
            "https://api.anthropic.com/v1/messages".parse::<Uri>().unwrap()
        );
        for base_url in [
            "https://api.anthropic.com/",
            "https://api.anthropic.com/v1",
            "https://other.example",
        ] {
            assert!(messages_uri(base_url, "claude-sonnet-4-6").is_none());
        }
        for model in [
            "claude-3-7-sonnet-20250219",
            "claude-sonnet-4-5",
            "claude-internal-20250101",
        ] {
            assert!(messages_uri(BASE_URL, model).is_none(), "{model}");
        }
    }

    #[test]
    fn emits_required_protocol_headers_without_secret_material() {
        let headers = request_headers();
        assert_eq!(headers[CONTENT_TYPE], "application/json");
        assert_eq!(headers[ACCEPT], "text/event-stream");
        assert_eq!(headers["anthropic-version"], VERSION);
        assert!(headers.get("x-api-key").is_none());
        assert!(headers.get("authorization").is_none());
    }

    #[test]
    fn requires_a_matching_streaming_messages_request() {
        let valid = serde_json::json!({
            "model": "claude-sonnet-4-5-20250929",
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": 256,
            "stream": true
        });
        assert!(validate_request(
            &serde_json::to_vec(&valid).unwrap(),
            "claude-sonnet-4-5-20250929"
        ));
        for invalid in [
            serde_json::json!({"model":"other","messages":[{"role":"user","content":"hello"}],"max_tokens":256,"stream":true}),
            serde_json::json!({"model":"claude-sonnet-4-5-20250929","messages":[],"max_tokens":256,"stream":true}),
            serde_json::json!({"model":"claude-sonnet-4-5-20250929","messages":[{"role":"user","content":"hello"}],"max_tokens":0,"stream":true}),
            serde_json::json!({"model":"claude-sonnet-4-5-20250929","messages":[{"role":"user","content":"hello"}],"max_tokens":256,"stream":false}),
        ] {
            assert!(!validate_request(
                &serde_json::to_vec(&invalid).unwrap(),
                "claude-sonnet-4-5-20250929"
            ));
        }
    }

    #[test]
    fn bounds_the_validation_probe_and_requires_a_complete_message() {
        let body =
            serde_json::from_slice::<serde_json::Value>(&probe_request("claude-sonnet-4-5-20250929", 16).unwrap())
                .unwrap();
        assert_eq!(body["model"], "claude-sonnet-4-5-20250929");
        assert_eq!(body["max_tokens"], 16);
        assert_eq!(body["stream"], false);
        assert_eq!(body["messages"][0]["content"], "Reply with OK.");

        let valid = serde_json::json!({
            "id": "msg_fixture",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-5-20250929",
            "content": [{"type": "text", "text": "OK"}],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}
        });
        assert!(verify_probe(
            &serde_json::to_vec(&valid).unwrap(),
            "claude-sonnet-4-5-20250929",
            16
        ));

        for invalid in [
            serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"other","content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}),
            serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929","content":[],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}),
            serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929","content":[{"type":"text","text":"OK"}],"stop_reason":"max_tokens","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}),
            serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929","content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":17}}),
        ] {
            assert!(!verify_probe(
                &serde_json::to_vec(&invalid).unwrap(),
                "claude-sonnet-4-5-20250929",
                16
            ));
        }
    }
}
