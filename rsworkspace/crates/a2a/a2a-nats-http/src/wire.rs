//! JSON-RPC framing for the HTTP edge.
//!
//! Outbound envelopes come from [`jsonrpc_nats`], the same codec the NATS side
//! encodes with (ADR#0056), so the two ends of a bridged call cannot drift into
//! different renderings of `{jsonrpc, id, result|error}`.

use a2a_nats::error::{
    AGENT_UNAVAILABLE, CONTENT_TYPE_NOT_SUPPORTED, EXTENDED_AGENT_CARD_NOT_CONFIGURED, EXTENSION_SUPPORT_REQUIRED,
    PUSH_NOTIFICATION_NOT_SUPPORTED, TASK_NOT_CANCELABLE, TASK_NOT_FOUND, UNSUPPORTED_OPERATION, VERSION_NOT_SUPPORTED,
    error_info, jsonrpc_error_data,
};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use jsonrpc_nats::{
    INVALID_PARAMS, INVALID_REQUEST, JSONRPC_VERSION, METHOD_NOT_FOUND, Message, PARSE_ERROR, ResponseId, to_json_value,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Inbound JSON-RPC request exactly as it arrived, before validation.
///
/// Every member stays a [`Value`] so that deserialization of a syntactically
/// valid JSON body always succeeds: shape is a JSON-RPC concern answered with
/// `-32600` and the caller's id, not something to hand off to the HTTP layer's
/// own rejection. That makes this deliberately more permissive than [`Message`],
/// which can only accept or reject the envelope whole.
#[derive(Debug, Deserialize)]
pub struct InboundRequest {
    jsonrpc: Option<Value>,
    id: Option<Value>,
    method: Option<Value>,
    params: Option<Value>,
}

impl InboundRequest {
    /// Whether the caller declared the one JSON-RPC version this edge speaks.
    pub fn has_supported_version(&self) -> bool {
        matches!(self.jsonrpc.as_ref(), Some(Value::String(version)) if version == JSONRPC_VERSION)
    }

    /// Method to dispatch on, or [`None`] when the member is absent or not a string.
    pub fn method(&self) -> Option<&str> {
        self.method.as_ref()?.as_str()
    }

    /// Id to correlate responses against, coerced to a canonical response id.
    pub fn response_id(&self) -> ResponseId {
        self.id
            .as_ref()
            .map_or(ResponseId::Null, ResponseId::from_request_value)
    }

    /// Params to dispatch on; an omitted `params` member reads as `null`.
    pub fn params(&mut self) -> Value {
        self.params.take().unwrap_or(Value::Null)
    }
}

/// JSON-RPC success response wrapping a typed result.
///
/// Fails only if `result` is not representable as JSON; callers answer that with
/// [`error`] carrying [`jsonrpc_nats::INTERNAL_ERROR`].
pub fn success<T: Serialize>(id: &ResponseId, result: &T) -> Result<Value, serde_json::Error> {
    Ok(to_json_value(&Message::Success {
        id: id.clone(),
        result: serde_json::to_value(result)?,
    }))
}

/// JSON-RPC error response; an A2A-specific `code` carries its
/// `google.rpc.ErrorInfo` in `error.data` (§9.5).
pub fn error(id: &ResponseId, code: i32, message: impl Into<String>) -> Value {
    to_json_value(&Message::Error {
        id: id.clone(),
        code,
        message: message.into(),
        data: jsonrpc_error_data(code),
    })
}

/// The `google.rpc.Status` an HTTP+JSON failure carries in its `error` member (§11.6).
#[derive(Debug, Clone, Serialize)]
struct RpcStatus {
    code: u16,
    status: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    details: Vec<Value>,
}

/// HTTP+JSON failure (§11.6): the HTTP status of §5.4 and a `google.rpc.Status`
/// body whose `ErrorInfo` detail names the A2A error, so two errors sharing
/// `400 Bad Request` stay distinguishable.
#[derive(Debug, Clone, Serialize)]
pub struct RestError {
    #[serde(skip)]
    http: StatusCode,
    error: RpcStatus,
}

impl RestError {
    /// Build from the JSON-RPC `code` the same failure has on the other binding.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        let (http, status) = rest_status(code);
        Self {
            http,
            error: RpcStatus {
                code: http.as_u16(),
                status,
                message: message.into(),
                details: error_info(code).into_iter().collect(),
            },
        }
    }

    pub fn http_status(&self) -> StatusCode {
        self.http
    }
}

impl IntoResponse for RestError {
    fn into_response(self) -> Response {
        (self.http_status(), axum::Json(self)).into_response()
    }
}

/// HTTP status and `google.rpc.Code` name for a JSON-RPC error code: §5.4 for
/// the A2A errors, the usual JSON-RPC-to-gRPC mapping for the rest.
fn rest_status(code: i32) -> (StatusCode, &'static str) {
    match code {
        TASK_NOT_FOUND => (StatusCode::NOT_FOUND, "NOT_FOUND"),
        TASK_NOT_CANCELABLE
        | PUSH_NOTIFICATION_NOT_SUPPORTED
        | UNSUPPORTED_OPERATION
        | EXTENDED_AGENT_CARD_NOT_CONFIGURED
        | EXTENSION_SUPPORT_REQUIRED
        | VERSION_NOT_SUPPORTED => (StatusCode::BAD_REQUEST, "FAILED_PRECONDITION"),
        CONTENT_TYPE_NOT_SUPPORTED | PARSE_ERROR | INVALID_REQUEST | INVALID_PARAMS => {
            (StatusCode::BAD_REQUEST, "INVALID_ARGUMENT")
        }
        METHOD_NOT_FOUND => (StatusCode::NOT_IMPLEMENTED, "UNIMPLEMENTED"),
        AGENT_UNAVAILABLE => (StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
    }
}

#[cfg(test)]
mod tests;
