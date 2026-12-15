//! The managed Bedrock route supports one text turn and a fixed model ID.
//! Converse identifies the model in the request path, not in its response.

use axum::http::Uri;
use serde::Deserialize;

pub const MODEL: &str = "amazon.nova-micro-v1:0";
pub const BASE_URL: &str = "https://bedrock-runtime.us-east-1.amazonaws.com";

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

pub(crate) fn request_body(text: &str, max_tokens: u32) -> Vec<u8> {
    serde_json::json!({
        "messages": [{"role":"user","content":[{"text":text}]}],
        "inferenceConfig": {"maxTokens": max_tokens}
    })
    .to_string()
    .into_bytes()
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
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: [Text; 1],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    text: String,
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
mod tests {
    use super::*;

    #[test]
    fn only_exact_regional_model_paths_are_admitted() {
        let url = BASE_URL;
        assert_eq!(
            converse_uri(url, MODEL).unwrap().to_string(),
            format!("{url}/model/amazon.nova-micro-v1%3A0/converse")
        );
        assert!(base_url("us-west-2").is_none());
        assert!(converse_uri(&format!("{BASE_URL}/"), MODEL).is_none());
        assert!(converse_uri(BASE_URL, "amazon.nova-micro-v1:1").is_none());
        assert!(base_url("eu-west-1").is_none());
    }

    #[test]
    fn only_complete_text_replies_with_consistent_usage_are_admitted() {
        let response = serde_json::json!({
            "stopReason":"end_turn",
            "output":{"message":{"role":"assistant","content":[{"text":"OK"}]}},
            "usage":{"inputTokens":4,"outputTokens":1,"totalTokens":5},
            "metrics":{"latencyMs":35}
        });
        let decode = |r: &serde_json::Value| decode_response(r.to_string().as_bytes());
        assert_eq!(decode(&response).unwrap().text, "OK");
        for (pointer, value) in [
            ("/stopReason", serde_json::json!("max_tokens")),
            ("/output/message/role", serde_json::json!("user")),
            (
                "/output/message/content",
                serde_json::json!([{"text":"x","toolUse":{}}]),
            ),
            (
                "/output/message/content",
                serde_json::json!([{"text":"x"},{"text":"y"}]),
            ),
            ("/usage/totalTokens", serde_json::json!(1)),
            ("/usage", serde_json::json!([4, 1, 5])),
            ("/output/message/content", serde_json::json!([["OK"]])),
        ] {
            let mut bad = response.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(decode(&bad).is_none());
        }
    }
}
