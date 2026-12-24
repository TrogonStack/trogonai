//! JSON for the crate's own typed records, which always encodes.
//!
//! `serde_json` only fails to encode when a map has a key that is not a
//! string or when a hand-written `Serialize` reports an error of its own.
//! Everything passed here is plain data: strings, numbers, and records and
//! enums that derive `Serialize` with string keys.

use serde::Serialize;
use serde_json::Value;

/// A plain record as a JSON value.
#[expect(
    clippy::expect_used,
    reason = "callers pass only plain derived records, strings and numbers, which serde_json always encodes"
)]
pub(crate) fn plain_value<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).expect("plain typed data encodes as JSON")
}

/// A plain record, or a string, as JSON text.
#[expect(
    clippy::expect_used,
    reason = "callers pass only plain derived records, strings and numbers, which serde_json always encodes"
)]
pub(crate) fn plain_text<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("plain typed data encodes as JSON")
}
