//! Who owns a session directory, and what a half-finished migration left in it.
//!
//! Two small records answer that. `authority.json` says a directory is the
//! current format and names the run that owns it. `authority.pending.json` is
//! the fence: it exists only while a directory is being created or migrated,
//! and its presence means nobody else may read the directory yet. The fence
//! carries what the old snapshot was, byte for byte, so a migration that was
//! interrupted can tell whether the snapshot it was copying is still the one
//! it measured.
//!
//! What lives here is what those two records mean. Opening the directory,
//! taking the lock, writing the fence and clearing it belong to the store.

use crate::constants::AUTHORITY_SCHEMA_VERSION;
pub use crate::constants::EVENT_LOG_SCHEMA_VERSION;
use crate::constants::EVENT_LOG_STORAGE_FORMAT;
pub(crate) use crate::constants::LEGACY_MANIFEST_FILE;
use std::num::NonZeroU64;

use serde_json::{Map, Value};

use trogonai_harness_host::{
    FileKind, HostFailureError, LeafName, PrivateDirHandle, PrivateFileHandle, PrivateStore, Stat,
};
use trogonai_harness_types::{ContentHash, SessionId};

use crate::event_log::{EventIdentifier, parse_hex};
use crate::log_markers::{
    AUTHORITY_FILE, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES, AUTHORITY_MAX_BYTES, MANIFEST_FILE, OpenMode,
};
use crate::projection::{EventFileKind, EventFileStat, MANIFEST_MAX_BYTES, decode_manifest};
use crate::replay::CommitPosition;
use crate::stored_session::{SchemaVersion, SessionFormatError, parse_schema_version};

/// Which of the two shapes a session directory is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityClassification {
    /// The current event log with its projection.
    SchemaV3,
    /// One of the older single-file snapshots.
    Legacy,
}

/// How a directory came to be in the current format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthoritySource {
    /// It was created that way.
    NativeCreate,
    /// It was migrated from a snapshot.
    LegacyMigration,
}

impl AuthoritySource {
    /// The word this source is stored as.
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

/// What `authority.json` says about the directory holding it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityMarker {
    /// The session the directory holds.
    pub session_id: SessionId,
    /// The run of the log that owns it.
    pub authority_id: EventIdentifier,
    /// How it came to be in the current format.
    pub source: AuthoritySource,
}

/// The snapshot a migration measured before it started copying it.
///
/// A migration that was interrupted compares this against what is still on
/// disk. All three have to agree, because a snapshot that grew back to the same
/// length with different content is a different snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyFingerprint {
    /// Which of the two snapshot formats it was.
    pub schema: SchemaVersion,
    /// How long it was.
    pub primary_bytes: u64,
    /// What it hashed to.
    pub primary_sha256: ContentHash,
}

/// What a fence is in the middle of doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityTransitionKind {
    /// Bringing a new session directory into being.
    SessionCreate,
    /// Turning a snapshot into an event log.
    LegacyToV3,
}

impl AuthorityTransitionKind {
    /// The word this kind is stored as.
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

/// What `authority.pending.json` says is being done to the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityTransition {
    /// The session being brought over.
    pub session_id: SessionId,
    /// What is being done.
    pub kind: AuthorityTransitionKind,
    /// The run of the log that will own the directory when this finishes.
    pub authority_id: EventIdentifier,
    /// The snapshot being replaced, for a migration; nothing, for a creation.
    pub prior: Option<LegacyFingerprint>,
    /// The boundary the log will stand at when this finishes.
    pub proposed: CommitPosition,
}

/// Reads `authority.json`.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for anything that is not a marker
/// of the version this runtime writes.
pub fn parse_authority_marker(bytes: &[u8]) -> Result<AuthorityMarker, SessionFormatError> {
    let document: Value = serde_json::from_slice(bytes).map_err(|_| SessionFormatError::Malformed)?;
    let object = document.as_object().ok_or(SessionFormatError::Malformed)?;
    if json_u64(object, "schema_version")? != AUTHORITY_SCHEMA_VERSION
        || object_string(object, "storage_format")? != EVENT_LOG_STORAGE_FORMAT
    {
        return Err(SessionFormatError::Malformed);
    }
    let source = AuthoritySource::parse(object_string(object, "source")?).ok_or(SessionFormatError::Malformed)?;
    Ok(AuthorityMarker {
        session_id: session_id(object_string(object, "session_id")?)?,
        authority_id: parse_identifier(object_string(object, "authority_id")?)?,
        source,
    })
}

/// Reads `authority.pending.json`.
///
/// Every key the record may hold is named, and nothing else is allowed: a fence
/// with a field this runtime does not understand is a fence written by a runtime that
/// knew something this one does not, and reading past it would mean acting on
/// half a promise.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for anything that is not a fence
/// of the version this runtime writes.
pub fn parse_authority_transition(bytes: &[u8]) -> Result<AuthorityTransition, SessionFormatError> {
    let document: Value = serde_json::from_slice(bytes).map_err(|_| SessionFormatError::Malformed)?;
    let object = exact_json_object(
        &document,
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
    if json_u64(object, "schema_version")? != AUTHORITY_SCHEMA_VERSION {
        return Err(SessionFormatError::Malformed);
    }
    let session_id = session_id(object_string(object, "session_id")?)?;
    parse_identifier(object_string(object, "operation_id")?)?;
    let kind = AuthorityTransitionKind::parse(object_string(object, "kind")?).ok_or(SessionFormatError::Malformed)?;
    let authority_id = parse_identifier(object_string(object, "authority_id")?)?;
    let prior_value = object.get("prior").ok_or(SessionFormatError::Malformed)?;
    let prior = match kind {
        AuthorityTransitionKind::SessionCreate => {
            if !prior_value.is_null() {
                return Err(SessionFormatError::Malformed);
            }
            None
        }
        AuthorityTransitionKind::LegacyToV3 => Some(parse_legacy_fingerprint(prior_value)?),
    };
    Ok(AuthorityTransition {
        session_id,
        kind,
        authority_id,
        prior,
        proposed: parse_proposed_position(object.get("proposed").ok_or(SessionFormatError::Malformed)?)?,
    })
}

fn parse_legacy_fingerprint(value: &Value) -> Result<LegacyFingerprint, SessionFormatError> {
    let object = exact_json_object(value, &["storage_format", "primary_bytes", "primary_sha256"])?;
    let schema = SchemaVersion::from_storage_format(object_string(object, "storage_format")?)
        .ok_or(SessionFormatError::Malformed)?;
    Ok(LegacyFingerprint {
        schema,
        primary_bytes: json_u64(object, "primary_bytes")?,
        primary_sha256: parse_digest(object_string(object, "primary_sha256")?)?,
    })
}

fn parse_proposed_position(value: &Value) -> Result<CommitPosition, SessionFormatError> {
    let object = exact_json_object(
        value,
        &[
            "storage_format",
            "log_generation",
            "through_seq",
            "through_event_id",
            "through_event_log_bytes",
        ],
    )?;
    if object_string(object, "storage_format")? != EVENT_LOG_STORAGE_FORMAT {
        return Err(SessionFormatError::Malformed);
    }
    Ok(CommitPosition {
        log_generation: parse_identifier(object_string(object, "log_generation")?)?,
        through_seq: positive(json_u64(object, "through_seq")?)?,
        through_event_id: parse_identifier(object_string(object, "through_event_id")?)?,
        through_event_log_bytes: positive(json_u64(object, "through_event_log_bytes")?)?,
    })
}

/// The object behind a value, if it holds exactly the keys named and no others.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for a value that is not an object,
/// and for one missing a key or carrying one that was not asked for.
pub fn exact_json_object<'value>(
    value: &'value Value,
    expected_keys: &[&str],
) -> Result<&'value Map<String, Value>, SessionFormatError> {
    let object = value.as_object().ok_or(SessionFormatError::Malformed)?;
    if object.len() != expected_keys.len() {
        return Err(SessionFormatError::Malformed);
    }
    if object.keys().any(|key| !expected_keys.contains(&key.as_str())) {
        return Err(SessionFormatError::Malformed);
    }
    Ok(object)
}

fn parse_digest(raw: &str) -> Result<ContentHash, SessionFormatError> {
    parse_hex::<32>(raw)
        .map(ContentHash::from_bytes)
        .ok_or(SessionFormatError::Malformed)
}

/// Whether the bytes on disk are still the snapshot a fence measured.
///
/// All three have to agree. A snapshot of the same length is not the same
/// snapshot, and neither is one that hashes the same under a different format.
#[must_use]
pub fn legacy_fingerprint_matches(bytes: &[u8], expected: &LegacyFingerprint) -> bool {
    if bytes.len() as u64 != expected.primary_bytes {
        return false;
    }
    let Ok(text) = str::from_utf8(bytes) else {
        return false;
    };
    let Ok(schema) = parse_schema_version(text) else {
        return false;
    };
    schema == expected.schema && ContentHash::of(bytes) == expected.primary_sha256
}

/// Holds a fence to naming the session whose directory it was found in.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when it names another session,
/// which means the directory holds a fence that is not about it.
pub fn require_authority_transition_session(
    transition: &AuthorityTransition,
    session_id: &SessionId,
) -> Result<(), SessionFormatError> {
    if &transition.session_id != session_id {
        return Err(SessionFormatError::Malformed);
    }
    Ok(())
}

/// The version a manifest or snapshot claims, without reading the rest of it.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the bytes are not an object
/// carrying a whole, non-negative version.
pub fn manifest_schema_version(bytes: &[u8]) -> Result<u64, SessionFormatError> {
    let document: Value = serde_json::from_slice(bytes).map_err(|_| SessionFormatError::Malformed)?;
    let object = document.as_object().ok_or(SessionFormatError::Malformed)?;
    json_u64(object, "schema_version")
}

/// The string a key holds.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the key is absent or holds
/// something that is not a string.
pub fn object_string<'object>(
    object: &'object Map<String, Value>,
    key: &str,
) -> Result<&'object str, SessionFormatError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SessionFormatError::Malformed)
}

/// The count a key holds.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the key is absent, or holds
/// something that is not a whole number that fits a count.
pub fn json_u64(object: &Map<String, Value>, key: &str) -> Result<u64, SessionFormatError> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .ok_or(SessionFormatError::Malformed)
}

/// Reads an identifier back from the one spelling the runtime writes it in.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for anything that is not exactly
/// thirty-two lowercase hex digits.
pub fn parse_identifier(raw: &str) -> Result<EventIdentifier, SessionFormatError> {
    EventIdentifier::parse(raw).ok_or(SessionFormatError::Malformed)
}

/// What a session directory could not be read as.
#[derive(Debug, thiserror::Error)]
pub enum AuthorityError {
    /// What is in the directory is not what the runtime writes.
    #[error("the session directory holds something trogonai did not write")]
    Malformed,
    /// There is no session there, whatever else the directory holds.
    #[error("there is no session there")]
    NotFound,
    /// A creation or a migration is in flight, so nobody may read yet.
    #[error("the session is being written and cannot be read yet")]
    BoundaryUnavailable,
    /// An entry is not the plain, singly-named file it has to be.
    #[error("a session file is not the plain file it should be")]
    PathUnsafe,
    /// The snapshot being migrated is longer than one that can be held at once.
    #[error("the session being migrated holds more bytes than trogonai can read at once")]
    MigrationTooLarge,
    /// A rolled-back migration left the directory in no state the runtime can name.
    #[error("the interrupted migration left the session in a state trogonai cannot resolve")]
    MigrationIndeterminate,
    /// Everything was rolled back except the fence, which is still standing.
    #[error("the interrupted migration was rolled back but its fence is still there")]
    IntentCleanupPending,
    /// The host refused.
    #[error("the host could not read the session directory: {0}")]
    Host(#[from] HostFailureError),
}

impl AuthorityError {
    /// What a trace line calls this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Malformed => "InvalidSessionFormat",
            Self::NotFound => "SessionNotFound",
            Self::BoundaryUnavailable => "SessionAuthorityBoundaryUnavailable",
            Self::PathUnsafe => "DurablePathUnsafe",
            Self::MigrationTooLarge => "LegacySessionTooLarge",
            Self::MigrationIndeterminate => "SessionMigrationIndeterminate",
            Self::IntentCleanupPending => "SessionMigrationIntentCleanupPending",
            Self::Host(_) => "SessionStoreUnavailable",
        }
    }
}

impl From<SessionFormatError> for AuthorityError {
    fn from(_: SessionFormatError) -> Self {
        Self::Malformed
    }
}

/// The front half of both classifications: refuse a fence, then read the marker.
///
/// `None` means there is no marker, which the two callers read differently.
async fn classify_marker(
    session_dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<Option<AuthorityClassification>, AuthorityError> {
    require_authority_fence_absent(session_dir, session_id).await?;
    let Some(marker) = load_authority_marker(session_dir).await? else {
        return Ok(None);
    };
    if &marker.session_id != session_id {
        return Err(AuthorityError::Malformed);
    }
    Ok(Some(AuthorityClassification::SchemaV3))
}

/// What `authority.json` says, or nothing when the directory does not say.
///
/// Nothing is not the same as a marker that says nothing readable: a directory
/// with no marker is an older session, and a directory whose marker cannot be
/// read is a session nobody may touch.
///
/// # Errors
///
/// Returns [`AuthorityError::Malformed`] when the marker is not one the runtime wrote,
/// and [`AuthorityError::PathUnsafe`] when it is not a plain file of its own.
pub async fn load_authority_marker(
    session_dir: &dyn PrivateDirHandle,
) -> Result<Option<AuthorityMarker>, AuthorityError> {
    let Some(bytes) = read_optional_session_file(session_dir, AUTHORITY_FILE, AUTHORITY_MAX_BYTES).await? else {
        return Ok(None);
    };
    Ok(Some(parse_authority_marker(&bytes)?))
}

/// The fence a migration or a creation left standing, if one is standing.
///
/// # Errors
///
/// Returns [`AuthorityError::Malformed`] when what is standing is not a fence
/// The runtime wrote, and whatever the host said when it could not be read.
pub async fn load_authority_transition_optional(
    session_dir: &dyn PrivateDirHandle,
) -> Result<Option<AuthorityTransition>, AuthorityError> {
    let Some(bytes) =
        read_optional_session_file(session_dir, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES).await?
    else {
        return Ok(None);
    };
    parse_authority_transition(&bytes)
        .map(Some)
        .map_err(|_| AuthorityError::Malformed)
}

/// Which of the two shapes the directory is in.
///
/// A directory with no marker but a finished manifest is a creation that was
/// interrupted before its marker was written, and is reported as no session at
/// all. Reading it as a snapshot would be reading a manifest as the thing it
/// describes.
///
/// # Errors
///
/// Returns [`AuthorityError::BoundaryUnavailable`] while a fence stands,
/// [`AuthorityError::NotFound`] for that interrupted creation, and
/// [`AuthorityError::Malformed`] when the directory names another session.
pub async fn classify_authority(
    session_dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<AuthorityClassification, AuthorityError> {
    if let Some(classification) = classify_marker(session_dir, session_id).await? {
        return Ok(classification);
    }
    if is_prepared_creation_orphan(session_dir, session_id).await? {
        return Err(AuthorityError::NotFound);
    }
    Ok(AuthorityClassification::Legacy)
}

/// [`classify_authority`] without the interrupted-creation check.
///
/// A snapshot too long to be migrated under the ordinary limit is still a
/// snapshot, and the caller that asked for it by name is entitled to have it
/// read as one.
///
/// # Errors
///
/// The same as [`classify_authority`], less [`AuthorityError::NotFound`].
pub async fn classify_authority_allowing_large_legacy(
    session_dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<AuthorityClassification, AuthorityError> {
    Ok(classify_marker(session_dir, session_id)
        .await?
        .unwrap_or(AuthorityClassification::Legacy))
}

/// Whether the directory holds a finished manifest and no marker.
async fn is_prepared_creation_orphan(
    session_dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<bool, AuthorityError> {
    let Some(file) = open_session_file(session_dir, MANIFEST_FILE, OpenMode::ReadOnly).await? else {
        return Ok(false);
    };
    let size = file.stat().await?.size;
    if !usize::try_from(size).is_ok_and(|size| size <= MANIFEST_MAX_BYTES) {
        return Ok(false);
    }
    let Ok(bytes) = read_exact_legacy_file(file.as_ref(), size).await else {
        return Err(AuthorityError::Malformed);
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(false);
    };
    if !matches!(manifest_schema_version(text.as_bytes()), Ok(EVENT_LOG_SCHEMA_VERSION)) {
        return Ok(false);
    }
    let manifest = decode_manifest(&text).map_err(|_| AuthorityError::Malformed)?;
    if &manifest.id != session_id {
        return Err(AuthorityError::Malformed);
    }
    Ok(true)
}

/// Refuses a directory a fence is standing over.
///
/// Every read path goes through this. A directory in the middle of being
/// migrated holds a snapshot that is about to stop being the truth and a log
/// that is not yet, and a reader that picked either would be reading a session
/// that never existed.
///
/// # Errors
///
/// Returns [`AuthorityError::BoundaryUnavailable`] when a fence for this
/// session stands, and [`AuthorityError::Malformed`] when the one standing
/// names another session.
pub async fn require_authority_fence_absent(
    session_dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<(), AuthorityError> {
    let Some(bytes) =
        read_optional_session_file(session_dir, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES).await?
    else {
        return Ok(());
    };
    require_authority_transition_session(&parse_authority_transition(&bytes)?, session_id)?;
    Err(AuthorityError::BoundaryUnavailable)
}

/// The snapshot under `name`, if it is still the one the fence measured.
///
/// A snapshot that is there but no longer matches is the same answer as no
/// snapshot: it is not the one this rollback was going to put back. A file
/// longer than the length that was measured is one of those answers rather than
/// an unreadable directory, which is the whole reason the read is given one byte
/// more than the fence recorded.
async fn legacy_primary_bytes(
    session_dir: &dyn PrivateDirHandle,
    name: &str,
    expected: &LegacyFingerprint,
) -> Result<Option<Vec<u8>>, AuthorityError> {
    let max_bytes = expected
        .primary_bytes
        .checked_add(1)
        .and_then(|limit| usize::try_from(limit).ok())
        .ok_or(AuthorityError::MigrationTooLarge)?;
    let Some(file) = open_session_file(session_dir, name, OpenMode::ReadOnly).await? else {
        return Ok(None);
    };
    let bytes = match file.read_all(max_bytes).await {
        Ok(bytes) => bytes,
        Err(HostFailureError::TooLarge) => return Ok(None),
        Err(_) => return Err(AuthorityError::Malformed),
    };
    Ok(legacy_fingerprint_matches(&bytes, expected).then_some(bytes))
}

/// Removes an entry, and is content if there was none.
async fn remove_session_entry_if_present(session_dir: &dyn PrivateDirHandle, name: &str) -> Result<(), AuthorityError> {
    match session_dir.remove_child(&leaf(name)?).await {
        Ok(()) | Err(HostFailureError::NotFound) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Rolls an interrupted migration back to the snapshot it started from.
///
/// The order is the whole of it. The snapshot goes back first, then the marker
/// that would make the directory read as the current format comes off, then the
/// directory is synced, and only then is the fence cleared. A crash anywhere
/// before the last step leaves the fence standing, which is what makes the next
/// run do this again rather than read a directory that is half of each format.
///
/// # Errors
///
/// Returns [`AuthorityError::MigrationIndeterminate`] when neither copy of the
/// snapshot is the one the fence measured, or when a step that has to hold does
/// not, and [`AuthorityError::IntentCleanupPending`] when everything was put
/// back but the fence itself could not be cleared.
pub async fn restore_legacy_authority(
    session: &PrivateStore,
    transition: &AuthorityTransition,
) -> Result<(), AuthorityError> {
    let prior = transition.prior.ok_or(AuthorityError::Malformed)?;
    let session_dir = session.handle().as_ref();
    if legacy_primary_bytes(session_dir, MANIFEST_FILE, &prior)
        .await?
        .is_none()
    {
        let stable = legacy_primary_bytes(session_dir, LEGACY_MANIFEST_FILE, &prior)
            .await?
            .ok_or(AuthorityError::MigrationIndeterminate)?;
        session
            .replace(&leaf(MANIFEST_FILE)?, &stable)
            .await
            .map_err(|_| AuthorityError::MigrationIndeterminate)?;
    }
    remove_session_entry_if_present(session_dir, AUTHORITY_FILE)
        .await
        .map_err(|_| AuthorityError::MigrationIndeterminate)?;
    session_dir
        .sync()
        .await
        .map_err(|_| AuthorityError::MigrationIndeterminate)?;
    legacy_primary_bytes(session_dir, MANIFEST_FILE, &prior)
        .await?
        .ok_or(AuthorityError::MigrationIndeterminate)?;
    if entry_exists_relative(session_dir, AUTHORITY_FILE).await? {
        return Err(AuthorityError::MigrationIndeterminate);
    }
    delete_session_entry(session_dir, AUTHORITY_INTENT_FILE)
        .await
        .map_err(|_| AuthorityError::IntentCleanupPending)
}

/// Everything under `name`, up to `max_bytes`, or nothing when it is not there.
///
/// # Errors
///
/// Returns [`AuthorityError::PathUnsafe`] when what is there is not a lone
/// plain file, and [`AuthorityError::Malformed`] when it cannot be read whole,
/// which includes it holding more than `max_bytes`.
pub async fn read_optional_session_file(
    session_dir: &dyn PrivateDirHandle,
    name: &str,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, AuthorityError> {
    let Some(file) = open_session_file(session_dir, name, OpenMode::ReadOnly).await? else {
        return Ok(None);
    };
    file.read_all(max_bytes)
        .await
        .map(Some)
        .map_err(|_| AuthorityError::Malformed)
}

/// Opens a file in a session directory, without following a name out of it.
///
/// # Errors
///
/// Returns [`AuthorityError::PathUnsafe`] when the name leads to a symlink, a
/// directory, or a file that has another name somewhere else.
pub async fn open_session_file(
    session_dir: &dyn PrivateDirHandle,
    name: &str,
    mode: OpenMode,
) -> Result<Option<Box<dyn PrivateFileHandle>>, AuthorityError> {
    let name = leaf(name)?;
    let opened = match mode {
        OpenMode::ReadOnly => session_dir.open_child_file(&name).await,
        OpenMode::Writable => session_dir.open_existing_child_file(&name).await,
    };
    let file = match opened {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(None),
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
            return Err(AuthorityError::PathUnsafe);
        }
        Err(error) => return Err(error.into()),
    };
    verify_opened_session_file(file.stat().await?, mode)?;
    Ok(Some(file))
}

/// Holds an opened file to being the only name for a plain file.
fn verify_opened_session_file(stat: Stat, mode: OpenMode) -> Result<(), AuthorityError> {
    if !matches!(stat.kind, FileKind::File) || stat.links > 1 {
        return Err(AuthorityError::PathUnsafe);
    }
    // A replacement can unlink the file this handle holds after it was opened
    // and before it was stat'd. What is held is still an unchanging snapshot of
    // what was there, so a reader may keep it; a writer may not, because what it
    // wrote would go nowhere.
    if matches!(mode, OpenMode::Writable) && stat.links != 1 {
        return Err(AuthorityError::PathUnsafe);
    }
    Ok(())
}

/// Whether `name` is there, whatever it turns out to be.
///
/// # Errors
///
/// Returns [`AuthorityError::PathUnsafe`] when the name cannot be looked at
/// without leaving the directory.
pub async fn entry_exists_relative(session_dir: &dyn PrivateDirHandle, name: &str) -> Result<bool, AuthorityError> {
    match session_dir.stat_child(&leaf(name)?).await {
        Ok(entry) => Ok(entry.is_some()),
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => Err(AuthorityError::PathUnsafe),
        Err(error) => Err(error.into()),
    }
}

/// What the filesystem says about a session's log.
///
/// This is the fingerprint a projection is held against: a manifest describes a
/// log that stood exactly here, and a log that has been replaced under it is a
/// different file even at the same length.
///
/// # Errors
///
/// Returns [`AuthorityError::Malformed`] when there is no log, and
/// [`AuthorityError::PathUnsafe`] when what is there is not the only name for a
/// plain file.
pub async fn event_file_stat(session_dir: &dyn PrivateDirHandle, name: &str) -> Result<EventFileStat, AuthorityError> {
    let stat = match session_dir.stat_child(&leaf(name)?).await {
        Ok(Some(stat)) => stat,
        Ok(None) => return Err(AuthorityError::Malformed),
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
            return Err(AuthorityError::PathUnsafe);
        }
        Err(error) => return Err(error.into()),
    };
    if !stat.is_lone_file() {
        return Err(AuthorityError::PathUnsafe);
    }
    Ok(EventFileStat {
        device: stat.device,
        inode: stat.inode,
        kind: EventFileKind::Regular,
        mode: u64::from(stat.mode.bits()),
        link_count: stat.links,
        size: stat.size,
        mtime_ns: stat.modified_ns,
        ctime_ns: stat.changed_ns,
    })
}

/// Removes an entry and makes the removal outlast the process.
///
/// # Errors
///
/// Returns whatever the host said about the removal or the sync. A removal the
/// host reported and then lost would leave a fence standing that nothing will
/// clear.
pub async fn delete_session_entry(session_dir: &dyn PrivateDirHandle, name: &str) -> Result<(), AuthorityError> {
    session_dir.remove_child(&leaf(name)?).await?;
    session_dir.sync().await?;
    Ok(())
}

/// Reads a snapshot whose length is already known, and one byte more.
///
/// The extra byte is how a file that grew between the stat and the read is
/// caught: the read comes back longer than the length that was measured, and
/// the caller that was going to hash it against that length does not.
///
/// # Errors
///
/// Returns [`AuthorityError::MigrationTooLarge`] when the length will not fit
/// a read, and whatever the host said otherwise.
pub async fn read_exact_legacy_file(file: &dyn PrivateFileHandle, size: u64) -> Result<Vec<u8>, AuthorityError> {
    let limit = size
        .checked_add(1)
        .and_then(|limit| usize::try_from(limit).ok())
        .ok_or(AuthorityError::MigrationTooLarge)?;
    Ok(file.read_all(limit).await?)
}

fn leaf(name: &str) -> Result<LeafName, AuthorityError> {
    LeafName::new(name).map_err(|_| AuthorityError::PathUnsafe)
}

fn positive(value: u64) -> Result<NonZeroU64, SessionFormatError> {
    NonZeroU64::new(value).ok_or(SessionFormatError::Malformed)
}

fn session_id(raw: &str) -> Result<SessionId, SessionFormatError> {
    SessionId::new(raw).map_err(|_| SessionFormatError::Malformed)
}

#[cfg(test)]
#[path = "authority_tests.rs"]
mod tests;
