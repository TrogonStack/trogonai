use serde_json::Value;

/// Whether two schema definitions are the same document.
pub fn equivalent(left: &Value, right: &Value) -> bool {
    match (left, right) {
        // JSON numbers have one number representation in the Vercel protocol.
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| equivalent(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|other| equivalent(value, other)))
        }
        _ => left == right,
    }
}
