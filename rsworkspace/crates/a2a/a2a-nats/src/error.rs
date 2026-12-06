//! JSON-RPC error codes used by the A2A NATS binding.
//!
//! Spec-defined codes (§5.4 of the A2A v1.0 specification) are reused where
//! possible. Binding-specific codes (NATS transport issues that have no spec analogue)
//! use the JSON-RPC reserved server-error range -32000..-32099.

use a2a::errordetails::{PROTOCOL_DOMAIN, TypedDetail};
use serde_json::Value;

pub use crate::constants::{
    AGENT_UNAVAILABLE, CONTENT_TYPE_NOT_SUPPORTED, EXTENDED_AGENT_CARD_NOT_CONFIGURED, EXTENSION_SUPPORT_REQUIRED,
    INVALID_AGENT_RESPONSE, PUSH_NOTIFICATION_NOT_SUPPORTED, TASK_NOT_CANCELABLE, TASK_NOT_FOUND,
    UNSUPPORTED_OPERATION, VERSION_NOT_SUPPORTED,
};

/// The `google.rpc.ErrorInfo` detail (§3.3.2) that tells an A2A-specific error
/// apart from others sharing its status: reason `TASK_NOT_FOUND` and so on, domain
/// `a2a-protocol.org`. [`None`] for codes outside §5.4.
pub fn error_info(code: i32) -> Option<Value> {
    // §5.4 numbers the A2A errors from -32001 (TaskNotFound) to -32009 (VersionNotSupported).
    if !(VERSION_NOT_SUPPORTED..=TASK_NOT_FOUND).contains(&code) {
        return None;
    }
    let detail = TypedDetail::error_info(a2a::errors::error_reason(code), PROTOCOL_DOMAIN, None);
    serde_json::to_value(detail).ok()
}

/// The JSON-RPC `error.data` array the A2A v1.0 JSON-RPC binding attaches to an
/// A2A-specific error: the [`error_info`] detail alone.
pub fn jsonrpc_error_data(code: i32) -> Option<Value> {
    error_info(code).map(|info| Value::Array(vec![info]))
}

#[cfg(test)]
mod tests;
