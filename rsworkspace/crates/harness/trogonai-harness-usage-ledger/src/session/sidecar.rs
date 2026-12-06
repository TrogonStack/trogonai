//! The richer account of what a session spent, kept beside the session.
//!
//! Agreeing is the whole job, and it is done by refusing to believe the richer
//! file about anything the frozen one is authoritative for. The frozen ledger
//! decides what was billed. The sidecar may only add what the frozen shape
//! cannot carry: reasoning counts, request counts, when a pending generation was
//! last seen, and the recovery state that says something is still owed. If the
//! two disagree about billing at all, the sidecar is set aside and the session
//! is marked as having a gap in its account rather than being corrected.
//!
//! A gap is also marked when the sidecar is missing or unreadable, and for the
//! same reason: a session whose sequence has moved past its first invocation has
//! been billed for something, and rich state that is absent is indistinguishable
//! from a rollback binary having billed without writing the sidecar. Reports
//! that include the window say so instead of quietly under-reporting it.
//!
//! The file itself is one of the session's own: it is reached through the
//! session's directory handle rather than by building a path, it is confirmed
//! to be the runtime's own file before it is read, and it is replaced whole or not at
//! all. The agreement itself stays pure, so it can be tested without a
//! filesystem.

pub use crate::session::constants::{MAX_SIDECAR_BYTES, SIDECAR_FILE};
use serde_json::Value;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{DurableError, HostFailureError, LeafName, PrivateStore};
use trogonai_harness_types::time::UnixMillis;

use super::TRACE_SCOPE;
use crate::report::{Incident, IncidentKind};
use crate::session::usage::{
    Shape, Snapshot, SnapshotError, append_incident, billing_projection_eql, parse_snapshot_value,
    rollback_projection_eql, write_snapshot,
};

/// What happened when the sidecar was consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// There was no sidecar.
    Missing,
    /// The frozen ledger now carries what the sidecar knew.
    Restored,
    /// There was a sidecar and it was not readable as one.
    Invalid,
    /// The sidecar disagreed with the frozen ledger about billing.
    Mismatched,
}

/// What reading the sidecar's file produced, before anything is made of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Captured {
    /// No file was there.
    Missing,
    /// A file was there and could not be trusted.
    Invalid(Unreadable),
    /// The bytes that were read.
    Encoded(Vec<u8>),
}

/// Why a sidecar's file could not be trusted enough to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreadable {
    /// The host refused to look.
    Host(HostFailureError),
    /// The name was not a lone private file.
    UnsafeInitialShape,
    /// The file was empty.
    Empty,
    /// The file was larger than a sidecar may be.
    Oversized,
    /// The opened handle was not a lone private file.
    UnsafeVerifiedShape,
    /// The file changed size between being looked at and being opened.
    ChangedDuringOpen,
}

impl Unreadable {
    /// The one word a trace line calls this by.
    #[must_use]
    pub const fn reason(&self) -> &'static str {
        match self {
            Self::Host(failure) => failure.name(),
            Self::UnsafeInitialShape => "unsafe_initial_shape",
            Self::Empty => "empty",
            Self::Oversized => "oversized",
            Self::UnsafeVerifiedShape => "unsafe_verified_shape",
            Self::ChangedDuringOpen => "changed_during_open",
        }
    }

    /// Whether what is there is damaged accounting rather than storage that is not safe to read.
    const fn is_recoverable(&self) -> bool {
        matches!(self, Self::Empty | Self::Oversized)
    }
}

/// Why a sidecar is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SidecarError {
    /// The encoded form is empty, or larger than a sidecar may be.
    #[error("a usage sidecar is not the size one may be")]
    WrongSize,
    /// What was stored is not a sidecar.
    #[error("what was stored is not a usage sidecar")]
    Invalid,
    /// The snapshot inside it is not a snapshot.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
}

/// Why a sidecar could not be written down.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// What was to be written is not a sidecar.
    #[error(transparent)]
    Sidecar(#[from] SidecarError),
    /// The session directory would not take it.
    #[error(transparent)]
    Durable(#[from] DurableError),
}

impl WriteError {
    /// The name a trace line calls this by.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Sidecar(error) => error.label(),
            Self::Durable(error) => error.name(),
        }
    }
}

impl SidecarError {
    /// The name a trace line calls this by.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::WrongSize | Self::Invalid => "InvalidUsageSidecar",
            Self::Snapshot(_) => "InvalidUsageSnapshot",
        }
    }
}

/// Why a sidecar's bytes could not be turned into a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LoadCapturedError {
    /// What was stored is not a sidecar.
    #[error("what was stored is not a usage sidecar")]
    InvalidUsageSidecar,
    /// The sidecar names another session.
    #[error("the sidecar names another session")]
    UsageSidecarSessionMismatch,
}

impl LoadCapturedError {
    /// The name a trace line calls this by.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::InvalidUsageSidecar => "InvalidUsageSidecar",
            Self::UsageSidecarSessionMismatch => "UsageSidecarSessionMismatch",
        }
    }
}

/// Why accounting-only recovery could not classify a sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecoverableCorruptionError {
    /// What was stored is not a sidecar.
    #[error("what was stored is not a usage sidecar")]
    InvalidUsageSidecar,
    /// The sidecar names another session.
    #[error("the sidecar names another session")]
    UsageSidecarSessionMismatch,
    /// The snapshot schema inside the sidecar is not one the runtime supports.
    #[error("the sidecar snapshot schema is not one trogonai supports")]
    UnsupportedUsageSidecar,
}

/// Why a conversation could not be admitted from its sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LoadConversationError {
    /// What was stored is not a sidecar, or the storage is not safe to read.
    #[error("what was stored is not a usage sidecar")]
    InvalidUsageSidecar,
    /// The ledger could not record that accounting is incomplete.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
}

/// A sidecar that was read.
#[derive(Debug, Clone, PartialEq)]
struct Decoded {
    session_id: String,
    snapshot: Snapshot,
}

/// Writes a sidecar's contents.
///
/// # Errors
///
/// [`SidecarError::Snapshot`] when the snapshot contradicts itself, and
/// [`SidecarError::WrongSize`] when what it encodes to is larger than a sidecar
/// may be.
pub fn encode(session_id: &str, snapshot: &Snapshot) -> Result<String, SidecarError> {
    let mut encoded = String::from("{\"schema_version\":1,\"session_id\":");
    encoded.push_str(&Value::String(session_id.to_owned()).to_string());
    encoded.push_str(",\"snapshot\":");
    write_snapshot(&mut encoded, snapshot, Shape::Rich)?;
    encoded.push('}');
    if encoded.len() > MAX_SIDECAR_BYTES {
        return Err(SidecarError::WrongSize);
    }
    Ok(encoded)
}

/// Whether an already-encoded sidecar is one that may be written down.
///
/// # Errors
///
/// [`SidecarError::WrongSize`] for an empty or oversized encoding. Writing it
/// is the caller's, because writing needs a filesystem.
pub const fn check_encoded(encoded: &str) -> Result<(), SidecarError> {
    if encoded.is_empty() || encoded.len() > MAX_SIDECAR_BYTES {
        return Err(SidecarError::WrongSize);
    }
    Ok(())
}

/// Agrees a session's frozen ledger with what its sidecar knew.
///
/// `durable` is the ledger read out of the session itself, and it is the
/// authority on billing. `continuity_at_ms` is the moment a gap would be
/// recorded at, which is used only if one has to be.
///
/// # Errors
///
/// [`SnapshotError`] when recording a continuity gap does not fit.
pub fn restore_captured(
    tracer: &Tracer,
    captured: &Captured,
    session_id: &str,
    continuity_at_ms: i64,
    durable: &mut Snapshot,
) -> Result<RestoreOutcome, SnapshotError> {
    let read = match captured {
        Captured::Missing => Err(RestoreOutcome::Missing),
        Captured::Invalid(unreadable) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=usage_sidecar_invalid reason={}",
                unreadable.reason()
            );
            Err(RestoreOutcome::Invalid)
        }
        Captured::Encoded(bytes) => match decode(bytes) {
            Err(error) => {
                trace_invalid(tracer, error.label());
                Err(RestoreOutcome::Invalid)
            }
            Ok(decoded) if decoded.session_id != session_id => {
                trace_invalid(tracer, LoadCapturedError::UsageSidecarSessionMismatch.label());
                Err(RestoreOutcome::Invalid)
            }
            Ok(decoded) => Ok(decoded.snapshot),
        },
    };
    let mut rich = match read {
        Ok(rich) => rich,
        Err(outcome) => {
            mark_continuity_gap(durable, continuity_at_ms)?;
            return Ok(outcome);
        }
    };

    if !billing_projection_eql(durable, &rich) {
        carry_recovery_state(durable, &mut rich);
        mark_continuity_gap(durable, continuity_at_ms)?;
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event=usage_sidecar_mismatched reason=billing_projection_changed"
        );
        return Ok(RestoreOutcome::Mismatched);
    }

    if rollback_projection_eql(durable, &rich) {
        *durable = rich;
        return Ok(RestoreOutcome::Restored);
    }
    // Take from the sidecar only what the frozen shape cannot carry.
    if let Some(tokens) = durable.tokens.with_reasoning(rich.tokens.reasoning()) {
        durable.tokens = tokens;
    }
    durable.request_count = rich.request_count;
    for (target, source) in durable.models.iter_mut().zip(&rich.models) {
        if let Some(tokens) = target.tokens.with_reasoning(source.tokens.reasoning()) {
            target.tokens = tokens;
        }
        target.request_count = source.request_count;
    }
    for (target, source) in durable.pending.iter_mut().zip(&rich.pending) {
        target.observed_at = source.observed_at;
    }
    carry_recovery_state(durable, &mut rich);
    Ok(RestoreOutcome::Restored)
}

/// Records that part of this session's account cannot be vouched for, once it has billed anything.
fn mark_continuity_gap(durable: &mut Snapshot, continuity_at_ms: i64) -> Result<(), SnapshotError> {
    if durable.next_sequence.get() <= 1 {
        return Ok(());
    }
    append_continuity_gap(&mut durable.incidents, continuity_at_ms)
}

fn append_continuity_gap(incidents: &mut Vec<Incident>, continuity_at_ms: i64) -> Result<(), SnapshotError> {
    let incident = Incident {
        occurred_at: UnixMillis::new(continuity_at_ms.max(0)),
        kind: IncidentKind::Incomplete,
    };
    append_incident(incidents, incident)
}

/// Moves across what says something is still owed, when nothing here says so.
fn carry_recovery_state(durable: &mut Snapshot, rich: &mut Snapshot) {
    if durable.publication_backlog.is_empty() {
        durable.publication_backlog = std::mem::take(&mut rich.publication_backlog);
    }
    if durable.incidents.is_empty() {
        durable.incidents = std::mem::take(&mut rich.incidents);
    }
}

/// Reads a sidecar's bytes.
fn decode(bytes: &[u8]) -> Result<Decoded, SidecarError> {
    if bytes.is_empty() || bytes.len() > MAX_SIDECAR_BYTES {
        return Err(SidecarError::WrongSize);
    }
    let parsed: Value = serde_json::from_slice(bytes).map_err(|_| SidecarError::Invalid)?;
    let object = parsed
        .as_object()
        .filter(|object| object.len() == 3)
        .ok_or(SidecarError::Invalid)?;
    let session_id = object
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let snapshot = object.get("snapshot").filter(|snapshot| {
        snapshot
            .as_object()
            .is_some_and(|fields| fields.contains_key("schema_version"))
    });
    let (Some(1), Some(session_id), Some(snapshot)) = (
        object.get("schema_version").and_then(Value::as_i64),
        session_id,
        snapshot,
    ) else {
        return Err(SidecarError::Invalid);
    };
    Ok(Decoded {
        session_id: session_id.to_owned(),
        snapshot: parse_snapshot_value(snapshot)?,
    })
}

fn trace_invalid(tracer: &Tracer, error: &str) {
    trace_log!(tracer, TRACE_SCOPE, "event=usage_sidecar_invalid err={error}");
}

/// Writes what a session spent to the file beside it.
///
/// # Errors
///
/// [`WriteError::Sidecar`] when the snapshot does not encode to a sidecar, and
/// [`WriteError::Durable`] when the session directory would not take it.
pub async fn write(session_dir: &PrivateStore, session_id: &str, snapshot: &Snapshot) -> Result<(), WriteError> {
    write_encoded(session_dir, &encode(session_id, snapshot)?).await
}

/// Writes an already-encoded sidecar, all of it or none of it.
///
/// # Errors
///
/// See [`write`].
pub async fn write_encoded(session_dir: &PrivateStore, encoded: &str) -> Result<(), WriteError> {
    check_encoded(encoded)?;
    session_dir.replace(&sidecar_name(), encoded.as_bytes()).await?;
    Ok(())
}

/// Reads the sidecar's bytes, or says why they are not believed.
///
/// The file is looked at twice: once by name and once through the open handle,
/// and both times it has to be a file, answering to one name, that nobody else
/// may read. Between the two, a file that changed size is a file something else
/// is writing, and what it holds now is not what was measured.
pub async fn capture(session_dir: &PrivateStore) -> Captured {
    let name = sidecar_name();
    let initial = match session_dir.handle().stat_child(&name).await {
        Ok(Some(stat)) => stat,
        Ok(None) | Err(HostFailureError::NotFound) => return Captured::Missing,
        Err(failure) => return Captured::Invalid(Unreadable::Host(failure)),
    };
    let refused = if !initial.is_private_file() {
        Some(Unreadable::UnsafeInitialShape)
    } else if initial.size == 0 {
        Some(Unreadable::Empty)
    } else if initial.size > MAX_SIDECAR_BYTES as u64 {
        Some(Unreadable::Oversized)
    } else {
        None
    };
    if let Some(unreadable) = refused {
        return Captured::Invalid(unreadable);
    }
    let file = match session_dir.handle().open_child_file(&name).await {
        Ok(Some(file)) => file,
        Ok(None) | Err(HostFailureError::NotFound) => return Captured::Missing,
        Err(failure) => return Captured::Invalid(Unreadable::Host(failure)),
    };
    let read = match file.stat().await {
        Ok(stat) if !stat.is_private_file() => return Captured::Invalid(Unreadable::UnsafeVerifiedShape),
        Ok(stat) if stat.size != initial.size => return Captured::Invalid(Unreadable::ChangedDuringOpen),
        Ok(_) => file.read_all(MAX_SIDECAR_BYTES).await,
        Err(failure) => Err(failure),
    };
    read.map_or_else(
        |failure| Captured::Invalid(Unreadable::Host(failure)),
        Captured::Encoded,
    )
}

/// Reads a sidecar's bytes into a snapshot when they are whole.
///
/// A missing sidecar answers with none rather than a refusal.
///
/// # Errors
///
/// [`LoadCapturedError::InvalidUsageSidecar`] when the bytes are not a sidecar,
/// and [`LoadCapturedError::UsageSidecarSessionMismatch`] when they name another
/// session.
pub fn load_captured(captured: &Captured, session_id: &str) -> Result<Option<Snapshot>, LoadCapturedError> {
    let bytes = match captured {
        Captured::Missing => return Ok(None),
        Captured::Invalid(_) => return Err(LoadCapturedError::InvalidUsageSidecar),
        Captured::Encoded(bytes) => bytes,
    };
    let decoded = decode(bytes).map_err(|_| LoadCapturedError::InvalidUsageSidecar)?;
    if decoded.session_id != session_id {
        return Err(LoadCapturedError::UsageSidecarSessionMismatch);
    }
    Ok(Some(decoded.snapshot))
}

/// Whether a sidecar's accounting damage may be copied without changing resume.
///
/// Empty and oversized sidecars count as recoverable corruption. Unsafe storage
/// and recognized foreign formats still refuse.
///
/// # Errors
///
/// [`RecoverableCorruptionError::InvalidUsageSidecar`] when the storage is not
/// safe to read, [`RecoverableCorruptionError::UsageSidecarSessionMismatch`]
/// when the sidecar names another session, and
/// [`RecoverableCorruptionError::UnsupportedUsageSidecar`] when the envelope or
/// snapshot schema is not one the runtime supports.
pub async fn has_recoverable_corruption(
    session_dir: &PrivateStore,
    session_id: &str,
) -> Result<bool, RecoverableCorruptionError> {
    let captured = capture(session_dir).await;
    let bytes = match &captured {
        Captured::Missing => return Ok(false),
        Captured::Invalid(unreadable) if unreadable.is_recoverable() => return Ok(true),
        Captured::Invalid(_) => return Err(RecoverableCorruptionError::InvalidUsageSidecar),
        Captured::Encoded(bytes) => bytes,
    };
    match load_captured(&captured, session_id) {
        Ok(_) => Ok(false),
        Err(LoadCapturedError::UsageSidecarSessionMismatch) => {
            Err(RecoverableCorruptionError::UsageSidecarSessionMismatch)
        }
        Err(LoadCapturedError::InvalidUsageSidecar) => sidecar_corruption_is_recoverable(bytes, session_id),
    }
}

/// Loads accounting for a conversation even when the sidecar is damaged.
///
/// File access and private-path failures still prevent admission. When the
/// sidecar is missing or unreadable as accounting, the answer is an incomplete
/// ledger rather than a refusal to open the conversation.
///
/// # Errors
///
/// [`LoadConversationError::InvalidUsageSidecar`] when the storage is not safe
/// to read, and [`LoadConversationError::Snapshot`] when recording the gap does
/// not fit.
pub async fn load_conversation(
    tracer: &Tracer,
    session_dir: &PrivateStore,
    session_id: &str,
    continuity_at_ms: i64,
) -> Result<Snapshot, LoadConversationError> {
    let captured = capture(session_dir).await;
    if let Captured::Invalid(unreadable) = &captured
        && !unreadable.is_recoverable()
    {
        return Err(LoadConversationError::InvalidUsageSidecar);
    }
    match load_captured(&captured, session_id) {
        Ok(Some(snapshot)) => return Ok(snapshot),
        Ok(None) => {}
        Err(LoadCapturedError::UsageSidecarSessionMismatch) => return Err(LoadConversationError::InvalidUsageSidecar),
        Err(LoadCapturedError::InvalidUsageSidecar) => {
            trace_invalid(tracer, LoadCapturedError::InvalidUsageSidecar.label());
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "conversation accounting unavailable session={session_id} completeness=incomplete"
            );
        }
    }
    let mut snapshot = Snapshot::incomplete();
    append_continuity_gap(&mut snapshot.incidents, continuity_at_ms)?;
    Ok(snapshot)
}

/// Whether a sidecar that does not parse is damage rather than a format this runtime refuses.
fn sidecar_corruption_is_recoverable(bytes: &[u8], session_id: &str) -> Result<bool, RecoverableCorruptionError> {
    let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(true);
    };
    if object
        .get("session_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty() && id != session_id)
    {
        return Err(RecoverableCorruptionError::UsageSidecarSessionMismatch);
    }
    let envelope_version = object.get("schema_version").and_then(Value::as_i64);
    let snapshot_version = object
        .get("snapshot")
        .and_then(Value::as_object)
        .and_then(|snapshot| snapshot.get("schema_version"))
        .and_then(Value::as_i64);
    if envelope_version.is_some_and(|version| version != 1)
        || snapshot_version.is_some_and(|version| version != 2 && version != 3)
    {
        return Err(RecoverableCorruptionError::UnsupportedUsageSidecar);
    }
    Ok(true)
}

/// Agrees a session's frozen ledger with the sidecar written beside it.
///
/// # Errors
///
/// See [`restore_captured`].
pub async fn restore_if_matching(
    tracer: &Tracer,
    session_dir: &PrivateStore,
    session_id: &str,
    continuity_at_ms: i64,
    durable: &mut Snapshot,
) -> Result<RestoreOutcome, SnapshotError> {
    restore_captured(
        tracer,
        &capture(session_dir).await,
        session_id,
        continuity_at_ms,
        durable,
    )
}

/// The sidecar's name, which the runtime chose, and which is therefore a name.
fn sidecar_name() -> LeafName {
    LeafName::new(SIDECAR_FILE).expect("a name trogonai chose itself is a leaf name")
}

#[cfg(test)]
mod tests;
