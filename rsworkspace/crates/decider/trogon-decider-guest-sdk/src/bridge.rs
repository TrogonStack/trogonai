use std::error::Error as _;

use trogon_decider::{
    Decider, DecisionError, EventData, EventDecode, EventEncode, EventType, Evolve, EvolveError, TerminalOutcome,
    evaluate_decision,
};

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

/// Wire projection of a domain error: the `code`/`message`/`details` the WIT `domain-error`
/// record carries. Produced from a typed [`BridgeError`] at the boundary, never built from a
/// stringified source mid-pipeline.
///
/// `details` carries the error's `#[source]` chain below `message` as ordered `("cause.N",
/// text)` pairs, so causes `message`'s single `Display` line would otherwise erase crossing the
/// WIT boundary remain available in structured form.
pub struct DomainErrorParts {
    /// Stable, machine-readable rejection code (see [`BridgeError::code`]).
    pub code: String,
    /// The error's rendered `Display` text.
    pub message: String,
    /// The error's `#[source]` chain below `message`, as ordered `("cause.N", text)` pairs (see
    /// [`causal_chain`]).
    pub details: Vec<(String, String)>,
}

/// Constructs a caller's own decide-error type from [`DomainErrorParts`], routing business-rule
/// rejections and processing failures to two different constructors (see [`into_decide_error`]
/// for how [`BridgeError::is_rejection`] selects between them).
pub trait DecideErrorView {
    /// Builds the caller's error type for a business-rule rejection raised by `decide`.
    fn rejected(parts: DomainErrorParts) -> Self;
    /// Builds the caller's error type for any other processing failure in the bridge pipeline.
    fn faulted(parts: DomainErrorParts) -> Self;
}

/// Typed failures raised while bridging a [`Decider`] across the WASM boundary.
///
/// Each variant maps to a stable wire `code`. The human-readable `message` is rendered from
/// `Display` only when projecting into [`DomainErrorParts`] at the WIT boundary.
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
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
    /// The persisted frame, schema, or encoded payload could not be read.
    #[error("failed to decode snapshot: {0}")]
    SnapshotDecode(#[source] crate::SnapshotDecodeError),
    /// The decoded snapshot violates a state invariant.
    #[error("invalid snapshot state: {0}")]
    InvalidSnapshot(#[source] Box<dyn std::error::Error>),
    /// A stored event envelope's payload failed to decode during replay.
    #[error("failed to decode event: {0}")]
    EventDecode(#[source] Box<dyn std::error::Error>),
    /// State evolution failed while folding a decoded event into state.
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

impl BridgeError {
    fn code(&self) -> &str {
        match self {
            Self::UnknownCommandType { .. } | Self::CommandDecode(_) | Self::CommandConvert(_) => "invalid-command",
            Self::EventDecode(_) => "decode-failed",
            Self::SnapshotDecode(_) => "snapshot-decode-failed",
            Self::InvalidSnapshot(_) => "invalid-snapshot-state",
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

impl From<BridgeError> for DomainErrorParts {
    fn from(error: BridgeError) -> Self {
        let details = causal_chain(error.source());
        Self {
            code: error.code().to_string(),
            message: error.to_string(),
            details,
        }
    }
}

/// Flattens a `#[source]` chain into ordered `("cause.N", text)` pairs, starting one level
/// below the error whose `Display` already produced [`DomainErrorParts::message`].
fn causal_chain(mut source: Option<&(dyn std::error::Error + 'static)>) -> Vec<(String, String)> {
    let mut details = Vec::new();
    let mut depth = 0usize;
    while let Some(error) = source {
        details.push((format!("cause.{depth}"), error.to_string()));
        source = error.source();
        depth += 1;
    }
    details
}

/// Project a [`BridgeError`] into a caller-facing error built from [`DomainErrorParts`].
fn into_view<E: From<DomainErrorParts>>(error: BridgeError) -> E {
    DomainErrorParts::from(error).into()
}

/// Project a [`BridgeError`] into a [`DecideErrorView`], routing business rejections to
/// `rejected` and every processing failure to `faulted`.
fn into_decide_error<D: DecideErrorView>(error: BridgeError) -> D {
    if error.is_rejection() {
        D::rejected(error.into())
    } else {
        D::faulted(error.into())
    }
}

/// Restore a checked state. Only an absent snapshot permits starting from the initial state.
pub fn load_or_initial<S>(snapshot: Option<&[u8]>, schema_version: &str) -> Result<S, BridgeError>
where
    S: Default + trogon_decider::StateSnapshot,
    S::Payload: buffa::Message,
    trogon_decider::SnapshotRestoreError<S>: std::error::Error + 'static,
{
    let Some(bytes) = snapshot else {
        return Ok(S::default());
    };
    let payload =
        crate::snapshot::decode_snapshot::<S::Payload>(bytes, schema_version).map_err(BridgeError::SnapshotDecode)?;
    S::try_from(payload).map_err(|error| BridgeError::InvalidSnapshot(Box::new(error)))
}

/// Wire-agnostic bag of an event's type name and encoded payload bytes, the encoded-event
/// counterpart to [`DomainErrorParts`]. A caller's own event-envelope type is built
/// `From<AnyEnvelopeParts>`.
pub struct AnyEnvelopeParts {
    /// The event's persistent type name.
    pub type_url: String,
    /// The event's encoded wire payload.
    pub payload: Vec<u8>,
}

/// Decodes and converts an incoming command envelope into the caller's typed command `Cmd`,
/// checking the envelope's type URL first and returning the caller's error type `E` (built via
/// [`DomainErrorParts`]) on any failure.
pub fn decode_command<Env, Proto, Cmd, E>(expected_type_url: &str, envelope: Env) -> Result<Cmd, E>
where
    Env: CommandEnvelopeView,
    Proto: buffa::Message,
    Cmd: TryFrom<Proto, Error: std::error::Error + 'static>,
    E: From<DomainErrorParts>,
{
    if envelope.command_type() != expected_type_url {
        return Err(into_view(BridgeError::UnknownCommandType {
            actual: envelope.command_type().to_string(),
        }));
    }

    let proto = <Proto as buffa::Message>::decode_from_slice(envelope.command_payload())
        .map_err(|source| into_view(BridgeError::CommandDecode(Box::new(source))))?;

    Cmd::try_from(proto).map_err(|source| into_view(BridgeError::CommandConvert(Box::new(source))))
}

/// Decodes one stored event envelope and folds it into state via [`Evolve`]. Envelopes
/// whose event type isn't recognized by this decider's event set are skipped (not errored),
/// mirroring the native runtime's replay behavior so WASM and native replay fold the same stream
/// to the same state.
#[allow(
    clippy::disallowed_methods,
    reason = "decider guest bridge dispatch path; the disallowed_methods rule targets test code calling decide/evolve directly"
)]
pub fn evolve_one<C, E, A>(state: C::State, envelope: A) -> Result<C::State, E>
where
    C: Decider,
    EvolveError<C>: 'static,
    C::Event: EventDecode,
    A: AnyEnvelopeView,
    E: From<DomainErrorParts>,
{
    let Some(event) = C::Event::decode(EventData::new(envelope.event_type(), envelope.event_payload()))
        .map_err(|source| into_view(BridgeError::EventDecode(Box::new(source))))?
    else {
        return Ok(state);
    };

    state
        .evolve(&event)
        .map_err(|source| into_view(BridgeError::Evolve(Box::new(source))))
}

/// Project a [`DecisionError`] into a [`BridgeError`], mirroring the native runtime's
/// handling of the same failure type in `append_decision`.
fn map_decision_failure<C>(failure: DecisionError<C::DecideError, EvolveError<C>, TerminalOutcome<C>>) -> BridgeError
where
    C: Decider<DecideError: 'static>,
    EvolveError<C>: 'static,
{
    match failure {
        DecisionError::Terminal(_) => BridgeError::Terminal,
        DecisionError::Rejected(source) => BridgeError::Rejected {
            source: Box::new(source),
        },
        DecisionError::Evolve(source) => BridgeError::Evolve(Box::new(source)),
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
    let payload =
        EventEncode::encode(&event).map_err(|source| into_decide_error(BridgeError::EventEncode(Box::new(source))))?;
    Ok(AnyEnvelopeParts {
        type_url: EventType::event_type(&event)
            .map_err(|source| into_decide_error(BridgeError::EventTypeResolve(Box::new(source))))?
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
