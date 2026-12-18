//! Starting a session, and the handle a run writes one through.

use crate::constants::{STAGED_SESSION_LOCK, STAGED_SESSION_PREFIX, WRITABLE_TRACE_SCOPE as TRACE_SCOPE};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::private_state::{DurableError, HostFailureError, LeafName, LockError, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_types::SessionId;

use crate::child_store::SessionChildCapability;
use crate::display_metadata::DisplayMetadata;
use crate::durable_state::DurableSessionState;
use crate::event_log::{Envelope, Event, EventIdentifier, SessionStarted, encode_frame};
use crate::layout;
use crate::log::{
    AuthorityResolutionError, Boundary, CommitLifecycle, CommitLifecycleError, CommitPreparation, FailedTail,
    InterruptedError, LockKind, MarkerError, Options, PublicationResolutionError, SessionLockError, SessionOpenError,
    WritableSessionDir, commit_lock_name, create_managed_file, entry_exists, event_stat,
    load_current_position_reference, load_open_state, managed_leaf, open_managed_file, open_session_dir,
    resolve_authority_intent, resolve_publication_intent, session_leaf, session_lock_name, sync_dir,
    verify_private_dir,
};
use crate::log_markers::{
    AUTHORITY_FILE, AuthorityMarker, AuthoritySource, DecodedWatermark, EVENTS_FILE, MANIFEST_FILE, OpenMode,
    PUBLICATION_INTENT_FILE, ProjectionStatus, watermark_name,
};
use crate::projection::{Manifest, ManifestCheckpoint, encode_manifest, event_file_stat_fingerprint};
use crate::replay::CommitPosition;
use crate::resume_view::{self, Capture, LoadOutcome, View, WriteViewError};
use crate::root::SessionsRoot;
use crate::stored_session::SessionFormatError;

/// This session was taken up without a hold on what sits beside its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this session has no hold on what is kept beside its log")]
pub struct ChildCapabilityUnavailableError;

/// The former name of [`ChildCapabilityUnavailableError`].
pub type ChildCapabilityUnavailable = ChildCapabilityUnavailableError;

pub mod cleanup;
pub mod commit;
pub mod migrate;
pub mod recovery;

/// The parts of the platform a session's writes go through.
///
/// The clock and the tracer are [`Arc`]s rather than borrows because what is
/// built from this host outlives the call: a fresh ledger keeps a clock, and a
/// turn keeps a tracer. Everything else is only borrowed for the length of the
/// call.
pub struct SessionHost<'host> {
    /// What the session's own timings are measured against.
    pub clock: &'host Arc<dyn Clock>,
    /// What a wait for one of the directory's locks is spent on.
    pub timer: &'host dyn Timer,
    /// Where the names a session is written under come from.
    pub entropy: &'host dyn Entropy,
    /// How a caller stops a run that is waiting for a lock.
    pub cancel: &'host CancelToken,
    /// Where what went wrong beside the log is written down.
    pub tracer: &'host Arc<Tracer>,
}

impl std::fmt::Debug for SessionHost<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionHost").finish_non_exhaustive()
    }
}

/// Where the prompt a run is answering came from.
///
/// This is never written into the log: it says how this run of the runtime came to be
/// holding the session, not anything about the session itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExternalPromptOrigin {
    /// The person at the terminal.
    #[default]
    Root,
    /// A manager that owns this session as one of its children.
    PersistentChild,
}

/// What a session carried over from an older shape was carried over from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationSource {
    /// The shape the session was stored in before.
    pub schema_version: u8,
    /// How large the file it was carried over from was.
    pub bytes: u64,
}

/// What this run knows about the prompt it is answering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalPrompt {
    /// Where the prompt came from.
    pub origin: ExternalPromptOrigin,
    /// The turns a manager already showed the person, when there were any.
    pub root_user_messages: Vec<String>,
    /// Whether those turns are all of them.
    pub evidence_complete: bool,
}

/// Why a session could not be started.
///
/// The difference between [`Self::Failed`] and [`Self::Indeterminate`] is the whole point of
/// the split: the first says nothing claimed the directory, and the second says something may
/// have.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionStartError {
    /// This run may not write sessions at all.
    #[error("this run may not write sessions")]
    StoreUnavailable,
    /// There is already something under that name.
    #[error("there is already a session under that name")]
    AlreadyExists,
    /// The start did not happen, and nothing claims the directory.
    #[error("the session could not be started")]
    Failed,
    /// It cannot be told whether the start happened.
    #[error("it cannot be told whether the session was started")]
    Indeterminate,
    /// The session being started contradicts itself.
    #[error(transparent)]
    Invalid(#[from] SessionFormatError),
    /// One of the directory's locks could not be taken.
    #[error(transparent)]
    Lock(#[from] SessionLockError),
    /// Something riding along with the first commit refused to be readied.
    #[error(transparent)]
    Lifecycle(#[from] CommitLifecycleError),
    /// Something watching the run stopped it.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
}

/// A commit lifecycle was installed on a session that already had one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this session already carries a commit lifecycle")]
pub struct LifecycleAlreadyInstalledError;

/// The former name of [`LifecycleAlreadyInstalledError`].
pub type LifecycleAlreadyInstalled = LifecycleAlreadyInstalledError;

/// A session this run holds open and writes to.
///
/// They are private with readers rather than public, because several of them
/// only mean anything together: a projection that is stale and a namespace that
/// wants confirming are two halves of one interrupted start.
pub struct WritableSession {
    log: WritableSessionDir,
    active_id: SessionId,
    state: DurableSessionState,
    position: CommitPosition,
    authority_id: EventIdentifier,
    generation_base_seq: NonZeroU64,
    generation_base_bytes: NonZeroU64,
    checkpoint: Option<ManifestCheckpoint>,
    commit_lifecycle: Option<Box<dyn CommitLifecycle>>,
    child_capability: Option<SessionChildCapability>,
    freshly_started: bool,
    state_replacement_pending: bool,
    /// Whether bookkeeping commits have moved the session past what the index
    /// and the latest pointer last said about it.
    listing_behind: bool,
    projection_status: ProjectionStatus,
    namespace_confirmation_required: bool,
    degraded_tail: Option<FailedTail>,
    compaction_warning_active: bool,
    migration_source: Option<MigrationSource>,
    resume_view_stale: bool,
    external_prompt: ExternalPrompt,
}

impl std::fmt::Debug for WritableSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WritableSession")
            .field("active_id", &self.active_id)
            .field("position", &self.position)
            .field("freshly_started", &self.freshly_started)
            .field("projection_status", &self.projection_status)
            .finish_non_exhaustive()
    }
}

impl WritableSession {
    /// The directory the session is written into.
    #[must_use]
    pub const fn log(&self) -> &WritableSessionDir {
        &self.log
    }

    /// The directory, so a caller may park or unpark the session.
    pub fn log_mut(&mut self) -> &mut WritableSessionDir {
        &mut self.log
    }

    /// Gives this session the hold it writes what sits beside its log through.
    pub fn install_child_capability(&mut self, capability: SessionChildCapability) {
        self.child_capability = Some(capability);
    }

    /// The hold on what this session keeps beside its log.
    ///
    /// # Errors
    ///
    /// Returns [`ChildCapabilityUnavailableError`] when the session was taken up
    /// without one, which is what a reader of somebody else's session holds.
    pub fn child_capability(&mut self) -> Result<&mut SessionChildCapability, ChildCapabilityUnavailableError> {
        self.child_capability.as_mut().ok_or(ChildCapabilityUnavailableError)
    }

    /// Caches the screen a person is looking at beside the session.
    ///
    /// # Errors
    ///
    /// Returns [`WriteViewError`] when the screen is not one the runtime would repaint,
    /// or when the directory would not take it.
    pub async fn write_resume_view(&self, capture: Capture, text: String) -> Result<(), WriteViewError> {
        let view = View {
            session_id: self.active_id.clone(),
            boundary: self.position.resume_view_boundary(),
            capture,
            text,
        };
        view.write(self.log.store()).await
    }

    /// The session this run is speaking as.
    #[must_use]
    pub const fn active_id(&self) -> &SessionId {
        &self.active_id
    }

    /// The session as it now stands.
    #[must_use]
    pub const fn state(&self) -> &DurableSessionState {
        &self.state
    }

    /// The session as it now stands, to be corrected in place.
    ///
    /// This is for a correction the session itself would have made had it known
    /// where it was being read from, such as where its snapshots are actually
    /// standing. Anything a person or a model changes goes through a commit.
    #[expect(dead_code, reason = "in-place correction hook retained for writable session parity")]
    pub(crate) const fn state_mut(&mut self) -> &mut DurableSessionState {
        &mut self.state
    }

    /// How far the log is committed.
    #[must_use]
    pub const fn position(&self) -> CommitPosition {
        self.position
    }

    /// What this run's holding of the session is called.
    #[must_use]
    pub const fn authority_id(&self) -> EventIdentifier {
        self.authority_id
    }

    /// Whether this run is the one that brought the session into being.
    #[must_use]
    pub const fn freshly_started(&self) -> bool {
        self.freshly_started
    }

    /// Whether what is written beside the log still describes it.
    #[must_use]
    pub const fn projection_status(&self) -> ProjectionStatus {
        self.projection_status
    }

    /// Whether the directory's claim on the session still wants confirming.
    #[must_use]
    pub const fn namespace_confirmation_required(&self) -> bool {
        self.namespace_confirmation_required
    }

    /// Says the directory's claim on the session wants confirming again.
    ///
    /// A commit that did not land leaves nobody able to say whether the
    /// directory still names this session, so the next boundary check has to
    /// go and look rather than trust what was last seen.
    pub const fn require_namespace_confirmation(&mut self) {
        self.namespace_confirmation_required = true;
    }

    /// Whether the view a resume is offered from no longer matches the log.
    #[must_use]
    pub const fn resume_view_stale(&self) -> bool {
        self.resume_view_stale
    }

    /// Marks that the next complete frame should replace the cached view.
    pub const fn mark_resume_view_stale(&mut self) {
        self.resume_view_stale = true;
    }

    /// Marks that the cached view now describes the current committed boundary.
    pub const fn mark_resume_view_current(&mut self) {
        self.resume_view_stale = false;
    }

    /// Whether the log has grown past what a caller should be warned about.
    #[must_use]
    pub const fn compaction_warning_active(&self) -> bool {
        self.compaction_warning_active
    }

    /// The directory this session is written in.
    #[must_use]
    pub const fn store(&self) -> &PrivateStore {
        self.log.store()
    }

    /// What this session was carried over from, when it was carried over.
    #[must_use]
    pub const fn migration_source(&self) -> Option<MigrationSource> {
        self.migration_source
    }

    /// What this run knows about the prompt it is answering.
    #[must_use]
    pub const fn external_prompt(&self) -> &ExternalPrompt {
        &self.external_prompt
    }

    /// What this run knows about the prompt it is answering, to be said.
    ///
    /// Where the prompt came from is settled by whoever admitted the resume,
    /// which is above this crate: a session cannot tell on its own whether a
    /// manager or the person at the terminal asked for it.
    pub const fn external_prompt_mut(&mut self) -> &mut ExternalPrompt {
        &mut self.external_prompt
    }

    /// The tail that reached the log and never became the committed boundary.
    #[must_use]
    pub const fn degraded_tail(&self) -> Option<&FailedTail> {
        self.degraded_tail.as_ref()
    }

    /// Whether there is a checkpoint beside the log that still describes it.
    #[must_use]
    pub const fn has_current_checkpoint(&self) -> bool {
        self.checkpoint.is_some() && matches!(self.projection_status, ProjectionStatus::Current)
    }

    /// Whether the session has to be written down whole before it is closed,
    /// because a replacement never landed.
    #[must_use]
    pub const fn needs_final_state_replacement(&self) -> bool {
        self.state_replacement_pending
    }

    /// Whether nothing has happened in this session since it was started.
    ///
    /// A session the runtime started, wrote the opening frame of, and then closed
    /// without a turn ever reaching it is a directory nobody will want back.
    /// Every field asked about here is one way a session could have moved: a
    /// turn, a context boundary, tokens spent, a checkpoint, a namespace still
    /// to be confirmed, a tail that failed to publish, or a migration it came
    /// out of. Any one of them and the directory is somebody's history.
    #[must_use]
    pub fn is_pristine_started(&self) -> bool {
        self.freshly_started
            && self.active_id == self.state.id
            && self.log.session_id() == &self.state.id
            && self.state.history.is_empty()
            && self.state.history.context_start() == 0
            && self.state.total_input_tokens == 0
            && self.state.total_output_tokens == 0
            && self.state.recovery_checkpoint.is_none()
            && !self.namespace_confirmation_required
            && self.degraded_tail.is_none()
            && self.migration_source.is_none()
    }

    /// Whether this session writes into the directory `sessions_dir` calls it.
    ///
    /// Nothing here resolves a handle back to a path, so the question goes to the hold the
    /// session writes everything beside its log through, which was spelled from the sessions
    /// directory of the store that started it. A session taken up without one answers no, which
    /// is the same "leave it where it is" that a mismatch gets.
    #[must_use]
    pub fn stands_in(&self, sessions_dir: &Path) -> bool {
        self.child_capability.as_ref().is_some_and(|capability| {
            Path::new(capability.display_session_path()) == layout::session_dir(sessions_dir, &self.active_id)
        })
    }

    /// Whatever rides along with this session's commits, to be readied.
    pub(crate) fn commit_lifecycle_mut(&mut self) -> Option<&mut Box<dyn CommitLifecycle>> {
        self.commit_lifecycle.as_mut()
    }

    /// Puts something in step with this session's commits.
    ///
    /// # Errors
    ///
    /// [`LifecycleAlreadyInstalledError`] when one is already installed, because two
    /// would each believe they were the one preparing a commit.
    pub fn install_commit_lifecycle(
        &mut self,
        lifecycle: Box<dyn CommitLifecycle>,
    ) -> Result<(), LifecycleAlreadyInstalledError> {
        if self.commit_lifecycle.is_some() {
            return Err(LifecycleAlreadyInstalledError);
        }
        self.commit_lifecycle = Some(lifecycle);
        Ok(())
    }

    /// Carries a landed commit through to whatever rides along with it.
    ///
    /// The commit has already happened, so a refusal is recorded rather than
    /// raised: `false` says the caller has to write the session down whole
    /// before it closes.
    pub async fn publish_commit_lifecycle(&mut self, tracer: &Tracer) -> bool {
        let Some(lifecycle) = self.commit_lifecycle.as_mut() else {
            return true;
        };
        match lifecycle.publish(&self.state).await {
            Ok(()) => {
                self.listing_behind = false;
                true
            }
            Err(error) => {
                let error = error.name();
                trace_log!(tracer, TRACE_SCOPE, "event=latest_cache_publish_failed err={error}");
                false
            }
        }
    }
}

impl SessionsRoot {
    /// Brings a session into being and holds it open to be written to.
    ///
    /// # Errors
    ///
    /// See [`SessionStartError`].
    pub async fn start_writable_session(
        &self,
        initial_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<WritableSession, SessionStartError> {
        self.start_writable_session_with_lifecycle(initial_state, options, None, host)
            .await
    }

    /// Brings a session into being with something kept in step with its commits.
    ///
    /// What rides along is readied before any directory exists for this
    /// session, so a lifecycle that refuses leaves nothing on disk to take
    /// back.
    ///
    /// # Errors
    ///
    /// See [`SessionStartError`].
    pub async fn start_writable_session_with_lifecycle(
        &self,
        initial_state: DurableSessionState,
        options: &Options,
        lifecycle: Option<Box<dyn CommitLifecycle>>,
        host: &SessionHost<'_>,
    ) -> Result<WritableSession, SessionStartError> {
        let sessions = self
            .require_writable()
            .map_err(|_| SessionStartError::StoreUnavailable)?;
        initial_state.validate()?;

        let leaf = session_leaf(initial_state.id.as_str()).map_err(|_| SessionStartError::Failed)?;

        let mut lifecycle = lifecycle;
        if let Some(lifecycle) = lifecycle.as_mut()
            && let Err(error) = lifecycle
                .prepare_with_cancel(
                    &CommitPreparation {
                        session_id: initial_state.id.clone(),
                        previous_workspace_root: initial_state.workspace_root.clone(),
                        next_workspace_root: initial_state.workspace_root.clone(),
                        commit_lock_deadline: options.commit_lock_deadline,
                    },
                    host.cancel,
                )
                .await
        {
            return Err(error.into());
        }

        let mut created = stage_and_publish_native_session(sessions, &leaf, initial_state, options, host).await?;
        if let Some(lifecycle) = lifecycle {
            created
                .install_commit_lifecycle(lifecycle)
                .map_err(|_| SessionStartError::Failed)?;
            if !created.publish_commit_lifecycle(host.tracer).await {
                created.state_replacement_pending = true;
            }
        }
        Ok(created)
    }

    /// Brings a conversation-format session into being.
    ///
    /// # Errors
    ///
    /// See [`SessionStartError`].
    pub async fn start_conversation_session(
        &self,
        initial_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<crate::loaded_writable::LoadedWritableSession, SessionStartError> {
        self.start_conversation_session_inner(initial_state, options, host, false)
            .await
    }

    pub(crate) async fn start_projected_conversation_session(
        &self,
        initial_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<crate::loaded_writable::LoadedWritableSession, SessionStartError> {
        crate::logical_read::validate_state(&initial_state).map_err(|_| SessionStartError::Failed)?;
        self.start_conversation_session_inner(initial_state, options, host, true)
            .await
    }

    async fn start_conversation_session_inner(
        &self,
        initial_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
        projected: bool,
    ) -> Result<crate::loaded_writable::LoadedWritableSession, SessionStartError> {
        let sessions = self
            .require_writable()
            .map_err(|_| SessionStartError::StoreUnavailable)?;
        initial_state.validate()?;

        let leaf = session_leaf(initial_state.id.as_str()).map_err(|_| SessionStartError::Failed)?;
        let session_id = initial_state.id.clone();

        stage_and_publish(sessions, &leaf, session_id, options, host, move |writable| async move {
            let result = if projected {
                crate::loaded_writable::create_projected_conversation_session(writable, initial_state, host.entropy)
                    .await
            } else {
                crate::loaded_writable::create_conversation_session(writable, initial_state, host.entropy).await
            };
            result.map_err(|_| SessionStartError::Failed)
        })
        .await
    }
}

/// Something a staged-and-published session build produces: whatever it is,
/// the directory it landed in has to be synced before the publish rename, and
/// this is where [`stage_and_publish`] reaches it without caring which format
/// built it.
trait StagedSessionOutput {
    fn staged_store(&self) -> &PrivateStore;
}

impl StagedSessionOutput for WritableSession {
    fn staged_store(&self) -> &PrivateStore {
        self.log().store()
    }
}

impl StagedSessionOutput for crate::loaded_writable::LoadedWritableSession {
    fn staged_store(&self) -> &PrivateStore {
        self.log().store()
    }
}

/// Stages a session under a name nobody else could have taken, fills it in
/// with whatever `build` writes, and publishes it over the name it will live
/// under from now on.
///
/// The staging name carries no session id, because two starts of the same id racing each other
/// both get to stage; only one gets to publish, and the other reads its own
/// [`HostFailureError::AlreadyExists`] back.
///
/// Every session format that stages goes through here, so there is one staging implementation
/// rather than one per format that has to be kept in agreement by hand.
async fn stage_and_publish<T, Fut>(
    sessions: &PrivateStore,
    leaf: &LeafName,
    session_id: SessionId,
    options: &Options,
    host: &SessionHost<'_>,
    build: impl FnOnce(WritableSessionDir) -> Fut,
) -> Result<T, SessionStartError>
where
    Fut: std::future::Future<Output = Result<T, SessionStartError>>,
    T: StagedSessionOutput,
{
    let dir = sessions.handle();
    // The final name is what a genuine collision is a collision against: the
    // staging name is always fresh, so this is the only place that name is
    // consulted before the race-proof check at publish time below.
    if dir
        .stat_child(leaf)
        .await
        .map_err(|_| SessionStartError::Failed)?
        .is_some()
    {
        return Err(SessionStartError::AlreadyExists);
    }

    let suffix = EventIdentifier::generate(host.entropy);
    let staging_leaf =
        LeafName::new(format!("{STAGED_SESSION_PREFIX}{suffix}")).map_err(|_| SessionStartError::Failed)?;

    // Held from before the staging directory exists until its own lock is taken, so a staging
    // directory with no lock in it is, whenever `doctor` holds this, one whose start died.
    let making = sessions
        .lock(
            &session_leaf(STAGED_SESSION_LOCK).map_err(|_| SessionStartError::Failed)?,
            options.session_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
        .map_err(SessionLockError::from)?;

    let opened = dir
        .open_or_create_child_dir(&staging_leaf, Mode::PRIVATE_DIR)
        .await
        .map_err(|_| SessionStartError::Failed)?;
    if !opened.was_created() {
        return Err(SessionStartError::Failed);
    }
    let staging_dir = opened.into_handle();
    staging_dir
        .set_permissions(Mode::PRIVATE_DIR)
        .await
        .map_err(|_| SessionStartError::Failed)?;
    let stat = staging_dir.stat().await.map_err(|_| SessionStartError::Failed)?;
    verify_private_dir(stat, OpenMode::Writable).map_err(|_| SessionStartError::Failed)?;
    sessions.sync().await.map_err(|_| SessionStartError::Failed)?;
    let staging = PrivateStore::new(staging_dir);

    options.crash_points.at(Boundary::BeforeStagedSessionLock)?;
    options.crash_points.locking(LockKind::Session);
    let lock = match staging
        .lock(
            &session_lock_name(),
            options.session_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
        .map_err(SessionLockError::from)
    {
        Ok(lock) => lock,
        Err(error) => {
            let _ = dir.remove_child_tree(&staging_leaf).await;
            return Err(error.into());
        }
    };
    drop(making);
    let writable = WritableSessionDir::new(staging, session_id, Some(lock));

    let created = match build(writable).await {
        Ok(created) => created,
        Err(error) => {
            let _ = dir.remove_child_tree(&staging_leaf).await;
            return Err(error);
        }
    };

    if created.staged_store().sync().await.is_err() {
        let _ = dir.remove_child_tree(&staging_leaf).await;
        return Err(SessionStartError::Failed);
    }

    options.crash_points.at(Boundary::BeforeStagedSessionPublish)?;

    // The race-proof check: a collision on the final name can only be found
    // out for certain here, because nothing stops another call from
    // publishing its own staged directory over this leaf between the
    // pre-check above and this rename.
    if let Err(failure) = dir.rename_child_exclusive(&staging_leaf, leaf).await {
        let _ = dir.remove_child_tree(&staging_leaf).await;
        return Err(match failure {
            HostFailureError::AlreadyExists => SessionStartError::AlreadyExists,
            _ => SessionStartError::Failed,
        });
    }

    // The session is live under its real name from here on. A failure past
    // this point is not cleaned up: there is nothing left to take back, only
    // a namespace-level record of what already happened that could not be
    // confirmed durable.
    if dir.sync().await.is_err() {
        return Err(SessionStartError::Indeterminate);
    }

    Ok(created)
}

/// Stages and publishes a native-format session; see [`stage_and_publish`].
async fn stage_and_publish_native_session(
    sessions: &PrivateStore,
    leaf: &LeafName,
    initial_state: DurableSessionState,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<WritableSession, SessionStartError> {
    let session_id = initial_state.id.clone();
    stage_and_publish(sessions, leaf, session_id, options, host, move |writable| {
        create_native_session(writable, initial_state, options, host)
    })
    .await
}

/// Writes the first frame, the watermark for it, and the marker for whose
/// session it is.
///
/// The commit lock is taken and let go of before anything is written, which is
/// how a directory whose lock this host cannot take is refused before it holds
/// a log nobody can commit to. Unlike every later claim on this directory, the
/// first one is never fenced: nothing else can be racing a session that does
/// not exist as a published name yet, so the marker is simply written.
async fn create_native_session(
    writable: WritableSessionDir,
    initial_state: DurableSessionState,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<WritableSession, SessionStartError> {
    let store = writable.store().clone();
    let dir = Arc::clone(store.handle());

    let state = initial_state;

    let generation = EventIdentifier::generate(host.entropy);
    let event_id = EventIdentifier::generate(host.entropy);
    let authority_id = EventIdentifier::generate(host.entropy);
    let envelope = Envelope {
        log_generation: generation,
        seq: NonZeroU64::MIN,
        event_id,
        timestamp: state.updated_at,
        event: Event::SessionStarted(SessionStarted {
            id: state.id.clone(),
            created_at: state.created_at,
            origin_workspace_root: state.origin_workspace_root.clone(),
            workspace_root: state.workspace_root.clone(),
            conversation_language: state.conversation_language.clone(),
            preferences: state.preferences.clone(),
            subagent_child: state.subagent_child,
        }),
    };
    let line = encode_frame(&envelope).map_err(|_| SessionStartError::Failed)?;

    drop(
        store
            .lock(
                &commit_lock_name(),
                options.commit_lock_deadline,
                host.clock.as_ref(),
                host.timer,
                host.cancel,
            )
            .await
            .map_err(SessionLockError::from)?,
    );

    let mut log = create_managed_file(dir.as_ref(), EVENTS_FILE)
        .await
        .map_err(|_| SessionStartError::Failed)?;
    log.write_at(0, line.as_bytes())
        .await
        .map_err(|_| SessionStartError::Failed)?;
    options.crash_points.at(Boundary::AfterEventAppend)?;
    log.sync().await.map_err(|_| SessionStartError::Failed)?;
    options.crash_points.at(Boundary::AfterEventSync)?;
    drop(log);

    let position = CommitPosition {
        log_generation: generation,
        through_seq: NonZeroU64::MIN,
        through_event_id: event_id,
        through_event_log_bytes: u64::try_from(line.len())
            .ok()
            .and_then(NonZeroU64::new)
            .ok_or(SessionStartError::Failed)?,
    };
    let watermark = DecodedWatermark {
        session_id: state.id.clone(),
        position,
    }
    .encode()
    .map_err(|_| SessionStartError::Failed)?;
    replace_at_boundary(
        &store,
        &managed_leaf(&watermark_name(generation)).map_err(|_| SessionStartError::Failed)?,
        watermark.as_bytes(),
        options,
        Boundary::AfterWatermarkRename,
    )
    .await
    .map_err(|error| error.unless_interrupted(SessionStartError::Failed))?;

    options.crash_points.locking(LockKind::Commit);
    let commit_lock = store
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await
        .map_err(SessionLockError::from)?;

    let marker = AuthorityMarker {
        session_id: state.id.clone(),
        authority_id,
        source: AuthoritySource::NativeCreate,
    }
    .encode()
    .map_err(|_| SessionStartError::Failed)?;
    let marked = replace_at_boundary(
        &store,
        &managed_leaf(AUTHORITY_FILE).map_err(|_| SessionStartError::Failed)?,
        marker.as_bytes(),
        options,
        Boundary::AfterAuthorityMarkerRename,
    )
    .await
    .map_err(|error| error.unless_interrupted(SessionStartError::Failed));
    drop(commit_lock);
    marked?;

    let mut session = WritableSession {
        log: writable,
        active_id: state.id.clone(),
        state,
        position,
        authority_id,
        generation_base_seq: position.through_seq,
        generation_base_bytes: position.through_event_log_bytes,
        checkpoint: None,
        commit_lifecycle: None,
        child_capability: None,
        freshly_started: true,
        state_replacement_pending: false,
        listing_behind: false,
        projection_status: ProjectionStatus::Current,
        namespace_confirmation_required: false,
        degraded_tail: None,
        compaction_warning_active: false,
        migration_source: None,
        resume_view_stale: false,
        external_prompt: ExternalPrompt::default(),
    };

    if write_manifest_projection(&mut session, host.tracer).await.is_err() {
        session.projection_status = ProjectionStatus::Stale;
    }
    Ok(session)
}

/// Puts new contents under a name and stops at the point between the two writes.
///
/// Here the replace leaves the directory unsynced and the sync is the next statement, which is
/// the same two writes with the point between them spelled out.
async fn replace_at_boundary(
    store: &PrivateStore,
    name: &LeafName,
    bytes: &[u8],
    options: &Options,
    boundary: Boundary,
) -> Result<(), BoundaryReplaceError> {
    store
        .replace_unsynced(name, bytes)
        .await
        .map_err(|_| BoundaryReplaceError::NotWritten)?;
    options.crash_points.at(boundary)?;
    store.sync().await.map_err(|_| BoundaryReplaceError::NotWritten)?;
    Ok(())
}

/// Why a replace that a run may be stopped inside of did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum BoundaryReplaceError {
    /// The directory would not take the new contents.
    #[error("the new contents were not written")]
    NotWritten,
    /// Something watching the run stopped it between the two writes.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
}

impl BoundaryReplaceError {
    /// The caller's own word for a failed write, keeping an interruption whole.
    fn unless_interrupted(self, failure: SessionStartError) -> SessionStartError {
        match self {
            Self::NotWritten => failure,
            Self::Interrupted(interrupted) => SessionStartError::Interrupted(interrupted),
        }
    }
}

/// Writes down what the log adds up to, so a reader need not replay it.
///
/// # Errors
///
/// Whatever the directory or the log said. Every caller treats a failure as the
/// manifest being stale rather than as the commit having failed, because the
/// log is what is believed either way.
pub(crate) async fn write_manifest_projection(
    session: &mut WritableSession,
    tracer: &Tracer,
) -> Result<(), SessionStartError> {
    let dir = Arc::clone(session.log.store().handle());
    let log = open_managed_file(dir.as_ref(), EVENTS_FILE, OpenMode::ReadOnly)
        .await
        .map_err(|_| SessionStartError::Failed)?;
    let stat = event_stat(log.as_ref(), session.position.through_event_log_bytes.get())
        .await
        .map_err(|_| SessionStartError::Failed)?;
    let fingerprint = event_file_stat_fingerprint(&stat, session.position.through_event_log_bytes.get())
        .map_err(|_| SessionStartError::Failed)?;
    let manifest = Manifest {
        id: session.log.session_id().clone(),
        authority_id: session.authority_id,
        log_generation: session.position.log_generation,
        created_at: session.state.created_at,
        updated_at: session.state.updated_at,
        origin_workspace_root: session.state.origin_workspace_root.clone(),
        workspace_root: session.state.workspace_root.clone(),
        conversation_language: session.state.conversation_language.clone(),
        history_len: u64::try_from(session.state.history.len()).map_err(|_| SessionStartError::Failed)?,
        total_input_tokens: session.state.total_input_tokens,
        total_output_tokens: session.state.total_output_tokens,
        last_event_seq: session.position.through_seq,
        event_log_bytes: session.position.through_event_log_bytes,
        event_log_stat_fingerprint: fingerprint,
        generation_base_seq: session.generation_base_seq,
        generation_base_bytes: session.generation_base_bytes,
        checkpoint: session.checkpoint,
        preferences: session.state.preferences.clone(),
    };
    let bytes = encode_manifest(&manifest).map_err(|_| SessionStartError::Failed)?;
    session
        .log
        .store()
        .replace(
            &managed_leaf(MANIFEST_FILE).map_err(|_| SessionStartError::Failed)?,
            bytes.as_bytes(),
        )
        .await
        .map_err(|_| SessionStartError::Failed)?;

    write_display_metadata(session, tracer).await;
    Ok(())
}

/// Derives what to show for the session, and writes it down the first time.
///
/// A sidecar that is already there is frozen and already durable, so only a
/// first derivation, or a repair after one could not be read, is written.
async fn write_display_metadata(session: &WritableSession, tracer: &Tracer) {
    let store = session.log.store();
    match DisplayMetadata::read_sidecar_or_fallback(store).await {
        Ok(metadata) if metadata.has_usable_title() => return,
        Ok(_) => {}
        Err(error) => {
            let id = session.state.id.as_str();
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=display_sidecar_read_failed id={id} err={error}"
            );
        }
    }
    let mut derived = DisplayMetadata::derive_from_history(session.state.history.turns());
    if let DisplayMetadata::Present {
        origin_workspace_root, ..
    } = &mut derived
        && origin_workspace_root.is_none()
    {
        *origin_workspace_root = Some(session.state.origin_workspace_root.as_str().to_owned());
    }
    if derived.has_usable_title() {
        let _ = derived.write_sidecar(store).await;
    }
}

/// Why a session that is already there could not be taken up again.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionResumeError {
    /// This root cannot open a session for writing.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The session is somebody else's, or nobody can promise it is anybody's.
    #[error(transparent)]
    Lock(#[from] SessionLockError),
    /// A start that stopped halfway could not be settled.
    #[error(transparent)]
    Authority(#[from] AuthorityResolutionError),
    /// A commit that stopped halfway could not be settled.
    #[error(transparent)]
    Publication(#[from] PublicationResolutionError),
    /// Something beside the log could not be read, or does not describe it.
    #[error(transparent)]
    Marker(#[from] MarkerError),
    /// The log itself could not be cut back to the boundary that stands.
    #[error("the session's log could not be cut back to its boundary: {0}")]
    Unavailable(#[from] DurableError),
    /// Something watching the run stopped it.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
    /// The directory still speaks a shape this run does not open for writing.
    #[error("the session still needs to be migrated")]
    MigrationRequired,
    /// A conversation directory could not be read or written.
    #[error(transparent)]
    Conversation(#[from] crate::conversation_storage::ConversationStorageError),
}

impl From<LockError> for SessionResumeError {
    fn from(error: LockError) -> Self {
        Self::Lock(error.into())
    }
}

/// A session opened for writing, with whatever screen was cached beside it.
///
/// Here [`Self::resume_for_write`] takes the admission by value, so there is no second call to
/// refuse.
#[derive(Debug)]
pub struct ResumeViewAdmission {
    writable: WritableSessionDir,
    view: LoadOutcome,
}

impl ResumeViewAdmission {
    /// The session this admits.
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        self.writable.session_id()
    }

    /// What was cached to paint before the log has been read.
    #[must_use]
    pub const fn view(&self) -> &LoadOutcome {
        &self.view
    }

    /// The directory this admission holds open.
    #[must_use]
    pub const fn writable(&self) -> &WritableSessionDir {
        &self.writable
    }

    /// Takes the held directory, ending this admission.
    pub fn into_writable(self) -> WritableSessionDir {
        self.writable
    }

    /// Opens the session this admits.
    ///
    /// # Errors
    ///
    /// Whatever [`SessionsRoot::resume_for_write`] refuses.
    pub async fn resume_for_write(
        self,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<WritableSession, SessionResumeError> {
        open_writable_session(self.writable, options, host).await
    }
}

impl SessionsRoot {
    /// Opens a session's directory and takes it for this run.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when there is no such session, and
    /// [`SessionLockError::Busy`] when another run holds it.
    pub async fn open_writable_session_dir(
        &self,
        session_id: &SessionId,
        within: Duration,
        host: &SessionHost<'_>,
    ) -> Result<WritableSessionDir, SessionResumeError> {
        let sessions = self.require_writable()?;
        let dir = open_session_dir(sessions.handle().as_ref(), session_id, OpenMode::Writable).await?;
        let store = PrivateStore::new(dir);
        let lock = store
            .lock(
                &session_lock_name(),
                within,
                host.clock.as_ref(),
                host.timer,
                host.cancel,
            )
            .await?;
        Ok(WritableSessionDir::new(store, session_id.clone(), Some(lock)))
    }

    /// Takes a session that is already there up again, for writing.
    ///
    /// # Errors
    ///
    /// Whatever opening the directory, settling a half-finished boundary, or
    /// reading the log refuses.
    pub async fn resume_for_write(
        &self,
        session_id: &SessionId,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<WritableSession, SessionResumeError> {
        options.crash_points.locking(LockKind::Session);
        let writable = self
            .open_writable_session_dir(session_id, options.session_lock_deadline, host)
            .await?;
        open_writable_session(writable, options, host).await
    }

    /// Takes a conversation-format session up again, for writing.
    ///
    /// # Errors
    ///
    /// [`SessionResumeError::MigrationRequired`] when the directory has not yet
    /// been carried over into the conversation format.
    pub async fn resume_conversation_for_write(
        &self,
        session_id: &SessionId,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<crate::loaded_writable::LoadedWritableSession, SessionResumeError> {
        options.crash_points.locking(LockKind::Session);
        let writable = self
            .open_writable_session_dir(session_id, options.session_lock_deadline, host)
            .await?;
        if !crate::conversation_storage::has_conversation_metadata(writable.store()).await? {
            return Err(SessionResumeError::MigrationRequired);
        }
        crate::loaded_writable::open_conversation_writable_session(
            writable,
            trogonai_harness_types::UnixMillis::from_system_time(host.clock.now())
                .unwrap_or_else(|| trogonai_harness_types::UnixMillis::new(0))
                .as_millis(),
            host.entropy,
            host.tracer,
        )
        .await
        .map_err(SessionResumeError::Conversation)
    }

    /// The cached screen beside a session, with the session held for this run.
    ///
    /// The directory is taken without waiting: a screen worth painting first is
    /// only worth painting if this run is going to get the session at all.
    ///
    /// A conversation-format session's screen is matched against its
    /// publication instance and the log's length on disk instead of the event
    /// log's watermark; one with no publication instance is admitted with none.
    ///
    /// # Errors
    ///
    /// Whatever opening and taking the directory refuses, and
    /// [`MarkerError::NotFound`] when an event log has no watermark to match a
    /// screen against.
    pub async fn admit_resume_view(
        &self,
        session_id: &SessionId,
        host: &SessionHost<'_>,
    ) -> Result<ResumeViewAdmission, SessionResumeError> {
        let writable = self.open_writable_session_dir(session_id, Duration::ZERO, host).await?;
        if crate::conversation_storage::has_conversation_metadata(writable.store()).await? {
            let view = match crate::conversation_storage::resume_view_boundary(writable.store(), None).await? {
                Some(boundary) => resume_view::load_matching(writable.store(), writable.session_id(), &boundary).await,
                None => LoadOutcome::Missing,
            };
            return Ok(ResumeViewAdmission { writable, view });
        }
        let position =
            load_current_position_reference(writable.store().handle().as_ref(), writable.session_id()).await?;
        let view = resume_view::load_matching(
            writable.store(),
            writable.session_id(),
            &position.resume_view_boundary(),
        )
        .await;
        Ok(ResumeViewAdmission { writable, view })
    }
}

/// Reads a held session back out of its directory.
///
/// The order is what makes this recoverable rather than merely careful. A start
/// that stopped halfway is settled first, because until it is there is no saying
/// whose session this is. Then a commit that stopped halfway, because until it is
/// settled there is no saying where the log ends. Only then is the log read, and
/// only then is anything past the boundary cut off: a tail written but never
/// published is not part of the session, and leaving it there would let the next
/// commit be appended after frames nobody agreed to.
pub(crate) async fn open_writable_session(
    writable: WritableSessionDir,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<WritableSession, SessionResumeError> {
    options.crash_points.locking(LockKind::Commit);
    let store = writable.store().clone();
    let commit_lock = store
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await?;

    let marker = resolve_authority_intent(&writable, options).await?;
    let dir = store.handle().as_ref();
    let position = if entry_exists(dir, PUBLICATION_INTENT_FILE).await? {
        resolve_publication_intent(&writable, options, host.tracer).await?
    } else {
        load_current_position_reference(dir, writable.session_id()).await?
    };
    sync_dir(dir).await?;

    let mut log = open_managed_file(dir, EVENTS_FILE, OpenMode::Writable).await?;
    let length = log.stat().await.map_err(MarkerError::Host)?.size;
    if length < position.through_event_log_bytes.get() {
        return Err(MarkerError::InvalidFormat.into());
    }

    let started = host.clock.elapsed();
    let open_state = load_open_state(dir, writable.session_id(), marker.authority_id, position, host.tracer).await?;
    let state = open_state.state;
    let elapsed_us = host.clock.elapsed().saturating_sub(started).as_micros();
    let source = open_state.source.label();
    let checkpoint_seq = open_state.checkpoint.map_or(0, |checkpoint| checkpoint.seq.get());
    let tail_bytes = open_state.tail_bytes;
    trace_log!(
        host.tracer,
        TRACE_SCOPE,
        "event=session_replay source={source} checkpoint_seq={checkpoint_seq} \
         tail_bytes={tail_bytes} elapsed_us={elapsed_us}"
    );

    if length > position.through_event_log_bytes.get() {
        log.set_length(position.through_event_log_bytes.get())
            .await
            .map_err(DurableError::NotWritten)?;
        log.sync().await.map_err(DurableError::Indeterminate)?;
    }
    drop(commit_lock);

    let active_id = writable.session_id().clone();
    let mut session = WritableSession {
        log: writable,
        active_id,
        state,
        position,
        authority_id: marker.authority_id,
        generation_base_seq: open_state.generation_base_seq,
        generation_base_bytes: open_state.generation_base_bytes,
        checkpoint: open_state.checkpoint,
        commit_lifecycle: None,
        child_capability: None,
        freshly_started: false,
        state_replacement_pending: false,
        listing_behind: false,
        projection_status: open_state.projection_status,
        namespace_confirmation_required: false,
        degraded_tail: None,
        compaction_warning_active: false,
        migration_source: None,
        resume_view_stale: false,
        external_prompt: ExternalPrompt::default(),
    };
    if session.projection_status == ProjectionStatus::Stale {
        // A manifest that will not write leaves the status where it already is.
        let _ = write_manifest_projection(&mut session, host.tracer).await;
    }
    Ok(session)
}

#[cfg(test)]
#[path = "writable_tests.rs"]
mod tests;
