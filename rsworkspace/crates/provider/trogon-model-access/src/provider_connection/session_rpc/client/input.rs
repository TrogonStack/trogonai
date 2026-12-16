use super::super::{Request, valid_request};
use super::constants::{COUNT, MESSAGES};
use aws_lc_rs::constant_time;
use axum::http::{HeaderMap, StatusCode, request::Parts};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use trogonai_harness_gateway::PRIMARY_MAX_OUTPUT_TOKENS;
use trogonai_harness_types::json::is_strict_document;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) fn one<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut all = headers.get_all(name).iter();
    let value = all.next()?.to_str().ok()?;
    (all.next().is_none()).then_some(value)
}

pub(super) fn authenticated(headers: &HeaderMap, expected: &[u8; 32]) -> bool {
    let Some(token) = one(headers, "authorization").and_then(|s| s.strip_prefix("Bearer ")) else {
        return false;
    };
    if token.len() != 43 {
        return false;
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    URL_SAFE_NO_PAD.decode_slice(token, bytes.as_mut()).ok() == Some(32)
        && constant_time::verify_slices_are_equal(&Sha256::digest(token.as_bytes()), expected).is_ok()
}

pub(super) struct Selection {
    pub count: bool,
    pub request: Request,
}

impl Selection {
    pub fn parse(parts: &Parts, authority: &str) -> Result<Self, StatusCode> {
        let headers = &parts.headers;
        let invalid = StatusCode::BAD_REQUEST;
        if one(headers, "host") != Some(authority)
            || parts.uri.authority().is_some()
            || parts.uri.scheme().is_some()
            || parts.uri.query().is_some()
            || !matches!(parts.uri.path(), MESSAGES | COUNT)
            || [
                "cookie",
                "origin",
                "x-api-key",
                "proxy-authorization",
                "content-encoding",
                "anthropic-beta",
                "forwarded",
                "x-forwarded-host",
            ]
            .iter()
            .any(|h| headers.contains_key(*h))
            || one(headers, "anthropic-version") != Some("2023-06-01")
            || !one(headers, "content-type").is_some_and(|mime| mime.eq_ignore_ascii_case("application/json"))
        {
            return Err(invalid);
        }
        let count = parts.uri.path() == COUNT;
        let key = if count {
            Uuid::new_v4().to_string()
        } else {
            one(headers, "idempotency-key").ok_or(invalid)?.to_owned()
        };
        let revision = one(headers, "x-trogon-revision").ok_or(invalid)?;
        let number = revision.parse::<u64>().map_err(|_| invalid)?;
        if number == 0 || number.to_string() != revision {
            return Err(invalid);
        }
        Ok(Self {
            count,
            request: Request {
                parent_node_id: one(headers, "x-trogon-project").ok_or(invalid)?.to_owned(),
                connection_id: one(headers, "x-trogon-connection").ok_or(invalid)?.to_owned(),
                expected_revision: number,
                turn_id: key,
                prompt: String::new(),
            },
        })
    }

    pub fn read(&mut self, bytes: &[u8]) -> Option<String> {
        let text = std::str::from_utf8(bytes).ok()?;
        if !is_strict_document(text) {
            return None;
        }
        let value: Value = serde_json::from_str(text).ok()?;
        // Deserialize via Value after duplicate-key rejection. Serde structs
        // alone also accept positional arrays.
        let obj = value.as_object()?;
        if obj.len() != if self.count { 2 } else { 4 } || !value["messages"].get(0)?.is_object() {
            return None;
        }
        if !self.count && (value["stream"] != true || value["max_tokens"].as_u64() != Some(PRIMARY_MAX_OUTPUT_TOKENS)) {
            return None;
        }
        let [message] = <[Message; 1]>::deserialize(&value["messages"]).ok()?;
        if message.role != "user" {
            return None;
        }
        let model = value["model"].as_str()?;
        let prompt = match message.content {
            Value::String(text) => text,
            Value::Array(blocks)
                if blocks.len() == 1 && blocks[0].as_object()?.len() == 2 && blocks[0]["type"] == "text" =>
            {
                blocks[0]["text"].as_str()?.to_owned()
            }
            _ => return None,
        };
        self.request.prompt = prompt;
        valid_request(&self.request).then(|| model.to_owned())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: Value,
}
