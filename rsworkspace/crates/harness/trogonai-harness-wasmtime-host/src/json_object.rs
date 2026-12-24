//! Ordered JSON objects built without the `json!` macro.

use serde_json::{Map, Value};

/// Builds a JSON object whose keys keep the order of `entries`.
///
/// A repeated key keeps the last value, the same as inserting into a map.
pub(crate) fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(object_map(entries))
}

/// Builds the map of a JSON object whose keys keep the order of `entries`.
pub(crate) fn object_map<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    map
}

#[cfg(test)]
mod tests;
