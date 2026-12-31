//! One request's outcome as the reply that carries it: the method's response
//! on success, one `google.rpc.Status` under `Nats-Service-Error-Code`
//! otherwise (ADR#0016, ADR#0057).

use async_nats::HeaderMap;
use buffa::Message as _;
use std::error::Error as StdError;
use trogon_decider_nats_server::constants::{
    CONTENT_TYPE_HEADER, NATS_SERVICE_ERROR_CODE_HEADER, NATS_SERVICE_ERROR_HEADER, PROTOBUF_CONTENT_TYPE,
};
use trogon_decider_nats_server::status::{self, FaultClass};
use trogon_decider_runtime::{OverloadedError, UnauthorizedError};
use trogon_files_domain::constants::FILES_ERROR_DOMAIN;
use trogonai_base_proto::google::rpc::Status;

use crate::constants::{ERROR_TEXT_TRUNCATION_MARK, MAX_ERROR_TEXT_BYTES};
use crate::refusal::Refusal;

#[derive(Debug, Clone, PartialEq)]
pub enum FilesReply {
    Response(Vec<u8>),
    ServiceError(Status),
}

impl FilesReply {
    pub fn response(message: &impl buffa::Message) -> Self {
        Self::Response(message.encode_to_vec())
    }

    pub fn refused(refusal: &dyn Refusal) -> Self {
        Self::bounded(status::rejected(
            FILES_ERROR_DOMAIN,
            refusal.code(),
            refusal.to_string(),
            &[],
        ))
    }

    pub fn faulted(class: FaultClass, error: &dyn StdError) -> Self {
        Self::bounded(status::faulted(class, error))
    }

    pub fn denied(error: &UnauthorizedError) -> Self {
        Self::bounded(status::denied(error))
    }

    pub fn unauthenticated(error: &dyn StdError) -> Self {
        Self::bounded(status::unauthenticated(error))
    }

    pub fn shed(error: OverloadedError) -> Self {
        Self::bounded(status::shed(error))
    }

    /// A service error whose message fits in a reply: request text such as an
    /// invalid `command_id` can be as large as the request itself, and the
    /// message travels twice, in a header and in the body.
    pub fn bounded(mut status: Status) -> Self {
        status.message = bounded_text(status.message);
        Self::ServiceError(status)
    }

    pub fn status(&self) -> Option<&Status> {
        match self {
            Self::ServiceError(status) => Some(status),
            Self::Response(_) => None,
        }
    }

    pub fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE);
        if let Some(status) = self.status() {
            headers.insert(NATS_SERVICE_ERROR_CODE_HEADER, status.code.to_string());
            headers.insert(NATS_SERVICE_ERROR_HEADER, status.message.replace(['\r', '\n'], " "));
        }
        headers
    }

    pub fn into_body(self) -> Vec<u8> {
        match self {
            Self::Response(body) => body,
            Self::ServiceError(status) => status.encode_to_vec(),
        }
    }
}

fn bounded_text(mut text: String) -> String {
    if text.len() <= MAX_ERROR_TEXT_BYTES {
        return text;
    }
    let mut end = MAX_ERROR_TEXT_BYTES - ERROR_TEXT_TRUNCATION_MARK.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(ERROR_TEXT_TRUNCATION_MARK);
    text
}

#[cfg(test)]
mod tests;
