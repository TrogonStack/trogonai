//! The profile's own append-only account of what every session spent.
//!
//! Being append-only means the file is the history, so reading it has to decide
//! what the history means. A record repeated byte for byte is the same record
//! seen twice and is dropped. A record that contradicts one already there is
//! kept, but only once: two accounts of one generation are a disagreement worth
//! keeping and a third adds nothing, and for a pending marker the disagreement
//! itself is written down as an incident, because a generation nobody can settle
//! is exactly what an incomplete window is.
//!
//! Nothing is trusted to be reachable before coverage is: a generation or a
//! marker that appears before the line saying when the ledger started watching
//! is refused, because a record outside the watched window would be counted
//! against a period the ledger never claimed to cover.
//!
//! Records expire, and compaction is what expiry costs. It happens only when the
//! file is against a limit and only when there is something expired to drop, so
//! an ordinary append never rewrites the file, and a file that has genuinely
//! outgrown itself is not rewritten into the same size.
//!
//! Opening, locking and replacing the file are not here. Deciding what the bytes
//! mean, what a record looks like and when compaction is worth doing is, and all
//! of it is pure.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::generation::record_codec;
use crate::report::{Incident, IncidentKind, PendingMarker, ProfileEvent, is_reportable};
use trogonai_harness_host::{
    CancelToken, Clock, DurableError, FileKind, HostFailureError, LeafName, LockError, Mode, PrivateFileHandle,
    PrivateStore, Stat, Timer, Tracer, trace_log,
};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{GenerationId, GenerationRecord, Profile};

mod constants;
pub use constants::{
    COMPACTION_THRESHOLD_BYTES, LOCK_DEADLINE, LOCK_DEADLINE_MS, MAX_FILE_BYTES, MAX_FILE_INCIDENTS, MAX_RECORD_BYTES,
    MAX_RECORDS, RETENTION_MS, USAGE_LOCK_FILE,
};
use constants::{TAIL_SAMPLE_BYTES, TAIL_WINDOW_BYTES, TRACE_SCOPE, WRITE_CANNOT_FAIL};

/// What appending an event did to the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// The event was not there and now is.
    Appended,
    /// The event was already there, exactly as it is.
    Duplicate,
    /// Something about the same thing was already there, saying otherwise.
    Conflict,
}

/// Why a ledger is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// A line is not a record, or the records do not describe a ledger.
    #[error("what was stored is not a usage ledger")]
    Invalid,
    /// The ledger holds more than a ledger may.
    #[error("a usage ledger holds more than it may")]
    CapacityExceeded,
    /// The last record was cut off partway through being written.
    #[error("a usage ledger ends partway through a record")]
    Incomplete,
    /// One record is larger than a record may be.
    #[error("a usage record is larger than one may be")]
    RecordTooLarge,
}

/// Everything the ledger says, once the repetitions are resolved.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    /// When the ledger started watching, if it ever said.
    pub coverage_started_at: Option<UnixMillis>,
    /// The generations it has the full account of.
    pub facts: Vec<GenerationRecord>,
    /// The generations it knows only the identity of.
    pub pending: Vec<PendingMarker>,
    /// The moments its account broke.
    pub incidents: Vec<Incident>,
    /// How many lines it took to say all that.
    pub record_count: usize,
}

/// One line of the ledger.
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedRecord {
    /// When the ledger started watching.
    Coverage(UnixMillis),
    /// A generation and what it cost.
    Generation(GenerationRecord),
    /// A generation seen but not yet settled.
    Pending(PendingMarker),
    /// A moment the account broke.
    Incident(Incident),
}

/// What appending an event should do, and what it will be called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendDecision {
    /// What to answer the caller.
    pub outcome: AppendOutcome,
    /// Whether the event still goes on the end of the file.
    pub write: bool,
}

/// Where the at most two accounts of one identity ended up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VariantIndexes {
    first: usize,
    second: Option<usize>,
}

/// One durable parse of the usage ledger, kept across appends so steady-state
/// publication reads only the bytes appended since the last boundary instead
/// of re-parsing the whole file.
pub(crate) struct RecordIndex {
    coverage_started_at: Option<UnixMillis>,
    facts: Vec<GenerationRecord>,
    pending: Vec<PendingMarker>,
    incidents: Vec<Incident>,
    fact_indexes: HashMap<GenerationId, VariantIndexes>,
    pending_indexes: HashMap<GenerationId, VariantIndexes>,
    record_count: usize,
    boundary: u64,
    tail_sample: [u8; TAIL_SAMPLE_BYTES],
    tail_sample_len: usize,
    incremental_absorbs: usize,
}

impl RecordIndex {
    fn to_loaded(&self) -> Loaded {
        Loaded {
            coverage_started_at: self.coverage_started_at,
            facts: self.facts.clone(),
            pending: self.pending.clone(),
            incidents: self.incidents.clone(),
            record_count: self.record_count,
        }
    }

    fn capture_tail_sample(&mut self, bytes: &[u8]) {
        let sample_len = bytes.len().min(TAIL_SAMPLE_BYTES);
        self.tail_sample[..sample_len].copy_from_slice(&bytes[bytes.len() - sample_len..]);
        self.tail_sample_len = sample_len;
    }
}

/// The moment before which records may be compacted away.
#[must_use]
pub const fn retention_cutoff(now_ms: i64) -> i64 {
    match now_ms.checked_sub(RETENTION_MS) {
        Some(cutoff) => cutoff,
        None => 0,
    }
}

fn absorb_record(index: &mut RecordIndex, record: ParsedRecord) -> Result<(), StoreError> {
    match record {
        ParsedRecord::Coverage(started_at) => match index.coverage_started_at {
            Some(existing) if existing != started_at => return Err(StoreError::Invalid),
            Some(_) => {}
            None => index.coverage_started_at = Some(started_at),
        },
        ParsedRecord::Generation(fact) => {
            if index.coverage_started_at.is_none() {
                return Err(StoreError::Invalid);
            }
            keep_variant(&mut index.facts, &mut index.fact_indexes, fact.id.clone(), fact);
        }
        ParsedRecord::Pending(marker) => {
            if index.coverage_started_at.is_none() {
                return Err(StoreError::Invalid);
            }
            let observed_at = marker.observed_at;
            if keep_variant(
                &mut index.pending,
                &mut index.pending_indexes,
                marker.id.clone(),
                marker,
            ) {
                index.incidents.push(Incident {
                    occurred_at: observed_at,
                    kind: IncidentKind::Incomplete,
                });
            }
        }
        ParsedRecord::Incident(incident) => index.incidents.push(incident),
    }
    Ok(())
}

fn absorb_bytes(index: &mut RecordIndex, bytes: &[u8]) -> Result<(), StoreError> {
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        index.record_count += 1;
        if index.record_count > MAX_RECORDS || line.len() > MAX_RECORD_BYTES {
            return Err(StoreError::CapacityExceeded);
        }
        absorb_record(index, parse_record(line)?)?;
    }
    Ok(())
}

/// Whether compacting would drop anything at all.
#[must_use]
pub(crate) fn has_expired_records(index: &RecordIndex, now_ms: i64) -> bool {
    let cutoff_ms = retention_cutoff(now_ms);
    index.facts.iter().any(|fact| fact.created_at.as_millis() < cutoff_ms)
        || index
            .pending
            .iter()
            .any(|marker| marker.observed_at.as_millis() < cutoff_ms || pending_resolved(index, &marker.id))
        || index
            .incidents
            .iter()
            .any(|incident| incident.occurred_at.as_millis() < cutoff_ms)
}

/// Whether any record is old enough to compact, without treating a resolved
/// pending marker as expired on its own.
#[must_use]
pub(crate) fn has_aged_records(index: &RecordIndex, now_ms: i64) -> bool {
    let cutoff_ms = retention_cutoff(now_ms);
    index.facts.iter().any(|fact| fact.created_at.as_millis() < cutoff_ms)
        || index
            .pending
            .iter()
            .any(|marker| marker.observed_at.as_millis() < cutoff_ms)
        || index
            .incidents
            .iter()
            .any(|incident| incident.occurred_at.as_millis() < cutoff_ms)
}

/// Whether a marker's generation has since been fully accounted for.
#[must_use]
pub(crate) fn pending_resolved(index: &RecordIndex, id: &GenerationId) -> bool {
    index.fact_indexes.contains_key(id)
}

/// How many records the ledger would hold after adding this many.
///
/// # Errors
///
/// [`StoreError::CapacityExceeded`] when it would hold more than it may.
pub fn checked_record_count(current: usize, additional: usize) -> Result<usize, StoreError> {
    let next = current.checked_add(additional).ok_or(StoreError::CapacityExceeded)?;
    if next > MAX_RECORDS {
        return Err(StoreError::CapacityExceeded);
    }
    Ok(next)
}

/// Whether adding this many records would be more than the ledger may hold.
#[must_use]
pub fn exceeds_record_capacity(current: usize, additional: usize) -> bool {
    checked_record_count(current, additional).is_err()
}

/// How many records a compaction now would keep.
#[must_use]
pub(crate) fn retained_record_count(index: &RecordIndex, now_ms: i64) -> usize {
    let cutoff_ms = retention_cutoff(now_ms);
    usize::from(index.coverage_started_at.is_some())
        + index
            .facts
            .iter()
            .filter(|fact| fact.created_at.as_millis() >= cutoff_ms)
            .count()
        + index
            .pending
            .iter()
            .filter(|marker| marker.observed_at.as_millis() >= cutoff_ms && !pending_resolved(index, &marker.id))
            .count()
        + index
            .incidents
            .iter()
            .filter(|incident| incident.occurred_at.as_millis() >= cutoff_ms)
            .count()
}

/// Whether the append cannot happen until the file has been compacted.
///
/// Only when the append would put the file over a limit, and only when there is
/// something expired to drop: compacting a file that is legitimately that large
/// rewrites it into the same size for nothing.
#[must_use]
pub(crate) fn should_compact_before_append(
    next_length: u64,
    record_count: usize,
    append_record_count: usize,
    index: &RecordIndex,
    now_ms: i64,
) -> bool {
    (next_length > MAX_FILE_BYTES as u64 || exceeds_record_capacity(record_count, append_record_count))
        && has_expired_records(index, now_ms)
}

/// Whether the file is worth compacting now that the append has happened.
#[must_use]
pub(crate) fn should_compact_after_append(
    next_length: u64,
    index: &RecordIndex,
    appended_at_ms: i64,
    now_ms: i64,
    compacted_before_append: bool,
) -> bool {
    !compacted_before_append
        && next_length > COMPACTION_THRESHOLD_BYTES
        && (has_aged_records(index, now_ms) || appended_at_ms < retention_cutoff(now_ms))
}

/// Writes out everything a compaction keeps, in the order the ledger reads it.
pub(crate) fn write_retained_records(out: &mut String, index: &RecordIndex, now_ms: i64) {
    let cutoff_ms = retention_cutoff(now_ms);
    if let Some(started_at) = index.coverage_started_at {
        write_coverage(out, started_at);
    }
    for fact in &index.facts {
        if fact.created_at.as_millis() >= cutoff_ms {
            write_generation(out, fact);
        }
    }
    for marker in &index.pending {
        if marker.observed_at.as_millis() >= cutoff_ms && !pending_resolved(index, &marker.id) {
            write_pending(out, marker);
        }
    }
    for incident in &index.incidents {
        if incident.occurred_at.as_millis() >= cutoff_ms {
            write_incident(out, *incident);
        }
    }
}

/// Whether an event is one the ledger may be told about.
///
/// # Errors
///
/// [`StoreError::Invalid`] for an event a report could not account for.
pub fn validate_event(event: &ProfileEvent) -> Result<(), StoreError> {
    let valid = match event {
        ProfileEvent::Generation(fact) => is_reportable(fact),
        ProfileEvent::Pending(marker) => marker.is_valid(),
        ProfileEvent::Incident(incident) => incident.is_valid(),
    };
    if valid { Ok(()) } else { Err(StoreError::Invalid) }
}

/// What appending this event to what is already there should do.
#[must_use]
pub(crate) fn classify_event(index: &RecordIndex, event: &ProfileEvent) -> AppendDecision {
    match event {
        ProfileEvent::Generation(fact) => classify_generation(index, fact),
        ProfileEvent::Pending(marker) => classify_pending(index, marker),
        ProfileEvent::Incident(incident) => {
            if index.incidents.len() >= MAX_FILE_INCIDENTS {
                trace_log!(
                    Tracer::disabled(),
                    TRACE_SCOPE,
                    "usage profile incident dropped reason=cap limit={MAX_FILE_INCIDENTS}"
                );
                return AppendDecision {
                    outcome: AppendOutcome::Duplicate,
                    write: false,
                };
            }
            if index.incidents.contains(incident) {
                AppendDecision {
                    outcome: AppendOutcome::Duplicate,
                    write: false,
                }
            } else {
                AppendDecision {
                    outcome: AppendOutcome::Appended,
                    write: true,
                }
            }
        }
    }
}

/// What appending this account of a generation should do.
#[must_use]
pub(crate) fn classify_generation(index: &RecordIndex, fact: &GenerationRecord) -> AppendDecision {
    let Some(seen) = index.fact_indexes.get(&fact.id) else {
        return AppendDecision {
            outcome: AppendOutcome::Appended,
            write: true,
        };
    };
    if index.facts[seen.first] == *fact {
        return AppendDecision {
            outcome: AppendOutcome::Duplicate,
            write: false,
        };
    }
    if let Some(second) = seen.second {
        if index.facts[second] == *fact {
            return AppendDecision {
                outcome: AppendOutcome::Duplicate,
                write: false,
            };
        }
        return AppendDecision {
            outcome: AppendOutcome::Conflict,
            write: false,
        };
    }
    AppendDecision {
        outcome: AppendOutcome::Conflict,
        write: true,
    }
}

/// What appending this marker should do.
#[must_use]
pub(crate) fn classify_pending(index: &RecordIndex, marker: &PendingMarker) -> AppendDecision {
    let Some(seen) = index.pending_indexes.get(&marker.id) else {
        return AppendDecision {
            outcome: AppendOutcome::Appended,
            write: true,
        };
    };
    if index.pending[seen.first] == *marker {
        return AppendDecision {
            outcome: AppendOutcome::Duplicate,
            write: false,
        };
    }
    if let Some(second) = seen.second {
        if index.pending[second] == *marker {
            return AppendDecision {
                outcome: AppendOutcome::Duplicate,
                write: false,
            };
        }
        return AppendDecision {
            outcome: AppendOutcome::Conflict,
            write: false,
        };
    }
    AppendDecision {
        outcome: AppendOutcome::Conflict,
        write: true,
    }
}

/// When the thing an event describes happened.
#[must_use]
pub fn event_timestamp(event: &ProfileEvent) -> UnixMillis {
    match event {
        ProfileEvent::Generation(fact) => UnixMillis::new(fact.created_at.as_millis()),
        ProfileEvent::Pending(marker) => marker.observed_at,
        ProfileEvent::Incident(incident) => incident.occurred_at,
    }
}

/// The one line an event is written as.
///
/// # Errors
///
/// [`StoreError::RecordTooLarge`] when the line is longer than a record may be.
pub fn serialize_event(event: &ProfileEvent) -> Result<String, StoreError> {
    let mut line = String::new();
    match event {
        ProfileEvent::Generation(fact) => write_generation(&mut line, fact),
        ProfileEvent::Pending(marker) => write_pending(&mut line, marker),
        ProfileEvent::Incident(incident) => write_incident(&mut line, *incident),
    }
    if line.len() > MAX_RECORD_BYTES {
        return Err(StoreError::RecordTooLarge);
    }
    Ok(line)
}

/// Writes the line saying when the ledger started watching.
pub fn write_coverage(out: &mut String, started_at: UnixMillis) {
    writeln!(
        out,
        "{{\"schema_version\":1,\"kind\":\"coverage\",\"started_at_ms\":{}}}",
        started_at.as_millis()
    )
    .expect(WRITE_CANNOT_FAIL);
}

/// Writes the line accounting for one generation.
pub fn write_generation(out: &mut String, fact: &GenerationRecord) {
    out.push_str("{\"schema_version\":1,\"kind\":\"generation\",\"fact\":");
    record_codec::write(out, fact);
    out.push_str("}\n");
}

/// Writes the line naming a generation nobody has settled yet.
pub fn write_pending(out: &mut String, marker: &PendingMarker) {
    out.push_str("{\"schema_version\":1,\"kind\":\"pending\",\"id\":");
    out.push_str(&serde_json::Value::String(marker.id.as_str().to_owned()).to_string());
    writeln!(out, ",\"observed_at_ms\":{}}}", marker.observed_at.as_millis()).expect(WRITE_CANNOT_FAIL);
}

/// Writes the line saying the account broke.
pub fn write_incident(out: &mut String, incident: Incident) {
    let completeness = match incident.kind {
        IncidentKind::Pending => "pending",
        IncidentKind::Incomplete => "incomplete",
    };
    writeln!(
        out,
        "{{\"schema_version\":1,\"kind\":\"incident\",\"occurred_at_ms\":{},\"completeness\":\"{completeness}\"}}",
        incident.occurred_at.as_millis()
    )
    .expect(WRITE_CANNOT_FAIL);
}

/// Reads one line of the ledger.
///
/// # Errors
///
/// [`StoreError::Invalid`] for anything that is not exactly one of the four
/// records, with exactly the fields that record has.
pub fn parse_record(line: &[u8]) -> Result<ParsedRecord, StoreError> {
    let parsed: serde_json::Value = serde_json::from_slice(line).map_err(|_| StoreError::Invalid)?;
    let object = parsed.as_object().ok_or(StoreError::Invalid)?;
    if parse_u64(object.get("schema_version"))? != 1 {
        return Err(StoreError::Invalid);
    }
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or(StoreError::Invalid)?;

    match kind {
        "coverage" if object.len() == 3 => Ok(ParsedRecord::Coverage(parse_millis(object.get("started_at_ms"))?)),
        "pending" if object.len() == 4 => {
            let id = object
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or(StoreError::Invalid)?;
            let marker = PendingMarker {
                id: GenerationId::parse(id).map_err(|_| StoreError::Invalid)?,
                observed_at: parse_millis(object.get("observed_at_ms"))?,
            };
            if !marker.is_valid() {
                return Err(StoreError::Invalid);
            }
            Ok(ParsedRecord::Pending(marker))
        }
        "incident" if object.len() == 4 => {
            let kind = match object.get("completeness").and_then(serde_json::Value::as_str) {
                Some("pending") => IncidentKind::Pending,
                Some("incomplete") => IncidentKind::Incomplete,
                _ => return Err(StoreError::Invalid),
            };
            Ok(ParsedRecord::Incident(Incident {
                occurred_at: parse_millis(object.get("occurred_at_ms"))?,
                kind,
            }))
        }
        "generation" if object.len() == 3 => {
            let fact = object.get("fact").ok_or(StoreError::Invalid)?;
            record_codec::parse(fact)
                .map(ParsedRecord::Generation)
                .map_err(|_| StoreError::Invalid)
        }
        _ => Err(StoreError::Invalid),
    }
}

/// Reads everything the ledger's bytes say.
///
/// The bytes are the caller's, because reading them needs a file. What they mean
/// is here.
///
/// # Errors
///
/// [`StoreError::CapacityExceeded`] for a ledger past a limit,
/// [`StoreError::Incomplete`] for one whose last record was cut off, and
/// [`StoreError::Invalid`] for one whose records do not describe a ledger.
pub fn load_from_bytes(bytes: &[u8]) -> Result<Loaded, StoreError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(StoreError::CapacityExceeded);
    }
    if bytes.is_empty() {
        return Ok(Loaded::default());
    }
    if bytes[bytes.len() - 1] != b'\n' {
        return Err(StoreError::Incomplete);
    }

    Ok(load_index_from_bytes(bytes)?.to_loaded())
}

fn load_index_from_bytes(bytes: &[u8]) -> Result<RecordIndex, StoreError> {
    let mut index = RecordIndex {
        coverage_started_at: None,
        facts: Vec::new(),
        pending: Vec::new(),
        incidents: Vec::new(),
        fact_indexes: HashMap::new(),
        pending_indexes: HashMap::new(),
        record_count: 0,
        boundary: 0,
        tail_sample: [0; TAIL_SAMPLE_BYTES],
        tail_sample_len: 0,
        incremental_absorbs: 0,
    };
    absorb_bytes(&mut index, bytes)?;
    Ok(index)
}

/// Files one account of an identity, keeping at most two that disagree.
///
/// Answers whether this was the second, which is the disagreement itself.
fn keep_variant<T: PartialEq>(
    kept: &mut Vec<T>,
    indexes: &mut HashMap<GenerationId, VariantIndexes>,
    id: GenerationId,
    candidate: T,
) -> bool {
    let Some(seen) = indexes.get_mut(&id) else {
        kept.push(candidate);
        indexes.insert(
            id,
            VariantIndexes {
                first: kept.len() - 1,
                second: None,
            },
        );
        return false;
    };

    if kept[seen.first] == candidate || seen.second.is_some_and(|second| kept[second] == candidate) {
        return false;
    }
    if seen.second.is_some() {
        return false;
    }
    kept.push(candidate);
    seen.second = Some(kept.len() - 1);
    true
}

fn parse_u64(value: Option<&serde_json::Value>) -> Result<u64, StoreError> {
    value.and_then(serde_json::Value::as_u64).ok_or(StoreError::Invalid)
}

fn parse_millis(value: Option<&serde_json::Value>) -> Result<UnixMillis, StoreError> {
    i64::try_from(parse_u64(value)?)
        .map(UnixMillis::new)
        .map_err(|_| StoreError::Invalid)
}

/// Why the ledger on disk could not be read or added to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    /// What is stored is not a ledger.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Another process was still using the ledger when the wait ran out.
    #[error("another process is writing the usage ledger")]
    Busy,
    /// The caller asked to stop waiting.
    #[error("cancelled while waiting for the usage ledger")]
    Cancelled,
    /// This host has no advisory locks, so nobody can be alone with the ledger.
    #[error("this host cannot lock the usage ledger")]
    LocksUnsupported,
    /// Something other than the runtime's own directory or file holds the name.
    #[error("the usage ledger is not a private file trogonai can use")]
    PathUnsafe,
    /// The host cannot keep the ledger to the person it belongs to.
    #[error("this host cannot restrict the usage ledger to its owner")]
    PermissionsUnsupported,
    /// The profile directory could not be opened or brought into being.
    #[error("the profile directory could not be prepared")]
    LayoutFailed,
    /// The ledger is there and would not be read.
    #[error("the usage ledger could not be read")]
    ReadFailed,
    /// Nothing was written, and what was there is still there.
    #[error("the usage ledger was not written")]
    NotWritten,
    /// It was written and may not have reached storage.
    #[error("the usage ledger was written but may not have reached storage")]
    Indeterminate,
}

impl LedgerError {
    /// Traces name the reason rather than describing it, so that a line read
    /// from a runtime run and a line read from a reference run say the same thing.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Store(StoreError::Invalid) => "InvalidUsageStore",
            Self::Store(StoreError::CapacityExceeded) => "UsageCapacityExceeded",
            Self::Store(StoreError::Incomplete) => "UsageStoreIncomplete",
            Self::Store(StoreError::RecordTooLarge) => "UsageRecordTooLarge",
            Self::Busy => "UsageLockBusy",
            Self::Cancelled => "UsageLockCancelled",
            Self::LocksUnsupported => "UsageLockUnsupported",
            Self::PathUnsafe => "DurablePathUnsafe",
            Self::PermissionsUnsupported => "PrivateStatePermissionsUnsupported",
            Self::LayoutFailed => "DurableLayoutFailed",
            Self::ReadFailed => "UsageReadFailed",
            Self::NotWritten => "UsageWriteFailed",
            Self::Indeterminate => "UsageCommitIndeterminate",
        }
    }
}

impl From<LockError> for LedgerError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy => Self::Busy,
            LockError::Cancelled => Self::Cancelled,
            LockError::Unsupported => Self::LocksUnsupported,
            LockError::Unavailable(durable) => durable.into(),
        }
    }
}

impl From<DurableError> for LedgerError {
    fn from(error: DurableError) -> Self {
        match error {
            DurableError::PathUnsafe => Self::PathUnsafe,
            DurableError::PermissionsUnsupported => Self::PermissionsUnsupported,
            DurableError::AccessDenied | DurableError::NotWritten(_) => Self::NotWritten,
            DurableError::Indeterminate(_) => Self::Indeterminate,
            DurableError::Host(failure) => failure.into(),
        }
    }
}

impl From<HostFailureError> for LedgerError {
    fn from(failure: HostFailureError) -> Self {
        match failure {
            HostFailureError::Symlink | HostFailureError::WrongKind => Self::PathUnsafe,
            HostFailureError::PermissionsUnsupported => Self::PermissionsUnsupported,
            _ => Self::ReadFailed,
        }
    }
}

/// Where the last whole record ends, and whether anything followed it.
struct TailBoundary {
    /// How much of the file is whole records.
    length: u64,
    /// Whether there is a fragment after them.
    incomplete: bool,
}

/// The ledger in one profile directory.
///
/// Holds the profile directory open once rather than resolving the path on
/// every call, because the guarantee the ledger rests on is that a name checked
/// and a name written to are the same entry, and only a handle carries that.
pub struct Store {
    home: PrivateStore,
    profile: Option<PrivateStore>,
    index: Option<RecordIndex>,
}

impl Clone for Store {
    fn clone(&self) -> Self {
        Self {
            home: self.home.clone(),
            profile: self.profile.clone(),
            index: None,
        }
    }
}

impl Store {
    /// Opens the ledger's directory if the profile is already there.
    ///
    /// Nothing is created: a profile that does not exist yet stays not existing
    /// until something actually writes.
    ///
    /// # Errors
    ///
    /// [`LedgerError::PathUnsafe`] when something that is not the runtime's directory
    /// holds the name.
    pub async fn open(home: &PrivateStore) -> Result<Self, LedgerError> {
        Ok(Self {
            home: home.clone(),
            profile: existing_profile(home).await?,
            index: None,
        })
    }

    /// Reads the whole ledger without bringing a profile into being.
    ///
    /// A reader that finds the ledger unlocked still has to look again
    /// afterwards: a writer that took the lock between the two would have been
    /// appending while the read was happening, and what was read is then a file
    /// nobody ever wrote. Seeing the lock file at all is enough to read again.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Busy`] when a writer held the ledger for the whole wait,
    /// and the path and permission refusals of [`Store::open`].
    pub async fn load(
        &mut self,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<Loaded, LedgerError> {
        if self.profile.is_none() {
            self.profile = existing_profile(&self.home).await?;
        }
        self.validate_readable().await?;
        loop {
            let held = match &self.profile {
                Some(profile) => {
                    profile
                        .lock_existing(&lock_name(), LOCK_DEADLINE, clock, timer, cancel)
                        .await?
                }
                None => None,
            };
            if held.is_some() {
                return self.load_unlocked().await;
            }
            let loaded = self.load_unlocked().await?;
            if !self.lock_file_exists().await? {
                return Ok(loaded);
            }
        }
    }

    /// Adds one event to the end of the ledger.
    ///
    /// # Errors
    ///
    /// [`LedgerError::Store`] when the event is not one a ledger holds or the
    /// ledger has outgrown what it may hold, [`LedgerError::Busy`] when another
    /// process held it for the whole wait, and the path and permission refusals
    /// of [`Store::open`].
    pub async fn append_event(
        &mut self,
        event: &ProfileEvent,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<AppendOutcome, LedgerError> {
        validate_event(event)?;
        let event_line = serialize_event(event)?;

        self.ensure_writable().await?;
        let profile = self.profile.clone().expect("a writable ledger has a profile directory");
        let _lock = profile.lock(&lock_name(), LOCK_DEADLINE, clock, timer, cancel).await?;

        let mut file = self.open_usage(true).await?.ok_or(LedgerError::LayoutFailed)?;
        let tail = inspect_tail(file.as_ref()).await?;
        let incomplete_tail = tail.incomplete;
        let boundary = tail.length;
        let index = self.ensure_index(file.as_ref(), boundary).await?;

        let decision = classify_event(index, event);
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        let now_ms = now.as_millis();

        let mut addition = String::new();
        let mut added_records = 0usize;
        if index.coverage_started_at.is_none() {
            write_coverage(&mut addition, now);
            added_records += 1;
        }
        if incomplete_tail {
            write_incident(
                &mut addition,
                Incident {
                    occurred_at: now,
                    kind: IncidentKind::Incomplete,
                },
            );
            added_records += 1;
        }
        if decision.write {
            addition.push_str(&event_line);
            added_records += 1;
        }
        if addition.is_empty() {
            return Ok(decision.outcome);
        }

        let mut write_boundary = boundary;
        let mut next_length = added_length(boundary, addition.len())?;
        let mut compacted_first = false;
        let mut already_written = false;
        let mut base_records = index.record_count;
        if should_compact_before_append(next_length, base_records, added_records, index, now_ms) {
            compacted_first = true;
            base_records = retained_record_count(index, now_ms);
            if incomplete_tail {
                // The fragment on the end has to go, and a compaction already
                // rewrites the file, so the two become one write.
                let mut replacement = String::new();
                write_retained_records(&mut replacement, index, now_ms);
                replacement.push_str(&addition);
                next_length = added_length(0, replacement.len())?;
                if next_length > MAX_FILE_BYTES as u64 {
                    return Err(StoreError::CapacityExceeded.into());
                }
                checked_record_count(base_records, added_records)?;
                self.replace_usage_locked(replacement.as_bytes()).await?;
                already_written = true;
            } else {
                drop(file);
                self.compact_locked(now_ms).await?;
                self.invalidate_index();
                file = self.open_usage(false).await?.ok_or(LedgerError::ReadFailed)?;
                write_boundary = file.stat().await?.size;
                next_length = added_length(write_boundary, addition.len())?;
            }
        }
        if next_length > MAX_FILE_BYTES as u64 {
            return Err(StoreError::CapacityExceeded.into());
        }
        checked_record_count(base_records, added_records)?;
        if !already_written {
            if incomplete_tail {
                let mut replacement = read_prefix(file.as_ref(), boundary).await?;
                replacement.extend_from_slice(addition.as_bytes());
                self.replace_usage_locked(&replacement).await?;
            } else {
                file.write_at(write_boundary, addition.as_bytes())
                    .await
                    .map_err(|_| LedgerError::NotWritten)?;
                file.sync().await.map_err(|_| LedgerError::NotWritten)?;
            }
        }

        self.note_appended_records(addition.as_bytes(), next_length, compacted_first);
        let compact_after = should_compact_after_append(
            next_length,
            self.index.as_ref().expect("index follows append"),
            event_timestamp(event).as_millis(),
            now_ms,
            compacted_first,
        );
        if compact_after {
            drop(file);
            self.compact_locked(now_ms).await?;
            self.invalidate_index();
        }
        Ok(decision.outcome)
    }

    async fn ensure_index(
        &mut self,
        file: &dyn PrivateFileHandle,
        boundary: u64,
    ) -> Result<&mut RecordIndex, LedgerError> {
        let mut cache_hit = false;
        if let Some(index) = self.index.as_ref() {
            if boundary == index.boundary && verify_tail_sample(index, file).await? {
                cache_hit = true;
            } else if boundary > index.boundary {
                let absorbed = try_absorb_tail(
                    self.index.as_mut().expect("index was present for absorb"),
                    file,
                    boundary,
                )
                .await?;
                if absorbed {
                    cache_hit = true;
                } else {
                    self.invalidate_index();
                }
            } else {
                self.invalidate_index();
            }
        }
        if cache_hit {
            return Ok(self.index.as_mut().expect("index cache hit"));
        }
        if boundary > MAX_FILE_BYTES as u64 {
            return Err(StoreError::CapacityExceeded.into());
        }
        let mut fresh = RecordIndex {
            coverage_started_at: None,
            facts: Vec::new(),
            pending: Vec::new(),
            incidents: Vec::new(),
            fact_indexes: HashMap::new(),
            pending_indexes: HashMap::new(),
            record_count: 0,
            boundary: 0,
            tail_sample: [0; TAIL_SAMPLE_BYTES],
            tail_sample_len: 0,
            incremental_absorbs: 0,
        };
        if boundary > 0 {
            let bytes = read_prefix(file, boundary).await?;
            if bytes.last() != Some(&b'\n') {
                return Err(StoreError::Incomplete.into());
            }
            absorb_bytes(&mut fresh, &bytes).map_err(LedgerError::from)?;
            fresh.boundary = boundary;
            fresh.capture_tail_sample(&bytes);
        }
        self.index = Some(fresh);
        Ok(self.index.as_mut().expect("index was just installed"))
    }

    fn note_appended_records(&mut self, written: &[u8], final_length: u64, content_replaced: bool) {
        if content_replaced {
            self.invalidate_index();
            return;
        }
        let Some(index) = self.index.as_mut() else {
            return;
        };
        if absorb_bytes(index, written).is_err() {
            self.invalidate_index();
            return;
        }
        index.boundary = final_length;
        index.capture_tail_sample(written);
    }

    fn invalidate_index(&mut self) {
        self.index = None;
    }

    /// Refuses a profile directory anybody else could read.
    async fn validate_readable(&self) -> Result<(), LedgerError> {
        let Some(profile) = &self.profile else {
            return Ok(());
        };
        let stat = profile.handle().stat().await?;
        if stat.kind != FileKind::Directory {
            return Err(LedgerError::PathUnsafe);
        }
        if stat.mode.bits() != Mode::PRIVATE_DIR.bits() {
            return Err(LedgerError::PermissionsUnsupported);
        }
        Ok(())
    }

    /// Brings the profile directory into being if it is not there, and makes
    /// sure it is the runtime's own either way.
    async fn ensure_writable(&mut self) -> Result<(), LedgerError> {
        if self.profile.is_none() {
            self.profile = Some(self.home.child(&self.home.profile_directory()).await?);
        }
        let profile = self.profile.as_ref().expect("the profile directory was just opened");
        profile
            .handle()
            .set_permissions(Mode::PRIVATE_DIR)
            .await
            .map_err(|_| LedgerError::PermissionsUnsupported)?;
        self.validate_readable().await
    }

    /// Whether a writer's lock file is standing in the profile directory.
    async fn lock_file_exists(&self) -> Result<bool, LedgerError> {
        let Some(profile) = &self.profile else {
            return Ok(false);
        };
        let Some(stat) = stat_child(profile, &lock_name()).await? else {
            return Ok(false);
        };
        confirm_private_file(stat)?;
        Ok(true)
    }

    /// Opens the ledger file for writing.
    ///
    /// Read-write even to read, because everything that opens it this way is
    /// under the lock and about to write. `create` says whether a profile with
    /// no ledger yet gets one.
    async fn open_usage(&self, create: bool) -> Result<Option<Box<dyn PrivateFileHandle>>, LedgerError> {
        let Some(profile) = &self.profile else {
            return Ok(None);
        };
        let name = usage_name();
        if !create && stat_child(profile, &name).await?.is_none() {
            return Ok(None);
        }
        let opened = profile
            .handle()
            .open_or_create_child_file(&name, Mode::PRIVATE_FILE)
            .await?;
        let created = opened.was_created();
        let file = opened.into_handle();
        file.set_permissions(Mode::PRIVATE_FILE)
            .await
            .map_err(|_| LedgerError::PermissionsUnsupported)?;
        confirm_private_file(file.stat().await?)?;
        if created {
            profile.handle().sync().await.map_err(|_| LedgerError::LayoutFailed)?;
        }
        Ok(Some(file))
    }

    /// Opens the ledger file for reading, without creating anything.
    async fn read_usage(&self) -> Result<Option<Box<dyn PrivateFileHandle>>, LedgerError> {
        let Some(profile) = &self.profile else {
            return Ok(None);
        };
        let file = match profile.handle().open_child_file(&usage_name()).await {
            Ok(Some(file)) => file,
            Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
            Err(failure) => return Err(failure.into()),
        };
        confirm_private_file(file.stat().await?)?;
        Ok(Some(file))
    }

    /// Reads the ledger as it stands, whoever else may be writing it.
    async fn load_unlocked(&self) -> Result<Loaded, LedgerError> {
        let Some(file) = self.read_usage().await? else {
            return Ok(Loaded::default());
        };
        let boundary = file.stat().await?.size;
        read_to_boundary(file.as_ref(), boundary).await
    }

    /// Rewrites the ledger with only the records worth keeping.
    async fn compact_locked(&mut self, now_ms: i64) -> Result<(), LedgerError> {
        let Some(file) = self.read_usage().await? else {
            return Ok(());
        };
        let boundary = file.stat().await?.size;
        let index = self.ensure_index(file.as_ref(), boundary).await?;
        let mut replacement = String::new();
        write_retained_records(&mut replacement, index, now_ms);
        drop(file);
        self.replace_usage_locked(replacement.as_bytes()).await
    }

    /// Puts new contents in place of the ledger, whole or not at all.
    async fn replace_usage_locked(&self, contents: &[u8]) -> Result<(), LedgerError> {
        let profile = self.profile.as_ref().ok_or(LedgerError::LayoutFailed)?;
        profile.replace(&usage_name(), contents).await?;
        Ok(())
    }
}

/// The profile directory, if it is already there.
async fn existing_profile(home: &PrivateStore) -> Result<Option<PrivateStore>, LedgerError> {
    match home.handle().open_child_dir(&home.profile_directory()).await {
        Ok(Some(dir)) => Ok(Some(PrivateStore::new(dir))),
        Ok(None) | Err(HostFailureError::NotFound) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

/// What a name in the profile directory is, if anything is there.
async fn stat_child(profile: &PrivateStore, name: &LeafName) -> Result<Option<Stat>, LedgerError> {
    match profile.handle().stat_child(name).await {
        Ok(found) => Ok(found),
        Err(HostFailureError::NotFound) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}

/// Refuses anything that is not a lone regular file only its owner may read.
fn confirm_private_file(stat: Stat) -> Result<(), LedgerError> {
    if !stat.is_lone_file() {
        return Err(LedgerError::PathUnsafe);
    }
    if stat.mode.bits() != Mode::PRIVATE_FILE.bits() {
        return Err(LedgerError::PermissionsUnsupported);
    }
    Ok(())
}

/// How long the file will be once this much is added to it.
fn added_length(boundary: u64, addition: usize) -> Result<u64, StoreError> {
    u64::try_from(addition)
        .ok()
        .and_then(|added| boundary.checked_add(added))
        .ok_or(StoreError::CapacityExceeded)
}

/// Where the last whole record ends.
///
/// A file that ends in a newline ends where it ends, which is the answer almost
/// every time and costs one byte to find out. Only a file some process died
/// partway through writing needs the walk backwards for the newline before the
/// fragment.
async fn inspect_tail(file: &dyn PrivateFileHandle) -> Result<TailBoundary, LedgerError> {
    let length = file.stat().await?.size;
    if length == 0 {
        return Ok(TailBoundary {
            length: 0,
            incomplete: false,
        });
    }
    if file.read_range(length - 1, 1).await? == b"\n" {
        return Ok(TailBoundary {
            length,
            incomplete: false,
        });
    }

    let mut cursor = length;
    while cursor > 0 {
        let start = cursor.saturating_sub(TAIL_WINDOW_BYTES as u64);
        let wanted = usize::try_from(cursor - start).unwrap_or(TAIL_WINDOW_BYTES);
        let window = file.read_range(start, wanted).await?;
        if window.len() != wanted {
            return Err(LedgerError::ReadFailed);
        }
        if let Some(newline) = window.iter().rposition(|byte| *byte == b'\n') {
            return Ok(TailBoundary {
                length: start + newline as u64 + 1,
                incomplete: true,
            });
        }
        cursor = start;
    }
    Ok(TailBoundary {
        length: 0,
        incomplete: true,
    })
}

/// The first `boundary` bytes of the file, all of them or none.
async fn read_prefix(file: &dyn PrivateFileHandle, boundary: u64) -> Result<Vec<u8>, LedgerError> {
    let wanted = usize::try_from(boundary).map_err(|_| StoreError::CapacityExceeded)?;
    let bytes = file.read_range(0, wanted).await?;
    if bytes.len() != wanted {
        return Err(LedgerError::ReadFailed);
    }
    Ok(bytes)
}

/// Reads what the ledger says, up to where its last whole record ends.
async fn read_to_boundary(file: &dyn PrivateFileHandle, boundary: u64) -> Result<Loaded, LedgerError> {
    if boundary > MAX_FILE_BYTES as u64 {
        return Err(StoreError::CapacityExceeded.into());
    }
    if boundary == 0 {
        return Ok(Loaded::default());
    }
    Ok(load_from_bytes(&read_prefix(file, boundary).await?)?)
}

async fn try_absorb_tail(
    index: &mut RecordIndex,
    file: &dyn PrivateFileHandle,
    boundary: u64,
) -> Result<bool, LedgerError> {
    if boundary - index.boundary > MAX_FILE_BYTES as u64 {
        return Ok(false);
    }
    if !verify_tail_sample(index, file).await? {
        return Ok(false);
    }
    let start = index.boundary;
    let tail_len = usize::try_from(boundary - start).map_err(|_| LedgerError::ReadFailed)?;
    let bytes = file
        .read_range(start, tail_len)
        .await
        .map_err(|_| LedgerError::ReadFailed)?;
    if bytes.is_empty() || bytes.last() != Some(&b'\n') {
        return Ok(false);
    }
    absorb_bytes(index, &bytes).map_err(LedgerError::from)?;
    index.boundary = boundary;
    index.capture_tail_sample(&bytes);
    index.incremental_absorbs += 1;
    Ok(true)
}

async fn verify_tail_sample(index: &RecordIndex, file: &dyn PrivateFileHandle) -> Result<bool, LedgerError> {
    if index.tail_sample_len == 0 {
        return Ok(false);
    }
    let start = index
        .boundary
        .checked_sub(index.tail_sample_len as u64)
        .ok_or(LedgerError::ReadFailed)?;
    let read = file
        .read_range(start, index.tail_sample_len)
        .await
        .map_err(|_| LedgerError::ReadFailed)?;
    Ok(read.len() == index.tail_sample_len && read == index.tail_sample[..index.tail_sample_len])
}

/// The profile directory's name, which the runtime chose, and which is therefore a name.
#[cfg(test)]
fn profile_name() -> LeafName {
    LeafName::new(Profile::DIR_NAME).expect("a name trogonai chose itself is a leaf name")
}

/// The ledger's name, which the runtime chose, and which is therefore a name.
fn usage_name() -> LeafName {
    LeafName::new(Profile::USAGE_FILE).expect("a name trogonai chose itself is a leaf name")
}

/// The lock's name, which the runtime chose, and which is therefore a name.
fn lock_name() -> LeafName {
    LeafName::new(USAGE_LOCK_FILE).expect("a name trogonai chose itself is a leaf name")
}

#[cfg(test)]
mod tests;
