//! Keeping a session an older runtime wrote the way this one keeps them.

pub(crate) use crate::constants::FIRST_SEQ;
use std::num::NonZeroU64;

use trogonai_harness_host::Entropy;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::id::SessionId;

use crate::authority::{
    AuthorityError, AuthoritySource as MarkerSource, LEGACY_MANIFEST_FILE, event_file_stat, load_authority_marker,
    open_session_file, read_optional_session_file,
};
use crate::discovery::CandidateError;
use crate::durable_state::{DurableHistory, DurableSessionPreferences, DurableSessionState};
use crate::event_log::{
    Envelope, Event, EventIdentifier, EventLogError, IdentifierSequence, ReplacementReason, ReplacementWriteOptions,
    SessionStarted, encode_frame, reduce_jsonl, write_state_replacement,
};
use crate::layout::WorkspaceRoot;
use crate::log_markers::{
    AuthorityIntent, AuthorityKind, AuthorityMarker, AuthoritySource, CHECKPOINT_FILE, DecodedWatermark, EVENTS_FILE,
    LegacyFingerprint, MANIFEST_FILE, OpenMode, WATERMARK_MAX_BYTES, watermark_name,
};
use crate::projection::{
    CHECKPOINT_MAX_BYTES, Checkpoint, EventBoundary, EventFileStat, MANIFEST_MAX_BYTES, Manifest, ManifestCheckpoint,
    ProjectionError, decode_checkpoint, decode_manifest, encode_checkpoint, encode_manifest,
    event_file_stat_fingerprint, state_matches_manifest, validate_checkpoint_reference,
};
use crate::replay::{CommitPosition, ReplayError, read_first_generation, replay_committed_prefix};
use crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES;
use crate::stored_session::{SchemaVersion, SessionFormatError, StoredSession, parse_schema_version};

/// Whatever reads a project's settings.
///
/// A session written before event logs records no preferences of its own, so
/// the ones it is read or migrated with have to come from somewhere. The
/// reference reads the merged settings here, out of the home directory the
/// store carries. Reading settings is not something a sessions directory does,
/// so it is handed in; what the session layer decides is which project they are
/// read for, and that is [`MigrationPreferenceSource`].
#[async_trait::async_trait]
pub trait MigrationSettings: std::fmt::Debug + Send + Sync {
    /// The preferences a session under `workspace_root` is read or migrated with.
    async fn for_workspace(&self, workspace_root: &WorkspaceRoot) -> DurableSessionPreferences;
}

/// Whose settings a migrated session takes its preferences from.
///
/// A session is migrated either because somebody opened it here, or because the runtime
/// went looking for what was left behind. The two want different answers: the
/// first should pick up the project it was opened in, and the second must not
/// move a session into a project nobody asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationPreferenceSource {
    /// The project the migration was asked for in.
    RequestingWorkspace,
    /// The project the session already named, when it named one.
    PreservedWorkspace,
}

impl MigrationPreferenceSource {
    /// The project whose settings apply to the migrated session.
    #[must_use]
    pub fn workspace<'root>(
        self,
        legacy: &'root StoredSession,
        requesting: &'root WorkspaceRoot,
    ) -> &'root WorkspaceRoot {
        match self {
            Self::RequestingWorkspace => requesting,
            Self::PreservedWorkspace => migrated_workspace_root(legacy, requesting),
        }
    }
}

/// The project a migrated session is continued in.
///
/// A snapshot written before the runtime recorded one is continued where it was found,
/// which is the only project anybody could mean by it.
fn migrated_workspace_root<'root>(
    legacy: &'root StoredSession,
    requesting: &'root WorkspaceRoot,
) -> &'root WorkspaceRoot {
    legacy.workspace_root.as_ref().unwrap_or(requesting)
}

/// Turns the session in a snapshot into the session this runtime keeps.
///
/// Here every field that validation looked at is a type that cannot hold anything else, so
/// there is nothing left to check and nothing left to refuse.
///
/// The project is recorded twice, as where the session began and where it is
/// being continued, and a migration is not a move: both are the one project the
/// snapshot is continued in.
#[must_use]
pub fn legacy_to_durable_state(
    legacy: StoredSession,
    requesting_workspace: &WorkspaceRoot,
    preferences: DurableSessionPreferences,
) -> DurableSessionState {
    let root = migrated_workspace_root(&legacy, requesting_workspace).clone();
    let mut state = DurableSessionState::new(legacy.id, root, legacy.created_at, preferences);
    state.updated_at = legacy.updated_at;
    state.conversation_language = legacy.conversation_language;
    state.history = DurableHistory::new(legacy.history);
    state.total_input_tokens = legacy.token_usage.input;
    state.total_output_tokens = legacy.token_usage.output;
    state
}

/// A schema-v3 log read only as an import source, not as storage.
///
/// The v3 event log is an import source only; none of its watermark, checkpoint,
/// or replacement writers run on this path.
#[derive(Debug, Clone)]
pub struct SchemaV3Import {
    /// The session the committed prefix holds.
    pub state: DurableSessionState,
    /// How far into the log the import read.
    pub source_bytes: u64,
    /// The run of the log that was read.
    pub generation: EventIdentifier,
}

impl SchemaV3Import {
    /// Takes the session out, leaving nothing behind.
    #[must_use]
    pub fn take_state(self) -> DurableSessionState {
        self.state
    }
}

/// Reads the schema-v3 watermark's committed prefix.
///
/// The manifest is only a derived projection and may lag an acknowledged commit
/// or be absent, so the watermark names how far the log is committed.
///
/// # Errors
///
/// Returns [`AuthorityError::Malformed`] when the directory is not a schema-v3
/// log with a matching watermark, and whatever the host said when the directory
/// could not be read at all.
pub async fn load_schema_v3_read_only(
    session_dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<SchemaV3Import, AuthorityError> {
    let stat = event_file_stat(session_dir, EVENTS_FILE).await?;
    let limit = log_limit(&stat)?;
    let log_bytes = read_optional_session_file(session_dir, EVENTS_FILE, limit)
        .await?
        .ok_or(AuthorityError::Malformed)?;
    let log = String::from_utf8(log_bytes).map_err(|_| AuthorityError::Malformed)?;
    let generation = read_first_generation(&log).map_err(map_replay_error)?;
    let watermark_bytes = read_optional_session_file(session_dir, &watermark_name(generation), WATERMARK_MAX_BYTES)
        .await?
        .ok_or(AuthorityError::Malformed)?;
    let position = DecodedWatermark::position_for(&watermark_bytes, session_id, generation)
        .map_err(|_| AuthorityError::Malformed)?;
    let replayed = replay_committed_prefix(
        &log,
        position.log_generation,
        position.through_seq,
        position.through_event_log_bytes,
    )
    .map_err(map_replay_error)?;
    if &replayed.state.id != session_id || replayed.position.through_event_id != position.through_event_id {
        return Err(AuthorityError::Malformed);
    }
    let mut state = replayed.state;
    let _ = state.archive_legacy_recovery();
    Ok(SchemaV3Import {
        state,
        source_bytes: position.through_event_log_bytes.get(),
        generation,
    })
}

fn map_replay_error(_: ReplayError) -> AuthorityError {
    AuthorityError::Malformed
}

/// Everything a migration is going to write, worked out before any of it is.
///
/// They are worked out together here because they have to agree with each other: the watermark,
/// the checkpoint and the pending record all name the same position in the same log, and a run
/// that stopped between two of them is read back by comparing them.
#[derive(Debug, Clone)]
pub struct MigrationCanonical {
    /// The log the migrated session begins as.
    pub events: String,
    /// The watermark saying how far that log is committed.
    pub watermark: String,
    /// What the watermark is called.
    pub watermark_name: String,
    /// The session as it stands at the end of that log.
    pub checkpoint: String,
    /// The marker saying whose session the directory is.
    pub authority: String,
    /// The record left in place while the migration is in flight.
    pub intent: String,
    /// What this holding of the authority is called.
    pub authority_id: EventIdentifier,
    /// Where the log stands once it is written.
    pub position: CommitPosition,
    /// How far into the log the opening frame ends.
    pub generation_base_bytes: NonZeroU64,
}

/// What a migration could not work out.
#[derive(Debug, thiserror::Error)]
pub enum CanonicalError {
    /// The session cannot be written down as frames.
    #[error(transparent)]
    Log(#[from] EventLogError),
    /// The session cannot be written down beside its log.
    #[error(transparent)]
    Projection(#[from] ProjectionError),
    /// One of the records the runtime leaves would not fit in one.
    #[error(transparent)]
    Format(#[from] SessionFormatError),
}

/// Works out everything a migration writes, without writing any of it.
///
/// # Errors
///
/// Returns [`CanonicalError`] when the session will not fit in a log, a
/// checkpoint, or one of the small records the runtime leaves beside them.
pub fn build_migration_canonical(
    state: &DurableSessionState,
    schema: SchemaVersion,
    primary_bytes: &[u8],
    entropy: &dyn Entropy,
) -> Result<MigrationCanonical, CanonicalError> {
    let generation = EventIdentifier::generate(entropy);
    let authority_id = EventIdentifier::generate(entropy);
    let opening = encode_frame(&Envelope {
        log_generation: generation,
        seq: FIRST_SEQ,
        event_id: EventIdentifier::generate(entropy),
        timestamp: state.created_at,
        event: Event::SessionStarted(SessionStarted {
            id: state.id.clone(),
            created_at: state.created_at,
            origin_workspace_root: state.origin_workspace_root.clone(),
            workspace_root: state.workspace_root.clone(),
            conversation_language: state.conversation_language.clone(),
            preferences: state.preferences.clone(),
            subagent_child: state.subagent_child,
        }),
    })?;
    let generation_base_bytes = NonZeroU64::new(opening.len() as u64).ok_or(EventLogError::InvalidReplacement)?;

    let mut events = opening;
    let mut event_ids = IdentifierSequence::seeded(entropy);
    let replacement = write_state_replacement(
        &mut events,
        state,
        ReplacementWriteOptions {
            log_generation: generation,
            first_seq: FIRST_SEQ.checked_add(1).ok_or(EventLogError::InvalidReplacement)?,
            replacement_id: EventIdentifier::generate(entropy),
            event_ids: &mut event_ids,
            timestamp: state.updated_at,
            reason: ReplacementReason::Migration,
        },
    )?;
    let position = CommitPosition {
        log_generation: generation,
        through_seq: replacement.last_seq,
        through_event_id: replacement.last_event_id,
        through_event_log_bytes: NonZeroU64::new(events.len() as u64).ok_or(EventLogError::InvalidReplacement)?,
    };

    let checkpoint = encode_checkpoint(&Checkpoint {
        session_id: state.id.clone(),
        log_generation: generation,
        through_seq: position.through_seq,
        through_event_id: position.through_event_id,
        through_event_log_bytes: position.through_event_log_bytes,
        state: state.clone(),
    })?;

    Ok(MigrationCanonical {
        events,
        watermark: DecodedWatermark {
            session_id: state.id.clone(),
            position,
        }
        .encode()?,
        watermark_name: watermark_name(generation),
        checkpoint,
        authority: AuthorityMarker {
            session_id: state.id.clone(),
            authority_id,
            source: AuthoritySource::LegacyMigration,
        }
        .encode()?,
        intent: AuthorityIntent {
            session_id: state.id.clone(),
            operation_id: EventIdentifier::generate(entropy),
            kind: AuthorityKind::LegacyToV3,
            authority_id,
            prior: Some(LegacyFingerprint {
                storage_format: schema.storage_format().to_owned(),
                primary_bytes: primary_bytes.len() as u64,
                primary_sha256: ContentHash::of(primary_bytes),
            }),
            proposed: position,
        }
        .encode()?,
        authority_id,
        position,
        generation_base_bytes,
    })
}

/// What the migrated session's projection says, once its log is on disk.
///
/// It is handed in here, because everything else about a migration is worked out before
/// anything is written and only this one field cannot be.
///
/// # Errors
///
/// Returns [`ProjectionError::InvalidEventFileStat`] when the log on disk is
/// not the log that was just written, and [`ProjectionError`] when the
/// projection would not fit in one record.
pub fn encode_migration_manifest(
    state: &DurableSessionState,
    canonical: &MigrationCanonical,
    log: &EventFileStat,
) -> Result<String, ProjectionError> {
    let fingerprint = event_file_stat_fingerprint(log, canonical.position.through_event_log_bytes.get())?;
    encode_manifest(&Manifest {
        id: state.id.clone(),
        authority_id: canonical.authority_id,
        log_generation: canonical.position.log_generation,
        created_at: state.created_at,
        updated_at: state.updated_at,
        origin_workspace_root: state.origin_workspace_root.clone(),
        workspace_root: state.workspace_root.clone(),
        conversation_language: state.conversation_language.clone(),
        history_len: state.history.turns().len() as u64,
        total_input_tokens: state.total_input_tokens,
        total_output_tokens: state.total_output_tokens,
        last_event_seq: canonical.position.through_seq,
        event_log_bytes: canonical.position.through_event_log_bytes,
        event_log_stat_fingerprint: fingerprint,
        generation_base_seq: FIRST_SEQ,
        generation_base_bytes: canonical.generation_base_bytes,
        checkpoint: Some(ManifestCheckpoint {
            seq: canonical.position.through_seq,
            digest: ContentHash::of(canonical.checkpoint.as_bytes()),
        }),
        preferences: state.preferences.clone(),
    })
}

/// Reads back the log a migration wrote, as far as it says it committed.
///
/// One pass does both here: reducing already refuses a frame out of order, from another run, or
/// part of a replacement that never finished, and says where it stopped.
///
/// # Errors
///
/// Returns [`EventLogError`] when the log is not the log the position names,
/// which includes it being shorter than the position says, ending somewhere
/// else, or ending on a different frame.
pub fn replay_migration_events(log: &str, position: CommitPosition) -> Result<DurableSessionState, EventLogError> {
    let committed =
        usize::try_from(position.through_event_log_bytes.get()).map_err(|_| EventLogError::TruncatedFrame)?;
    let through = log.get(..committed).ok_or(EventLogError::TruncatedFrame)?;
    let reduction = reduce_jsonl(through, None)?;
    if reduction.truncate_from.is_some() || reduction.bytes_consumed != committed as u64 {
        return Err(EventLogError::TruncatedFrame);
    }
    let boundary = reduction.through.ok_or(EventLogError::TruncatedFrame)?;
    if boundary.log_generation != position.log_generation
        || boundary.seq != position.through_seq
        || boundary.event_id != position.through_event_id
    {
        return Err(EventLogError::NonContiguousSequence);
    }
    Ok(reduction.state)
}

/// The session a committed migration left behind, or nothing anybody may touch.
///
/// Everything a migration writes is read back and made to agree before the
/// directory is called migrated. A migration that stopped part way leaves some
/// of these records and not others, and there is no telling from any one of
/// them alone which of the two happened, so disagreeing at all is
/// [`AuthorityError::MigrationIndeterminate`].
///
/// # Errors
///
/// Returns [`AuthorityError::MigrationIndeterminate`] when any record is
/// missing or does not name the same session at the same place, and whatever
/// the host said when the directory could not be read at all.
pub async fn validate_migration_target(
    session_dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    authority_id: EventIdentifier,
    position: CommitPosition,
) -> Result<DurableSessionState, AuthorityError> {
    let marker = load_authority_marker(session_dir)
        .await?
        .ok_or(AuthorityError::MigrationIndeterminate)?;
    if &marker.session_id != session_id
        || marker.authority_id != authority_id
        || marker.source != MarkerSource::LegacyMigration
    {
        return Err(AuthorityError::MigrationIndeterminate);
    }

    let manifest_bytes = read_session_record(session_dir, MANIFEST_FILE, MANIFEST_MAX_BYTES).await?;
    let manifest = decode_manifest(&manifest_bytes).map_err(|_| indeterminate())?;
    if &manifest.id != session_id
        || manifest.authority_id != authority_id
        || manifest.log_generation != position.log_generation
        || manifest.last_event_seq != position.through_seq
        || manifest.event_log_bytes != position.through_event_log_bytes
    {
        return Err(AuthorityError::MigrationIndeterminate);
    }

    let stat = event_file_stat(session_dir, EVENTS_FILE).await?;
    let fingerprint =
        event_file_stat_fingerprint(&stat, position.through_event_log_bytes.get()).map_err(|_| indeterminate())?;
    if fingerprint != manifest.event_log_stat_fingerprint {
        return Err(AuthorityError::MigrationIndeterminate);
    }

    let watermark = read_session_record(
        session_dir,
        &watermark_name(position.log_generation),
        WATERMARK_MAX_BYTES,
    )
    .await?;
    let committed = DecodedWatermark::position_for(watermark.as_bytes(), session_id, position.log_generation)
        .map_err(|_| indeterminate())?;
    if committed != position {
        return Err(AuthorityError::MigrationIndeterminate);
    }

    let log = read_session_record(session_dir, EVENTS_FILE, log_limit(&stat)?).await?;
    let state = replay_migration_events(&log, position).map_err(|_| indeterminate())?;
    if !state_matches_manifest(&state, &manifest) {
        return Err(AuthorityError::MigrationIndeterminate);
    }

    let checkpoint_bytes = read_session_record(session_dir, CHECKPOINT_FILE, CHECKPOINT_MAX_BYTES).await?;
    let checkpoint = decode_checkpoint(&checkpoint_bytes).map_err(|_| indeterminate())?;
    let boundary = EventBoundary {
        log_generation: position.log_generation,
        seq: position.through_seq,
        event_id: position.through_event_id,
        event_log_bytes: position.through_event_log_bytes.get(),
        semantic: true,
    };
    validate_checkpoint_reference(&manifest, &checkpoint_bytes, &checkpoint, &boundary, &boundary)
        .map_err(|_| indeterminate())?;
    Ok(state)
}

const fn indeterminate() -> AuthorityError {
    AuthorityError::MigrationIndeterminate
}

fn log_limit(stat: &EventFileStat) -> Result<usize, AuthorityError> {
    usize::try_from(stat.size).map_err(|_| AuthorityError::MigrationIndeterminate)
}

async fn read_session_record(
    session_dir: &dyn PrivateDirHandle,
    name: &str,
    max_bytes: usize,
) -> Result<String, AuthorityError> {
    let bytes = read_optional_session_file(session_dir, name, max_bytes)
        .await?
        .ok_or(AuthorityError::MigrationIndeterminate)?;
    String::from_utf8(bytes).map_err(|_| AuthorityError::MigrationIndeterminate)
}

/// How long a snapshot the runtime is willing to read to answer for it.
///
/// The two answers are not degrees of the same thing: one is the runtime deciding on its own what it
/// will open while walking a directory it was not asked about, and the other is a person naming
/// this session and waiting for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLength {
    /// Only what the runtime opens on its own.
    OpenedOnItsOwn,
    /// However long it is, because this session was asked for by name.
    AskedForByName,
}

/// How many bytes the snapshot kept beside a migrated session holds.
///
/// # Errors
///
/// Returns [`AuthorityError::NotFound`] when the directory kept no snapshot,
/// which is what a session that was never migrated looks like.
pub async fn migrated_source_bytes(session_dir: &PrivateStore) -> Result<u64, CandidateError> {
    Ok(open_source(session_dir).await?.1)
}

/// Which schema the snapshot kept beside a migrated session was written under.
///
/// # Errors
///
/// Returns [`AuthorityError::NotFound`] when the directory kept no snapshot,
/// [`CandidateError::LegacyTooLarge`] for one longer than `length` allows, and
/// [`CandidateError::UnsupportedSchema`] for one written under a schema this runtime
/// does not read.
pub async fn migrated_source_schema_version(
    session_dir: &PrivateStore,
    length: SourceLength,
) -> Result<SchemaVersion, CandidateError> {
    let (file, size) = open_source(session_dir).await?;
    if length == SourceLength::OpenedOnItsOwn && size > AUTOMATIC_LEGACY_MAX_BYTES {
        return Err(CandidateError::LegacyTooLarge);
    }
    let limit = usize::try_from(size).map_err(|_| CandidateError::LegacyTooLarge)?;
    let bytes = file.read_all(limit).await.map_err(AuthorityError::from)?;
    let text = String::from_utf8(bytes).map_err(|_| AuthorityError::Malformed)?;
    Ok(parse_schema_version(&text)?)
}

/// The kept snapshot and how long it is.
async fn open_source(
    session_dir: &PrivateStore,
) -> Result<(Box<dyn trogonai_harness_host::private_state::PrivateFileHandle>, u64), CandidateError> {
    let dir = session_dir.handle().as_ref();
    let Some(file) = open_session_file(dir, LEGACY_MANIFEST_FILE, OpenMode::ReadOnly).await? else {
        return Err(AuthorityError::NotFound.into());
    };
    let size = file.stat().await.map_err(AuthorityError::from)?.size;
    Ok((file, size))
}

#[cfg(test)]
#[path = "migration_tests.rs"]
mod tests;
