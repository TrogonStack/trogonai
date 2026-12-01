//! A scalar written into the runtime's own JSON.

use trogonai_harness_text::ModelScalar;

/// A value written into the runtime's own JSON, encoded for the model first.
///
/// It is a value here because it is JSON either way, and building it is the only part worth
/// naming.
#[must_use]
pub fn encoded_json_scalar(value: &str) -> String {
    serde_json::Value::String(ModelScalar::encode(value).into_string()).to_string()
}
