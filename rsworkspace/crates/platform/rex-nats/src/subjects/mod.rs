//! Typed builders and parsers for the Rex adapter subject contract.
//!
//! The subject is the authoritative routing and identity surface. A request
//! subject carries host, principal, optional target, service, and method; an
//! event subject carries host, target, and a fixed event terminal. Parsing
//! never trusts a body field or a caller-supplied header.

mod event;
mod method;
mod request;
mod signal;
mod target;
mod token;

pub use event::{EventKind, EventSubject, EventTarget, EventTargetKind};
pub use method::AdapterMethod;
pub use request::RequestSubject;
pub use signal::{SignalKind, SignalSubject};
pub use target::{SubjectTarget, TargetKind};
pub use token::{BlockKey, HostAlias, MAX_ENTITY_TOKEN_BYTES, SessionKey, WindowKey};

use trogon_identity_types::SubjectPrincipalError;
use trogon_nats::SubjectTokenViolationError;

pub use crate::constants::MICRO_SERVICE_NAME as SERVICE_NAME;
pub use crate::constants::{
    EVENT_STREAM_FILTER, EVENTS_ROOT, HOST_ROOT, MAX_SUBJECT_TOKENS, REQUESTS_ROOT, SIGNALS_ROOT, SUBJECT_PREFIX,
    SUBJECT_VERSION,
};

/// Why a subject could not be built or parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubjectError {
    #[error("subject is empty")]
    Empty,
    #[error("subject has {count} tokens, expected at most {MAX_SUBJECT_TOKENS}")]
    TooManyTokens { count: usize },
    #[error("subject has {count} tokens, too few to be a Rex subject")]
    TooFewTokens { count: usize },
    #[error("expected {expected} at token {position}, found {actual:?}")]
    UnexpectedToken {
        position: usize,
        expected: &'static str,
        actual: String,
    },
    #[error("missing {0} target key")]
    MissingTargetKey(&'static str),
    #[error("invalid {kind} token: {source}")]
    InvalidToken {
        kind: &'static str,
        #[source]
        source: SubjectTokenViolationError,
    },
    #[error("{kind} token is {len} bytes, the contract allows at most {max}")]
    TokenTooLong { kind: &'static str, len: usize, max: usize },
    #[error("invalid principal: {0}")]
    Principal(#[from] SubjectPrincipalError),
    #[error("unknown RexAdapter method {0:?}")]
    UnknownMethod(String),
    #[error("unknown event {event:?} for a {target:?} target")]
    UnknownEvent { event: String, target: EventTargetKind },
    #[error("unknown signal {0:?}")]
    UnknownSignal(String),
    #[error("{method} does not use a {target:?} target")]
    TargetNotAllowed { method: AdapterMethod, target: TargetKind },
    #[error("a {event:?} event does not use a {target:?} target")]
    EventTargetNotAllowed { event: EventKind, target: EventTargetKind },
}

/// Wildcard request root for one host. The adapter subscribes only to the
/// declared method patterns below this, never to the broad wildcard.
pub fn request_root_pattern(host: &HostAlias) -> String {
    format!("{SUBJECT_PREFIX}.{SUBJECT_VERSION}.{HOST_ROOT}.{host}.{REQUESTS_ROOT}.*.*.>")
}

/// Event filter for one host.
pub fn event_filter(host: &HostAlias) -> String {
    format!("{SUBJECT_PREFIX}.{SUBJECT_VERSION}.{HOST_ROOT}.{host}.{EVENTS_ROOT}.>")
}

/// Request filter for one principal on one host.
pub fn principal_request_filter(host: &HostAlias, principal: &trogon_identity_types::SubjectPrincipal) -> String {
    format!("{SUBJECT_PREFIX}.{SUBJECT_VERSION}.{HOST_ROOT}.{host}.{REQUESTS_ROOT}.{principal}.>")
}

/// Inbox prefix a caller must use so reply subjects stay bound to the
/// principal derived from the request subject.
pub fn inbox_prefix(principal: &trogon_identity_types::SubjectPrincipal) -> String {
    format!("_INBOX.rex.{principal}.")
}

#[cfg(test)]
mod tests;
