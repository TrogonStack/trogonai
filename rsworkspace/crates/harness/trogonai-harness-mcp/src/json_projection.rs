//! JSON projection for MCP result envelopes.
//!
//! Object keys and non-string values keep their wire representation. String
//! values are cleared for model use recursively, with optional secret masking
//! for diagnostic projections.

use serde_json::Value;
use trogonai_harness_text::{ModelText, mask_secrets};

mod constants;
use constants::{SERIALIZE_CANNOT_FAIL, TEXT_SERIALIZE_CANNOT_FAIL};

/// Appends the MCP result projection of `value` to `out`.
///
/// When `mask_strings` is false, strings are sanitized without hiding their
/// contents, as required for model-facing result envelopes. Diagnostic callers
/// pass true to mask secrets after sanitization.
pub fn write_json_projection(out: &mut String, value: &Value, mask_strings: bool) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            out.push_str(&serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL));
        }
        Value::String(text) => {
            let sanitized = ModelText::sanitized(text);
            let projected = if mask_strings {
                mask_secrets(sanitized.as_str()).into_string()
            } else {
                sanitized.into_string()
            };
            out.push_str(&serde_json::to_string(&projected).expect(TEXT_SERIALIZE_CANNOT_FAIL));
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_projection(out, item, mask_strings);
            }
            out.push(']');
        }
        Value::Object(object) => {
            out.push('{');
            for (index, (key, item)) in object.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect(TEXT_SERIALIZE_CANNOT_FAIL));
                out.push(':');
                write_json_projection(out, item, mask_strings);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests;
