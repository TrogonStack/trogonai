//! Keeping a session an older runtime wrote the way this one keeps them.

use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_types::id::SessionId;

use crate::authority::{
    AuthorityError, LEGACY_MANIFEST_FILE, event_file_stat, open_session_file, read_optional_session_file,
};
use crate::discovery::CandidateError;
use crate::durable_state::{DurableHistory, DurableSessionPreferences, DurableSessionState};
use crate::event_log::EventIdentifier;
use crate::layout::WorkspaceRoot;
use crate::log_markers::{DecodedWatermark, EVENTS_FILE, OpenMode, WATERMARK_MAX_BYTES, watermark_name};
use crate::projection::EventFileStat;
use crate::replay::{ReplayError, read_first_generation, replay_committed_prefix};
use crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES;
use crate::stored_session::{SchemaVersion, StoredSession, parse_schema_version};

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

fn log_limit(stat: &EventFileStat) -> Result<usize, AuthorityError> {
    usize::try_from(stat.size).map_err(|_| AuthorityError::MigrationIndeterminate)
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
