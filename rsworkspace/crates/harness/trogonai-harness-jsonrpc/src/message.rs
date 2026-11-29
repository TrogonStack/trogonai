//! What shape a JSON-RPC 2.0 message has, and the replies every peer writes.

use serde_json::Value;

mod constants;
pub use constants::{INTERNAL_ERROR, METHOD_NOT_FOUND};

/// Which request a response belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResponseId<'frame> {
    /// An integer id, which is what this side issues.
    Integer(u64),
    /// A text id, which some other client issued.
    Text(&'frame str),
}

/// What one parsed frame is, by the base protocol alone.
#[derive(Clone, Debug, PartialEq)]
pub enum Message<'frame> {
    /// A request the peer is putting to us.
    Request {
        /// What the answer has to be addressed to.
        id: &'frame Value,
        /// What is being asked.
        method: &'frame str,
    },
    /// Something the peer wanted to say that nothing answers.
    Notification {
        /// What it is about.
        method: &'frame str,
        /// What it carried, when it carried anything.
        params: Option<&'frame Value>,
    },
    /// An answer to a request of ours.
    Response(ResponseId<'frame>),
}

/// Why a parsed frame is not a JSON-RPC message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ClassifyError {
    /// It is not an object, its method is not text, or it is neither a request,
    /// a notification nor a well-formed response.
    #[error("the frame is not a JSON-RPC message")]
    NotAMessage,
    /// It answers a request, with an id no request could have been given.
    #[error("the response id is neither an integer nor text")]
    UnsupportedResponseId,
}

/// Decides what one parsed frame is.
///
/// The order the questions are asked in is the whole of it: a frame carrying
/// both a method and an id is a request being put to us, never a response.
///
/// # Errors
///
/// Returns [`ClassifyError::NotAMessage`] when the frame is not an object, its
/// method is not text, or it claims to be a response without being a JSON-RPC
/// response envelope; and [`ClassifyError::UnsupportedResponseId`] when a
/// response carries an id that is neither a non-negative integer nor text.
pub fn classify(value: &Value) -> Result<Message<'_>, ClassifyError> {
    let object = value.as_object().ok_or(ClassifyError::NotAMessage)?;
    let id_value = object.get("id");

    if let Some(method) = object.get("method") {
        let method = method.as_str().ok_or(ClassifyError::NotAMessage)?;
        if let Some(id) = id_value {
            return Ok(Message::Request { id, method });
        }
        return Ok(Message::Notification {
            method,
            params: object.get("params"),
        });
    }

    validate_response_envelope(value).map_err(|_| ClassifyError::NotAMessage)?;
    let id = id_value.ok_or(ClassifyError::NotAMessage)?;
    if let Some(number) = id.as_u64() {
        return Ok(Message::Response(ResponseId::Integer(number)));
    }
    if let Some(text) = id.as_str() {
        return Ok(Message::Response(ResponseId::Text(text)));
    }
    Err(ClassifyError::UnsupportedResponseId)
}

/// A JSON-RPC frame that is not a well-formed response envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the frame is not a JSON-RPC 2.0 response envelope")]
pub struct InvalidEnvelopeError;

/// Checks the two things every JSON-RPC response envelope has to get right.
///
/// # Errors
///
/// Returns [`InvalidEnvelopeError`] when the frame is not an object, when it does
/// not declare version `2.0`, or when it carries both a result and an error or
/// neither of them.
pub fn validate_response_envelope(value: &Value) -> Result<(), InvalidEnvelopeError> {
    let object = value.as_object().ok_or(InvalidEnvelopeError)?;
    let jsonrpc = object.get("jsonrpc").ok_or(InvalidEnvelopeError)?;
    if jsonrpc.as_str() != Some("2.0") {
        return Err(InvalidEnvelopeError);
    }
    if object.contains_key("result") == object.contains_key("error") {
        return Err(InvalidEnvelopeError);
    }
    Ok(())
}

/// The id a request frame carries, or `null` when it cannot be read.
///
/// A reply has to be addressed to something; a peer that sent an unreadable
/// request is still owed an answer it can recognise as an error.
#[must_use]
pub fn request_id_of(request_frame: &str) -> Value {
    serde_json::from_str::<Value>(request_frame)
        .ok()
        .and_then(|parsed| parsed.get("id").cloned())
        .unwrap_or(Value::Null)
}

/// A success reply to the request with `id`, carrying `result`.
#[must_use]
pub fn result_response(id: &Value, result: &Value) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{}}}",
        serde_json::to_string(id).unwrap_or_else(|_| "null".to_owned()),
        serde_json::to_string(result).unwrap_or_else(|_| "null".to_owned()),
    )
}

/// An error reply to the request with `id`.
///
/// The message travels as JSON text, so a message carrying a quote arrives as
/// the message rather than as a broken frame.
#[must_use]
pub fn error_response(id: &Value, code: i64, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{code},\"message\":{}}}}}",
        serde_json::to_string(id).unwrap_or_else(|_| "null".to_owned()),
        Value::String(message.to_owned()),
    )
}

#[cfg(test)]
mod tests;
