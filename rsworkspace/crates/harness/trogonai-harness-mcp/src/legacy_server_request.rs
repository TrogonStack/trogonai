//! The parts of a legacy server-to-client request the runtime reads and writes itself.
//!
//! On the legacy wires a server may put a request to the runtime rather than only
//! answering one. Its id comes back on the reply, so it has to be an id the runtime can
//! give back unchanged and the server will recognize: a whole number it can
//! read, or a string short enough that echoing it is not a way to make the runtime
//! write megabytes on request.
//!
//! Rendering the refusal is separate from sending it. What the frame says
//! depends on nothing but its three parts, while sending it depends on which
//! transport the request arrived over, and only the caller knows that.

use serde_json::Value;

mod constants;
use constants::MAX_STRING_ID_BYTES;

/// Whether a server-sent request carries an id the runtime can answer.
///
/// A number the runtime cannot read back as a whole number is refused rather than
/// rounded: the reply has to carry the id the server sent, and an id that
/// changed on the way through is not that id.
#[must_use]
pub fn valid_legacy_server_request_id(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.as_i64().is_some(),
        Value::String(text) => text.len() <= MAX_STRING_ID_BYTES,
        _ => false,
    }
}

/// The frame that refuses a server-sent request.
///
/// Sending needs the transport the request came in over, which is the caller's to know, so what
/// is built here is the frame and the caller puts it where it goes.
#[must_use]
pub fn legacy_server_request_error(id: &Value, code: i64, message: &str) -> String {
    trogonai_harness_jsonrpc::error_response(id, code, message)
}

#[cfg(test)]
mod tests;
