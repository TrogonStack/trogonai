//! Carrying a session written as one snapshot over to one written as a log.

use trogonai_harness_host::private_state::{DurableError, PrivateStore};
use trogonai_harness_images::{SnapshotCapturer, repair_legacy_images};
use trogonai_harness_types::hash::ContentHash;

use crate::authority::{
    AuthorityError, LEGACY_MANIFEST_FILE, event_file_stat, open_session_file, read_optional_session_file,
    require_authority_fence_absent,
};
use crate::conversation_storage::ConversationStorageError;
use crate::durable_state::DurableSessionState;
use crate::loaded_writable::LoadedWritableSession;
use crate::log::{
    Boundary, CommitLifecycle, CommitLifecycleError, CommitPreparation, InterruptedError, LockKind, MarkerError,
    Options, SessionLockError, commit_lock_name, delete_and_sync, entry_exists, managed_leaf, sync_dir,
};
use crate::log_markers::ProjectionStatus;
use crate::log_markers::{
    AUTHORITY_FILE, AUTHORITY_INTENT_FILE, CHECKPOINT_FILE, EVENTS_FILE, MANIFEST_FILE, OpenMode,
};
use crate::migration::{
    FIRST_SEQ, MigrationCanonical, MigrationPreferenceSource, MigrationSettings, SourceLength,
    build_migration_canonical, encode_migration_manifest, legacy_to_durable_state, validate_migration_target,
};
use crate::projection::ManifestCheckpoint;
use crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES;
use crate::stored_session::{SessionFormatError, parse_schema_version, parse_stored_session};
use crate::writable::{ExternalPrompt, MigrationSource, SessionHost, WritableSession, write_manifest_projection};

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
    /// Somebody wrote the snapshot while it was being carried over.
    #[error("the session changed while it was being carried over")]
    SnapshotChanged,
    /// The session was carried over, and the record saying so is still there.
    #[error("the session was carried over but its pending record still stands")]
    CleanupPending,
    /// The directory already holds a session in the current shape.
    #[error("this session is already in the shape this trogonai writes")]
    AlreadyMigrated,
    /// The snapshot is not one the runtime wrote.
    #[error(transparent)]
    Invalid(#[from] SessionFormatError),
    /// The directory's commit lock could not be taken.
    #[error(transparent)]
    Lock(#[from] SessionLockError),
    /// Something riding along with the first commit refused to be readied.
    #[error(transparent)]
    Lifecycle(#[from] CommitLifecycleError),
    /// Something watching the run stopped it.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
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

/// Carries a session written as a snapshot over to one written as a log.
///
/// The caller holds the session lock.
///
/// # Errors
///
/// Returns [`MigrationError`], where [`MigrationError::Failed`] leaves the
/// directory exactly as it was and [`MigrationError::Indeterminate`] does not.
pub async fn migrate_legacy(
    writable: WritableSessionDir,
    request: MigrationRequest<'_>,
    options: &Options,
    host: &SessionHost<'_>,
    lifecycle: Option<Box<dyn CommitLifecycle>>,
) -> Result<WritableSession, MigrationError> {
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
    let state = legacy_to_durable_state(legacy, &request.workspace_root, preferences);

    let mut lifecycle = lifecycle;
    if let Some(installed) = lifecycle.as_mut() {
        installed
            .prepare_with_cancel(
                &CommitPreparation {
                    session_id: state.id.clone(),
                    previous_workspace_root: state.workspace_root.clone(),
                    next_workspace_root: state.workspace_root.clone(),
                    commit_lock_deadline: options.commit_lock_deadline,
                },
                host.cancel,
            )
            .await?;
    }

    let canonical = build_migration_canonical(&state, schema, snapshot.text.as_bytes(), host.entropy)
        .map_err(|_| MigrationError::Failed)?;
    let manifest = write_canonical_projection(&store, &state, &canonical).await?;
    assert_snapshot_unchanged(&store, &snapshot).await?;
    let migrated =
        commit_migration_authority(&store, writable.session_id(), &canonical, &manifest, options, host).await?;

    let position = canonical.position;
    let active_id = writable.session_id().clone();
    let mut session = WritableSession {
        log: writable,
        active_id,
        state: migrated,
        position,
        authority_id: canonical.authority_id,
        generation_base_seq: FIRST_SEQ,
        generation_base_bytes: canonical.generation_base_bytes,
        checkpoint: Some(ManifestCheckpoint {
            seq: position.through_seq,
            digest: ContentHash::of(canonical.checkpoint.as_bytes()),
        }),
        commit_lifecycle: lifecycle,
        child_capability: None,
        freshly_started: false,
        state_replacement_pending: false,
        listing_behind: false,
        projection_status: ProjectionStatus::Current,
        namespace_confirmation_required: false,
        degraded_tail: None,
        compaction_warning_active: false,
        migration_source: Some(MigrationSource {
            schema_version: schema.number(),
            bytes: snapshot.size,
        }),
        resume_view_stale: false,
        external_prompt: ExternalPrompt::default(),
    };
    if write_manifest_projection(&mut session, host.tracer).await.is_err() {
        session.projection_status = ProjectionStatus::Stale;
    }
    Ok(session)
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
    digest: ContentHash,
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
    let digest = ContentHash::of(&bytes);
    let text = String::from_utf8(bytes).map_err(|_| SessionFormatError::Malformed)?;
    if file.stat().await.map_err(|_| MigrationError::Failed)? != stat {
        return Err(MigrationError::Failed);
    }
    Ok(Snapshot {
        text,
        size,
        digest,
        file,
        stat,
    })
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

/// Writes the log and everything that describes it, and hands back what the
/// commit will put under the snapshot's own name.
async fn write_canonical_projection(
    store: &PrivateStore,
    state: &DurableSessionState,
    canonical: &MigrationCanonical,
) -> Result<String, MigrationError> {
    for (name, bytes) in [
        (EVENTS_FILE, canonical.events.as_str()),
        (canonical.watermark_name.as_str(), canonical.watermark.as_str()),
        (CHECKPOINT_FILE, canonical.checkpoint.as_str()),
    ] {
        store
            .replace(&managed_leaf(name)?, bytes.as_bytes())
            .await
            .map_err(|_: DurableError| MigrationError::Failed)?;
    }
    let stat = event_file_stat(store.handle().as_ref(), EVENTS_FILE).await?;
    encode_migration_manifest(state, canonical, &stat).map_err(|_| MigrationError::Failed)
}

/// Refuses a snapshot somebody wrote while the log was being built from it.
async fn assert_snapshot_unchanged(store: &PrivateStore, snapshot: &Snapshot) -> Result<(), MigrationError> {
    let dir = store.handle().as_ref();
    let file = open_session_file(dir, MANIFEST_FILE, OpenMode::ReadOnly)
        .await?
        .ok_or(MigrationError::SnapshotChanged)?;
    let stat = file.stat().await.map_err(|_| MigrationError::SnapshotChanged)?;
    if stat.size != snapshot.size {
        return Err(MigrationError::SnapshotChanged);
    }
    let limit = usize::try_from(stat.size).map_err(|_| MigrationError::SnapshotChanged)?;
    let bytes = file
        .read_all(limit)
        .await
        .map_err(|_| MigrationError::SnapshotChanged)?;
    if ContentHash::of(&bytes) != snapshot.digest {
        return Err(MigrationError::SnapshotChanged);
    }
    Ok(())
}

/// Swaps the directory over to the log, under the commit lock.
///
/// Once the marker is down, every remaining refusal is indeterminate: the
/// directory now says it is a log, and whether it is a readable one is settled
/// by reading it rather than by trying the migration again.
async fn commit_migration_authority(
    store: &PrivateStore,
    session_id: &trogonai_harness_types::SessionId,
    canonical: &MigrationCanonical,
    manifest: &str,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<DurableSessionState, MigrationError> {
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

    store
        .replace(&managed_leaf(AUTHORITY_INTENT_FILE)?, canonical.intent.as_bytes())
        .await
        .map_err(|_: DurableError| MigrationError::Failed)?;
    options.crash_points.at(Boundary::AfterAuthorityIntentSync)?;

    store
        .replace(&managed_leaf(AUTHORITY_FILE)?, canonical.authority.as_bytes())
        .await
        .map_err(|_: DurableError| MigrationError::Indeterminate)?;
    options
        .crash_points
        .at(Boundary::AfterAuthorityMarkerRename)
        .map_err(|_| MigrationError::Indeterminate)?;

    store
        .replace(&managed_leaf(MANIFEST_FILE)?, manifest.as_bytes())
        .await
        .map_err(|_: DurableError| MigrationError::Indeterminate)?;
    sync_dir(dir).await.map_err(|_| MigrationError::Indeterminate)?;

    let state = validate_migration_target(dir, session_id, canonical.authority_id, canonical.position).await?;
    options
        .crash_points
        .at(Boundary::AfterAuthorityNamespaceSync)
        .map_err(|_| MigrationError::Indeterminate)?;

    delete_and_sync(
        dir,
        AUTHORITY_INTENT_FILE,
        options.crash_points.as_ref(),
        Some(Boundary::AfterAuthorityIntentRemove),
    )
    .await
    .map_err(|_| MigrationError::CleanupPending)?;
    drop(lock);
    Ok(state)
}

#[cfg(test)]
#[path = "migrate_tests.rs"]
mod tests;
