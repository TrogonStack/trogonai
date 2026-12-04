//! Typed result bodies the libtrogonai and steering handlers answer with.

use serde::Serialize;
use serde_json::Value;

/// Serializes a result body. Every type here is plain strings, numbers and booleans, so it cannot fail.
fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

#[derive(Serialize)]
struct Checkpoint<'a> {
    checkpoint: &'a str,
}

#[derive(Serialize)]
struct Context<'a> {
    context: &'a Value,
}

#[derive(Serialize)]
struct Outcome<'a> {
    outcome: &'a str,
}

#[derive(Serialize)]
struct Queued {
    delivery: &'static str,
    index: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Replayed {
    delivery: &'static str,
    index: u32,
    model_call_index: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Fork<'a> {
    fork_handle: &'a str,
    lineage: &'a str,
    revision: u64,
    in_flight: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextPending<'a> {
    session_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelRequest {
    request_id: u64,
}

/// The `checkpoint` result.
pub(super) fn checkpoint(encoded: &str) -> Value {
    to_value(&Checkpoint { checkpoint: encoded })
}

/// The `context` comparison result.
pub(super) fn context_result(comparison: &Value) -> Value {
    to_value(&Context { context: comparison })
}

/// The `outcome` result of a wake.
pub(super) fn outcome(name: &str) -> Value {
    to_value(&Outcome { outcome: name })
}

/// A steer that is queued.
pub(super) fn queued(index: u32) -> Value {
    to_value(&Queued {
        delivery: "queued",
        index,
    })
}

/// A steer receipt returned again.
pub(super) fn replayed(index: u32, model_call_index: Option<u32>) -> Value {
    to_value(&Replayed {
        delivery: if model_call_index.is_some() {
            "applied"
        } else {
            "queued"
        },
        index,
        model_call_index,
    })
}

/// A retained fork handle.
pub(super) fn fork(handle: &str, lineage: &str, revision: u64, in_flight: bool) -> Value {
    to_value(&Fork {
        fork_handle: handle,
        lineage,
        revision,
        in_flight,
    })
}

/// Params of `$/cancel_request`.
pub(super) fn cancel_request(request_id: u64) -> Value {
    to_value(&CancelRequest { request_id })
}

/// Params of `_libtrogonai/context_pending`.
pub(super) fn context_pending(session_id: &str) -> Value {
    to_value(&ContextPending { session_id })
}

/// The empty result object.
pub(super) fn empty() -> Value {
    Value::Object(serde_json::Map::new())
}

#[cfg(test)]
mod tests;
