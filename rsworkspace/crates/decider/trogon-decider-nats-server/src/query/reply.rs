//! Projecting one query outcome onto the ADR#0016 reply.
//!
//! Success is the method's response message. Every other outcome is one
//! complete `google.rpc.Status` under `Nats-Service-Error-Code`, built from the
//! same value as the body so the headers and the body cannot disagree.

use async_nats::HeaderMap;
use buffa::Message as _;
use std::error::Error as StdError;
use trogon_decider_runtime::UnauthorizedError;
use trogonai_base_proto::google::rpc::Status;

use crate::constants::{
    CONTENT_TYPE_HEADER, ERROR_TEXT_TRUNCATION_MARK, MAX_ERROR_TEXT_BYTES, NATS_SERVICE_ERROR_CODE_HEADER,
    NATS_SERVICE_ERROR_HEADER, PROTOBUF_CONTENT_TYPE,
};
use crate::status::{self, FaultClass};

/// One query's outcome as the reply that carries it.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryReply {
    body: QueryReplyBody,
}

#[derive(Debug, Clone, PartialEq)]
enum QueryReplyBody {
    Response(Vec<u8>),
    ServiceError(Status),
}

impl QueryReply {
    /// The method's response, encoded for the wire.
    pub fn response(message: &impl buffa::Message) -> Self {
        Self::bytes(message.encode_to_vec())
    }

    /// An already encoded method response.
    pub const fn bytes(bytes: Vec<u8>) -> Self {
        Self {
            body: QueryReplyBody::Response(bytes),
        }
    }

    /// A domain answer, such as not found, that already has its status.
    pub fn from_status(status: Status) -> Self {
        Self {
            body: QueryReplyBody::ServiceError(bounded(status)),
        }
    }

    /// The query type or service is not one this host answers.
    pub fn unroutable(error: &dyn StdError) -> Self {
        Self::faulted(FaultClass::Unroutable, error)
    }

    /// The request's content type or payload is malformed.
    pub fn invalid_request(error: &dyn StdError) -> Self {
        Self::faulted(FaultClass::InvalidRequest, error)
    }

    /// The subject named no principal, so the request was refused before its
    /// payload was read.
    pub fn unauthenticated(error: &dyn StdError) -> Self {
        Self::from_status(status::unauthenticated(error))
    }

    /// The authorizer refused the query for this principal.
    pub fn denied(error: &UnauthorizedError) -> Self {
        Self::from_status(status::denied(error))
    }

    /// A host or storage failure.
    pub fn faulted(class: FaultClass, error: &dyn StdError) -> Self {
        Self::from_status(status::query_faulted(class, error))
    }

    /// The status that makes this reply a service error, if it is one.
    pub const fn status(&self) -> Option<&Status> {
        match &self.body {
            QueryReplyBody::ServiceError(status) => Some(status),
            QueryReplyBody::Response(_) => None,
        }
    }

    /// The headers for this reply, including the micro error headers when it
    /// is a service error.
    pub fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE);
        if let Some(status) = self.status() {
            headers.insert(NATS_SERVICE_ERROR_CODE_HEADER, status.code.to_string());
            if let Ok(message) = status.message.parse::<async_nats::HeaderValue>() {
                headers.insert(NATS_SERVICE_ERROR_HEADER, message);
            }
        }
        headers
    }

    /// Encodes the reply body for the wire.
    pub fn into_body(self) -> Vec<u8> {
        match self.body {
            QueryReplyBody::Response(bytes) => bytes,
            QueryReplyBody::ServiceError(status) => status.encode_to_vec(),
        }
    }
}

fn bounded(mut status: Status) -> Status {
    if status.message.len() > MAX_ERROR_TEXT_BYTES {
        let mut end = MAX_ERROR_TEXT_BYTES - ERROR_TEXT_TRUNCATION_MARK.len();
        while !status.message.is_char_boundary(end) {
            end -= 1;
        }
        status.message.truncate(end);
        status.message.push_str(ERROR_TEXT_TRUNCATION_MARK);
    }
    status
}

#[cfg(test)]
mod tests;
