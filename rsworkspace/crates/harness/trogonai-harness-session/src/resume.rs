//! Taking a session that is already there up again, through the store.

use crate::constants::BARRIER_WAIT;
use crate::constants::CURRENT_SCHEMA_VERSION;
use crate::constants::RESUME_TRACE_SCOPE as TRACE_SCOPE;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::private_state::{LeafName, LockError};
use trogonai_harness_host::{PrivateStore, trace_log};

use trogonai_harness_images::{
    CaptureBudget, ImageReader, SnapshotCapturer, SnapshotDirectory, SnapshotUnavailableError, repair_legacy_images,
};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::id::SessionId;

use crate::authority::{
    AuthorityClassification, AuthorityError, LEGACY_MANIFEST_FILE, classify_authority,
    classify_authority_allowing_large_legacy, delete_session_entry, open_session_file,
};
use crate::child_store::ChildStoreError;
use crate::conversation_storage::{
    ConversationStorageError, has_conversation_metadata_with_source_length, legacy_import_recovery_needed,
    migrate_schema_v3_locked, recover_interrupted_legacy_import_with_source_length,
};
use crate::durable_state::DurableSessionPreferences;
use crate::event_log::WorkspaceRebound;
use crate::latest_pointer::{LATEST_SESSIONS_LOCK_FILE, LatestError};
use crate::latest_publish::{HeldCommitWait, InstallLifecycleError, repair_latest_pointer};
use crate::layout::WorkspaceRoot;
use crate::loaded_writable::{LoadedWritableError, LoadedWritableSession, SessionUpdate};
use crate::log::{
    Boundary, LockKind, SessionLockError, SessionOpenError, commit_lock_name, entry_exists, managed_leaf,
    resolve_publication_intent, sync_dir,
};
use crate::log_markers::{
    AUTHORITY_FILE, AUTHORITY_INTENT_FILE, CHECKPOINT_FILE, MANIFEST_FILE, OpenMode, PUBLICATION_INTENT_FILE,
};
use crate::migration::{MigrationPreferenceSource, MigrationSettings, SourceLength, load_schema_v3_read_only};
use crate::start::attach_loaded_writable_child_capability;
use crate::store::{IMAGE_DIR, SessionStore, resolve_snapshot_locators};
use crate::store_types::{
    MigrationOptions, ResumeOptions, ResumeTarget, SessionMigrationResult, SessionMigrationStatus,
};
use crate::stored_session::{SessionFormatError, parse_schema_version};
use crate::writable::migrate::{MigrationError, MigrationRequest, migrate_legacy_locked};
use crate::writable::{ResumeViewAdmission, SessionHost, SessionResumeError};
use crate::writable_last::{WritableCandidateError, writable_last_id};

fn map_conversation_storage_resume_error(error: ConversationStorageError) -> WritableResumeError {
    match error {
        ConversationStorageError::UnsupportedLegacySchema { version } => {
            MigrationError::Invalid(SessionFormatError::UnsupportedSchema { version }).into()
        }
        ConversationStorageError::ManifestTooLarge => MigrationError::TooLarge.into(),
        error => WritableResumeError::Conversation(error),
    }
}

/// The name the runtime locks while it moves this project's latest pointer.
fn barrier_name() -> LeafName {
    LeafName::new(LATEST_SESSIONS_LOCK_FILE).expect("a name trogonai chose itself is a leaf name")
}

/// Whether a session found in another project may be moved into this one.
///
/// The two answers are not degrees of the same thing: one continues a session somewhere new and
/// writes down that it moved, and the other refuses because the caller asked for a session in
/// the project it named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rebind {
    /// Move the session into this project, recording the move.
    Allowed,
    /// Refuse a session that belongs to another project.
    Refused,
}

/// Whatever puts a session's images back where the runtime keeps them.
///
/// A session written before the runtime kept snapshots names its images by the path they
/// were read from, and taking it up again copies those bytes somewhere the runtime owns.
/// Both halves of that need a filesystem, which this crate does not have and
/// which [`trogonai_harness_images`] does not have either, so both arrive from whoever asked
/// for the resume.
#[async_trait(?Send)]
pub trait LegacyImageRepair {
    /// Records `attachment`'s bytes as a file under `images_dir`.
    ///
    /// # Errors
    ///
    /// [`SnapshotUnavailableError`] when the bytes cannot be read or written, which
    /// drops the image from the conversation.
    async fn capture(
        &self,
        images_dir: &Path,
        attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError>;

    /// Lets go of the snapshot file at `path`.
    ///
    /// Nothing can be done about a failure: this is only ever reached to undo a
    /// repair that was not committed, and the session is already being refused.
    async fn discard(&self, path: &str);
}

/// A repair that refuses every image.
///
/// For a host with nowhere to keep a repaired snapshot: a resumed session
/// whose images need repair loses those images rather than failing the resume
/// outright.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoImageRepair;

#[async_trait(?Send)]
impl LegacyImageRepair for NoImageRepair {
    async fn capture(
        &self,
        _images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, _path: &str) {}
}

/// One session's snapshot directory, as the two [`trogonai_harness_images`] seams see it.
///
/// The repair works inside one directory for the whole of a resume, so the
/// directory is bound once and the pair of seams the repair needs are the same
/// value asked two different questions.
struct SessionSnapshots<'repair> {
    repair: &'repair dyn LegacyImageRepair,
    images_dir: PathBuf,
}

#[async_trait(?Send)]
impl SnapshotCapturer for SessionSnapshots<'_> {
    async fn capture(&self, attachment: &ImageAttachment) -> Result<ImageAttachment, SnapshotUnavailableError> {
        self.repair.capture(&self.images_dir, attachment).await
    }
}

/// The production [`LegacyImageRepair`]: a session store rooted above every
/// session's images directory, plus whatever reads an image's bytes off disk.
///
/// `images_dir` names a directory the trait does not know in advance, so each
/// call re-derives which session it belongs to and opens that session's
/// private images directory fresh, rather than holding one directory open for
/// the implementor's whole lifetime.
pub struct SessionImageRepair {
    sessions: PrivateStore,
    reader: ImageReader,
}

impl SessionImageRepair {
    /// `sessions` is the writable sessions root; `reader` reads an image's
    /// bytes off the file system it was read from.
    #[must_use]
    pub fn new(sessions: PrivateStore, reader: ImageReader) -> Self {
        Self { sessions, reader }
    }

    /// Opens `images_dir`'s private store, by walking down from the sessions
    /// root through the session id `images_dir` names.
    async fn open(&self, images_dir: &Path) -> Option<SnapshotDirectory> {
        let session_id = images_dir.parent()?.file_name()?.to_str()?;
        let session_leaf = LeafName::new(session_id).ok()?;
        let images_leaf = LeafName::new(IMAGE_DIR).ok()?;
        let session_store = self.sessions.child(&session_leaf).await.ok()?;
        let images_store = session_store.child(&images_leaf).await.ok()?;
        Some(SnapshotDirectory::new(
            images_store.handle().clone(),
            images_dir.to_path_buf(),
        ))
    }
}

#[async_trait(?Send)]
impl LegacyImageRepair for SessionImageRepair {
    async fn capture(
        &self,
        images_dir: &Path,
        attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        let directory = self.open(images_dir).await.ok_or(SnapshotUnavailableError)?;
        let mut captured = attachment.clone();
        directory
            .capture(&self.reader, &mut captured, &CaptureBudget::unbounded())
            .await
            .map_err(|_| SnapshotUnavailableError)?;
        Ok(captured)
    }

    async fn discard(&self, path: &str) {
        let Some(parent) = Path::new(path).parent() else {
            return;
        };
        let Some(directory) = self.open(parent).await else {
            return;
        };
        let mut synthetic = ImageAttachment {
            id: 0,
            path: String::new(),
            media_type: String::new(),
            snapshot_path: Some(path.to_owned()),
            snapshot_sha256: None,
        };
        directory.discard_snapshot(&mut synthetic).await;
    }
}

/// The preferences a migration invents, when the caller offered some.
///
/// Here the merged configuration arrives as a reader, so an offer is a reader that has already
/// made up its mind.
#[derive(Debug)]
struct SeededSettings<'seed> {
    seed: &'seed DurableSessionPreferences,
}

#[async_trait::async_trait]
impl MigrationSettings for SeededSettings<'_> {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        self.seed.clone()
    }
}

/// Why a session that is already there could not be opened for writing.
#[derive(Debug, thiserror::Error)]
pub enum WritableResumeError {
    /// There is no sessions directory, or no session in it.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The directory could not be read as a session directory.
    #[error(transparent)]
    Authority(#[from] AuthorityError),
    /// The log could not be read back or cut to its boundary.
    #[error(transparent)]
    Resume(#[from] SessionResumeError),
    /// A session written by an older runtime could not be carried over.
    #[error(transparent)]
    Migration(#[from] MigrationError),
    /// A conversation directory could not be read or written.
    #[error(transparent)]
    Conversation(#[from] ConversationStorageError),
    /// What is written there is not what the runtime writes.
    #[error(transparent)]
    Format(#[from] SessionFormatError),
    /// The store's latest pointer could not be put under the session.
    #[error(transparent)]
    Lifecycle(#[from] InstallLifecycleError),
    /// The move into this project could not be written down.
    #[error("the session could not be moved into this project")]
    RebindFailed,
    /// The session is not the one the caller asked for.
    #[error("the session that was opened is not the one that was asked for")]
    TargetChanged,
    /// A creation or carry-over is standing and nothing says what it was.
    #[error("the session's boundary cannot be settled")]
    AuthorityBoundaryUnavailable,
    /// The commit boundary could not be taken to settle the carry-over.
    #[error("the session's commit boundary could not be taken")]
    CommitBoundaryUnavailable,
    /// The carry-over was settled but the fence it left is still standing.
    #[error("the carried-over session's fence is still there")]
    IntentCleanupPending,
    /// The session was opened but will not take what is written beside its log.
    #[error(transparent)]
    Children(#[from] ChildStoreError),
    /// The repair the resume made could not be written down.
    #[error(transparent)]
    Commit(#[from] crate::writable::commit::CommitError),
    /// A directory that could have been the last session would not be read.
    #[error(transparent)]
    Candidate(#[from] WritableCandidateError),
    /// The barrier that orders this project's latest pointer would not be taken.
    #[error(transparent)]
    Barrier(#[from] SessionLockError),
    /// This project's latest pointer would not be read.
    #[error(transparent)]
    Latest(#[from] LatestError),
    /// This project has never had a session to go back to.
    #[error("this project has no session to go back to")]
    NoSavedSessions,
}

impl WritableResumeError {
    /// What a trace line calls this refusal.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Open(error) => error.name(),
            Self::Authority(error) => error.name(),
            Self::Resume(_) => "SessionReplayFailed",
            Self::Migration(_) => "LegacySessionMigrationFailed",
            Self::Conversation(_) => "LegacySessionMigrationFailed",
            Self::Format(_) => "InvalidSessionFormat",
            Self::Lifecycle(_) => "SessionStoreUnavailable",
            Self::RebindFailed => "SessionWorkspaceRebindFailed",
            Self::TargetChanged => "SessionTargetChanged",
            Self::AuthorityBoundaryUnavailable => "SessionAuthorityBoundaryUnavailable",
            Self::CommitBoundaryUnavailable => "SessionCommitBoundaryUnavailable",
            Self::IntentCleanupPending => "SessionAuthorityIntentCleanupPending",
            Self::Children(_) => "SessionChildStoreUnavailable",
            Self::Commit(error) => error.name(),
            Self::Candidate(_) => "SessionCandidateUnreadable",
            Self::Barrier(error) => error.name(),
            Self::Latest(_) => "SessionLatestPointerUnavailable",
            Self::NoSavedSessions => "NoSavedSessions",
        }
    }

    /// Whether a resume aimed at the cached pointer may go looking instead.
    ///
    /// Between the pointer being read and what it named being opened, that session may have
    /// been taken away, moved to another project, or found to be half-written.
    const fn cached_pointer_unusable(&self) -> bool {
        matches!(
            self,
            Self::Open(SessionOpenError::NotFound | SessionOpenError::PathUnsafe)
                | Self::TargetChanged
                | Self::Format(_)
        )
    }

    /// Whether the session a pointer was being moved to is not there any more.
    const fn published_gone(&self) -> bool {
        matches!(self, Self::Open(SessionOpenError::NotFound) | Self::TargetChanged)
    }

    /// Whether nothing at all answers to the name that was tried.
    ///
    /// Here they are the one condition, because a session is its directory and there is no
    /// third thing that could be missing.
    const fn nothing_there(&self) -> bool {
        matches!(
            self,
            Self::Open(SessionOpenError::NotFound)
                | Self::Candidate(WritableCandidateError::Open(SessionOpenError::NotFound))
        )
    }
}

/// Whether anybody else was at the barrier that orders the latest pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contention {
    /// Nothing held it, so nothing else was moving the pointer.
    Clear,
    /// Another run held it, and this one waited for that run to finish.
    Waited,
}

impl SessionStore {
    /// Takes a named session up again, for writing.
    ///
    /// A session found in another project is moved into this one, a session
    /// written by an older runtime is carried over first, and a carry-over another
    /// run left half finished is settled before either.
    ///
    /// # Errors
    ///
    /// See [`WritableResumeError`].
    pub async fn resume_for_write(
        &self,
        session_id: &SessionId,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        self.resume_target_for_write(&ResumeTarget::Id(session_id.clone()), resume, images, wait, host)
            .await
    }

    /// Carries a session written by an older runtime over, and hands nothing back.
    ///
    /// This is the storage half of a resume on its own: the session is brought
    /// up to what this runtime writes and let go of again, and what comes back says
    /// what was read and how much of it. A session that is already current is
    /// not touched, and says so.
    ///
    /// # Errors
    ///
    /// See [`WritableResumeError`].
    pub async fn migrate_legacy_storage_only(
        &self,
        session_id: &SessionId,
        options: &MigrationOptions,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<SessionMigrationResult, WritableResumeError> {
        let resume = &ResumeOptions::from(options.clone());
        let dir = self.open_session_dir(session_id).await?;
        let read_store = PrivateStore::new(Arc::clone(&dir));
        if has_conversation_metadata_with_source_length(
            &read_store,
            if options.allow_large {
                SourceLength::AskedForByName
            } else {
                SourceLength::OpenedOnItsOwn
            },
        )
        .await
        .map_err(map_conversation_storage_resume_error)?
        {
            crate::conversation_storage::read_conversation_metadata(&read_store)
                .await
                .map_err(map_conversation_storage_resume_error)?
                .ok_or(ConversationStorageError::InvalidMetadata)?;
            return Ok(already_current(session_id));
        }
        let _length = if options.allow_large {
            SourceLength::AskedForByName
        } else {
            SourceLength::OpenedOnItsOwn
        };
        let classified = if options.allow_large {
            classify_authority_allowing_large_legacy(dir.as_ref(), session_id).await
        } else {
            classify_authority(dir.as_ref(), session_id).await
        };
        match classified {
            Err(AuthorityError::BoundaryUnavailable) => {
                drop(dir);
                let resolved = self
                    .resolve_authority_transition_for_write(
                        session_id,
                        MigrationPreferenceSource::PreservedWorkspace,
                        resume,
                        wait,
                        &NoImageRepair,
                        host,
                    )
                    .await?;
                migration_result_from_loaded(session_id, &resolved)
            }
            Err(error) => Err(error.into()),
            Ok(AuthorityClassification::SchemaV3) => Ok(already_current(session_id)),
            Ok(AuthorityClassification::Legacy) => {
                drop(dir);
                let migrated = self
                    .migrate_legacy_for_write(
                        session_id,
                        MigrationPreferenceSource::PreservedWorkspace,
                        resume,
                        wait,
                        &NoImageRepair,
                        host,
                    )
                    .await?;
                migration_result_from_loaded(session_id, &migrated)
            }
        }
    }

    /// Takes whichever session a resume is aiming at up again, for writing.
    ///
    /// # Errors
    ///
    /// See [`WritableResumeError`].
    pub async fn resume_target_for_write(
        &self,
        target: &ResumeTarget,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let session = match target {
            ResumeTarget::Id(session_id) => {
                self.resume_exact_for_write(session_id, Rebind::Allowed, resume, wait, images, host)
                    .await?
            }
            ResumeTarget::Last => self.resume_latest_for_write(resume, wait, images, host).await?,
        };
        self.finish_resumed_for_write(session, resume, host).await
    }

    /// The cached screen beside whichever session a resume is aiming at.
    ///
    /// `Ok(None)` when the resume is for the last session and this project has
    /// never had one: there is nothing to paint and nothing to hold.
    ///
    /// # Errors
    ///
    /// Whatever reading the pointer, or opening and taking the session's
    /// directory, refuses.
    pub async fn admit_resume_view(
        &self,
        target: &ResumeTarget,
        host: &SessionHost<'_>,
    ) -> Result<Option<ResumeViewAdmission>, WritableResumeError> {
        let session_id = match target {
            ResumeTarget::Id(session_id) => session_id.clone(),
            ResumeTarget::Last => {
                let Some(pointer) = self.latest_pointer(self.workspace_root()).await? else {
                    return Ok(None);
                };
                pointer.session_id
            }
        };
        let admission = self.root().admit_resume_view(&session_id, host).await?;
        Ok(Some(admission))
    }

    /// Takes up a session this run already holds through an admission.
    ///
    /// The caller says which session it painted a screen for, and a session
    /// that is not that one is refused rather than continued: whatever is on
    /// screen belongs to the session that was admitted.
    ///
    /// # Errors
    ///
    /// [`WritableResumeError::TargetChanged`] when the admission is not for the
    /// session the caller names, and otherwise see [`WritableResumeError`].
    pub async fn resume_admitted_for_write(
        &self,
        admission: ResumeViewAdmission,
        expected: &SessionId,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        if admission.session_id() != expected {
            return Err(WritableResumeError::TargetChanged);
        }
        let session = if has_conversation_metadata_with_source_length(
            admission.writable().store(),
            if resume.allow_large_legacy {
                SourceLength::AskedForByName
            } else {
                SourceLength::OpenedOnItsOwn
            },
        )
        .await
        .map_err(map_conversation_storage_resume_error)?
        {
            crate::loaded_writable::open_conversation_writable_session(
                admission.into_writable(),
                now(host).as_millis(),
                host.entropy,
                host.tracer,
            )
            .await
            .map_err(map_conversation_storage_resume_error)?
        } else {
            self.resume_held_writable_for_write(admission.into_writable(), resume, images, wait, host)
                .await?
        };
        let rebound = self
            .finish_workspace_resume(session, Rebind::Allowed, resume, images, host)
            .await?;
        self.finish_resumed_for_write(rebound, resume, host).await
    }

    /// Takes the session this project was last in up again, for writing.
    ///
    /// Three things can say which session that is, and they are tried in the
    /// order of how much they promise. A ready pointer names it outright, so it
    /// is taken first, and kept only if what was opened is still what the
    /// pointer named by the time the open finished. A pending pointer says
    /// another run was in the middle of moving it, so this one waits at the
    /// barrier and looks again on the other side. With neither, the directories
    /// themselves are the only thing left to ask.
    async fn resume_latest_for_write(
        &self,
        resume: &ResumeOptions,
        wait: &HeldCommitWait,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let project = self.workspace_root().clone();
        if let Ok(Some(pointer)) = self.latest_pointer(&project).await {
            match self
                .resume_exact_for_write(&pointer.session_id, Rebind::Refused, resume, wait, images, host)
                .await
            {
                Ok(session) => {
                    let named = session.state().id == pointer.session_id
                        && session.state().workspace_root == project
                        && session.state().updated_at == pointer.updated_at;
                    if named && self.latest_pointer_still_matches(&project, &pointer).await {
                        return Ok(session);
                    }
                }
                Err(error) => {
                    if self.latest_pointer_still_matches(&project, &pointer).await && !error.cached_pointer_unusable() {
                        return Err(error);
                    }
                    return self.resume_latest_by_discovery(resume, wait, images, host).await;
                }
            }
        }
        if !matches!(self.pending_latest_session_id(&project).await, Ok(Some(_))) {
            return self.resume_latest_by_discovery(resume, wait, images, host).await;
        }
        let contention = self.cross_latest_barrier(resume, host).await?;
        let Ok(Some(published)) = self.pending_latest_session_id(&project).await else {
            return match self.resume_latest_discovery_attempt(resume, wait, images, host).await {
                Err(error) if error.nothing_there() => {
                    self.resume_latest_by_discovery(resume, wait, images, host).await
                }
                settled => settled,
            };
        };
        resume
            .log
            .crash_points
            .at(Boundary::LatestBarrierCompleted)
            .map_err(SessionResumeError::from)?;
        match self
            .resume_exact_for_write(&published, Rebind::Refused, resume, wait, images, host)
            .await
        {
            Ok(session) => {
                drop(session);
                self.resume_latest_by_discovery(resume, wait, images, host).await
            }
            Err(error) if error.published_gone() => match contention {
                Contention::Waited => {
                    self.resume_latest_discovery_after_barrier(resume, wait, images, host)
                        .await
                }
                Contention::Clear => self.resume_latest_by_discovery(resume, wait, images, host).await,
            },
            Err(error) => Err(error),
        }
    }

    /// Finds the last session by walking the directories, at most twice.
    ///
    /// A first look can lose to another run that is finishing a session right
    /// now, and the barrier is what that run is holding, so crossing it again
    /// and looking again is asking a question that has changed rather than
    /// asking the same one twice. Only nothing being there is worth a second
    /// look: every other refusal is the answer.
    async fn resume_latest_by_discovery(
        &self,
        resume: &ResumeOptions,
        wait: &HeldCommitWait,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        self.cross_latest_barrier(resume, host).await?;
        match self.resume_latest_discovery_attempt(resume, wait, images, host).await {
            Err(error) if error.nothing_there() => {}
            settled => return settled,
        }
        self.cross_latest_barrier(resume, host).await?;
        self.resume_latest_discovery_attempt(resume, wait, images, host).await
    }

    /// One look at the directories, once the barrier has been crossed.
    async fn resume_latest_discovery_attempt(
        &self,
        resume: &ResumeOptions,
        wait: &HeldCommitWait,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        resume
            .log
            .crash_points
            .at(Boundary::LatestBarrierCompleted)
            .map_err(SessionResumeError::from)?;
        self.resume_latest_discovery_after_barrier(resume, wait, images, host)
            .await
    }

    /// Opens the newest session the directories offer, and repairs the pointer.
    ///
    /// The pointer is written down again because it was wrong or missing, which
    /// is why the directories had to be walked at all. That repair is not what
    /// the caller asked for, so a failure is written down and the session is
    /// handed over anyway.
    async fn resume_latest_discovery_after_barrier(
        &self,
        resume: &ResumeOptions,
        wait: &HeldCommitWait,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let Some(selected) = writable_last_id(self, resume, host).await? else {
            return Err(WritableResumeError::NoSavedSessions);
        };
        let session = self
            .resume_exact_for_write(&selected, Rebind::Refused, resume, wait, images, host)
            .await?;
        if let Err(error) = repair_latest_pointer(self, session.state(), wait).await {
            trace_log!(host.tracer, TRACE_SCOPE, "event=latest_cache_repair_failed err={error}");
        }
        Ok(session)
    }

    /// Waits for whatever else is moving this project's latest pointer.
    ///
    /// A take that waits for no time at all is that same single attempt, so the probe is
    /// spelled out here and the real wait follows it, and the host goes on offering one way to
    /// lock.
    async fn cross_latest_barrier(
        &self,
        resume: &ResumeOptions,
        host: &SessionHost<'_>,
    ) -> Result<Contention, WritableResumeError> {
        let sessions = self.require_writable()?;
        let name = barrier_name();
        match sessions
            .lock(&name, Duration::ZERO, host.clock.as_ref(), host.timer, host.cancel)
            .await
        {
            Ok(barrier) => {
                barrier.release();
                return Ok(Contention::Clear);
            }
            Err(LockError::Busy) => {}
            Err(error) => return Err(SessionLockError::from(error).into()),
        }
        resume
            .log
            .crash_points
            .at(Boundary::LatestBarrierContended)
            .map_err(SessionResumeError::from)?;
        let barrier = sessions
            .lock(&name, BARRIER_WAIT, host.clock.as_ref(), host.timer, host.cancel)
            .await
            .map_err(SessionLockError::from)?;
        barrier.release();
        Ok(Contention::Waited)
    }

    /// Opens one named session, whatever shape its directory is in.
    pub(crate) async fn resume_exact_for_write(
        &self,
        session_id: &SessionId,
        rebind: Rebind,
        resume: &ResumeOptions,
        wait: &HeldCommitWait,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let mut dir = self.open_session_dir(session_id).await?;
        let mut read_store = PrivateStore::new(Arc::clone(&dir));
        if legacy_import_recovery_needed(&read_store)
            .await
            .map_err(map_conversation_storage_resume_error)?
        {
            drop(dir);
            let writable = self
                .root()
                .open_writable_session_dir(session_id, resume.log.session_lock_deadline, host)
                .await?;
            recover_interrupted_legacy_import_with_source_length(
                &writable,
                if resume.allow_large_legacy {
                    SourceLength::AskedForByName
                } else {
                    SourceLength::OpenedOnItsOwn
                },
            )
            .await
            .map_err(map_conversation_storage_resume_error)?;
            dir = self.open_session_dir(session_id).await?;
            read_store = PrivateStore::new(Arc::clone(&dir));
        }
        if has_conversation_metadata_with_source_length(
            &read_store,
            if resume.allow_large_legacy {
                SourceLength::AskedForByName
            } else {
                SourceLength::OpenedOnItsOwn
            },
        )
        .await
        .map_err(map_conversation_storage_resume_error)?
        {
            drop(dir);
            let loaded = self
                .root()
                .resume_conversation_for_write(session_id, &resume.log, host)
                .await
                .map_err(|error| match error {
                    SessionResumeError::Conversation(
                        error @ ConversationStorageError::UnsupportedLegacySchema { .. },
                    ) => map_conversation_storage_resume_error(error),
                    error => error.into(),
                })?;
            return self.finish_workspace_resume(loaded, rebind, resume, images, host).await;
        }
        drop(dir);
        let loaded = match classify_authority(self.open_session_dir(session_id).await?.as_ref(), session_id).await {
            Err(AuthorityError::BoundaryUnavailable) => {
                self.resolve_authority_transition_for_write(
                    session_id,
                    MigrationPreferenceSource::RequestingWorkspace,
                    resume,
                    wait,
                    images,
                    host,
                )
                .await?
            }
            Err(error) => return Err(error.into()),
            Ok(AuthorityClassification::SchemaV3) => self.migrate_schema_v3_for_write(session_id, resume, host).await?,
            Ok(AuthorityClassification::Legacy) => {
                self.migrate_legacy_for_write(
                    session_id,
                    MigrationPreferenceSource::RequestingWorkspace,
                    resume,
                    wait,
                    images,
                    host,
                )
                .await?
            }
        };
        self.finish_workspace_resume(loaded, rebind, resume, images, host).await
    }

    /// Points the session at where its snapshots actually are and settles which
    /// project it belongs to.
    pub(crate) async fn finish_workspace_resume(
        &self,
        mut loaded: LoadedWritableSession,
        rebind: Rebind,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let sessions_dir = self.root().display_root().to_path_buf();
        let active_id = loaded.active_id().clone();
        resolve_snapshot_locators(loaded.state_mut().history.turns_mut(), &sessions_dir, &active_id)?;
        let snapshots = SessionSnapshots {
            repair: images,
            images_dir: crate::layout::session_dir(&sessions_dir, &active_id).join(IMAGE_DIR),
        };
        let _ = repair_legacy_images(loaded.state_mut().history.turns_mut(), &snapshots).await;

        let previous = loaded.state().workspace_root.clone();
        if previous == *self.workspace_root() || resume.keep_recorded_workspace {
            return Ok(loaded);
        }
        if rebind == Rebind::Refused {
            return Err(WritableResumeError::TargetChanged);
        }
        loaded
            .append_event(
                SessionUpdate::WorkspaceRebound(WorkspaceRebound {
                    previous_workspace_root: previous,
                    workspace_root: self.workspace_root().clone(),
                }),
                now(host).as_millis().max(loaded.state().updated_at.as_millis()),
                host.tracer,
            )
            .await
            .map_err(|error| match error {
                LoadedWritableError::ImmutableSessionIdentity => WritableResumeError::RebindFailed,
                LoadedWritableError::WriterParked
                | LoadedWritableError::Writer(_)
                | LoadedWritableError::ChildCapability(_)
                | LoadedWritableError::Metadata(_)
                | LoadedWritableError::Storage(_)
                | LoadedWritableError::Externalize(_)
                | LoadedWritableError::Durable(_) => {
                    WritableResumeError::Conversation(ConversationStorageError::InvalidMetadata)
                }
            })?;
        Ok(loaded)
    }

    /// Settles permission migration and hands the session what it writes beside
    /// its log through.
    pub(crate) async fn finish_resumed_for_write(
        &self,
        mut loaded: LoadedWritableSession,
        resume: &ResumeOptions,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let _ = resume;
        let current = trogonai_harness_permissions::session_state::SessionPermissions::new().schema_version();
        if loaded.state().permission_state.schema_version() != current
            && let Ok(migrated) =
                trogonai_harness_permissions::session_state::migrate_v1_to_v2(loaded.state().permission_state.clone())
        {
            loaded
                .replace_permission_state(migrated, now(host).as_millis())
                .await
                .map_err(map_loaded_writable_resume_error)?;
        }
        attach_loaded_writable_child_capability(self.root().display_root(), &mut loaded)
            .await
            .map_err(WritableResumeError::Children)?;
        Ok(loaded)
    }

    /// Carries a session written by an older runtime over, holding it while it goes.
    pub(crate) async fn migrate_legacy_for_write(
        &self,
        session_id: &SessionId,
        preference_source: MigrationPreferenceSource,
        resume: &ResumeOptions,
        wait: &HeldCommitWait,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let _ = wait;
        self.require_writable()?;
        let writable = self
            .root()
            .open_writable_session_dir(session_id, resume.log.session_lock_deadline, host)
            .await?;
        self.migrate_legacy_without_cache(writable, preference_source, resume, images, host)
            .await
    }

    /// The carry-over itself, without the store's latest pointer riding along.
    async fn migrate_legacy_without_cache(
        &self,
        writable: crate::log::WritableSessionDir,
        preference_source: MigrationPreferenceSource,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        self.migrate_legacy_without_cache_inner(writable, preference_source, resume, images, host, false)
            .await
    }

    async fn migrate_legacy_without_cache_inner(
        &self,
        writable: crate::log::WritableSessionDir,
        preference_source: MigrationPreferenceSource,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
        raw: bool,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let seeded = resume.seed_preferences.as_ref().map(|seed| SeededSettings { seed });
        let settings: &dyn MigrationSettings = match seeded.as_ref() {
            Some(seeded) => seeded,
            None => self.settings().as_ref(),
        };
        let request = MigrationRequest {
            workspace_root: self.workspace_root().clone(),
            preference_source,
            settings,
            length: if resume.allow_large_legacy {
                SourceLength::AskedForByName
            } else {
                SourceLength::OpenedOnItsOwn
            },
        };
        let snapshots = SessionSnapshots {
            repair: images,
            images_dir: crate::layout::session_dir(self.root().display_root(), writable.session_id()).join(IMAGE_DIR),
        };
        let loaded = if raw {
            crate::writable::migrate::migrate_legacy_raw_locked(
                writable,
                request,
                &resume.log,
                self.root().display_root(),
                &snapshots,
                host,
            )
            .await?
        } else {
            migrate_legacy_locked(
                writable,
                request,
                &resume.log,
                self.root().display_root(),
                &snapshots,
                host,
            )
            .await?
        };
        Ok(loaded)
    }

    /// Opens a session this run already holds, without taking its lock again.
    async fn resume_held_writable_for_write(
        &self,
        writable: crate::log::WritableSessionDir,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let session_id = writable.session_id().clone();
        match classify_authority(writable.store().handle().as_ref(), &session_id).await {
            Err(AuthorityError::BoundaryUnavailable) => {
                drop(writable);
                return self
                    .resolve_authority_transition_for_write(
                        &session_id,
                        MigrationPreferenceSource::RequestingWorkspace,
                        resume,
                        wait,
                        images,
                        host,
                    )
                    .await;
            }
            Err(error) => Err(error.into()),
            Ok(AuthorityClassification::SchemaV3) => {
                self.migrate_held_schema_v3_for_write(writable, resume, host).await
            }
            Ok(AuthorityClassification::Legacy) => {
                self.migrate_legacy_without_cache(
                    writable,
                    MigrationPreferenceSource::RequestingWorkspace,
                    resume,
                    images,
                    host,
                )
                .await
            }
        }
    }

    pub(crate) async fn resume_raw_held_for_write(
        &self,
        writable: crate::log::WritableSessionDir,
        resume: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        match classify_authority(writable.store().handle().as_ref(), writable.session_id()).await? {
            AuthorityClassification::SchemaV3 => {
                self.migrate_held_schema_v3_for_write_inner(writable, resume, host, true)
                    .await
            }
            AuthorityClassification::Legacy => {
                self.migrate_legacy_without_cache_inner(
                    writable,
                    MigrationPreferenceSource::RequestingWorkspace,
                    resume,
                    images,
                    host,
                    true,
                )
                .await
            }
        }
    }

    pub(crate) async fn migrate_schema_v3_for_write(
        &self,
        session_id: &SessionId,
        resume: &ResumeOptions,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        self.require_writable()?;
        let writable = self
            .root()
            .open_writable_session_dir(session_id, resume.log.session_lock_deadline, host)
            .await?;
        self.migrate_held_schema_v3_for_write(writable, resume, host).await
    }

    async fn migrate_held_schema_v3_for_write(
        &self,
        writable: crate::log::WritableSessionDir,
        resume: &ResumeOptions,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        self.migrate_held_schema_v3_for_write_inner(writable, resume, host, false)
            .await
    }

    async fn migrate_held_schema_v3_for_write_inner(
        &self,
        writable: crate::log::WritableSessionDir,
        resume: &ResumeOptions,
        host: &SessionHost<'_>,
        raw: bool,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let import = {
            resume.log.crash_points.locking(LockKind::Commit);
            let store = writable.store();
            let commit_lock = store
                .lock(
                    &commit_lock_name(),
                    resume.log.commit_lock_deadline,
                    host.clock.as_ref(),
                    host.timer,
                    host.cancel,
                )
                .await
                .map_err(SessionResumeError::from)?;
            if entry_exists(store.handle().as_ref(), PUBLICATION_INTENT_FILE)
                .await
                .map_err(SessionResumeError::from)?
            {
                resolve_publication_intent(&writable, &resume.log, host.tracer)
                    .await
                    .map_err(SessionResumeError::from)?;
            }
            let import = load_schema_v3_read_only(store.handle().as_ref(), writable.session_id()).await?;
            commit_lock.release();
            import
        };
        let loaded = if raw {
            crate::conversation_storage::migrate_schema_v3_raw_locked(
                import,
                writable,
                self.workspace_root(),
                self.root().display_root(),
                host.entropy,
                host.tracer,
            )
            .await?
        } else {
            migrate_schema_v3_locked(import, writable, self.root().display_root(), host.entropy, host.tracer).await?
        };
        Ok(loaded)
    }

    /// Settles a carry-over another run started and did not finish.
    ///
    /// The fence is read once without the lock to learn what kind of boundary
    /// is standing, and read again under it because only what is there while
    /// the boundary is held is worth acting on. A directory that agrees with
    /// everything the fence promised is a carry-over that landed, and the only
    /// thing left is to clear the fence and open what is there. A directory
    /// that does not is a carry-over that did not, and it is put back the way
    /// it was and done again.
    async fn resolve_authority_transition_for_write(
        &self,
        session_id: &SessionId,
        preference_source: MigrationPreferenceSource,
        resume: &ResumeOptions,
        wait: &HeldCommitWait,
        images: &dyn LegacyImageRepair,
        host: &SessionHost<'_>,
    ) -> Result<LoadedWritableSession, WritableResumeError> {
        let _ = wait;
        let writable = self
            .root()
            .open_writable_session_dir(session_id, resume.log.session_lock_deadline, host)
            .await?;
        let store = writable.store().clone();
        let dir = store.handle().as_ref();
        let file = open_session_file(dir, LEGACY_MANIFEST_FILE, OpenMode::ReadOnly)
            .await
            .map_err(WritableResumeError::Authority)?
            .ok_or(WritableResumeError::AuthorityBoundaryUnavailable)?;
        let size = file.stat().await.map_err(|_| MigrationError::Failed)?.size;
        let allowed_size = if resume.allow_large_legacy {
            size
        } else {
            crate::store_types::AUTOMATIC_LEGACY_MAX_BYTES
        };
        if size > allowed_size {
            return Err(MigrationError::TooLarge.into());
        }
        let limit = usize::try_from(size).map_err(|_| MigrationError::Failed)?;
        let bytes = file.read_all(limit).await.map_err(|_| MigrationError::Failed)?;
        parse_schema_version(std::str::from_utf8(&bytes).map_err(|_| SessionFormatError::Malformed)?)?;
        store
            .replace(
                &managed_leaf(MANIFEST_FILE).map_err(|_| MigrationError::Failed)?,
                &bytes,
            )
            .await
            .map_err(|_| MigrationError::Failed)?;
        delete_session_entry(dir, AUTHORITY_INTENT_FILE)
            .await
            .map_err(|_| MigrationError::Failed)?;
        delete_session_entry(dir, AUTHORITY_FILE)
            .await
            .map_err(|_| MigrationError::Failed)?;
        delete_session_entry(dir, CHECKPOINT_FILE)
            .await
            .map_err(|_| MigrationError::Failed)?;
        sync_dir(dir).await.map_err(|_| MigrationError::Indeterminate)?;
        self.migrate_legacy_without_cache(writable, preference_source, resume, images, host)
            .await
    }
}

/// The moment the host's clock says it is.
fn now(host: &SessionHost<'_>) -> trogonai_harness_types::UnixMillis {
    trogonai_harness_types::UnixMillis::from_system_time(host.clock.now())
        .unwrap_or_else(|| trogonai_harness_types::UnixMillis::new(0))
}

fn map_loaded_writable_resume_error(error: LoadedWritableError) -> WritableResumeError {
    match error {
        LoadedWritableError::ImmutableSessionIdentity => WritableResumeError::RebindFailed,
        LoadedWritableError::WriterParked
        | LoadedWritableError::Writer(_)
        | LoadedWritableError::ChildCapability(_)
        | LoadedWritableError::Metadata(_)
        | LoadedWritableError::Storage(_)
        | LoadedWritableError::Externalize(_)
        | LoadedWritableError::Durable(_) => {
            WritableResumeError::Conversation(ConversationStorageError::InvalidMetadata)
        }
    }
}

fn migration_result_from_loaded(
    session_id: &SessionId,
    loaded: &LoadedWritableSession,
) -> Result<SessionMigrationResult, WritableResumeError> {
    let source = loaded
        .migration_source()
        .ok_or(WritableResumeError::Migration(MigrationError::Failed))?;
    Ok(SessionMigrationResult {
        session_id: session_id.clone(),
        source_schema_version: source.schema_version,
        source_bytes: source.bytes,
        status: SessionMigrationStatus::Migrated,
    })
}

/// What a session that was already current says about itself.
fn already_current(session_id: &SessionId) -> SessionMigrationResult {
    SessionMigrationResult {
        session_id: session_id.clone(),
        source_schema_version: CURRENT_SCHEMA_VERSION,
        source_bytes: 0,
        status: SessionMigrationStatus::AlreadyCurrent,
    }
}

#[cfg(test)]
#[path = "resume_tests.rs"]
mod tests;
