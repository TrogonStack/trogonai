//! Comparing two JSON documents by what they say, not how they were written.

use serde_json::Value;

/// Whether two serialized JSON documents say the same thing.
#[must_use]
pub fn serialized_equal(lhs: &str, rhs: &str) -> bool {
    if lhs == rhs {
        return true;
    }
    let (Ok(left), Ok(right)) = (serde_json::from_str::<Value>(lhs), serde_json::from_str::<Value>(rhs)) else {
        return false;
    };
    values_equal(&left, &right)
}

/// Whether two parsed JSON values say the same thing: objects compare without
/// regard to key order, and numbers by their text. That text is the digits as
/// written when `serde_json` keeps arbitrary precision, and the shortest form
/// of the parsed value otherwise.
#[must_use]
pub fn values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => numbers_equal(a, b),
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(l, r)| values_equal(l, r))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, left_value)| match b.get(key) {
                    Some(right_value) => values_equal(left_value, right_value),
                    None => false,
                })
        }
        _ => false,
    }
}

fn numbers_equal(left: &serde_json::Number, right: &serde_json::Number) -> bool {
    left.to_string() == right.to_string()
}

#[cfg(test)]
mod tests;
