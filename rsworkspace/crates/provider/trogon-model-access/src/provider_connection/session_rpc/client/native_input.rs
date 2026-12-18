use super::constants::{COUNT, MESSAGES, RESPONSES};
use super::input::one;
use super::{NativeRequest, PersonalProtocol};
use axum::body::Bytes;
use axum::http::{Method, StatusCode, request::Parts};
use serde::{Deserialize, Deserializer, de::IgnoredAny};
use trogonai_harness_types::json::is_strict_document;

#[derive(Deserialize)]
struct ResponsesEnvelope {
    model: String,
    stream: bool,
}

fn strict_object(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    // Serde also accepts positional arrays for structs.
    (text.trim_ascii_start().starts_with('{') && is_strict_document(text)).then_some(text)
}

/// Read the model for routing without rebuilding the caller's Responses body.
pub fn native_responses_model(bytes: &[u8]) -> Option<String> {
    if bytes.len() > trogon_connector_relay::TransportLimits::platform().max_request_content {
        return None;
    }
    let ResponsesEnvelope { model, stream } = serde_json::from_str(strict_object(bytes)?).ok()?;
    (stream && PersonalProtocol::Responses.valid_native_model(&model)).then_some(model)
}

#[derive(Deserialize)]
struct Envelope {
    model: String,
    messages: Vec<IgnoredAny>,
    #[serde(default, deserialize_with = "present_bool")]
    stream: Option<bool>,
}

// An explicit null cannot select the finite response path.
fn present_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

fn valid_beta(value: &str) -> bool {
    value.len() <= 4096
        && value.split(',').all(|item| {
            let item = item.trim_matches(' ');
            !item.is_empty()
                && item
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

pub(super) fn parse(parts: &Parts, authority: &str, bytes: Bytes) -> Result<NativeRequest, StatusCode> {
    let invalid = StatusCode::BAD_REQUEST;
    if parts.method != Method::POST
        || one(&parts.headers, "host") != Some(authority)
        || parts.uri.authority().is_some()
        || parts.uri.scheme().is_some()
        || !matches!(parts.uri.query(), None | Some("beta=true"))
        || !matches!(parts.uri.path(), MESSAGES | COUNT | RESPONSES)
        || parts.headers.keys().any(|name| {
            matches!(
                name.as_str(),
                "cookie"
                    | "origin"
                    | "x-api-key"
                    | "proxy-authorization"
                    | "content-encoding"
                    | "forwarded"
                    | "x-forwarded-host"
            ) || name.as_str().starts_with("sec-fetch-")
        })
        || !one(&parts.headers, "content-type").is_some_and(|mime| mime.eq_ignore_ascii_case("application/json"))
    {
        return Err(invalid);
    }
    if parts.uri.path() == RESPONSES {
        if parts.uri.query().is_some()
            || parts.headers.contains_key("anthropic-version")
            || parts.headers.contains_key("anthropic-beta")
        {
            return Err(invalid);
        }
        return Ok(NativeRequest {
            protocol: PersonalProtocol::Responses,
            model: native_responses_model(&bytes).ok_or(invalid)?,
            body: bytes.to_vec(),
            stream: true,
            count: false,
            beta_query: false,
            beta: None,
        });
    }
    if one(&parts.headers, "anthropic-version") != Some("2023-06-01") {
        return Err(invalid);
    }
    let beta = if parts.headers.contains_key("anthropic-beta") {
        Some(
            one(&parts.headers, "anthropic-beta")
                .filter(|value| valid_beta(value))
                .ok_or(invalid)?
                .to_owned(),
        )
    } else {
        None
    };

    let text = strict_object(&bytes).ok_or(invalid)?;
    let Envelope {
        model,
        messages,
        stream,
    } = serde_json::from_str(text).map_err(|_| invalid)?;
    let count = parts.uri.path() == COUNT;
    if model.trim().is_empty() || messages.is_empty() || (count && stream.is_some()) {
        return Err(invalid);
    }
    Ok(NativeRequest {
        protocol: PersonalProtocol::Messages,
        model,
        body: bytes.to_vec(),
        count,
        stream: stream.unwrap_or(false),
        beta_query: parts.uri.query().is_some(),
        beta,
    })
}

#[cfg(test)]
mod tests;
