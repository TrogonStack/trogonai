use trogon_decider::{
    Decider, DecisionError, EventData, EventDecode, EventEncode, EventType, Evolve, EvolveError, TerminalOutcome,
    evaluate_decision,
};

use crate::{ErrorDetails, ReplayError};

/// Abstraction over whatever concrete WIT-generated command-envelope type a guest's generated
/// bindings produce, so the bridge functions in this module stay generic over the exact struct
/// shape.
pub trait CommandEnvelopeView {
    /// The envelope's persistent command-type string, used to dispatch to the right decoder.
    fn command_type(&self) -> &str;
    /// The raw, still-encoded command payload bytes.
    fn command_payload(&self) -> &[u8];
}

/// Abstraction over whatever concrete WIT-generated stored-event envelope type a guest's
/// generated bindings produce, mirroring the WIT `any-envelope` record (`%type`/`payload`).
pub trait AnyEnvelopeView {
    /// The stored event's persistent event-type string, used to dispatch to the right decoder.
    fn event_type(&self) -> &str;
    /// The raw, still-encoded event payload bytes.
    fn event_payload(&self) -> &[u8];
}

/// Command diagnostics for the native runner and the WIT `command-diagnostic` record.
/// The module owns its rejection codes. Restoration and replay have separate typed errors.
pub struct CommandDiagnosticParts {
    /// Stable command error code.
    pub code: String,
    /// Human-readable message and ordered causes.
    pub diagnostic: ErrorDetails,
}

/// Projects a command failure into the caller's `decide-error` variant.
pub trait DecideErrorView {
    /// Builds the caller's error type for a business-rule rejection raised by `decide`.
    fn rejected(parts: CommandDiagnosticParts) -> Self;
    /// Builds the caller's error type for any other processing failure in the bridge pipeline.
    fn faulted(parts: CommandDiagnosticParts) -> Self;
}

/// Failures while resolving or deciding a command.
///
/// Each variant maps to a stable wire `code`. The human-readable `message` is rendered from
/// `Display` only when projecting into [`CommandDiagnosticParts`] at the WIT boundary.
#[derive(Debug, thiserror::Error)]
pub enum CommandBridgeError {
    /// The incoming command envelope's type URL did not match this decider's expected command
    /// type.
    #[error("unknown command type '{actual}'")]
    UnknownCommandType {
        /// The type URL actually carried by the envelope.
        actual: String,
    },
    /// The command envelope's payload failed to decode as the expected protobuf/`buffa`
    /// message.
    #[error("failed to decode command payload: {0}")]
    CommandDecode(#[source] Box<dyn std::error::Error>),
    /// The decoded protobuf command failed `TryFrom` conversion into the decider's typed
    /// command.
    #[error("failed to convert command: {0}")]
    CommandConvert(#[source] Box<dyn std::error::Error>),
    /// A proposed event could not be applied during the decision.
    #[error("failed to evolve state: {0}")]
    Evolve(#[source] Box<dyn std::error::Error>),
    /// Admission failed. The domain outcome does not cross the guest boundary.
    #[error("stream already terminal")]
    Terminal,
    /// A business-rule rejection raised by `decide`.
    #[error("{source}")]
    Rejected {
        /// The original error returned by `decide`.
        #[source]
        source: Box<dyn std::error::Error>,
    },
    /// An event produced by `decide` failed to encode to its wire payload.
    #[error("failed to encode event: {0}")]
    EventEncode(#[source] Box<dyn std::error::Error>),
    /// An event produced by `decide` failed to resolve its persistent event-type string.
    #[error("failed to resolve event type: {0}")]
    EventTypeResolve(#[source] Box<dyn std::error::Error>),
}

impl CommandBridgeError {
    fn code(&self) -> &str {
        match self {
            Self::UnknownCommandType { .. } | Self::CommandDecode(_) | Self::CommandConvert(_) => "invalid-command",
            Self::Evolve(_) => "evolve-failed",
            Self::Terminal => "already-terminal",
            Self::Rejected { .. } => "rejected",
            Self::EventEncode(_) | Self::EventTypeResolve(_) => "encode-failed",
        }
    }

    fn is_rejection(&self) -> bool {
        matches!(self, Self::Terminal | Self::Rejected { .. })
    }
}

impl From<CommandBridgeError> for CommandDiagnosticParts {
    fn from(error: CommandBridgeError) -> Self {
        Self {
            code: error.code().to_owned(),
            diagnostic: ErrorDetails::from_error(&error),
        }
    }
}

/// Project a [`CommandBridgeError`] into a caller-facing error built from [`CommandDiagnosticParts`].
fn into_view<E: From<CommandDiagnosticParts>>(error: CommandBridgeError) -> E {
    CommandDiagnosticParts::from(error).into()
}

/// Project a [`CommandBridgeError`] into a [`DecideErrorView`], routing business rejections to
/// `rejected` and every processing failure to `faulted`.
fn into_decide_error<D: DecideErrorView>(error: CommandBridgeError) -> D {
    if error.is_rejection() {
        D::rejected(error.into())
    } else {
        D::faulted(error.into())
    }
}

/// Wire-agnostic bag of an event's type name and encoded payload bytes, the encoded-event
/// counterpart to [`CommandDiagnosticParts`]. A caller's own event-envelope type is built
/// `From<AnyEnvelopeParts>`.
pub struct AnyEnvelopeParts {
    /// The event's persistent type name.
    pub type_url: String,
    /// The event's encoded wire payload.
    pub payload: Vec<u8>,
}

/// Decodes and converts an incoming command envelope into the caller's typed command `Cmd`,
/// checking the envelope's type URL first and returning the caller's error type `E` (built via
/// [`CommandDiagnosticParts`]) on any failure.
pub fn decode_command<Env, Proto, Cmd, E>(expected_type_url: &str, envelope: Env) -> Result<Cmd, E>
where
    Env: CommandEnvelopeView,
    Proto: buffa::Message,
    Cmd: TryFrom<Proto, Error: std::error::Error + 'static>,
    E: From<CommandDiagnosticParts>,
{
    if envelope.command_type() != expected_type_url {
        return Err(into_view(CommandBridgeError::UnknownCommandType {
            actual: envelope.command_type().to_string(),
        }));
    }

    let proto = <Proto as buffa::Message>::decode_from_slice(envelope.command_payload())
        .map_err(|source| into_view(CommandBridgeError::CommandDecode(Box::new(source))))?;

    Cmd::try_from(proto).map_err(|source| into_view(CommandBridgeError::CommandConvert(Box::new(source))))
}

/// Decodes one stored event envelope and folds it into state via [`Evolve`]. Envelopes
/// whose event type isn't recognized by this decider's event set are skipped (not errored),
/// mirroring the native runtime's replay behavior so WASM and native replay fold the same stream
/// to the same state.
#[allow(
    clippy::disallowed_methods,
    reason = "decider guest bridge dispatch path; the disallowed_methods rule targets test code calling decide/evolve directly"
)]
pub fn evolve_one<C, A>(state: C::State, envelope: A) -> Result<C::State, ReplayError>
where
    C: Decider,
    EvolveError<C>: 'static,
    C::Event: EventDecode,
    A: AnyEnvelopeView,
{
    let Some(event) = C::Event::decode(EventData::new(envelope.event_type(), envelope.event_payload()))
        .map_err(|source| ReplayError::DecodeFailed(Box::new(source)))?
    else {
        return Ok(state);
    };

    state
        .evolve(&event)
        .map_err(|source| ReplayError::InvalidTransition(Box::new(source)))
}

/// Project a [`DecisionError`] into a [`CommandBridgeError`], mirroring the native runtime's
/// handling of the same failure type in `append_decision`.
fn map_decision_failure<C>(
    failure: DecisionError<C::DecideError, EvolveError<C>, TerminalOutcome<C>>,
) -> CommandBridgeError
where
    C: Decider<DecideError: 'static>,
    EvolveError<C>: 'static,
{
    match failure {
        DecisionError::Terminal(_) => CommandBridgeError::Terminal,
        DecisionError::Rejected(source) => CommandBridgeError::Rejected {
            source: Box::new(source),
        },
        DecisionError::Evolve(source) => CommandBridgeError::Evolve(Box::new(source)),
    }
}

/// Decides and evolves a command through the same [`evaluate_decision`] path the native
/// runtime uses, so a [`Decision::Act`](trogon_decider::Decision::Act) plan's steps observe
/// exactly the state they would observe natively. Returns the resulting state only after
/// the entire event batch encodes successfully.
#[allow(
    clippy::disallowed_methods,
    reason = "decider guest bridge dispatch path; the disallowed_methods rule targets test code calling decide/evolve directly"
)]
pub fn decide_command<C, D, A>(command: &C, state: C::State) -> Result<(C::State, Vec<A>), D>
where
    C: Decider<DecideError: 'static>,
    EvolveError<C>: 'static,
    C::Event: EventEncode + EventType,
    A: From<AnyEnvelopeParts>,
    D: DecideErrorView,
{
    let (state, events) = evaluate_decision::<C>(state, command)
        .map_err(|failure| into_decide_error(map_decision_failure::<C>(failure)))?;

    // `Events::try_map` preserves the non-empty guarantee the WIT `decide`
    // contract requires, so the returned list is non-empty by construction.
    let encoded = events.try_map(encode_event_envelope::<C::Event, A, D>)?;
    Ok((state, encoded.into_vec()))
}

fn encode_event_envelope<E, A, D>(event: E) -> Result<A, D>
where
    E: EventEncode + EventType,
    A: From<AnyEnvelopeParts>,
    D: DecideErrorView,
{
    let payload = EventEncode::encode(&event)
        .map_err(|source| into_decide_error(CommandBridgeError::EventEncode(Box::new(source))))?;
    Ok(AnyEnvelopeParts {
        type_url: EventType::event_type(&event)
            .map_err(|source| into_decide_error(CommandBridgeError::EventTypeResolve(Box::new(source))))?
            .to_string(),
        payload,
    }
    .into())
}

/// Projects the native [`trogon_decider::WritePrecondition`] into the guest-side
/// [`WritePreconditionTag`].
pub fn map_write_precondition(value: trogon_decider::WritePrecondition) -> WritePreconditionTag {
    match value {
        trogon_decider::WritePrecondition::StreamUnchanged => WritePreconditionTag::StreamUnchanged,
        trogon_decider::WritePrecondition::NoStream => WritePreconditionTag::NoStream,
        trogon_decider::WritePrecondition::StreamExists => WritePreconditionTag::StreamExists,
        trogon_decider::WritePrecondition::Any => WritePreconditionTag::Any,
    }
}

/// Guest-side mirror of [`trogon_decider::WritePrecondition`].
///
/// This crate compiles once, generically, before any concrete decider's WIT bindings exist, so
/// it cannot name the WIT-generated `write-precondition` variant that `wit_bindgen::generate!`
/// produces per-crate inside `trogon-decider-guest-macros`. Callers convert this tag into their
/// own generated `WritePrecondition` type (see `map_write_precondition_tag` in
/// `trogon-decider-guest-macros`).
pub enum WritePreconditionTag {
    /// The stream must still be exactly as replay observed it.
    StreamUnchanged,
    /// The stream must not yet exist.
    NoStream,
    /// The stream must already exist.
    StreamExists,
    /// No constraint on the stream's current state.
    Any,
}

/// Projects the native [`trogon_decider::SnapshotCadence`] into the guest-side
/// [`SnapshotPolicyTag`].
///
/// The WIT `frequency` case carries a plain `u64`, so a cadence that never snapshots crosses as
/// [`SnapshotPolicyTag::NoSnapshot`] rather than as a zero frequency.
pub fn map_snapshot_cadence(value: trogon_decider::SnapshotCadence) -> SnapshotPolicyTag {
    match value.frequency() {
        None => SnapshotPolicyTag::NoSnapshot,
        Some(frequency) => SnapshotPolicyTag::Frequency(frequency.get()),
    }
}

/// Guest-side mirror of the WIT `snapshot-policy` variant.
///
/// Carries the same per-crate binding constraint as [`WritePreconditionTag`]: callers convert it
/// into their generated `SnapshotPolicy` type (see `map_snapshot_policy_tag` in
/// `trogon-decider-guest-macros`).
pub enum SnapshotPolicyTag {
    /// The host never snapshots this command's state.
    NoSnapshot,
    /// The host snapshots once this many events accumulate since the last snapshot.
    Frequency(u64),
}

#[cfg(test)]
mod tests;
