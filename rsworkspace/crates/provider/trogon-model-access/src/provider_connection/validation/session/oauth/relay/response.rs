use serde_json::Value;
use trogon_connector_relay::RelayFetchResponse;
use trogonai_harness_gateway::{PRIMARY_MAX_OUTPUT_TOKENS, PRIMARY_MAX_TEXT_BYTES};
use trogonai_harness_types::{FinishReason, ProviderCompletion, ProviderUsage, json::is_strict_document};

use super::constants::MAX_RESPONSE_BYTES;
use super::{PersonalProtocol, RelayError};
use crate::provider_connection::messages;

fn trusted_response(reply: &RelayFetchResponse) -> bool {
    let mut upstream = false;
    let mut json = false;
    let mut encoding = false;
    for (name, value) in reply.headers() {
        if name.eq_ignore_ascii_case("trogon-connection-response") {
            if upstream || value != b"upstream" {
                return false;
            }
            upstream = true;
        } else if name.eq_ignore_ascii_case("content-type") {
            let mut parts = value.split(|b| *b == b';');
            if json
                || !parts
                    .next()
                    .is_some_and(|part| part.trim_ascii().eq_ignore_ascii_case(b"application/json"))
                || parts
                    .next()
                    .is_some_and(|part| !part.trim_ascii().eq_ignore_ascii_case(b"charset=utf-8"))
                || parts.next().is_some()
            {
                return false;
            }
            json = true;
        } else if name.eq_ignore_ascii_case("content-encoding") {
            if encoding || !value.eq_ignore_ascii_case(b"identity") {
                return false;
            }
            encoding = true;
        } else if name.eq_ignore_ascii_case("trogon-connection-failure") {
            return false;
        }
    }
    upstream && json
}

pub(super) fn native_json(reply: RelayFetchResponse) -> Result<Vec<u8>, RelayError> {
    if reply.status() != 200 || reply.body().len() > MAX_RESPONSE_BYTES || !trusted_response(&reply) {
        return Err(RelayError::Response);
    }
    let body = std::str::from_utf8(reply.body()).map_err(|_| RelayError::Response)?;
    if !is_strict_document(body) {
        return Err(RelayError::Response);
    }
    Ok(reply.into_body())
}

fn upstream_json(reply: RelayFetchResponse) -> Result<Value, RelayError> {
    serde_json::from_slice(&native_json(reply)?).map_err(|_| RelayError::Response)
}

pub(super) fn input_tokens(reply: RelayFetchResponse) -> Result<u64, RelayError> {
    upstream_json(reply)?
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("input_tokens"))
        .and_then(Value::as_u64)
        .ok_or(RelayError::Response)
}

pub(super) fn assistant_text(
    reply: RelayFetchResponse,
    expected_model: &str,
    protocol: PersonalProtocol,
) -> Result<ProviderCompletion, RelayError> {
    let response = upstream_json(reply)?;
    match protocol {
        PersonalProtocol::Messages => messages::decode_response(&response, expected_model).ok_or(RelayError::Response),
        PersonalProtocol::Responses => responses_completion(&response, expected_model),
    }
}

fn responses_completion(response: &Value, expected_model: &str) -> Result<ProviderCompletion, RelayError> {
    let item = only_item(&response["output"])?;
    let part = only_item(&item["content"])?;
    let text = part["text"].as_str().ok_or(RelayError::Response)?;
    let usage = &response["usage"];
    let input_tokens = usage["input_tokens"].as_u64().ok_or(RelayError::Response)?;
    let output_tokens = usage["output_tokens"].as_u64().ok_or(RelayError::Response)?;
    if response["object"] != "response"
        || response["model"] != expected_model
        || response["status"] != "completed"
        || !response["error"].is_null()
        || !response["incomplete_details"].is_null()
        || item["type"] != "message"
        || item["status"] != "completed"
        || item["role"] != "assistant"
        || part["type"] != "output_text"
        || output_tokens > PRIMARY_MAX_OUTPUT_TOKENS
        || text.trim().is_empty()
        || text.len() > PRIMARY_MAX_TEXT_BYTES
    {
        return Err(RelayError::Response);
    }
    Ok(ProviderCompletion {
        content: Some(text.to_owned()),
        finish_reason: Some(FinishReason::Stop),
        usage: ProviderUsage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            ..Default::default()
        },
        ..Default::default()
    })
}

fn only_item(value: &Value) -> Result<&Value, RelayError> {
    match value.as_array().map(Vec::as_slice) {
        Some([item]) => Ok(item),
        _ => Err(RelayError::Response),
    }
}
