//! Projecting one execution onto the ADR#0057 reply.
//!
//! Which of the two replies ADR#0016 defines a command earns is decided here,
//! and only here. An accepted command answers with the `Decide` method's
//! response message; every other outcome answers with one complete
//! `google.rpc.Status` under `Nats-Service-Error-Code`. Deriving those two
//! independently is what would let a reply carry an error header over a
//! success body, so both come from one value.
//!
//! This module decides which of the two an error belongs in. What its
//! `google.rpc.Status` looks like belongs to [`crate::status`].

use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Any;
use std::error::Error as StdError;
use trogon_decider_nats::OptimisticConcurrencyConflictError;
use trogon_decider_runtime::{Event, StreamPosition};
use trogon_decider_wasm_runtime::{GuestCommandDiagnostic, ModuleName, WasmCommandError, WasmCommandSuccess};
use trogon_semconv::attribute::DecisionOutcome;
use trogonai_base_proto::google::rpc::Status;
use trogonai_base_proto::trogonai::decider::v1;

use crate::constants::TYPE_URL_PREFIX;
use crate::status::{self, FaultClass};

/// One command's outcome, as the reply that carries it.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandReply {
    body: ReplyBody,
    decision: DecisionOutcome,
}

/// The two reply shapes ADR#0016 defines, and nothing between them.
#[derive(Debug, Clone, PartialEq)]
enum ReplyBody {
    /// The command was accepted, so the body is the method's response.
    Response(v1::DecideResponse),
    /// The command was not accepted, so the body is one `Status`.
    ServiceError(Status),
}

impl CommandReply {
    /// The command was decided and its events appended.
    pub fn decided(result: WasmCommandSuccess) -> Self {
        let (position, events) = result.into_parts();
        Self::decided_batch(position, events)
    }

    fn decided_batch(position: StreamPosition, events: Vec<Event>) -> Self {
        Self {
            body: ReplyBody::Response(v1::DecideResponse {
                stream_position: position.as_u64(),
                events: events.into_iter().map(decided_event).collect(),
            }),
            decision: DecisionOutcome::Decided,
        }
    }

    /// The module answered no.
    ///
    /// A service error, like every outcome but an acceptance: the method's
    /// response type describes what was decided and appended, and a refusal
    /// decided nothing and appended nothing. The code space it reports under is
    /// the module's rather than the host's, which is the whole of what makes it
    /// different from a fault.
    pub fn rejected(module: &ModuleName, diagnostic: &GuestCommandDiagnostic) -> Self {
        Self::service_error(
            DecisionOutcome::Rejected,
            status::rejected(
                module.as_str(),
                &diagnostic.code,
                diagnostic.message.clone(),
                &diagnostic.details,
            ),
        )
    }

    /// No activated module claims the command type the subject named.
    pub fn unroutable(error: &dyn StdError) -> Self {
        Self::faulted(FaultClass::Unroutable, error)
    }

    /// The subject or the headers could not be read as a command at all.
    pub fn invalid_request(error: &dyn StdError) -> Self {
        Self::faulted(FaultClass::InvalidRequest, error)
    }

    /// The host broke one of its own invariants, so neither the guest nor
    /// storage is answerable for the failure.
    pub fn internal(error: &dyn StdError) -> Self {
        Self::faulted(FaultClass::Internal, error)
    }

    /// The subject named no principal, so the request was refused before
    /// anything in it was read.
    pub fn unauthenticated(error: &dyn StdError) -> Self {
        Self::service_error(DecisionOutcome::Denied, status::unauthenticated(error))
    }

    /// Maps the runtime's error taxonomy onto the reply, per ADR#0057 section 5.
    ///
    /// The module is named because a rejection's code space belongs to it: the
    /// host reports that code under the module's domain rather than under its
    /// own, so two modules choosing the same code stay distinguishable.
    pub fn from_command_error<ReadSnapshotError, ReadStreamError, AppendStreamError>(
        module: &ModuleName,
        error: &WasmCommandError<ReadSnapshotError, ReadStreamError, AppendStreamError>,
    ) -> Self
    where
        ReadSnapshotError: StdError + 'static,
        ReadStreamError: StdError + 'static,
        AppendStreamError: StdError + 'static,
    {
        let guest_fault = |code: &str, details: &[(String, String)]| {
            Self::service_error(
                DecisionOutcome::Faulted,
                status::guest_faulted(error.to_string(), code, details),
            )
        };
        match error {
            WasmCommandError::Rejected(command) => Self::rejected(module, command),
            WasmCommandError::Overloaded(overloaded) => {
                Self::service_error(DecisionOutcome::Shed, status::shed(*overloaded))
            }
            WasmCommandError::Unauthorized(unauthorized) => {
                Self::service_error(DecisionOutcome::Denied, status::denied(unauthorized))
            }
            WasmCommandError::PreconditionConflict(_) => Self::faulted(FaultClass::UnsatisfiablePrecondition, error),
            // A concurrent writer won the race. Reaching for it through the
            // append error's chain rather than the variant, because the store
            // reports it as one storage failure among many and only the cause
            // tells a retryable conflict apart from a broken JetStream.
            WasmCommandError::Append(append) if carries_write_conflict(append) => {
                Self::faulted(FaultClass::Conflict, error)
            }
            WasmCommandError::Faulted(command) | WasmCommandError::StreamId(command) => {
                guest_fault(&command.code, &command.details)
            }
            WasmCommandError::InvalidSnapshot(restore) => guest_fault(restore.code(), &restore.diagnostic().details),
            WasmCommandError::Evolve(evolve) => guest_fault(evolve.code(), &evolve.diagnostic().details),
            WasmCommandError::Trap(_) | WasmCommandError::EmptyDecision | WasmCommandError::Instantiate(_) => {
                Self::faulted(FaultClass::Guest, error)
            }
            WasmCommandError::DeadlineExceeded(_) => Self::faulted(FaultClass::DeadlineExceeded, error),
            WasmCommandError::ReadSnapshot(_) | WasmCommandError::ReadStream(_) | WasmCommandError::Append(_) => {
                Self::faulted(FaultClass::Storage, error)
            }
            WasmCommandError::ReplayLimitExceeded(_)
            | WasmCommandError::SnapshotAheadOfStream(_)
            | WasmCommandError::ReadAfterOverflow(_)
            | WasmCommandError::Blocking(_) => Self::faulted(FaultClass::Internal, error),
        }
    }

    /// The discriminant this reply reports, shared with the decider's telemetry.
    ///
    /// Telemetry only. What a caller reads is the presence of the micro error
    /// header, per ADR#0016, and never a discriminant the host also publishes.
    pub const fn decision(&self) -> DecisionOutcome {
        self.decision
    }

    /// The `Status` that makes this reply a service error, if it is one.
    ///
    /// `Some` is exactly the condition for setting `Nats-Service-Error-Code`,
    /// so the header and the body cannot disagree about which reply this is.
    pub const fn service_error_status(&self) -> Option<&Status> {
        match &self.body {
            ReplyBody::ServiceError(status) => Some(status),
            ReplyBody::Response(_) => None,
        }
    }

    /// The method's response, if the command was accepted.
    pub const fn response(&self) -> Option<&v1::DecideResponse> {
        match &self.body {
            ReplyBody::Response(response) => Some(response),
            ReplyBody::ServiceError(_) => None,
        }
    }

    /// Encodes the reply body for the wire.
    pub fn encode(&self) -> Vec<u8> {
        match &self.body {
            ReplyBody::Response(response) => response.encode_to_vec(),
            ReplyBody::ServiceError(status) => status.encode_to_vec(),
        }
    }

    fn faulted(class: FaultClass, error: &dyn StdError) -> Self {
        Self::service_error(DecisionOutcome::Faulted, status::faulted(class, error))
    }

    fn service_error(decision: DecisionOutcome, status: Status) -> Self {
        Self {
            body: ReplyBody::ServiceError(status),
            decision,
        }
    }
}

/// Carries one appended event back to the caller that submitted the command.
///
/// The stream stores the bare protobuf full name in its `Trogon-Event-Type`
/// header while `Any` requires the `type.googleapis.com/` prefix, so the prefix
/// is applied here and nowhere else.
fn decided_event(event: Event) -> v1::DecidedEvent {
    v1::DecidedEvent {
        id: event.id.to_string(),
        event: MessageField::some(Any {
            type_url: format!("{TYPE_URL_PREFIX}{}", event.r#type),
            value: event.content.into(),
            ..Any::default()
        }),
    }
}

fn carries_write_conflict(error: &(dyn StdError + 'static)) -> bool {
    let mut source = Some(error);
    while let Some(error) = source {
        if error.is::<OptimisticConcurrencyConflictError>() {
            return true;
        }
        source = error.source();
    }
    false
}

#[cfg(test)]
mod tests;
