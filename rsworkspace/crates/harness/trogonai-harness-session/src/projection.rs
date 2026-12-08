//! What is known about a session without reading its whole log.

pub use crate::constants::CHECKPOINT_MAX_BYTES;
use crate::constants::CHECKPOINT_SCHEMA_VERSION;
pub use crate::constants::MANIFEST_MAX_BYTES;
use crate::constants::MANIFEST_SCHEMA_VERSION;
use crate::constants::MANIFEST_STORAGE_FORMAT;
use crate::constants::STAT_FINGERPRINT_DOMAIN;
use std::num::NonZeroU64;

use serde_json::{Map, Value};
use trogonai_harness_types::ContentHash;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::time::UnixMillis;

use crate::durable::{exact_object, parse_conversation_language};
use crate::durable_state::{DecodeLimits, DurableSessionPreferences, DurableSessionState};
use crate::durable_state_codec::{decode_state, encode_state};
use crate::event_log::{EventIdentifier, parse_hex};
use crate::layout::WorkspaceRoot;

/// Why a manifest or a checkpoint could not be written, read, or trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProjectionError {
    /// The manifest holds more bytes than a manifest may.
    #[error("the manifest holds more bytes than one may")]
    ManifestTooLarge,
    /// The manifest is not one the runtime wrote, or says something a manifest may not.
    #[error("the manifest is not one trogonai can read")]
    InvalidManifest,
    /// The checkpoint holds more bytes than a checkpoint may.
    #[error("the checkpoint holds more bytes than one may")]
    CheckpointTooLarge,
    /// The checkpoint is not one the runtime wrote, or says something one may not.
    #[error("the checkpoint is not one trogonai can read")]
    InvalidCheckpoint,
    /// What the filesystem says about the log is not what a log looks like.
    #[error("the event log is not the plain file it should be")]
    InvalidEventFileStat,
    /// The checkpoint is not the one this manifest and this log expect.
    #[error("the checkpoint no longer describes this log")]
    StaleCheckpoint,
    /// The checkpoint's bytes are not the bytes the manifest vouched for.
    #[error("the checkpoint is not the one the manifest vouched for")]
    CheckpointHashMismatch,
    /// The frame the checkpoint was taken through is not the frame it names.
    #[error("the checkpoint names a frame the log does not")]
    InvalidCheckpointBoundary,
}

impl ProjectionError {
    /// The word a trace line uses for this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::ManifestTooLarge => "ManifestTooLarge",
            Self::InvalidManifest => "InvalidManifest",
            Self::CheckpointTooLarge => "CheckpointTooLarge",
            Self::InvalidCheckpoint => "InvalidCheckpoint",
            Self::InvalidEventFileStat => "InvalidEventFileStat",
            Self::StaleCheckpoint => "StaleCheckpoint",
            Self::CheckpointHashMismatch => "CheckpointHashMismatch",
            Self::InvalidCheckpointBoundary => "InvalidCheckpointBoundary",
        }
    }
}

/// The checkpoint a manifest vouches for, when it vouches for one.
///
/// The frame it was taken through and the digest of its bytes are one value
/// because a manifest that carried one without the other could not be used:
/// the frame says whether the checkpoint is current, and the digest says
/// whether it is the file the manifest meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestCheckpoint {
    /// The frame the checkpoint was taken through.
    pub seq: NonZeroU64,
    /// The digest of the checkpoint's bytes.
    pub digest: ContentHash,
}

/// What a session's log adds up to, without reading it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// What the session is called.
    pub id: SessionId,
    /// Which run of the runtime last wrote to the log.
    pub authority_id: EventIdentifier,
    /// Which run of the log the frames counted here belong to.
    pub log_generation: EventIdentifier,
    /// When the session was started.
    pub created_at: UnixMillis,
    /// When it was last touched.
    pub updated_at: UnixMillis,
    /// The project it was started in.
    pub origin_workspace_root: WorkspaceRoot,
    /// The project it is held in.
    pub workspace_root: WorkspaceRoot,
    /// The language it is held in.
    pub conversation_language: ConversationLanguage,
    /// How many turns it holds.
    pub history_len: u64,
    /// Everything it has sent.
    pub total_input_tokens: u64,
    /// Everything it has been sent.
    pub total_output_tokens: u64,
    /// The last frame the log holds.
    pub last_event_seq: NonZeroU64,
    /// How long the log is.
    pub event_log_bytes: NonZeroU64,
    /// What the filesystem said about the log when this was written.
    pub event_log_stat_fingerprint: ContentHash,
    /// The frame this run of the log begins at.
    pub generation_base_seq: NonZeroU64,
    /// How far into the log that frame sits.
    pub generation_base_bytes: NonZeroU64,
    /// The checkpoint beside the log, when there is one.
    pub checkpoint: Option<ManifestCheckpoint>,
    /// What the next turn is sent as.
    pub preferences: DurableSessionPreferences,
}

/// What kind of thing the log's path turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventFileKind {
    /// A plain file, which is the only thing a log may be.
    Regular,
    /// A directory.
    Directory,
    /// A link to somewhere else.
    SymbolicLink,
    /// Something else entirely.
    Other,
}

impl EventFileKind {
    /// What the fingerprint counts this kind as.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Regular => 1,
            Self::Directory => 2,
            Self::SymbolicLink => 3,
            Self::Other => 255,
        }
    }
}

/// What the filesystem says about a session's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventFileStat {
    /// Which device holds it.
    pub device: u64,
    /// Which file on that device it is.
    pub inode: u64,
    /// What kind of thing it is.
    pub kind: EventFileKind,
    /// Its mode bits.
    pub mode: u64,
    /// How many names it has.
    pub link_count: u64,
    /// How long it is.
    pub size: u64,
    /// When it was last written.
    pub mtime_ns: i128,
    /// When what the filesystem knows about it last changed.
    pub ctime_ns: i128,
}

/// A session as it stood at one frame of its log.
#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint {
    /// What the session is called.
    pub session_id: SessionId,
    /// Which run of the log it was taken from.
    pub log_generation: EventIdentifier,
    /// The frame it was taken through.
    pub through_seq: NonZeroU64,
    /// What that frame was called.
    pub through_event_id: EventIdentifier,
    /// How far into the log that frame ends.
    pub through_event_log_bytes: NonZeroU64,
    /// The session itself.
    pub state: DurableSessionState,
}

/// One frame of a log, as somebody who scanned the log found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventBoundary {
    /// Which run of the log it belongs to.
    pub log_generation: EventIdentifier,
    /// Which frame of that run it is.
    pub seq: NonZeroU64,
    /// What it is called.
    pub event_id: EventIdentifier,
    /// How far into the log it ends.
    pub event_log_bytes: u64,
    /// Whether it says something about the session, rather than about the log.
    pub semantic: bool,
}

/// Writes a manifest.
///
/// # Errors
///
/// Returns [`ProjectionError::ManifestTooLarge`] when it would not fit, and
/// [`ProjectionError::InvalidManifest`] when it says something a manifest may
/// not say.
pub fn encode_manifest(manifest: &Manifest) -> Result<String, ProjectionError> {
    let mut out = String::from("{\"schema_version\":3,\"storage_format\":\"event_log_v1\",\"id\":");
    push_json_string(&mut out, manifest.id.as_str());
    out.push_str(",\"authority_id\":\"");
    out.push_str(&manifest.authority_id.to_string());
    out.push_str("\",\"log_generation\":\"");
    out.push_str(&manifest.log_generation.to_string());
    out.push_str("\",\"created_at_ms\":");
    out.push_str(&manifest.created_at.as_millis().to_string());
    out.push_str(",\"updated_at_ms\":");
    out.push_str(&manifest.updated_at.as_millis().to_string());
    out.push_str(",\"origin_workspace_root\":");
    push_json_string(&mut out, manifest.origin_workspace_root.as_str());
    out.push_str(",\"workspace_root\":");
    push_json_string(&mut out, manifest.workspace_root.as_str());
    out.push_str(",\"conversation_language\":");
    push_json_string(&mut out, manifest.conversation_language.as_str());
    out.push_str(",\"history_len\":");
    out.push_str(&manifest.history_len.to_string());
    out.push_str(",\"total_input_tokens\":");
    out.push_str(&manifest.total_input_tokens.to_string());
    out.push_str(",\"total_output_tokens\":");
    out.push_str(&manifest.total_output_tokens.to_string());
    out.push_str(",\"last_event_seq\":");
    out.push_str(&manifest.last_event_seq.to_string());
    out.push_str(",\"event_log_bytes\":");
    out.push_str(&manifest.event_log_bytes.to_string());
    out.push_str(",\"event_log_stat_fingerprint\":\"");
    out.push_str(&manifest.event_log_stat_fingerprint.to_string());
    out.push_str("\",\"generation_base_seq\":");
    out.push_str(&manifest.generation_base_seq.to_string());
    out.push_str(",\"generation_base_bytes\":");
    out.push_str(&manifest.generation_base_bytes.to_string());
    out.push_str(",\"checkpoint_seq\":");
    match &manifest.checkpoint {
        Some(checkpoint) => out.push_str(&checkpoint.seq.to_string()),
        None => out.push_str("null"),
    }
    out.push_str(",\"checkpoint_sha256\":");
    match &manifest.checkpoint {
        Some(checkpoint) => {
            out.push('"');
            out.push_str(&checkpoint.digest.to_string());
            out.push('"');
        }
        None => out.push_str("null"),
    }
    out.push_str(",\"preferences\":");
    crate::durable_state_codec::push_preferences(&mut out, &manifest.preferences);
    out.push('}');

    if out.len() > MANIFEST_MAX_BYTES {
        return Err(ProjectionError::ManifestTooLarge);
    }
    validate_manifest(manifest)?;
    Ok(out)
}

/// Reads a manifest back.
///
/// # Errors
///
/// Returns [`ProjectionError::ManifestTooLarge`] when there is more of it than
/// a manifest may hold, and [`ProjectionError::InvalidManifest`] when it is not
/// one the runtime wrote.
pub fn decode_manifest(bytes: &str) -> Result<Manifest, ProjectionError> {
    if bytes.is_empty() || bytes.len() > MANIFEST_MAX_BYTES {
        return Err(ProjectionError::ManifestTooLarge);
    }
    let document: Value = serde_json::from_str(bytes).map_err(|_| ProjectionError::InvalidManifest)?;
    let root = exact_object(
        &document,
        &[
            "schema_version",
            "storage_format",
            "id",
            "authority_id",
            "log_generation",
            "created_at_ms",
            "updated_at_ms",
            "origin_workspace_root",
            "workspace_root",
            "conversation_language",
            "history_len",
            "total_input_tokens",
            "total_output_tokens",
            "last_event_seq",
            "event_log_bytes",
            "event_log_stat_fingerprint",
            "generation_base_seq",
            "generation_base_bytes",
            "checkpoint_seq",
            "checkpoint_sha256",
            "preferences",
        ],
    )
    .map_err(|_| ProjectionError::InvalidManifest)?;
    if counted(root, "schema_version")? != MANIFEST_SCHEMA_VERSION
        || text(root, "storage_format")? != MANIFEST_STORAGE_FORMAT
    {
        return Err(ProjectionError::InvalidManifest);
    }

    let checkpoint = match (
        optional_counted(field(root, "checkpoint_seq")?)?,
        optional_digest(field(root, "checkpoint_sha256")?)?,
    ) {
        (Some(seq), Some(digest)) => Some(ManifestCheckpoint {
            seq: nonzero(seq)?,
            digest,
        }),
        (None, None) => None,
        _ => return Err(ProjectionError::InvalidManifest),
    };
    let manifest = Manifest {
        id: SessionId::new(text(root, "id")?).map_err(|_| ProjectionError::InvalidManifest)?,
        authority_id: identifier(text(root, "authority_id")?)?,
        log_generation: identifier(text(root, "log_generation")?)?,
        created_at: UnixMillis::new(integer(root, "created_at_ms")?),
        updated_at: UnixMillis::new(integer(root, "updated_at_ms")?),
        origin_workspace_root: workspace_root(text(root, "origin_workspace_root")?)?,
        workspace_root: workspace_root(text(root, "workspace_root")?)?,
        conversation_language: parse_conversation_language(text(root, "conversation_language")?)
            .map_err(|_| ProjectionError::InvalidManifest)?,
        history_len: counted(root, "history_len")?,
        total_input_tokens: counted(root, "total_input_tokens")?,
        total_output_tokens: counted(root, "total_output_tokens")?,
        last_event_seq: nonzero(counted(root, "last_event_seq")?)?,
        event_log_bytes: nonzero(counted(root, "event_log_bytes")?)?,
        event_log_stat_fingerprint: digest(text(root, "event_log_stat_fingerprint")?)?,
        generation_base_seq: nonzero(counted(root, "generation_base_seq")?)?,
        generation_base_bytes: nonzero(counted(root, "generation_base_bytes")?)?,
        checkpoint,
        preferences: parse_preferences(field(root, "preferences")?)?,
    };
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Takes the fingerprint a manifest compares its log against.
///
/// What the filesystem says is enough on its own: a log the runtime appends to keeps its
/// device, its inode and its one name, and grows. Anything else is another file
/// wearing the same path.
///
/// # Errors
///
/// Returns [`ProjectionError::InvalidEventFileStat`] when the path is not a
/// plain file with exactly one name and the length it was expected to have.
pub fn event_file_stat_fingerprint(stat: &EventFileStat, expected_size: u64) -> Result<ContentHash, ProjectionError> {
    if stat.kind != EventFileKind::Regular || stat.link_count != 1 || stat.size != expected_size {
        return Err(ProjectionError::InvalidEventFileStat);
    }

    let mut hashed = Vec::with_capacity(STAT_FINGERPRINT_DOMAIN.len() + 73);
    hashed.extend_from_slice(STAT_FINGERPRINT_DOMAIN);
    hashed.push(stat.kind.code());
    for number in [stat.device, stat.inode, stat.mode, stat.link_count, stat.size] {
        hashed.extend_from_slice(&number.to_be_bytes());
    }
    for number in [stat.mtime_ns, stat.ctime_ns] {
        hashed.extend_from_slice(&number.to_be_bytes());
    }
    Ok(ContentHash::of(&hashed))
}

/// Whether the log has changed since the manifest was written.
///
/// A log this cannot take a fingerprint of at all is stale by that fact.
#[must_use]
pub fn is_manifest_stale(manifest: &Manifest, current: &EventFileStat) -> bool {
    match event_file_stat_fingerprint(current, manifest.event_log_bytes.get()) {
        Ok(fingerprint) => fingerprint != manifest.event_log_stat_fingerprint,
        Err(_) => true,
    }
}

/// Whether a session read some other way is the one this manifest describes.
#[must_use]
pub fn state_matches_manifest(state: &DurableSessionState, manifest: &Manifest) -> bool {
    state.id == manifest.id
        && state.origin_workspace_root == manifest.origin_workspace_root
        && state.workspace_root == manifest.workspace_root
        && state.created_at == manifest.created_at
        && state.updated_at == manifest.updated_at
        && state.conversation_language == manifest.conversation_language
        && u64::try_from(state.history.len()) == Ok(manifest.history_len)
        && state.total_input_tokens == manifest.total_input_tokens
        && state.total_output_tokens == manifest.total_output_tokens
        && state.preferences == manifest.preferences
}

/// Writes a checkpoint.
///
/// # Errors
///
/// Returns [`ProjectionError::InvalidCheckpoint`] when it says something a
/// checkpoint may not say, and [`ProjectionError::CheckpointTooLarge`] when
/// there is more of it than a checkpoint may hold.
pub fn encode_checkpoint(checkpoint: &Checkpoint) -> Result<String, ProjectionError> {
    validate_checkpoint(checkpoint)?;

    let schema = crate::format_requirement::FormatRequirement::state(&checkpoint.state).projection_schema();
    let mut out = format!("{{\"schema_version\":{schema},\"session_id\":");
    push_json_string(&mut out, checkpoint.session_id.as_str());
    out.push_str(",\"log_generation\":\"");
    out.push_str(&checkpoint.log_generation.to_string());
    out.push_str("\",\"through_seq\":");
    out.push_str(&checkpoint.through_seq.to_string());
    out.push_str(",\"through_event_id\":\"");
    out.push_str(&checkpoint.through_event_id.to_string());
    out.push_str("\",\"through_event_log_bytes\":");
    out.push_str(&checkpoint.through_event_log_bytes.to_string());
    out.push_str(",\"state\":");
    encode_state(&mut out, &checkpoint.state).map_err(|_| ProjectionError::InvalidCheckpoint)?;
    out.push('}');

    if out.len() > CHECKPOINT_MAX_BYTES {
        return Err(ProjectionError::CheckpointTooLarge);
    }
    Ok(out)
}

/// Reads a checkpoint back.
///
/// # Errors
///
/// Returns [`ProjectionError::CheckpointTooLarge`] when there is more of it
/// than a checkpoint may hold, and [`ProjectionError::InvalidCheckpoint`] for
/// everything else that is wrong with it.
pub fn decode_checkpoint(bytes: &str) -> Result<Checkpoint, ProjectionError> {
    if bytes.is_empty() || bytes.len() > CHECKPOINT_MAX_BYTES {
        return Err(ProjectionError::CheckpointTooLarge);
    }
    decode_checkpoint_body(bytes).map_err(|error| match error {
        ProjectionError::CheckpointTooLarge => error,
        _ => ProjectionError::InvalidCheckpoint,
    })
}

fn decode_checkpoint_body(bytes: &str) -> Result<Checkpoint, ProjectionError> {
    let document = crate::canonical_checkpoint::strict_json(bytes).map_err(|_| ProjectionError::InvalidCheckpoint)?;
    let root = exact_object(
        &document,
        &[
            "schema_version",
            "session_id",
            "log_generation",
            "through_seq",
            "through_event_id",
            "through_event_log_bytes",
            "state",
        ],
    )
    .map_err(|_| ProjectionError::InvalidCheckpoint)?;
    let schema = counted(root, "schema_version")?;
    let newest = crate::format_requirement::FormatRequirement::NEWEST.projection_schema();
    if !(CHECKPOINT_SCHEMA_VERSION..=newest).contains(&schema) {
        return Err(ProjectionError::InvalidCheckpoint);
    }

    let state = decode_state(&field(root, "state")?.to_string(), DecodeLimits::default())
        .map_err(|_| ProjectionError::InvalidCheckpoint)?;
    if schema < crate::format_requirement::FormatRequirement::state(&state).projection_schema() {
        return Err(ProjectionError::InvalidCheckpoint);
    }
    let checkpoint = Checkpoint {
        session_id: SessionId::new(text(root, "session_id")?).map_err(|_| ProjectionError::InvalidCheckpoint)?,
        log_generation: identifier(text(root, "log_generation")?)?,
        through_seq: nonzero(counted(root, "through_seq")?)?,
        through_event_id: identifier(text(root, "through_event_id")?)?,
        through_event_log_bytes: nonzero(counted(root, "through_event_log_bytes")?)?,
        state,
    };
    validate_checkpoint(&checkpoint)?;
    Ok(checkpoint)
}

/// Checks a checkpoint against the manifest and the log it claims to describe.
///
/// Every part has to agree: the bytes against the digest the manifest vouched
/// for, the frame the checkpoint was taken through against the frame the log
/// actually holds there, and both against the run of the log the manifest names.
///
/// # Errors
///
/// Returns [`ProjectionError::CheckpointHashMismatch`] when the bytes are not
/// the ones vouched for, [`ProjectionError::InvalidCheckpointBoundary`] when
/// the log does not hold the frame the checkpoint names, and
/// [`ProjectionError::StaleCheckpoint`] when the three no longer describe each
/// other.
pub fn validate_checkpoint_reference(
    manifest: &Manifest,
    checkpoint_bytes: &str,
    checkpoint: &Checkpoint,
    watermark: &EventBoundary,
    checkpoint_boundary: &EventBoundary,
) -> Result<(), ProjectionError> {
    let expected = manifest.checkpoint.ok_or(ProjectionError::StaleCheckpoint)?;
    if ContentHash::of(checkpoint_bytes.as_bytes()) != expected.digest {
        return Err(ProjectionError::CheckpointHashMismatch);
    }
    if expected.seq != checkpoint.through_seq
        || checkpoint.session_id != manifest.id
        || checkpoint.log_generation != manifest.log_generation
        || watermark.log_generation != manifest.log_generation
        || checkpoint_boundary.log_generation != manifest.log_generation
    {
        return Err(ProjectionError::StaleCheckpoint);
    }
    if !checkpoint_boundary.semantic
        || checkpoint_boundary.seq != checkpoint.through_seq
        || checkpoint_boundary.event_log_bytes != checkpoint.through_event_log_bytes.get()
        || checkpoint_boundary.event_id != checkpoint.through_event_id
    {
        return Err(ProjectionError::InvalidCheckpointBoundary);
    }
    if !watermark.semantic
        || watermark.seq != manifest.last_event_seq
        || watermark.event_log_bytes != manifest.event_log_bytes.get()
        || checkpoint.through_seq > watermark.seq
        || checkpoint.through_event_log_bytes.get() > watermark.event_log_bytes
    {
        return Err(ProjectionError::StaleCheckpoint);
    }
    if checkpoint.state.id != manifest.id {
        return Err(ProjectionError::StaleCheckpoint);
    }
    Ok(())
}

fn validate_manifest(manifest: &Manifest) -> Result<(), ProjectionError> {
    let mut described = DurableSessionState::new(
        manifest.id.clone(),
        manifest.workspace_root.clone(),
        manifest.created_at,
        manifest.preferences.clone(),
    );
    described.origin_workspace_root = manifest.origin_workspace_root.clone();
    described.updated_at = manifest.updated_at;
    described.conversation_language = manifest.conversation_language.clone();
    described.total_input_tokens = manifest.total_input_tokens;
    described.total_output_tokens = manifest.total_output_tokens;
    described.validate().map_err(|_| ProjectionError::InvalidManifest)?;

    if manifest.generation_base_seq > manifest.last_event_seq
        || manifest.generation_base_bytes > manifest.event_log_bytes
    {
        return Err(ProjectionError::InvalidManifest);
    }
    if let Some(checkpoint) = &manifest.checkpoint
        && checkpoint.seq > manifest.last_event_seq
    {
        return Err(ProjectionError::InvalidManifest);
    }
    Ok(())
}

fn validate_checkpoint(checkpoint: &Checkpoint) -> Result<(), ProjectionError> {
    checkpoint
        .state
        .validate()
        .map_err(|_| ProjectionError::InvalidCheckpoint)?;
    if checkpoint.session_id != checkpoint.state.id {
        return Err(ProjectionError::InvalidCheckpoint);
    }
    Ok(())
}

fn parse_preferences(value: &Value) -> Result<DurableSessionPreferences, ProjectionError> {
    crate::durable_state_codec::parse_preferences(value).map_err(|_| ProjectionError::InvalidManifest)
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&Value::String(value.to_owned()).to_string());
}

fn field<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Value, ProjectionError> {
    object.get(key).ok_or(ProjectionError::InvalidManifest)
}

fn text<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value str, ProjectionError> {
    field(object, key)?.as_str().ok_or(ProjectionError::InvalidManifest)
}

fn integer(object: &Map<String, Value>, key: &str) -> Result<i64, ProjectionError> {
    field(object, key)?.as_i64().ok_or(ProjectionError::InvalidManifest)
}

fn counted(object: &Map<String, Value>, key: &str) -> Result<u64, ProjectionError> {
    field(object, key)?.as_u64().ok_or(ProjectionError::InvalidManifest)
}

fn optional_counted(value: &Value) -> Result<Option<u64>, ProjectionError> {
    if value.is_null() {
        return Ok(None);
    }
    value.as_u64().map(Some).ok_or(ProjectionError::InvalidManifest)
}

fn optional_digest(value: &Value) -> Result<Option<ContentHash>, ProjectionError> {
    if value.is_null() {
        return Ok(None);
    }
    digest(value.as_str().ok_or(ProjectionError::InvalidManifest)?).map(Some)
}

fn nonzero(number: u64) -> Result<NonZeroU64, ProjectionError> {
    NonZeroU64::new(number).ok_or(ProjectionError::InvalidManifest)
}

fn identifier(hex: &str) -> Result<EventIdentifier, ProjectionError> {
    EventIdentifier::parse(hex).ok_or(ProjectionError::InvalidManifest)
}

fn digest(hex: &str) -> Result<ContentHash, ProjectionError> {
    parse_hex::<32>(hex)
        .map(ContentHash::from_bytes)
        .ok_or(ProjectionError::InvalidManifest)
}

fn workspace_root(raw: &str) -> Result<WorkspaceRoot, ProjectionError> {
    WorkspaceRoot::new(raw).ok_or(ProjectionError::InvalidManifest)
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
