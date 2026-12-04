use serde::{Deserialize, Serialize};

use crate::recorded_request_wire::RecordedRequestWire;

/// An allowed request as its record names it: the method and the target with its query and fragment cut off.
///
/// The cut applies on construction and on deserialization, so a value read from the wire never carries a query token
/// either.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "RecordedRequestWire")]
pub struct RecordedRequest {
    method: String,
    target: String,
}

impl RecordedRequest {
    /// Builds the record from the request's full `url`, keeping everything up to and including the first `?` or `#`
    /// and replacing the rest with an ellipsis.
    pub fn new(method: &str, url: &str) -> Self {
        Self {
            method: method.to_string(),
            target: without_query(url),
        }
    }

    pub fn method(&self) -> &str {
        &self.method
    }

    /// The target with its query and fragment cut off.
    pub fn target(&self) -> &str {
        &self.target
    }
}

impl From<RecordedRequestWire> for RecordedRequest {
    fn from(wire: RecordedRequestWire) -> Self {
        Self::new(&wire.method, &wire.target)
    }
}

/// `url` up to and including the first `?` or `#`, with an ellipsis for the
/// rest, so a query token never reaches a record.
pub(crate) fn without_query(url: &str) -> String {
    match url.find(['?', '#']) {
        Some(cut) => format!("{}\u{2026}", &url[..=cut]),
        None => url.to_string(),
    }
}
