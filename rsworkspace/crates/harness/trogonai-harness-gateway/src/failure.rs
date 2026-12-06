//! What the runtime keeps about a request the gateway refused.

use serde_json::Value;

use crate::diagnostic::schema_diagnostic;
use crate::request_shape::request_shape_summary;

mod constants;
use constants::MAX_ERROR_BODY_BYTES;

/// A refused request, described from both ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureDiagnostics {
    schema: Option<String>,
    request_shape: String,
}

impl FailureDiagnostics {
    /// Reads both halves off the request and the answer to it.
    #[must_use]
    pub fn collect(payload: &str, error_body: Option<&str>) -> Self {
        Self {
            schema: error_body.and_then(schema_diagnostic),
            request_shape: request_shape_summary(payload),
        }
    }

    /// Which field the gateway rejected, when it named one.
    #[must_use]
    pub fn schema(&self) -> Option<&str> {
        self.schema.as_deref()
    }

    /// The shape of the request the runtime sent.
    #[must_use]
    pub fn request_shape(&self) -> &str {
        &self.request_shape
    }
}

/// Whether a gateway refusal records a provider attempt that answered 413.
///
/// The gateway reports the status of the last provider it tried, so a size
/// rejection from one provider can arrive as a 400 from a later fallback.
#[must_use]
pub fn provider_rejected_request_size(error_body: &str) -> bool {
    if error_body.len() > MAX_ERROR_BODY_BYTES {
        return false;
    }
    let Ok(parsed) = serde_json::from_str::<Value>(error_body) else {
        return false;
    };
    parsed
        .pointer("/providerMetadata/gateway/routing/modelAttempts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model_attempt| model_attempt.get("providerAttempts")?.as_array())
        .flatten()
        .any(|attempt| attempt.get("statusCode").and_then(Value::as_u64) == Some(413))
}

#[cfg(test)]
mod tests;
