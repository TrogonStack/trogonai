//! The small files a session directory keeps beside its log.
//!
//! So every record here is read back stricter than it needs to be. Keys must be
//! exactly the ones written, a number must be a number, an identifier must be
//! the lowercase hex it was written as, and a record larger than its ceiling is
//! refused unread. A marker that is nearly right is a marker written by
//! something that is not this format, and acting on it would hand a session a
//! position out of somebody else's log.
//!
//! The writing and reading of these files is the store's; this is only what
//! their bytes mean.

pub use crate::constants::AUTHORITY_FILE;
pub use crate::constants::AUTHORITY_INTENT_FILE;
pub use crate::constants::AUTHORITY_INTENT_MAX_BYTES;
pub use crate::constants::AUTHORITY_MAX_BYTES;
pub use crate::constants::CHECKPOINT_FILE;
pub use crate::constants::COMMIT_LOCK_FILE;
use crate::constants::COMPACTION_TEMP_PREFIX;
use crate::constants::COMPACTION_TEMP_SUFFIX;
pub use crate::constants::EVENTS_FILE;
pub use crate::constants::LOCK_DEADLINE_MS;
use crate::constants::LOG_MARKERS_SCHEMA_VERSION as SCHEMA_VERSION;
use crate::constants::LOG_MARKERS_WRITE_CANNOT_FAIL as WRITE_CANNOT_FAIL;
pub use crate::constants::MANIFEST_FILE;
pub use crate::constants::PUBLICATION_INTENT_FILE;
pub use crate::constants::PUBLICATION_INTENT_MAX_BYTES;
pub use crate::constants::SESSION_LOCK_FILE;
use crate::constants::STORAGE_FORMAT;
pub use crate::constants::WATERMARK_MAX_BYTES;
use crate::constants::WATERMARK_PREFIX;
use crate::constants::WATERMARK_SUFFIX;
use std::fmt::Write as _;
use std::num::NonZeroU64;

use serde_json::{Map, Value};
use trogonai_harness_types::{ContentHash, SessionId};

use crate::event_log::{EventIdentifier, parse_hex};
use crate::replay::CommitPosition;
use crate::stored_session::SessionFormatError;

/// Whether a session is being opened to be read or to be written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// Read what is there, and hold nothing.
    ReadOnly,
    /// Take the writer's lock and append.
    Writable,
}

/// Whether what a listing reads still describes the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionStatus {
    /// It does.
    Current,
    /// It does not, and the log is what to believe.
    Stale,
}

/// Whether leftovers found in a session directory are removed or only counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupMode {
    /// Say what is there and change nothing.
    ReportOnly,
    /// Remove what is safe to remove.
    Delete,
}

/// What a sweep of a session directory found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CleanupReport {
    /// How many leftovers were removed.
    pub removed: usize,
    /// How many would have been, had the sweep been allowed to.
    pub report_only: usize,
    /// How many were left alone because they may still be in use.
    pub ignored: usize,
}

/// How the authority over a session came to be held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthoritySource {
    /// The session was created in this format.
    NativeCreate,
    /// The session was carried over from an older one.
    LegacyMigration,
}

impl AuthoritySource {
    /// How it is written down.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NativeCreate => "native_create",
            Self::LegacyMigration => "legacy_migration",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "native_create" => Some(Self::NativeCreate),
            "legacy_migration" => Some(Self::LegacyMigration),
            _ => None,
        }
    }
}

/// Which operation an authority was being taken for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityKind {
    /// A session was coming into being.
    SessionCreate,
    /// An older session was being carried over.
    LegacyToV3,
}

impl AuthorityKind {
    /// How it is written down.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SessionCreate => "session_create",
            Self::LegacyToV3 => "legacy_to_v3",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "session_create" => Some(Self::SessionCreate),
            "legacy_to_v3" => Some(Self::LegacyToV3),
            _ => None,
        }
    }
}

/// What a commit being published was going to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationKind {
    /// Move the watermark further along the same log.
    WatermarkAdvance,
    /// Replace the log with a newly written run of it.
    LogGenerationReplace,
}

impl PublicationKind {
    /// How it is written down.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WatermarkAdvance => "watermark_advance",
            Self::LogGenerationReplace => "log_generation_replace",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "watermark_advance" => Some(Self::WatermarkAdvance),
            "log_generation_replace" => Some(Self::LogGenerationReplace),
            _ => None,
        }
    }
}

/// Whose session this directory is, and how it came to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityMarker {
    /// The session the directory holds.
    pub session_id: SessionId,
    /// What this holding of the authority is called.
    pub authority_id: EventIdentifier,
    /// How the authority came to be held.
    pub source: AuthoritySource,
}

impl AuthorityMarker {
    /// The bytes this marker is stored as.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the record would be larger
    /// than a marker may be.
    pub fn encode(&self) -> Result<String, SessionFormatError> {
        let mut out = String::from("{\"schema_version\":1,\"session_id\":");
        push_json_string(&mut out, self.session_id.as_str());
        writeln!(
            out,
            ",\"authority_id\":\"{}\",\"storage_format\":\"{STORAGE_FORMAT}\",\"source\":\"{}\"}}",
            self.authority_id,
            self.source.as_str()
        )
        .expect(WRITE_CANNOT_FAIL);
        within(out, AUTHORITY_MAX_BYTES)
    }

    /// The marker `bytes` hold.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the bytes are empty, larger
    /// than a marker may be, or not this record.
    pub fn decode(bytes: &[u8]) -> Result<Self, SessionFormatError> {
        let parsed = parse_within(bytes, AUTHORITY_MAX_BYTES)?;
        let object = exact(
            &parsed,
            &[
                "schema_version",
                "session_id",
                "authority_id",
                "storage_format",
                "source",
            ],
        )?;
        require_schema_version(object)?;
        if require_str(object, "storage_format")? != STORAGE_FORMAT {
            return Err(SessionFormatError::Malformed);
        }
        Ok(Self {
            session_id: require_session_id(object)?,
            authority_id: require_identifier(object, "authority_id")?,
            source: AuthoritySource::parse(require_str(object, "source")?).ok_or(SessionFormatError::Malformed)?,
        })
    }
}

/// What an older session looked like at the moment it was carried over.
///
/// It is written down so that a run which stops halfway can tell whether the
/// file it is looking at is still the one the carry-over started from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyFingerprint {
    /// What shape the older session was stored in.
    pub storage_format: String,
    /// How large the file was.
    pub primary_bytes: u64,
    /// What its contents digested to.
    pub primary_sha256: ContentHash,
}

/// An authority that was being taken when a run stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityIntent {
    /// The session it is about.
    pub session_id: SessionId,
    /// What this attempt is called.
    pub operation_id: EventIdentifier,
    /// What the attempt was for.
    pub kind: AuthorityKind,
    /// What the holding of the authority would be called.
    pub authority_id: EventIdentifier,
    /// What was there before, when the attempt was carrying something over.
    pub prior: Option<LegacyFingerprint>,
    /// Where the log would stand once the attempt finished.
    pub proposed: CommitPosition,
}

impl AuthorityIntent {
    /// The bytes this record is stored as.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the record would be larger
    /// than a pending authority record may be.
    pub fn encode(&self) -> Result<String, SessionFormatError> {
        let mut out = String::from("{\"schema_version\":1,\"session_id\":");
        push_json_string(&mut out, self.session_id.as_str());
        write!(
            out,
            ",\"operation_id\":\"{}\",\"kind\":\"{}\",\"authority_id\":\"{}\",\"prior\":",
            self.operation_id,
            self.kind.as_str(),
            self.authority_id
        )
        .expect(WRITE_CANNOT_FAIL);
        match &self.prior {
            Some(prior) => {
                out.push_str("{\"storage_format\":");
                push_json_string(&mut out, &prior.storage_format);
                write!(
                    out,
                    ",\"primary_bytes\":{},\"primary_sha256\":\"{}\"}}",
                    prior.primary_bytes, prior.primary_sha256
                )
                .expect(WRITE_CANNOT_FAIL);
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"proposed\":");
        push_authority_position(&mut out, self.proposed);
        out.push_str("}\n");
        within(out, AUTHORITY_INTENT_MAX_BYTES)
    }

    /// The record `bytes` hold.
    ///
    /// A carry-over says what it is carrying over and a fresh session says
    /// nothing was there, so a record that claims one and describes the other is
    /// refused: acting on it would either lose an older session or invent one.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the bytes are empty, larger
    /// than a pending authority record may be, or not this record.
    pub fn decode(bytes: &[u8]) -> Result<Self, SessionFormatError> {
        let parsed = parse_within(bytes, AUTHORITY_INTENT_MAX_BYTES)?;
        let object = exact(
            &parsed,
            &[
                "schema_version",
                "session_id",
                "operation_id",
                "kind",
                "authority_id",
                "prior",
                "proposed",
            ],
        )?;
        require_schema_version(object)?;
        let session_id = require_session_id(object)?;
        let kind = AuthorityKind::parse(require_str(object, "kind")?).ok_or(SessionFormatError::Malformed)?;

        let prior_value = at(object, "prior")?;
        let prior = if prior_value.is_null() {
            None
        } else {
            let prior_object = exact(prior_value, &["storage_format", "primary_bytes", "primary_sha256"])?;
            Some(LegacyFingerprint {
                storage_format: require_str(prior_object, "storage_format")?.to_owned(),
                primary_bytes: require_u64(prior_object, "primary_bytes")?,
                primary_sha256: require_digest(prior_object, "primary_sha256")?,
            })
        };
        if (kind == AuthorityKind::SessionCreate) != prior.is_none() {
            return Err(SessionFormatError::Malformed);
        }

        Ok(Self {
            session_id,
            operation_id: require_identifier(object, "operation_id")?,
            kind,
            authority_id: require_identifier(object, "authority_id")?,
            prior,
            proposed: parse_authority_position(at(object, "proposed")?)?,
        })
    }
}

/// A commit that was being published when a run stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationIntent {
    /// The session it is about.
    pub session_id: SessionId,
    /// What this attempt is called.
    pub operation_id: EventIdentifier,
    /// What the attempt was going to do.
    pub kind: PublicationKind,
    /// Where the log stood before it.
    pub prior: CommitPosition,
    /// Where the log would stand after it.
    pub proposed: CommitPosition,
}

impl PublicationIntent {
    /// The bytes this record is stored as.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the record would be larger
    /// than a pending publication record may be.
    pub fn encode(&self) -> Result<String, SessionFormatError> {
        let mut out = String::from("{\"schema_version\":1,\"session_id\":");
        push_json_string(&mut out, self.session_id.as_str());
        write!(
            out,
            ",\"operation_id\":\"{}\",\"kind\":\"{}\",\"prior\":",
            self.operation_id,
            self.kind.as_str()
        )
        .expect(WRITE_CANNOT_FAIL);
        push_commit_position(&mut out, self.prior);
        out.push_str(",\"proposed\":");
        push_commit_position(&mut out, self.proposed);
        out.push_str("}\n");
        within(out, PUBLICATION_INTENT_MAX_BYTES)
    }

    /// The record `bytes` hold.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the bytes are empty, larger
    /// than a pending publication record may be, or not this record.
    pub fn decode(bytes: &[u8]) -> Result<Self, SessionFormatError> {
        let parsed = parse_within(bytes, PUBLICATION_INTENT_MAX_BYTES)?;
        let object = exact(
            &parsed,
            &[
                "schema_version",
                "session_id",
                "operation_id",
                "kind",
                "prior",
                "proposed",
            ],
        )?;
        require_schema_version(object)?;
        Ok(Self {
            session_id: require_session_id(object)?,
            operation_id: require_identifier(object, "operation_id")?,
            kind: PublicationKind::parse(require_str(object, "kind")?).ok_or(SessionFormatError::Malformed)?,
            prior: parse_commit_position(at(object, "prior")?)?,
            proposed: parse_commit_position(at(object, "proposed")?)?,
        })
    }
}

/// How far a session has been committed, and whose session it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedWatermark {
    /// The session the watermark is about.
    pub session_id: SessionId,
    /// How far it has been committed.
    pub position: CommitPosition,
}

impl DecodedWatermark {
    /// The bytes a watermark is stored as.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the record would be larger
    /// than a watermark may be.
    pub fn encode(&self) -> Result<String, SessionFormatError> {
        let mut out = String::from("{\"schema_version\":1,\"session_id\":");
        push_json_string(&mut out, self.session_id.as_str());
        writeln!(
            out,
            ",\"log_generation\":\"{}\",\"through_seq\":{},\"through_event_id\":\"{}\",\"through_event_log_bytes\":{}}}",
            self.position.log_generation,
            self.position.through_seq,
            self.position.through_event_id,
            self.position.through_event_log_bytes
        )
        .expect(WRITE_CANNOT_FAIL);
        within(out, WATERMARK_MAX_BYTES)
    }

    /// The watermark `bytes` hold.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the bytes are empty, larger
    /// than a watermark may be, or not this record.
    pub fn decode(bytes: &[u8]) -> Result<Self, SessionFormatError> {
        let parsed = parse_within(bytes, WATERMARK_MAX_BYTES)?;
        let object = exact(
            &parsed,
            &[
                "schema_version",
                "session_id",
                "log_generation",
                "through_seq",
                "through_event_id",
                "through_event_log_bytes",
            ],
        )?;
        require_schema_version(object)?;
        Ok(Self {
            session_id: require_session_id(object)?,
            position: CommitPosition {
                log_generation: require_identifier(object, "log_generation")?,
                through_seq: require_nonzero(object, "through_seq")?,
                through_event_id: require_identifier(object, "through_event_id")?,
                through_event_log_bytes: require_nonzero(object, "through_event_log_bytes")?,
            },
        })
    }

    /// The position `bytes` hold, when they are about this session and this run
    /// of its log.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] when the bytes are not a
    /// watermark, or are somebody else's.
    pub fn position_for(
        bytes: &[u8],
        session_id: &SessionId,
        generation: EventIdentifier,
    ) -> Result<CommitPosition, SessionFormatError> {
        let decoded = Self::decode(bytes)?;
        if &decoded.session_id != session_id || decoded.position.log_generation != generation {
            return Err(SessionFormatError::Malformed);
        }
        Ok(decoded.position)
    }
}

/// What the watermark of one run of a log is called.
#[must_use]
pub fn watermark_name(generation: EventIdentifier) -> String {
    format!("commit.{generation}.json")
}

/// What a half-finished compaction of one run of a log is called.
#[must_use]
pub fn compaction_temp_name(generation: EventIdentifier) -> String {
    format!("{COMPACTION_TEMP_PREFIX}{generation}{COMPACTION_TEMP_SUFFIX}")
}

/// Which of the two files a compaction leaves behind a name belongs to.
///
/// The two are read back differently, so a sweep has to know which it is
/// holding before it can say whether the file is whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupCandidateKind {
    /// A watermark saying where a run of the log ended.
    Watermark,
    /// A log a compaction was writing out again.
    CompactionTemp,
}

/// The leftover a name in a session directory names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupCandidate {
    /// What the file is.
    pub kind: CleanupCandidateKind,
    /// The run of the log it belongs to.
    pub generation: EventIdentifier,
}

/// The leftover a name in a session directory names, when it names one.
///
/// `None` for every name that is not one of the two files a compaction leaves
/// behind, which is most of what a session directory holds. A caller sweeping
/// up compares the run that comes back against the run the manifest names: a
/// file from the current run is not leftover, it is in use.
#[must_use]
pub fn cleanup_candidate(name: &str) -> Option<CleanupCandidate> {
    let (kind, generation) = name
        .strip_prefix(WATERMARK_PREFIX)
        .and_then(|rest| rest.strip_suffix(WATERMARK_SUFFIX))
        .map(|generation| (CleanupCandidateKind::Watermark, generation))
        .or_else(|| {
            name.strip_prefix(COMPACTION_TEMP_PREFIX)
                .and_then(|rest| rest.strip_suffix(COMPACTION_TEMP_SUFFIX))
                .map(|generation| (CleanupCandidateKind::CompactionTemp, generation))
        })?;
    Some(CleanupCandidate {
        kind,
        generation: EventIdentifier::parse(generation)?,
    })
}

/// The run of the log a leftover file in a session directory belongs to.
#[must_use]
pub fn cleanup_candidate_generation(name: &str) -> Option<EventIdentifier> {
    cleanup_candidate(name).map(|candidate| candidate.generation)
}

/// Whether the watermark a session directory holds can be believed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitWatermarkStatus {
    /// It says a position the log stands at.
    Valid,
    /// There is none.
    Missing,
    /// There is one, and it is not a watermark.
    Invalid,
    /// There is one, and it belongs to another session or another run.
    Mismatched,
}

/// What was made of a session directory's watermark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitWatermarkInspection {
    /// Whether it can be believed.
    pub status: CommitWatermarkStatus,
    /// Where it says the log stands, when it can be.
    pub position: Option<CommitPosition>,
}

impl CommitWatermarkInspection {
    /// A finding that names no position.
    #[must_use]
    pub const fn nothing_to_believe(status: CommitWatermarkStatus) -> Self {
        Self { status, position: None }
    }

    /// A watermark that says where the log stands.
    #[must_use]
    pub const fn believed(position: CommitPosition) -> Self {
        Self {
            status: CommitWatermarkStatus::Valid,
            position: Some(position),
        }
    }
}

fn push_commit_position(out: &mut String, position: CommitPosition) {
    write!(
        out,
        "{{\"log_generation\":\"{}\",\"through_seq\":{},\"through_event_id\":\"{}\",\"through_event_log_bytes\":{}}}",
        position.log_generation, position.through_seq, position.through_event_id, position.through_event_log_bytes
    )
    .expect(WRITE_CANNOT_FAIL);
}

fn push_authority_position(out: &mut String, position: CommitPosition) {
    write!(
        out,
        "{{\"storage_format\":\"{STORAGE_FORMAT}\",\"log_generation\":\"{}\",\"through_seq\":{},\"through_event_id\":\"{}\",\"through_event_log_bytes\":{}}}",
        position.log_generation,
        position.through_seq,
        position.through_event_id,
        position.through_event_log_bytes
    )
    .expect(WRITE_CANNOT_FAIL);
}

fn parse_commit_position(value: &Value) -> Result<CommitPosition, SessionFormatError> {
    let object = exact(
        value,
        &[
            "log_generation",
            "through_seq",
            "through_event_id",
            "through_event_log_bytes",
        ],
    )?;
    position_fields(object)
}

fn parse_authority_position(value: &Value) -> Result<CommitPosition, SessionFormatError> {
    let object = exact(
        value,
        &[
            "storage_format",
            "log_generation",
            "through_seq",
            "through_event_id",
            "through_event_log_bytes",
        ],
    )?;
    if require_str(object, "storage_format")? != STORAGE_FORMAT {
        return Err(SessionFormatError::Malformed);
    }
    position_fields(object)
}

fn position_fields(object: &Map<String, Value>) -> Result<CommitPosition, SessionFormatError> {
    Ok(CommitPosition {
        log_generation: require_identifier(object, "log_generation")?,
        through_seq: require_nonzero(object, "through_seq")?,
        through_event_id: require_identifier(object, "through_event_id")?,
        through_event_log_bytes: require_nonzero(object, "through_event_log_bytes")?,
    })
}

fn within(out: String, ceiling: usize) -> Result<String, SessionFormatError> {
    if out.len() > ceiling {
        return Err(SessionFormatError::Malformed);
    }
    Ok(out)
}

fn parse_within(bytes: &[u8], ceiling: usize) -> Result<Value, SessionFormatError> {
    if bytes.is_empty() || bytes.len() > ceiling {
        return Err(SessionFormatError::Malformed);
    }
    serde_json::from_slice(bytes).map_err(|_| SessionFormatError::Malformed)
}

fn exact<'value>(value: &'value Value, keys: &[&str]) -> Result<&'value Map<String, Value>, SessionFormatError> {
    crate::durable::exact_object(value, keys)
}

fn at<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Value, SessionFormatError> {
    object.get(key).ok_or(SessionFormatError::Malformed)
}

fn require_schema_version(object: &Map<String, Value>) -> Result<(), SessionFormatError> {
    if require_u64(object, "schema_version")? != SCHEMA_VERSION {
        return Err(SessionFormatError::Malformed);
    }
    Ok(())
}

fn require_str<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value str, SessionFormatError> {
    at(object, key)?.as_str().ok_or(SessionFormatError::Malformed)
}

fn require_u64(object: &Map<String, Value>, key: &str) -> Result<u64, SessionFormatError> {
    at(object, key)?.as_u64().ok_or(SessionFormatError::Malformed)
}

fn require_nonzero(object: &Map<String, Value>, key: &str) -> Result<NonZeroU64, SessionFormatError> {
    NonZeroU64::new(require_u64(object, key)?).ok_or(SessionFormatError::Malformed)
}

fn require_session_id(object: &Map<String, Value>) -> Result<SessionId, SessionFormatError> {
    SessionId::new(require_str(object, "session_id")?).map_err(|_| SessionFormatError::Malformed)
}

fn require_identifier(object: &Map<String, Value>, key: &str) -> Result<EventIdentifier, SessionFormatError> {
    EventIdentifier::parse(require_str(object, key)?).ok_or(SessionFormatError::Malformed)
}

fn require_digest(object: &Map<String, Value>, key: &str) -> Result<ContentHash, SessionFormatError> {
    parse_hex::<32>(require_str(object, key)?)
        .map(ContentHash::from_bytes)
        .ok_or(SessionFormatError::Malformed)
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&Value::String(value.to_owned()).to_string());
}

#[cfg(test)]
#[path = "log_markers_tests.rs"]
mod tests;
