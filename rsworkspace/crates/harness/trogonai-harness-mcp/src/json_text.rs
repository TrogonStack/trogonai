//! JSON text for values whose serialization cannot fail.
//!
//! `serde_json` reports an error only for a map whose keys are not strings or
//! for a `Serialize` impl that fails on its own. A `str` and a parsed
//! [`Value`] are neither, so their JSON text is always there to take.

use serde_json::Value;

/// The JSON string literal for `text`, quotes and escapes included.
#[expect(clippy::expect_used, reason = "a str serializes as a JSON string without fail")]
pub(crate) fn string(text: &str) -> String {
    serde_json::to_string(text).expect("a str serializes as a JSON string")
}

/// The compact JSON text of `value`.
#[expect(
    clippy::expect_used,
    reason = "a parsed JSON value has only string keys, so it serializes without fail"
)]
pub(crate) fn value(value: &Value) -> String {
    serde_json::to_string(value).expect("a parsed JSON value serializes")
}
