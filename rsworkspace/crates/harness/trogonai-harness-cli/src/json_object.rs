//! Ordered JSON values built without the `json!` macro.

use serde::Serialize;
use serde_json::{Map, Value};

/// Builds a JSON object whose keys keep the order of `entries`.
///
/// A repeated key keeps the last value at the position of the first, the same as inserting into a map.
pub(crate) fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    Value::Object(map)
}

/// Converts one serializable value to JSON, panicking on a serializer failure exactly as an interpolated `json!` value does.
#[expect(
    clippy::expect_used,
    reason = "keeps `json!`'s own behavior, which panics when an interpolated value fails to serialize"
)]
pub(crate) fn to_json<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).expect("a value interpolated into JSON serializes")
}

#[cfg(test)]
mod tests;
