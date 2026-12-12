//! The transport-level part of one query request.
//!
//! The query's message type belongs to the endpoint, so the host does not
//! decode it. It only checks the encoding the caller declared and hands the
//! bytes to the registered handler.

use async_nats::HeaderMap;

use crate::constants::{CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE};

/// One query request as the transport delivered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRequest {
    payload: Vec<u8>,
}

impl QueryRequest {
    /// Reads a delivery's encoding and payload.
    ///
    /// An absent content type is accepted, matching the `Decide` endpoint.
    /// A present one must be protobuf, because a caller that declares another
    /// encoding believes it is speaking something this endpoint does not.
    pub fn parse(payload: &[u8], headers: Option<&HeaderMap>) -> Result<Self, QueryRequestError> {
        if let Some(content_type) = headers.and_then(|headers| headers.get(CONTENT_TYPE_HEADER))
            && content_type.as_str() != PROTOBUF_CONTENT_TYPE
        {
            return Err(QueryRequestError::UnsupportedContentType {
                content_type: content_type.as_str().to_owned(),
            });
        }
        Ok(Self {
            payload: payload.to_vec(),
        })
    }

    /// The encoded request message.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

/// Why an inbound message is not a query this endpoint can accept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryRequestError {
    /// The caller declared an encoding this endpoint does not accept.
    #[error("content type '{content_type}' is not '{PROTOBUF_CONTENT_TYPE}'")]
    UnsupportedContentType { content_type: String },
}

#[cfg(test)]
mod tests;
