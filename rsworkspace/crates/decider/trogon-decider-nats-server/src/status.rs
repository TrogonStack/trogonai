//! The `google.rpc.Status` bodies every outcome but an acceptance carries.
//!
//! [ADR#0016](../../../../../docs/adr/0016-protobuf-rpc-over-nats-micro-binding.md)
//! fixes the shape of an error body for the whole platform: one complete
//! `google.rpc.Status`, a canonical `google.rpc.Code`, and standard
//! `google.rpc` detail messages. This module is the decider's projection onto
//! that shape, and it is deliberately the only place in the host that decides
//! what code a failure reports as.
//!
//! What the decider adds on top is who owns the code space a `Status` reports
//! under, not where it travels: every one of these rides on the error channel,
//! and a rejection differs only in naming the module as its `ErrorInfo.domain`
//! because the code it carries is the module's and not the host's.

use crate::constants::{
    CONCURRENCY_QUOTA_METRIC, DECIDER_ERROR_DOMAIN, QUERY_REQUEST_MALFORMED_REASON, QUERY_UNROUTABLE_REASON,
};
use buffa_types::google::protobuf::Any;
use std::error::Error as StdError;
use trogon_decider_runtime::{OverloadedError, UnauthorizedError};
use trogonai_base_proto::google::rpc::{Code, DebugInfo, ErrorInfo, QuotaFailure, Status, quota_failure};

/// The class of failure the host assigns when it could not execute a command.
///
/// Two things a bare `google.rpc.Code` cannot carry on its own: `Guest` and
/// `Internal` are both `INTERNAL` to a caller yet answerable by different
/// parties, and the retry advice differs across classes that share a code. The
/// class is what the host reasons in; the code and the reason are what it
/// reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultClass {
    /// No activated module claims the command type the subject names.
    Unroutable,
    /// The subject or the headers could not be read as a command at all.
    InvalidRequest,
    /// The caller asserted an expected revision no stream state can satisfy.
    ///
    /// Separate from [`Self::Conflict`] because the two look alike and differ
    /// on the only question a caller asks of a write failure: a contended
    /// append succeeds on a retry that replays the stream, and a fabricated
    /// revision never does.
    UnsatisfiablePrecondition,
    /// The stream moved under the command between the read and the append.
    Conflict,
    /// The guest faulted, trapped, or broke the WIT contract.
    Guest,
    /// The guest exceeded its wall-clock deadline.
    DeadlineExceeded,
    /// Event or snapshot storage failed.
    Storage,
    /// The host broke one of its own invariants.
    Internal,
}

impl FaultClass {
    /// The canonical code this class reports as.
    pub const fn code(self) -> Code {
        match self {
            Self::Unroutable => Code::UNIMPLEMENTED,
            Self::InvalidRequest | Self::UnsatisfiablePrecondition => Code::INVALID_ARGUMENT,
            Self::Conflict => Code::ABORTED,
            Self::Guest | Self::Internal => Code::INTERNAL,
            Self::DeadlineExceeded => Code::DEADLINE_EXCEEDED,
            Self::Storage => Code::UNAVAILABLE,
        }
    }

    /// The `ErrorInfo.reason` that tells this class apart from the others
    /// sharing its code.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Unroutable => "COMMAND_TYPE_UNROUTABLE",
            Self::InvalidRequest => "COMMAND_REQUEST_MALFORMED",
            Self::UnsatisfiablePrecondition => "EXPECTED_REVISION_UNSATISFIABLE",
            Self::Conflict => "STREAM_WRITE_CONFLICT",
            Self::Guest => "GUEST_FAULT",
            Self::DeadlineExceeded => "GUEST_DEADLINE_EXCEEDED",
            Self::Storage => "STORAGE_UNAVAILABLE",
            Self::Internal => "HOST_INTERNAL",
        }
    }
}

/// Builds the `faulted` arm's status from a class and the error that raised it.
pub fn faulted(class: FaultClass, error: &dyn StdError) -> Status {
    status(
        class.code(),
        error.to_string(),
        [
            Some(error_info(class.reason(), DECIDER_ERROR_DOMAIN)),
            debug_info(causal_chain(error.source())),
        ],
    )
}

/// Builds a query fault's status.
///
/// A query has no command type to be unroutable for, and its malformed request
/// is not a command request, so those two classes name query-specific reasons.
/// Every other class keeps the reason the command binding already publishes.
pub fn query_faulted(class: FaultClass, error: &dyn StdError) -> Status {
    let reason = match class {
        FaultClass::Unroutable => QUERY_UNROUTABLE_REASON,
        FaultClass::InvalidRequest => QUERY_REQUEST_MALFORMED_REASON,
        _ => class.reason(),
    };
    status(
        class.code(),
        error.to_string(),
        [
            Some(error_info(reason, DECIDER_ERROR_DOMAIN)),
            debug_info(causal_chain(error.source())),
        ],
    )
}

/// Builds the `faulted` arm's status for a guest fault, whose chain crossed the
/// WIT boundary as pairs rather than as a live `#[source]` chain.
pub fn guest_faulted(message: String, guest_code: &str, chain: &[(String, String)]) -> Status {
    status(
        FaultClass::Guest.code(),
        message,
        [
            Some(pack_detail(&ErrorInfo {
                reason: FaultClass::Guest.reason().to_owned(),
                domain: DECIDER_ERROR_DOMAIN.to_owned(),
                metadata: [("guestCode".to_owned(), guest_code.to_owned())].into_iter().collect(),
            })),
            debug_info(flatten_pairs(chain)),
        ],
    )
}

/// Builds the `rejected` outcome's status from what the module answered.
///
/// `FAILED_PRECONDITION` rather than `INVALID_ARGUMENT`: the command is
/// well-formed and would succeed against a different stream state, which is
/// precisely the distinction `google.rpc.Code` draws between the two. The
/// module's own code goes in `ErrorInfo.reason` under the module's name as the
/// domain, because that code space belongs to the module and not to the host.
pub fn rejected(module: &str, code: &str, message: String, chain: &[(String, String)]) -> Status {
    status(
        Code::FAILED_PRECONDITION,
        message,
        [Some(error_info(code, module)), debug_info(flatten_pairs(chain))],
    )
}

/// Builds the `shed` arm's status from the limit that was already committed.
///
/// The limit travels as a typed `QuotaFailure.Violation.quota_value` rather
/// than as text in `ErrorInfo.metadata`, so a caller sizing its backoff reads a
/// number. `subject` stays empty because the limit is the host's, not the
/// caller's: nothing about who asked determined that the answer was no.
pub fn shed(overloaded: OverloadedError) -> Status {
    let limit = overloaded.limit().as_usize();
    let violation = quota_failure::Violation {
        quota_metric: CONCURRENCY_QUOTA_METRIC.to_owned(),
        quota_value: i64::try_from(limit).unwrap_or(i64::MAX),
        description: format!("all {limit} concurrent executions are committed"),
        ..quota_failure::Violation::default()
    };

    status(
        Code::RESOURCE_EXHAUSTED,
        overloaded.to_string(),
        [
            Some(error_info("ADMISSION_LIMIT_REACHED", DECIDER_ERROR_DOMAIN)),
            Some(pack_detail(&QuotaFailure {
                violations: vec![violation],
            })),
        ],
    )
}

/// Builds the `denied` arm's status from the authorization refusal.
///
/// The two refusals are separate codes because the caller's next move differs:
/// `UNAUTHENTICATED` says present credentials, `PERMISSION_DENIED` says present
/// different ones. Collapsing them into one code, or into one prose reason,
/// would leave a caller to tell them apart by matching on a message.
///
/// The message is whatever the configured authorizer chose to say and the host
/// adds no denial vocabulary of its own, per
/// [ADR#0026](../../../../../docs/adr/0026-command-authorization-principal.md).
pub fn denied(unauthorized: &UnauthorizedError) -> Status {
    match unauthorized {
        UnauthorizedError::MissingPrincipal => unauthenticated(unauthorized),
        UnauthorizedError::Denied(_) => status(
            Code::PERMISSION_DENIED,
            unauthorized.to_string(),
            [Some(error_info("PRINCIPAL_UNAUTHORIZED", DECIDER_ERROR_DOMAIN)), None],
        ),
    }
}

/// Builds the `denied` arm's status for a request that names no principal.
///
/// The same code and reason as an execution that reaches its authorizer with
/// no principal, because to a caller both say one thing: nothing it sent named
/// who it is. A subject whose principal tokens name nobody is refused this way
/// before its payload is read, per
/// [ADR#0082](../../../../../docs/adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md),
/// and why the tokens named nobody rides in `DebugInfo`.
pub fn unauthenticated(error: &dyn StdError) -> Status {
    status(
        Code::UNAUTHENTICATED,
        error.to_string(),
        [
            Some(error_info("PRINCIPAL_MISSING", DECIDER_ERROR_DOMAIN)),
            debug_info(causal_chain(error.source())),
        ],
    )
}

/// Reads one standard detail message out of a status, if it carries one.
///
/// Offered here rather than left to each caller because `Status.details` is a
/// `repeated Any` with no ordering guarantee, and a caller that reaches for
/// `details[0]` is reading a position this module never promised.
pub fn find_detail<M: buffa::Message + buffa::MessageName>(status: &Status) -> Option<M> {
    status
        .details
        .iter()
        .find_map(|detail| detail.unpack_if::<M>(M::TYPE_URL).ok().flatten())
}

fn status(code: Code, message: String, details: [Option<Any>; 2]) -> Status {
    Status {
        code: code as i32,
        message,
        details: details.into_iter().flatten().collect(),
    }
}

fn error_info(reason: &str, domain: &str) -> Any {
    pack_detail(&ErrorInfo {
        reason: reason.to_owned(),
        domain: domain.to_owned(),
        ..ErrorInfo::default()
    })
}

/// A `DebugInfo` only when there is a chain to carry: an empty detail says the
/// same thing as an absent one and costs a caller a decode to find that out.
fn debug_info(stack_entries: Vec<String>) -> Option<Any> {
    if stack_entries.is_empty() {
        return None;
    }
    Some(pack_detail(&DebugInfo {
        stack_entries,
        ..DebugInfo::default()
    }))
}

fn pack_detail<M: buffa::Message + buffa::MessageName>(message: &M) -> Any {
    Any::pack(message, M::TYPE_URL)
}

/// Flattens a live `#[source]` chain, outermost cause first.
///
/// `DebugInfo.stack_entries` is an ordered list, which is the whole of what the
/// host used to encode by numbering keys `cause.0`, `cause.1`, and so on. The
/// index was never information the list did not already carry.
fn causal_chain(mut source: Option<&(dyn StdError + 'static)>) -> Vec<String> {
    let mut entries = Vec::new();
    while let Some(error) = source {
        entries.push(error.to_string());
        source = error.source();
    }
    entries
}

/// Flattens the pairs a guest's chain arrives as, keeping the guest's own
/// labels: they crossed the WIT boundary already flattened, and the host cannot
/// recover the chain they came from to re-derive them.
fn flatten_pairs(chain: &[(String, String)]) -> Vec<String> {
    chain.iter().map(|(key, value)| format!("{key}: {value}")).collect()
}

#[cfg(test)]
mod tests;
