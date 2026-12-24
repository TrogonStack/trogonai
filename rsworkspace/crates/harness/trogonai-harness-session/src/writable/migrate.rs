//! Carrying a session written as one snapshot over to the conversation format.

use trogonai_harness_host::private_state::{DurableError, PrivateStore};
use trogonai_harness_images::{SnapshotCapturer, repair_legacy_images};

use crate::authority::{
    AuthorityError, LEGACY_MANIFEST_FILE, open_session_file, read_optional_session_file, require_authority_fence_absent,
};
use crate::conversation_storage::ConversationStorageError;
use crate::loaded_writable::LoadedWritableSession;
use crate::log::{LockKind, MarkerError, Options, SessionLockError, commit_lock_name, entry_exists, managed_leaf};
use crate::log_markers::{AUTHORITY_FILE, MANIFEST_FILE, OpenMode};
use crate::migration::{MigrationPreferenceSource, MigrationSettings, SourceLength, legacy_to_durable_state};
use crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES;
use crate::stored_session::{SessionFormatError, parse_schema_version, parse_stored_session};
use crate::writable::SessionHost;

use super::WritableSessionDir;

/// Why a session an older runtime wrote could not be carried over.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MigrationError {
    /// The snapshot is larger than the runtime opens without being asked to.
    #[error("the session is larger than trogonai opens on its own")]
    TooLarge,
    /// Nothing was carried over, and the snapshot is untouched.
    #[error("the session could not be carried over")]
    Failed,
    /// It cannot be told whether the session was carried over.
    #[error("it cannot be told whether the session was carried over")]
    Indeterminate,
    /// The directory already holds a session in the current shape.
    #[error("this session is already in the shape this trogonai writes")]
    AlreadyMigrated,
    /// The snapshot is not one the runtime wrote.
    #[error(transparent)]
    Invalid(#[from] SessionFormatError),
    /// The directory's commit lock could not be taken.
    #[error(transparent)]
    Lock(#[from] SessionLockError),
}

impl From<AuthorityError> for MigrationError {
    fn from(error: AuthorityError) -> Self {
        match error {
            AuthorityError::MigrationIndeterminate => Self::Indeterminate,
            AuthorityError::Malformed => Self::Invalid(SessionFormatError::Malformed),
            _ => Self::Failed,
        }
    }
}

impl From<MarkerError> for MigrationError {
    fn from(_: MarkerError) -> Self {
        Self::Failed
    }
}

/// What a migration is asked for beyond the options every session carries.
#[derive(Debug, Clone)]
pub struct MigrationRequest<'settings> {
    /// The project the migration was asked for in.
    pub workspace_root: crate::layout::WorkspaceRoot,
    /// Whose settings the migrated session takes its preferences from.
    pub preference_source: MigrationPreferenceSource,
    /// Whatever reads settings for a project.
    pub settings: &'settings dyn MigrationSettings,
    /// Whether the runtime opened this session on its own or was asked for it by name.
    pub length: SourceLength,
}

/// Carries a legacy snapshot into the conversation format this runtime writes.
///
/// # Errors
///
/// Returns [`MigrationError`], where [`MigrationError::Failed`] leaves the
/// directory exactly as it was and [`MigrationError::Indeterminate`] does not.
pub async fn migrate_legacy_locked(
    writable: WritableSessionDir,
    request: MigrationRequest<'_>,
    options: &Options,
    sessions_display_root: &std::path::Path,
    images: &dyn SnapshotCapturer,
    host: &SessionHost<'_>,
) -> Result<LoadedWritableSession, MigrationError> {
    migrate_legacy_locked_inner(writable, request, options, sessions_display_root, images, host, false).await
}

pub(crate) async fn migrate_legacy_raw_locked(
    writable: WritableSessionDir,
    request: MigrationRequest<'_>,
    options: &Options,
    sessions_display_root: &std::path::Path,
    images: &dyn SnapshotCapturer,
    host: &SessionHost<'_>,
) -> Result<LoadedWritableSession, MigrationError> {
    migrate_legacy_locked_inner(writable, request, options, sessions_display_root, images, host, true).await
}

async fn migrate_legacy_locked_inner(
    writable: WritableSessionDir,
    request: MigrationRequest<'_>,
    options: &Options,
    sessions_display_root: &std::path::Path,
    images: &dyn SnapshotCapturer,
    host: &SessionHost<'_>,
    raw: bool,
) -> Result<LoadedWritableSession, MigrationError> {
    let store = writable.store().clone();
    assert_migratable(&store, writable.session_id(), options, host).await?;

    let snapshot = read_snapshot(&store, request.length).await?;
    let schema = parse_schema_version(&snapshot.text)?;
    ensure_stable_copy(&store, &snapshot).await?;

    let legacy = parse_stored_session(&snapshot.text)?;
    if &legacy.id != writable.session_id() {
        return Err(SessionFormatError::Malformed.into());
    }
    let preferences = request
        .settings
        .for_workspace(request.preference_source.workspace(&legacy, &request.workspace_root))
        .await;
    let mut state = legacy_to_durable_state(legacy, &request.workspace_root, preferences);

    let _ = repair_legacy_images(state.history.turns_mut(), images).await;

    let source_bytes = snapshot.size;
    let admitted = crate::conversation_storage::AdmittedMetadata::from_snapshot(
        snapshot.text,
        snapshot.file,
        snapshot.stat,
        request.length,
    )
    .map_err(map_conversation_migration_error)?;
    crate::conversation_storage::import_legacy_snapshot_state_admitted(
        writable,
        state,
        crate::conversation_storage::LegacyImportSource {
            schema_version: schema.number(),
            bytes: source_bytes,
            generation: None,
            raw_workspace: raw.then(|| request.workspace_root.clone()),
        },
        admitted,
        sessions_display_root,
        host.entropy,
        host.tracer,
    )
    .await
    .map_err(map_conversation_migration_error)
}

fn map_conversation_migration_error(error: ConversationStorageError) -> MigrationError {
    match error {
        ConversationStorageError::UnsupportedLegacySchema { version } => {
            MigrationError::Invalid(SessionFormatError::UnsupportedSchema { version })
        }
        ConversationStorageError::ManifestTooLarge | ConversationStorageError::RawStateTooLarge => {
            MigrationError::TooLarge
        }
        ConversationStorageError::MigrationIncomplete
        | ConversationStorageError::ManifestRead(_)
        | ConversationStorageError::InvalidMetadata
        | ConversationStorageError::ControlRecordAheadOfLog { .. } => MigrationError::Failed,
        ConversationStorageError::Durable(DurableError::Indeterminate(_)) => MigrationError::Indeterminate,
        ConversationStorageError::Durable(_) => MigrationError::Failed,
        ConversationStorageError::Writer(_)
        | ConversationStorageError::Metadata(_)
        | ConversationStorageError::Open(_)
        | ConversationStorageError::Externalize(_)
        | ConversationStorageError::Marker(_)
        | ConversationStorageError::HistoryUnavailable => MigrationError::Failed,
    }
}

/// The snapshot a migration reads, and what it measured about it.
struct Snapshot {
    text: String,
    size: u64,
    file: Box<dyn trogonai_harness_host::PrivateFileHandle>,
    stat: trogonai_harness_host::Stat,
}

/// Refuses a directory nothing may migrate, and lets go of the lock again.
async fn assert_migratable(
    store: &PrivateStore,
    session_id: &trogonai_harness_types::SessionId,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), MigrationError> {
    options.crash_points.locking(LockKind::Commit);
    let lock = store
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
        .map_err(SessionLockError::from)?;
    let dir = store.handle().as_ref();
    require_authority_fence_absent(dir, session_id).await?;
    if entry_exists(dir, AUTHORITY_FILE).await? {
        return Err(MigrationError::AlreadyMigrated);
    }
    drop(lock);
    Ok(())
}

async fn read_snapshot(store: &PrivateStore, length: SourceLength) -> Result<Snapshot, MigrationError> {
    let dir = store.handle().as_ref();
    let file = open_session_file(dir, MANIFEST_FILE, OpenMode::ReadOnly)
        .await?
        .ok_or(MigrationError::Failed)?;
    let stat = file.stat().await.map_err(|_| MigrationError::Failed)?;
    let size = stat.size;
    if length == SourceLength::OpenedOnItsOwn && size > AUTOMATIC_LEGACY_MAX_BYTES {
        return Err(MigrationError::TooLarge);
    }
    let limit = usize::try_from(size).map_err(|_| MigrationError::TooLarge)?;
    let bytes = file.read_all(limit).await.map_err(|_| MigrationError::Failed)?;
    let text = String::from_utf8(bytes).map_err(|_| SessionFormatError::Malformed)?;
    if file.stat().await.map_err(|_| MigrationError::Failed)? != stat {
        return Err(MigrationError::Failed);
    }
    Ok(Snapshot { text, size, file, stat })
}

/// Puts the snapshot somewhere the migration cannot overwrite, or agrees the
/// copy already there is the same snapshot.
///
/// This is what a migration that does not finish is rolled back to, so a copy
/// that says something else is a directory nobody may migrate.
async fn ensure_stable_copy(store: &PrivateStore, snapshot: &Snapshot) -> Result<(), MigrationError> {
    let dir = store.handle().as_ref();
    let limit = usize::try_from(snapshot.size.saturating_add(1)).map_err(|_| MigrationError::TooLarge)?;
    if let Some(existing) = read_optional_session_file(dir, LEGACY_MANIFEST_FILE, limit).await? {
        if existing != snapshot.text.as_bytes() {
            return Err(SessionFormatError::Malformed.into());
        }
        return Ok(());
    }
    store
        .replace(&managed_leaf(LEGACY_MANIFEST_FILE)?, snapshot.text.as_bytes())
        .await
        .map_err(|_: DurableError| MigrationError::Failed)
}

#[cfg(test)]
#[path = "migrate_tests.rs"]
mod tests;
