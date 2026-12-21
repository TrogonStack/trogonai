//! Starting a session, and taking up the directory of one that is already there.

use crate::constants::{STAGED_SESSION_LOCK, STAGED_SESSION_PREFIX};
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::private_state::{
    DurableError, HostFailureError, LeafName, LockError, PrivateDirHandle, PrivateStore,
};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode, Timer};
use trogonai_harness_types::SessionId;

use crate::durable_state::DurableSessionState;
use crate::event_log::EventIdentifier;
use crate::log::{
    AuthorityResolutionError, Boundary, CommitLifecycleError, InterruptedError, LockKind, MarkerError, Options,
    PublicationResolutionError, SessionLockError, SessionOpenError, WritableSessionDir,
    load_current_position_reference, open_session_dir, session_leaf, session_lock_name, verify_private_dir,
};
use crate::log_markers::OpenMode;
use crate::resume_view::{self, LoadOutcome};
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
mod staged_dir;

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
    /// The latest pointer could not be readied for the start.
    #[error(transparent)]
    Lifecycle(#[from] CommitLifecycleError),
    /// Something watching the run stopped it.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
}

impl SessionsRoot {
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
    // Neither the staging name nor anything written under it is synced until just before the
    // publish rename: a start that dies first leaves garbage either way.
    let staged = staged_dir::StagedDir::wrap(staging_dir);
    let staging = PrivateStore::new(Arc::clone(&staged) as Arc<dyn PrivateDirHandle>);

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

    if staged.sync_before_publish().await.is_err() {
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

#[cfg(test)]
#[path = "writable_tests.rs"]
mod tests;
