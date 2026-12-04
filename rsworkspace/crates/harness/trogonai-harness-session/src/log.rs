//! The session directory a run writes into, and the points a test can stop it at.
//!
//! Holding the directory open is what makes a session one run's to write. The
//! lock is an advisory lock on a file inside the directory, taken through the
//! host's private-state seam, so parking a session is releasing that file and
//! unparking it is taking it back, with the directory itself never closed in
//! between.

use crate::constants::LOG_TRACE_SCOPE as TRACE_SCOPE;
use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use trogonai_harness_host::private_state::{DurableError, LeafName, LockError, PrivateFileLock, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{
    CancelToken, Clock, FileKind, HostFailureError, Mode, PrivateDirHandle, PrivateFileHandle, Stat, Timer,
};
use trogonai_harness_types::{ContentHash, SessionId};

use crate::durable_state::DurableSessionState;
use crate::durable_state_codec::encode_state;
use crate::event_log::{EVENT_FRAME_MAX_BYTES, EventIdentifier};
use crate::layout::WorkspaceRoot;
use crate::log_markers::{
    AUTHORITY_FILE, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES, AUTHORITY_MAX_BYTES, AuthorityIntent,
    AuthorityKind, AuthorityMarker, AuthoritySource, CHECKPOINT_FILE, COMMIT_LOCK_FILE, CommitWatermarkInspection,
    CommitWatermarkStatus, DecodedWatermark, EVENTS_FILE, LOCK_DEADLINE_MS, MANIFEST_FILE, OpenMode,
    PUBLICATION_INTENT_FILE, PUBLICATION_INTENT_MAX_BYTES, ProjectionStatus, PublicationIntent, PublicationKind,
    SESSION_LOCK_FILE, WATERMARK_MAX_BYTES, watermark_name,
};
use crate::projection::{
    CHECKPOINT_MAX_BYTES, EventBoundary, EventFileKind, EventFileStat, MANIFEST_MAX_BYTES, Manifest,
    ManifestCheckpoint, ProjectionError, decode_checkpoint, decode_manifest, is_manifest_stale, state_matches_manifest,
    validate_checkpoint_reference,
};
use crate::replay::{
    CommitPosition, RecoveryValidation, ReplayError, read_first_generation, replay_boundary, replay_exact_position,
    replay_from_checkpoint, scan_commit_position, validate_commit_position_for_recovery,
};
use crate::stored_session::SessionFormatError;

/// A point between two writes that a test may stop a run at.
///
/// Every name is a place where a crash leaves the directory in a state recovery
/// has to have an answer for. They are spelled out rather than derived from the
/// call sites because a test names one and the recovery it exercises is only
/// meaningful if the name still means the same moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Boundary {
    /// The frame is in the log and nothing has been flushed.
    AfterEventAppend,
    /// The log has reached storage.
    AfterEventSync,
    /// The intent naming the commit about to happen has reached storage.
    AfterCommitIntentSync,
    /// The watermark now names the new boundary.
    AfterWatermarkRename,
    /// The directory holding the watermark has reached storage.
    AfterTargetNamespaceSync,
    /// The commit intent is gone.
    AfterCommitIntentRemove,
    /// The intent naming the authority about to be taken has reached storage.
    AfterAuthorityIntentSync,
    /// The authority marker now names this run.
    AfterAuthorityMarkerRename,
    /// The directory holding the authority marker has reached storage.
    AfterAuthorityNamespaceSync,
    /// The authority intent is gone.
    AfterAuthorityIntentRemove,
    /// The compacted log has been written to a temporary name.
    AfterCompactionTempSync,
    /// The watermark for the compacted log has reached storage.
    AfterCompactionWatermarkSync,
    /// The intent naming the compaction has reached storage.
    AfterCompactionIntentSync,
    /// The compacted log has taken the live name.
    AfterCompactionLogRename,
    /// The directory holding the compacted log has reached storage.
    AfterCompactionNamespaceSync,
    /// The compacted log has been confirmed as the live one.
    AfterCompactionLiveConfirmation,
    /// The compaction intent is gone.
    AfterCompactionIntentRemove,
    /// The cache of the latest session has a pending entry.
    AfterLatestCachePending,
    /// The cache of the latest session is about to be made current.
    BeforeLatestCacheReady,
    /// The position being recovered to has not been checked yet.
    BeforeRecoveryProposedValidation,
    /// The position being recovered from has not been checked yet.
    BeforeRecoveryPriorValidation,
    /// Recovery has taken its snapshot of the latest pointer.
    AfterRecoveryLatestSnapshot,
    /// Recovery is about to publish the latest pointer.
    BeforeRecoveryLatestPublication,
    /// Two runs reached the latest-pointer barrier at once.
    LatestBarrierContended,
    /// The latest-pointer barrier has been passed.
    LatestBarrierCompleted,
    /// A session, native or conversation-format, has been built and synced entirely under its
    /// hidden staging name; the exclusive rename that gives it its real name has not happened
    /// yet.
    BeforeStagedSessionPublish,
}

impl Boundary {
    /// The one word this boundary is called in crash-point instrumentation.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AfterEventAppend => "after_event_append",
            Self::AfterEventSync => "after_event_sync",
            Self::AfterCommitIntentSync => "after_commit_intent_sync",
            Self::AfterWatermarkRename => "after_watermark_rename",
            Self::AfterTargetNamespaceSync => "after_target_namespace_sync",
            Self::AfterCommitIntentRemove => "after_commit_intent_remove",
            Self::AfterAuthorityIntentSync => "after_authority_intent_sync",
            Self::AfterAuthorityMarkerRename => "after_authority_marker_rename",
            Self::AfterAuthorityNamespaceSync => "after_authority_namespace_sync",
            Self::AfterAuthorityIntentRemove => "after_authority_intent_remove",
            Self::AfterCompactionTempSync => "after_compaction_temp_sync",
            Self::AfterCompactionWatermarkSync => "after_compaction_watermark_sync",
            Self::AfterCompactionIntentSync => "after_compaction_intent_sync",
            Self::AfterCompactionLogRename => "after_compaction_log_rename",
            Self::AfterCompactionNamespaceSync => "after_compaction_namespace_sync",
            Self::AfterCompactionLiveConfirmation => "after_compaction_live_confirmation",
            Self::AfterCompactionIntentRemove => "after_compaction_intent_remove",
            Self::AfterLatestCachePending => "after_latest_cache_pending",
            Self::BeforeLatestCacheReady => "before_latest_cache_ready",
            Self::BeforeRecoveryProposedValidation => "before_recovery_proposed_validation",
            Self::BeforeRecoveryPriorValidation => "before_recovery_prior_validation",
            Self::AfterRecoveryLatestSnapshot => "after_recovery_latest_snapshot",
            Self::BeforeRecoveryLatestPublication => "before_recovery_latest_publication",
            Self::LatestBarrierContended => "latest_barrier_contended",
            Self::LatestBarrierCompleted => "latest_barrier_completed",
            Self::BeforeStagedSessionPublish => "before_staged_session_publish",
        }
    }
}

impl fmt::Display for Boundary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Which of the directory's two locks is being taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockKind {
    /// The one that makes the session this run's to write.
    Session,
    /// The one held for the length of a single commit.
    Commit,
}

impl LockKind {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Commit => "commit",
        }
    }
}

/// A run stopped at a named point because something asked it to be.
///
/// There is one thing a watcher is for, so there is one thing it can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the run was stopped at {0}")]
pub struct InterruptedError(
    /// Where it was stopped.
    pub Boundary,
);

/// The former name of [`InterruptedError`].
pub type Interrupted = InterruptedError;

/// Something watching a run reach the points between its writes.
///
/// This exists so a test can cut a run in half exactly where a crash would hurt.
/// Nothing in a real run implements it; [`NoCrashPoints`] is what a real run
/// carries, and it is what makes both methods free.
pub trait CrashPoints: Send + Sync {
    /// Called as the run reaches `point`.
    ///
    /// # Errors
    ///
    /// [`InterruptedError`] to stop the run right there.
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        let _ = point;
        Ok(())
    }

    /// Called just before a lock is waited for.
    ///
    /// It cannot refuse. It is how a test arranges for the lock to be held by
    /// somebody else at the moment the wait begins.
    fn locking(&self, kind: LockKind) {
        let _ = kind;
    }
}

/// Nothing watching, which is every run that is not a test.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCrashPoints;

impl CrashPoints for NoCrashPoints {}

/// How the log is written.
///
/// The two deadlines are durations here rather than milliseconds, because both are only ever
/// handed to a wait.
#[derive(Clone)]
pub struct Options {
    /// Whatever is watching the points between the writes.
    pub crash_points: Arc<dyn CrashPoints>,
    /// How long to wait for the lock that makes the session this run's.
    pub session_lock_deadline: Duration,
    /// How long to wait for the lock held across a single commit.
    pub commit_lock_deadline: Duration,
    /// How many frames may pass before a checkpoint is written.
    pub checkpoint_interval: u64,
    /// How many frames a log may hold before it is compacted.
    pub compaction_frame_threshold: u64,
    /// How large a log may grow before it is compacted.
    pub compaction_byte_threshold: u64,
    /// Whether an authority left half-taken by a previous run is resolved.
    ///
    /// A run that says no is refused rather than resolving it, which is how a
    /// caller inspects such a directory without changing it.
    pub resolve_authority_intent: bool,
}

impl Options {
    /// How many frames may pass before a checkpoint is written.
    pub const DEFAULT_CHECKPOINT_INTERVAL: u64 = 32;
    /// How many frames a log may hold before it is compacted.
    pub const DEFAULT_COMPACTION_FRAME_THRESHOLD: u64 = 4096;
    /// How large a log may grow before it is compacted.
    pub const DEFAULT_COMPACTION_BYTE_THRESHOLD: u64 = 128 * 1024 * 1024;
}

impl Default for Options {
    fn default() -> Self {
        Self {
            crash_points: Arc::new(NoCrashPoints),
            session_lock_deadline: Duration::from_millis(LOCK_DEADLINE_MS),
            commit_lock_deadline: Duration::from_millis(LOCK_DEADLINE_MS),
            checkpoint_interval: Self::DEFAULT_CHECKPOINT_INTERVAL,
            compaction_frame_threshold: Self::DEFAULT_COMPACTION_FRAME_THRESHOLD,
            compaction_byte_threshold: Self::DEFAULT_COMPACTION_BYTE_THRESHOLD,
            resolve_authority_intent: true,
        }
    }
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("session_lock_deadline", &self.session_lock_deadline)
            .field("commit_lock_deadline", &self.commit_lock_deadline)
            .field("checkpoint_interval", &self.checkpoint_interval)
            .field("compaction_frame_threshold", &self.compaction_frame_threshold)
            .field("compaction_byte_threshold", &self.compaction_byte_threshold)
            .field("resolve_authority_intent", &self.resolve_authority_intent)
            .finish_non_exhaustive()
    }
}

/// What is to be done about a tail that was written and never published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedTailDisposition {
    /// Keep it and expect the next attempt to write the same bytes again.
    RetryExpectedTail,
    /// Take it back off the log so the caller may go on with something else.
    RollbackBeforeAdapterContinue,
}

/// The state replacement a failed tail was carrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailedStateReplacement {
    /// What the replacement itself is called.
    pub replacement_id: EventIdentifier,
    /// The last event the replacement stands for.
    pub final_event_id: EventIdentifier,
}

/// What a failed tail was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedTailKind {
    /// A single event.
    Event(EventIdentifier),
    /// A replacement of the whole state.
    StateReplacement(FailedStateReplacement),
}

/// A tail that reached the log and never became the committed boundary.
///
/// It is kept whole, bytes and digest included, because the only safe way out is
/// for the next attempt to write exactly these bytes again, and the only way to
/// know it did is to have them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedTail {
    /// The boundary the log was committed to before the tail was written.
    pub prior: CommitPosition,
    /// The boundary the tail would have made current.
    pub proposed: CommitPosition,
    /// What the tail was.
    pub kind: FailedTailKind,
    /// The bytes as they were appended.
    pub bytes: Vec<u8>,
    /// What those bytes digest to.
    pub sha256: ContentHash,
}

/// Why a session could not be held.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionLockError {
    /// Another run holds the session.
    #[error("another run is writing this session")]
    Busy,
    /// This host has no advisory locks, so nothing can promise the session is
    /// one run's.
    #[error("this host cannot lock a session")]
    Unsupported,
    /// The caller stopped waiting.
    #[error("cancelled while waiting for the session")]
    Cancelled,
    /// The lock file itself could not be opened.
    #[error(transparent)]
    Unavailable(#[from] DurableError),
}

impl SessionLockError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Busy => "SessionBusy",
            Self::Unsupported => "SessionLockUnsupported",
            Self::Cancelled => "SessionLockCancelled",
            Self::Unavailable(error) => error.name(),
        }
    }
}

impl From<LockError> for SessionLockError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy => Self::Busy,
            LockError::Unsupported => Self::Unsupported,
            LockError::Cancelled => Self::Cancelled,
            LockError::Unavailable(inner) => Self::Unavailable(inner),
        }
    }
}

struct WriterGeneration {
    revoked: AtomicBool,
    lock: Mutex<Option<PrivateFileLock>>,
}

impl WriterGeneration {
    fn new(lock: PrivateFileLock) -> Arc<Self> {
        Arc::new(Self {
            revoked: AtomicBool::new(false),
            lock: Mutex::new(Some(lock)),
        })
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        let lock = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(lock);
    }
}

/// A revocable lease on one acquisition of a session's exclusive writer lock.
///
/// Moving the writer between runtime slots preserves this lease. Parking or
/// dropping the actual owner revokes it before releasing the advisory lock.
#[derive(Clone)]
pub struct SessionWriterLease {
    generation: Weak<WriterGeneration>,
}

impl SessionWriterLease {
    /// Whether these leases were issued by the same lock acquisition.
    #[must_use]
    pub fn same_generation(&self, other: &Self) -> bool {
        self.generation.ptr_eq(&other.generation)
    }

    /// Runs an admitted operation while this lock acquisition remains owned.
    ///
    /// Returns None once revocation starts. Revocation waits for an operation
    /// already admitted here, but a lease never extends ownership by itself.
    pub fn with_writer<R>(&self, action: impl FnOnce() -> R) -> Option<R> {
        let generation = self.generation.upgrade()?;
        if generation.revoked.load(Ordering::Acquire) {
            return None;
        }
        let permit = generation.lock.lock().ok()?;
        if generation.revoked.load(Ordering::Acquire) || permit.is_none() {
            return None;
        }
        let result = action();
        drop(permit);
        Some(result)
    }
}

/// A session directory this run may write to.
///
/// Holding one does not mean holding the writer lock: a run that has parked the
/// session still has the directory open, which is the whole point of parking
/// rather than closing.
pub struct WritableSessionDir {
    store: PrivateStore,
    writer_lock: Option<Arc<WriterGeneration>>,
    session_id: SessionId,
}

impl WritableSessionDir {
    /// The directory, the session it holds, and the lock if it is held.
    #[must_use]
    pub fn new(store: PrivateStore, session_id: SessionId, writer_lock: Option<PrivateFileLock>) -> Self {
        Self {
            store,
            writer_lock: writer_lock.map(WriterGeneration::new),
            session_id,
        }
    }

    /// The session this directory holds.
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// The directory itself.
    #[must_use]
    pub const fn store(&self) -> &PrivateStore {
        &self.store
    }

    /// Whether the writer lock has been let go of.
    #[must_use]
    pub const fn is_parked(&self) -> bool {
        self.writer_lock.is_none()
    }

    /// Releases the writer lock while keeping the directory open.
    ///
    /// This is what a run does when it is suspended: another run may take the
    /// session in the meantime, and this one asks for it back with
    /// [`Self::unpark`].
    pub fn park(&mut self) {
        if let Some(generation) = self.writer_lock.take() {
            generation.revoke();
        }
    }

    /// A lease bound to the current acquisition, not to the directory path.
    #[must_use]
    pub fn writer_lease(&self) -> Option<SessionWriterLease> {
        self.writer_lock.as_ref().map(|generation| SessionWriterLease {
            generation: Arc::downgrade(generation),
        })
    }

    /// Takes the writer lock back after [`Self::park`].
    ///
    /// A session that was never parked is already held and nothing happens.
    ///
    /// # Errors
    ///
    /// [`SessionLockError::Busy`] when another run took the session while this
    /// one was parked.
    pub async fn unpark(
        &mut self,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<(), SessionLockError> {
        if self.writer_lock.is_some() {
            return Ok(());
        }
        let lock = self
            .store
            .lock(
                &session_lock_name(),
                Duration::from_millis(LOCK_DEADLINE_MS),
                clock,
                timer,
                cancel,
            )
            .await?;
        self.writer_lock = Some(WriterGeneration::new(lock));
        Ok(())
    }
}

impl Drop for WritableSessionDir {
    fn drop(&mut self) {
        self.park();
    }
}

impl fmt::Debug for WritableSessionDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WritableSessionDir")
            .field("session_id", &self.session_id)
            .field("parked", &self.is_parked())
            .finish_non_exhaustive()
    }
}

/// The writer lock's name, which is a constant this file spells.
pub(crate) fn session_lock_name() -> LeafName {
    LeafName::new(SESSION_LOCK_FILE).expect("the writer lock's name is a plain leaf")
}

/// Why a session's own directory, or one of the files in it, could not be
/// opened.
///
/// The permissions refusal is its own variant rather than a host failure because a host that
/// cannot keep a directory to its owner is not a host the runtime stores a session on, and the caller
/// that has to say so needs to tell it from a disk that merely refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionOpenError {
    /// The name does not lead to the plain, singly-named entry it has to.
    #[error("a session entry is not the plain entry it should be")]
    PathUnsafe,
    /// The host cannot keep the entry to its owner.
    #[error("the host cannot keep a session entry to its owner alone")]
    PermissionsUnsupported,
    /// Nothing is stored under that name.
    #[error("there is nothing stored under that name")]
    NotFound,
    /// Something is stored under that name already.
    #[error("something is stored under that name already")]
    AlreadyExists,
    /// The host refused.
    #[error("the host could not open the session directory: {0}")]
    Host(HostFailureError),
}

impl SessionOpenError {
    /// What a trace line calls this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::PathUnsafe => "SessionPathUnsafe",
            Self::PermissionsUnsupported => "PrivateStatePermissionsUnsupported",
            Self::NotFound => "FileNotFound",
            Self::AlreadyExists => "PathAlreadyExists",
            Self::Host(failure) => failure.name(),
        }
    }
}

/// A name that leads out of the directory is the path being unsafe rather than
/// the host being unable.
fn opening(failure: HostFailureError) -> SessionOpenError {
    match failure {
        HostFailureError::Symlink | HostFailureError::WrongKind => SessionOpenError::PathUnsafe,
        other => SessionOpenError::Host(other),
    }
}

pub(crate) fn session_leaf(name: &str) -> Result<LeafName, SessionOpenError> {
    LeafName::new(name).map_err(|_| SessionOpenError::PathUnsafe)
}

/// Holds a session directory to being a directory, and to being its owner's
/// alone when it is about to be written to.
///
/// A reader takes the directory however it is permitted, because a session
/// somebody has opened up is still a session whose events can be read; a writer
/// does not, because appending to it would leave what it wrote where anyone
/// could rewrite it.
///
/// # Errors
///
/// [`SessionOpenError::PathUnsafe`] when what was opened is not a directory,
/// and [`SessionOpenError::PermissionsUnsupported`] when a writer's directory is
/// readable by anyone else.
pub const fn verify_private_dir(stat: Stat, mode: OpenMode) -> Result<(), SessionOpenError> {
    if !matches!(stat.kind, FileKind::Directory) {
        return Err(SessionOpenError::PathUnsafe);
    }
    if matches!(mode, OpenMode::Writable) && !stat.is_private_dir() {
        return Err(SessionOpenError::PermissionsUnsupported);
    }
    Ok(())
}

/// Holds a file beside a log to being the only name for a plain file, and to
/// being its owner's alone when it is about to be written to.
///
/// # Errors
///
/// [`SessionOpenError::PathUnsafe`] when the file is not the only name for a
/// plain file, and [`SessionOpenError::PermissionsUnsupported`] when a writer's
/// file is readable by anyone else.
pub const fn verify_managed_file(stat: Stat, mode: OpenMode) -> Result<(), SessionOpenError> {
    if !stat.is_lone_file() {
        return Err(SessionOpenError::PathUnsafe);
    }
    if matches!(mode, OpenMode::Writable) && !stat.is_private_file() {
        return Err(SessionOpenError::PermissionsUnsupported);
    }
    Ok(())
}

/// Opens the directory one session's files live in.
///
/// A writer sets the permissions before looking at them, because a directory
/// left open by an older runtime is one this run may still take over, and the check
/// that follows is what says whether the host let it.
///
/// # Errors
///
/// [`SessionOpenError::NotFound`] when no such session is stored,
/// [`SessionOpenError::PathUnsafe`] when the name leads somewhere that is not a
/// directory in this store, and
/// [`SessionOpenError::PermissionsUnsupported`] when a writer cannot have it to
/// itself.
pub async fn open_session_dir(
    sessions: &dyn PrivateDirHandle,
    session_id: &SessionId,
    mode: OpenMode,
) -> Result<Arc<dyn PrivateDirHandle>, SessionOpenError> {
    let name = session_leaf(session_id.as_str())?;
    let dir = match sessions.open_child_dir(&name).await {
        Ok(Some(dir)) => dir,
        Ok(None) => return Err(SessionOpenError::NotFound),
        Err(failure) => return Err(opening(failure)),
    };
    if matches!(mode, OpenMode::Writable) {
        dir.set_permissions(Mode::PRIVATE_DIR)
            .await
            .map_err(|_| SessionOpenError::PermissionsUnsupported)?;
    }
    verify_private_dir(dir.stat().await.map_err(opening)?, mode)?;
    Ok(dir)
}

/// Opens one of the files beside a log, without following a name out of the
/// session's own directory.
///
/// # Errors
///
/// [`SessionOpenError::NotFound`] when nothing is written under that name, and
/// whatever [`verify_managed_file`] refuses about what was opened.
pub async fn open_managed_file(
    dir: &dyn PrivateDirHandle,
    name: &str,
    mode: OpenMode,
) -> Result<Box<dyn PrivateFileHandle>, SessionOpenError> {
    let name = session_leaf(name)?;
    let opened = match mode {
        OpenMode::ReadOnly => dir.open_child_file(&name).await,
        OpenMode::Writable => dir.open_existing_child_file(&name).await,
    };
    let file = match opened {
        Ok(Some(file)) => file,
        Ok(None) => return Err(SessionOpenError::NotFound),
        Err(failure) => return Err(opening(failure)),
    };
    verify_managed_file(file.stat().await.map_err(opening)?, mode)?;
    Ok(file)
}

/// Makes a file beside a log that was not there before.
///
/// The permissions are set again after the create because the host may have
/// masked what the create asked for, and a session file anyone else can read is
/// not one the runtime made.
///
/// # Errors
///
/// [`SessionOpenError::AlreadyExists`] when the name is taken, which is what
/// keeps a run from writing its first frame over somebody else's log.
pub async fn create_managed_file(
    dir: &dyn PrivateDirHandle,
    name: &str,
) -> Result<Box<dyn PrivateFileHandle>, SessionOpenError> {
    let name = session_leaf(name)?;
    let opened = dir
        .open_or_create_child_file(&name, Mode::PRIVATE_FILE)
        .await
        .map_err(opening)?;
    if !opened.was_created() {
        return Err(SessionOpenError::AlreadyExists);
    }
    let file = opened.into_handle();
    file.set_permissions(Mode::PRIVATE_FILE)
        .await
        .map_err(|_| SessionOpenError::PermissionsUnsupported)?;
    verify_managed_file(file.stat().await.map_err(opening)?, OpenMode::Writable)?;
    Ok(file)
}

/// Why one of the small files beside a log could not be read.
///
/// A missing file is one of them rather than an empty answer, because each caller here reads a
/// marker it has already decided should be there; the ones that treat absence as an answer ask
/// [`entry_exists`] first.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MarkerError {
    /// Nothing is written down under that name.
    #[error("there is nothing written down under that name")]
    NotFound,
    /// What is written down is not what the runtime writes.
    #[error("what is written down beside the log is not what trogonai writes")]
    InvalidFormat,
    /// The name does not lead to the plain, singly-named file it has to.
    #[error("a session file is not the plain file it should be")]
    PathUnsafe,
    /// An authority is half-written, so nobody may read past it yet.
    #[error("the session's authority is being written and cannot be read past yet")]
    AuthorityBoundaryUnavailable,
    /// A commit is half-published, so nobody may read past it yet.
    #[error("the session's commit is being published and cannot be read past yet")]
    CommitBoundaryUnavailable,
    /// The log was written by a runtime that writes logs this one does not read.
    #[error("the event log was written under a schema this trogonai does not read")]
    UnsupportedSchema,
    /// The host refused.
    #[error("the host could not read the session directory: {0}")]
    Host(HostFailureError),
}

impl From<ReplayError> for MarkerError {
    fn from(error: ReplayError) -> Self {
        match error {
            ReplayError::UnsupportedSessionSchema => Self::UnsupportedSchema,
            _ => Self::InvalidFormat,
        }
    }
}

impl MarkerError {
    /// What a trace line calls this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::NotFound => "FileNotFound",
            Self::InvalidFormat => "InvalidSessionFormat",
            Self::PathUnsafe => "SessionPathUnsafe",
            Self::AuthorityBoundaryUnavailable => "SessionAuthorityBoundaryUnavailable",
            Self::CommitBoundaryUnavailable => "SessionCommitBoundaryUnavailable",
            Self::UnsupportedSchema => "UnsupportedSessionSchema",
            Self::Host(failure) => failure.name(),
        }
    }
}

pub(crate) fn managed_leaf(name: &str) -> Result<LeafName, MarkerError> {
    LeafName::new(name).map_err(|_| MarkerError::PathUnsafe)
}

/// Whether `name` is there, whatever it turns out to be.
///
/// A directory counts, and so does a file nothing else names. Anything else
/// being there is a refusal rather than a `true`: a session directory holds only
/// what the runtime put in it, so a link or a second name for a file is somebody having
/// arranged for a read to land somewhere else.
///
/// # Errors
///
/// Returns [`MarkerError::PathUnsafe`] when the name cannot be looked at without
/// leaving the directory, or when what is there is neither of those two things.
pub async fn entry_exists(dir: &dyn PrivateDirHandle, name: &str) -> Result<bool, MarkerError> {
    match dir.stat_child(&managed_leaf(name)?).await {
        Ok(None) => Ok(false),
        Ok(Some(stat)) => {
            if matches!(stat.kind, FileKind::Directory) || stat.is_lone_file() {
                Ok(true)
            } else {
                Err(MarkerError::PathUnsafe)
            }
        }
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => Err(MarkerError::PathUnsafe),
        Err(failure) => Err(MarkerError::Host(failure)),
    }
}

/// A marker is read out of a read-only open, which never creates and never sets
/// permissions, so the two refusals only a writer reaches cannot arrive here.
pub(crate) fn marker_open_failure(error: SessionOpenError) -> MarkerError {
    match error {
        SessionOpenError::NotFound => MarkerError::NotFound,
        SessionOpenError::Host(failure) => MarkerError::Host(failure),
        SessionOpenError::PathUnsafe | SessionOpenError::AlreadyExists | SessionOpenError::PermissionsUnsupported => {
            MarkerError::PathUnsafe
        }
    }
}

async fn open_marker_file(dir: &dyn PrivateDirHandle, name: &str) -> Result<Box<dyn PrivateFileHandle>, MarkerError> {
    open_managed_file(dir, name, OpenMode::ReadOnly)
        .await
        .map_err(marker_open_failure)
}

/// Reads one of the small files beside a log, as long as it fits `max_bytes`.
///
/// A file that no longer fits is a file the runtime did not write, so the refusal is that
/// the format is wrong rather than that the read was too big: everything written
/// here is bounded by the encoder that wrote it.
async fn read_marker(dir: &dyn PrivateDirHandle, name: &str, max_bytes: usize) -> Result<Vec<u8>, MarkerError> {
    let file = open_marker_file(dir, name).await?;
    match file.read_all(max_bytes).await {
        Ok(bytes) => Ok(bytes),
        Err(HostFailureError::TooLarge) => Err(MarkerError::InvalidFormat),
        Err(failure) => Err(MarkerError::Host(failure)),
    }
}

/// Whose session this directory is, if it says it is `session_id`'s.
///
/// A marker naming somebody else is not a marker for this directory, and reading
/// it as one would let a directory that was moved or copied answer for a session
/// it never held.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when no authority has been written, and
/// [`MarkerError::InvalidFormat`] when what is there is not this record or names
/// another session.
pub async fn load_authority(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<AuthorityMarker, MarkerError> {
    let bytes = read_marker(dir, AUTHORITY_FILE, AUTHORITY_MAX_BYTES).await?;
    let marker = AuthorityMarker::decode(&bytes).map_err(|_| MarkerError::InvalidFormat)?;
    if marker.session_id != *session_id {
        return Err(MarkerError::InvalidFormat);
    }
    Ok(marker)
}

/// The authority that was being taken when the run stopped.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when no authority was being taken, and
/// [`MarkerError::InvalidFormat`] when what is there is not this record.
pub async fn load_authority_intent(dir: &dyn PrivateDirHandle) -> Result<AuthorityIntent, MarkerError> {
    let bytes = read_marker(dir, AUTHORITY_INTENT_FILE, AUTHORITY_INTENT_MAX_BYTES).await?;
    AuthorityIntent::decode(&bytes).map_err(|_| MarkerError::InvalidFormat)
}

/// The commit that was being published when the run stopped.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when nothing was being published, and
/// [`MarkerError::InvalidFormat`] when what is there is not this record.
pub async fn load_publication_intent(dir: &dyn PrivateDirHandle) -> Result<PublicationIntent, MarkerError> {
    let bytes = read_marker(dir, PUBLICATION_INTENT_FILE, PUBLICATION_INTENT_MAX_BYTES).await?;
    PublicationIntent::decode(&bytes).map_err(|_| MarkerError::InvalidFormat)
}

/// What the directory says its session looks like.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when there is no manifest, and
/// [`MarkerError::InvalidFormat`] when what is there is not one.
pub async fn load_manifest(dir: &dyn PrivateDirHandle) -> Result<Manifest, MarkerError> {
    let bytes = read_marker(dir, MANIFEST_FILE, MANIFEST_MAX_BYTES).await?;
    let text = str::from_utf8(&bytes).map_err(|_| MarkerError::InvalidFormat)?;
    decode_manifest(text).map_err(|_| MarkerError::InvalidFormat)
}

/// Refuses to go on while `name` says a boundary is half-written.
///
/// The intent is decoded before the refusal is raised, so a leftover nobody can
/// read is reported as the format being wrong rather than as a boundary that
/// might still be resolvable. Which of the two refusals comes back is what the
/// caller learns: an authority that is half-taken and a commit that is
/// half-published are recovered by different work.
///
/// # Errors
///
/// Returns [`MarkerError::AuthorityBoundaryUnavailable`] or
/// [`MarkerError::CommitBoundaryUnavailable`] when the intent is there and
/// readable.
pub async fn require_intent_absent(dir: &dyn PrivateDirHandle, name: &str) -> Result<(), MarkerError> {
    if !entry_exists(dir, name).await? {
        return Ok(());
    }
    if name == AUTHORITY_INTENT_FILE {
        load_authority_intent(dir).await?;
        return Err(MarkerError::AuthorityBoundaryUnavailable);
    }
    load_publication_intent(dir).await?;
    Err(MarkerError::CommitBoundaryUnavailable)
}

/// The frame the log opens with, which is as much as naming its run needs.
async fn read_log_head(dir: &dyn PrivateDirHandle) -> Result<String, MarkerError> {
    let file = open_marker_file(dir, EVENTS_FILE).await?;
    let bytes = file
        .read_range(0, EVENT_FRAME_MAX_BYTES)
        .await
        .map_err(MarkerError::Host)?;
    let end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or(MarkerError::InvalidFormat)?;
    String::from_utf8(bytes[..=end].to_vec()).map_err(|_| MarkerError::InvalidFormat)
}

/// The log up to the byte a position ends at, which is as far as a scan reads.
///
/// A log shorter than the position names is a log the position does not belong
/// to, so a short read is the format being wrong rather than a prefix to work
/// with.
pub(crate) async fn read_log_through(dir: &dyn PrivateDirHandle, through: NonZeroU64) -> Result<String, MarkerError> {
    let wanted = usize::try_from(through.get()).map_err(|_| MarkerError::InvalidFormat)?;
    let file = open_marker_file(dir, EVENTS_FILE).await?;
    let bytes = file.read_range(0, wanted).await.map_err(MarkerError::Host)?;
    if bytes.len() < wanted {
        return Err(MarkerError::InvalidFormat);
    }
    String::from_utf8(bytes).map_err(|_| MarkerError::InvalidFormat)
}

/// Which run of the log the directory currently holds.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when there is no log, and
/// [`MarkerError::InvalidFormat`] when it does not open with the frame that
/// starts a session.
pub async fn live_generation(dir: &dyn PrivateDirHandle) -> Result<EventIdentifier, MarkerError> {
    let head = read_log_head(dir).await?;
    Ok(read_first_generation(&head)?)
}

/// Where the watermark of `generation` says the log stands.
///
/// Nothing about the log itself is checked here. This is what a caller asks when
/// it wants the number that was written down rather than the boundary that
/// number still describes.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when that run has no watermark, and
/// [`MarkerError::InvalidFormat`] when the watermark is not one, or is somebody
/// else's, or belongs to another run.
pub async fn load_watermark_position(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    generation: EventIdentifier,
) -> Result<CommitPosition, MarkerError> {
    let bytes = read_marker(dir, &watermark_name(generation), WATERMARK_MAX_BYTES).await?;
    DecodedWatermark::position_for(&bytes, session_id, generation).map_err(|_| MarkerError::InvalidFormat)
}

/// The watermark of `generation`, held against the log it describes.
async fn load_and_validate_watermark(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    generation: EventIdentifier,
) -> Result<CommitPosition, MarkerError> {
    let position = load_watermark_position(dir, session_id, generation).await?;
    let log = read_log_through(dir, position.through_event_log_bytes).await?;
    scan_commit_position(&log, position)?;
    Ok(position)
}

/// Where the directory's log stands, as far as its watermark can be believed.
///
/// # Errors
///
/// Returns [`MarkerError::InvalidFormat`] when the watermark does not describe
/// the log it sits beside.
pub async fn load_current_position(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<CommitPosition, MarkerError> {
    let generation = live_generation(dir).await?;
    load_and_validate_watermark(dir, session_id, generation).await
}

/// What the watermark says, without asking the log whether it is still so.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when there is no watermark for the run the
/// log is on.
pub async fn load_current_position_reference(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<CommitPosition, MarkerError> {
    let generation = live_generation(dir).await?;
    load_watermark_position(dir, session_id, generation).await
}

/// Checks that `position` is where this directory's log actually stands.
///
/// Three things have to agree: the run the log is on, the watermark written
/// beside it, and the frames themselves. A position that only two of them agree
/// with belongs to some other log.
///
/// # Errors
///
/// Returns [`MarkerError::InvalidFormat`] when any of the three disagrees.
pub async fn validate_commit_position(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    position: CommitPosition,
) -> Result<EventBoundary, MarkerError> {
    let generation = live_generation(dir).await?;
    if generation != position.log_generation {
        return Err(MarkerError::InvalidFormat);
    }
    let watermark = load_and_validate_watermark(dir, session_id, generation).await?;
    if watermark != position {
        return Err(MarkerError::InvalidFormat);
    }
    let log = read_log_through(dir, position.through_event_log_bytes).await?;
    Ok(scan_commit_position(&log, position)?)
}

/// The same check, made by somebody holding a position it believes is live.
///
/// # Errors
///
/// Returns [`MarkerError::InvalidFormat`] when `expected` is not where the log
/// stands.
pub async fn validate_live_position(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    expected: CommitPosition,
) -> Result<EventBoundary, MarkerError> {
    let generation = live_generation(dir).await?;
    if generation != expected.log_generation {
        return Err(MarkerError::InvalidFormat);
    }
    let actual = load_and_validate_watermark(dir, session_id, generation).await?;
    if actual != expected {
        return Err(MarkerError::InvalidFormat);
    }
    validate_commit_position(dir, session_id, expected).await
}

/// What can be made of the watermark this session directory holds.
///
/// Unlike the checks above, almost nothing here is a refusal: a watermark that
/// is missing, unreadable, or about some other log is a finding, because the
/// caller asking this is deciding whether the directory needs recovering. Only a
/// log that cannot be opened at all, or a name that does not lead to the plain
/// file it should, comes back as an error.
///
/// # Errors
///
/// Returns [`MarkerError::NotFound`] when there is no log to read the run from,
/// and [`MarkerError::PathUnsafe`] when a name does not lead where it should.
pub async fn inspect_commit_watermark(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
) -> Result<CommitWatermarkInspection, MarkerError> {
    let generation = live_generation(dir).await?;
    let name = watermark_name(generation);
    if !entry_exists(dir, &name).await? {
        return Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Missing,
        ));
    }
    let bytes = match read_marker(dir, &name, WATERMARK_MAX_BYTES).await {
        Ok(bytes) => bytes,
        Err(MarkerError::PathUnsafe) => return Err(MarkerError::PathUnsafe),
        Err(_) => {
            return Ok(CommitWatermarkInspection::nothing_to_believe(
                CommitWatermarkStatus::Invalid,
            ));
        }
    };
    let Ok(decoded) = DecodedWatermark::decode(&bytes) else {
        return Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Invalid,
        ));
    };
    if decoded.session_id != *session_id || decoded.position.log_generation != generation {
        return Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Mismatched,
        ));
    }
    if validate_commit_position(dir, session_id, decoded.position)
        .await
        .is_err()
    {
        return Ok(CommitWatermarkInspection::nothing_to_believe(
            CommitWatermarkStatus::Mismatched,
        ));
    }
    Ok(CommitWatermarkInspection::believed(decoded.position))
}

pub(crate) fn commit_lock_name() -> LeafName {
    LeafName::new(COMMIT_LOCK_FILE).expect("the commit lock's name is a plain leaf")
}

/// What the filesystem says about a log this caller already holds open.
///
/// The stat is of the open handle rather than of the name, so a log that was
/// replaced between the open and the stat describes the file that is actually
/// going to be read. A length other than the one that was expected means the log
/// grew or shrank under whoever measured it, which is not a log a manifest can
/// still be held against.
pub(crate) async fn event_stat(file: &dyn PrivateFileHandle, expected_size: u64) -> Result<EventFileStat, MarkerError> {
    let stat = file.stat().await.map_err(MarkerError::Host)?;
    if !stat.is_lone_file() || stat.size != expected_size {
        return Err(MarkerError::InvalidFormat);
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

/// Why a session could not be recovered from the manifest it left behind.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BoundaryRecoveryError {
    /// This run does not hold the session, so it may not repair it.
    #[error("this run does not hold the session")]
    SessionBusy,
    /// Nobody can settle the commit boundary right now.
    #[error("the session's commit boundary cannot be settled right now")]
    CommitBoundaryUnavailable,
    /// The caller stopped waiting for the commit boundary.
    #[error("the wait for the session's commit boundary was stopped")]
    CommitLockCancelled,
    /// The watermark already stands, so there is nothing to recover.
    #[error("the session's watermark already stands")]
    RecoveryNotNeeded,
    /// Something beside the log could not be read.
    #[error(transparent)]
    Marker(#[from] MarkerError),
    /// The host could not be relied on to hold the lock.
    #[error("the session's commit boundary could not be held: {0}")]
    Unavailable(#[from] DurableError),
}

impl BoundaryRecoveryError {
    /// What a trace line calls this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::SessionBusy => "SessionBusy",
            Self::CommitBoundaryUnavailable => "SessionCommitBoundaryUnavailable",
            Self::CommitLockCancelled => "SessionCommitLockCancelled",
            Self::RecoveryNotNeeded => "SessionRecoveryNotNeeded",
            Self::Marker(error) => error.name(),
            Self::Unavailable(error) => error.name(),
        }
    }
}

impl From<ReplayError> for BoundaryRecoveryError {
    fn from(error: ReplayError) -> Self {
        Self::Marker(error.into())
    }
}

impl From<LockError> for BoundaryRecoveryError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy | LockError::Unsupported => Self::CommitBoundaryUnavailable,
            LockError::Cancelled => Self::CommitLockCancelled,
            LockError::Unavailable(error) => Self::Unavailable(error),
        }
    }
}

/// The session the manifest describes, read while ignoring a broken watermark.
///
/// This is the repair path for a directory whose watermark says nothing that can
/// be believed. The manifest names one exact boundary, and the log either ends
/// there or it does not; nothing here searches for a nearby boundary, and
/// nothing here writes. The caller gets the session as of that boundary and
/// decides what to do with it.
///
/// The watermark is inspected first because a directory whose watermark still
/// stands does not need repairing, and repairing it anyway would replace a
/// boundary somebody committed to with one merely written down.
///
/// # Errors
///
/// Returns [`BoundaryRecoveryError::SessionBusy`] when this run has parked the
/// session, [`BoundaryRecoveryError::RecoveryNotNeeded`] when the watermark
/// stands, and a [`MarkerError`] when the manifest and the log do not describe
/// each other.
pub async fn recover_manifest_boundary(
    writable: &WritableSessionDir,
    options: &Options,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<DurableSessionState, BoundaryRecoveryError> {
    if writable.is_parked() {
        return Err(BoundaryRecoveryError::SessionBusy);
    }
    let store = writable.store().clone();
    let dir = store.handle().as_ref();
    let session_id = writable.session_id().clone();

    require_intent_absent(dir, AUTHORITY_INTENT_FILE).await?;
    options.crash_points.locking(LockKind::Commit);
    let _commit = store
        .lock(&commit_lock_name(), options.commit_lock_deadline, clock, timer, cancel)
        .await?;
    require_intent_absent(dir, AUTHORITY_INTENT_FILE).await?;
    require_intent_absent(dir, PUBLICATION_INTENT_FILE).await?;

    let authority = load_authority(dir, &session_id).await?;
    if inspect_commit_watermark(dir, &session_id).await?.status == CommitWatermarkStatus::Valid {
        return Err(BoundaryRecoveryError::RecoveryNotNeeded);
    }

    let manifest = load_manifest(dir).await?;
    if manifest.id != session_id || manifest.authority_id != authority.authority_id {
        return Err(MarkerError::InvalidFormat.into());
    }

    let file = open_marker_file(dir, EVENTS_FILE).await?;
    let stat = event_stat(file.as_ref(), manifest.event_log_bytes.get()).await?;
    if is_manifest_stale(&manifest, &stat) {
        return Err(MarkerError::InvalidFormat.into());
    }

    let log = read_log_through(dir, manifest.event_log_bytes).await?;
    let replayed = replay_exact_position(
        &log,
        manifest.log_generation,
        manifest.last_event_seq,
        manifest.event_log_bytes,
    )?
    .state;
    if !state_matches_manifest(&replayed, &manifest) {
        return Err(MarkerError::InvalidFormat.into());
    }
    Ok(replayed)
}

/// Where the session a directory holds was read back from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaySource {
    /// A checkpoint, plus the frames the log holds after it.
    Checkpoint,
    /// The log, from its first frame.
    EventLog,
}

impl ReplaySource {
    /// The word a trace line uses for this source.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Checkpoint => "checkpoint",
            Self::EventLog => "event_log",
        }
    }
}

/// The session a directory holds, and what is known about how it came back.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenState {
    /// The session itself.
    pub state: DurableSessionState,
    /// The first frame of the run the log is currently on.
    pub generation_base_seq: NonZeroU64,
    /// How far into the log that run begins.
    pub generation_base_bytes: NonZeroU64,
    /// The checkpoint still worth believing, when there is one.
    pub checkpoint: Option<ManifestCheckpoint>,
    /// Whether what was written beside the log still describes it.
    pub projection_status: ProjectionStatus,
    /// Where the session was read back from.
    pub source: ReplaySource,
    /// How many bytes of the log had to be replayed to get here.
    pub tail_bytes: u64,
}

/// A session read back from a checkpoint, and where that checkpoint sits.
struct CheckpointReplay {
    state: DurableSessionState,
    through_event_log_bytes: NonZeroU64,
}

/// A manifest that describes the boundary being opened, and whether the log it
/// describes is still the log on disk.
struct OpenManifest {
    manifest: Manifest,
    event_file_matches: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum OpenManifestError {
    #[error("the manifest describes a boundary other than the one being opened")]
    Stale,
    #[error(transparent)]
    Marker(#[from] MarkerError),
}

impl OpenManifestError {
    const fn name(&self) -> &'static str {
        match self {
            Self::Stale => "StaleManifest",
            Self::Marker(error) => error.name(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum CheckpointReplayError {
    #[error("the checkpoint no longer adds up to what the manifest says")]
    Stale,
    #[error(transparent)]
    Marker(#[from] MarkerError),
    #[error(transparent)]
    Projection(#[from] ProjectionError),
    #[error(transparent)]
    Replay(#[from] ReplayError),
}

impl CheckpointReplayError {
    const fn name(&self) -> &'static str {
        match self {
            Self::Stale => "StaleCheckpoint",
            Self::Marker(error) => error.name(),
            Self::Projection(error) => error.name(),
            Self::Replay(error) => error.name(),
        }
    }
}

const fn projection_boundary(position: CommitPosition) -> EventBoundary {
    EventBoundary {
        log_generation: position.log_generation,
        seq: position.through_seq,
        event_id: position.through_event_id,
        event_log_bytes: position.through_event_log_bytes.get(),
        semantic: true,
    }
}

fn trace_checkpoint_fallback(tracer: &Tracer, reason: &str) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "event=session_replay_checkpoint_fallback reason={reason}"
    );
}

async fn load_current_manifest_for_open(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    authority_id: EventIdentifier,
    position: CommitPosition,
) -> Result<OpenManifest, OpenManifestError> {
    let manifest = load_manifest(dir).await?;
    if manifest.id != *session_id
        || manifest.authority_id != authority_id
        || manifest.log_generation != position.log_generation
        || manifest.last_event_seq != position.through_seq
        || manifest.event_log_bytes != position.through_event_log_bytes
    {
        return Err(OpenManifestError::Stale);
    }

    let file = open_marker_file(dir, EVENTS_FILE).await?;
    if file.stat().await.map_err(MarkerError::Host)?.size > position.through_event_log_bytes.get() {
        return Ok(OpenManifest {
            manifest,
            event_file_matches: false,
        });
    }

    let stat = event_stat(file.as_ref(), position.through_event_log_bytes.get()).await?;
    let event_file_matches = !is_manifest_stale(&manifest, &stat);
    Ok(OpenManifest {
        manifest,
        event_file_matches,
    })
}

async fn replay_current_checkpoint(
    dir: &dyn PrivateDirHandle,
    log: &str,
    manifest: &Manifest,
    position: CommitPosition,
) -> Result<CheckpointReplay, CheckpointReplayError> {
    let bytes = read_marker(dir, CHECKPOINT_FILE, CHECKPOINT_MAX_BYTES).await?;
    let text = str::from_utf8(&bytes).map_err(|_| MarkerError::InvalidFormat)?;
    let checkpoint = decode_checkpoint(text)?;
    let checkpoint_position = CommitPosition {
        log_generation: checkpoint.log_generation,
        through_seq: checkpoint.through_seq,
        through_event_id: checkpoint.through_event_id,
        through_event_log_bytes: checkpoint.through_event_log_bytes,
    };
    validate_checkpoint_reference(
        manifest,
        text,
        &checkpoint,
        &projection_boundary(position),
        &projection_boundary(checkpoint_position),
    )?;

    let state = replay_from_checkpoint(log, checkpoint_position, checkpoint.state, position)?;
    if !state_matches_manifest(&state, manifest) {
        return Err(CheckpointReplayError::Stale);
    }
    Ok(CheckpointReplay {
        state,
        through_event_log_bytes: checkpoint_position.through_event_log_bytes,
    })
}

/// The session a directory holds as of `position`.
///
/// Prefers the checkpoint written beside the log, and falls back to replaying
/// the log itself whenever anything written beside it has stopped describing
/// it. Every fallback is traced with the word that caused it, because a session
/// that quietly replays from the first frame every time it opens is a
/// performance problem nobody can see.
///
/// # Errors
///
/// Returns [`MarkerError`] when the log itself cannot be read or does not end
/// the boundary the position names. A manifest or checkpoint that cannot be
/// read is never an error here: it is a reason to read the log instead.
pub async fn load_open_state(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    authority_id: EventIdentifier,
    position: CommitPosition,
    tracer: &Tracer,
) -> Result<OpenState, MarkerError> {
    let candidate = match load_current_manifest_for_open(dir, session_id, authority_id, position).await {
        Ok(candidate) => Some(candidate),
        Err(error) => {
            trace_checkpoint_fallback(tracer, error.name());
            None
        }
    };

    let log = read_log_through(dir, position.through_event_log_bytes).await?;

    let mut checkpoint_failed = false;
    if let Some(candidate) = &candidate {
        if candidate.event_file_matches {
            if candidate.manifest.checkpoint.is_some() {
                match replay_current_checkpoint(dir, &log, &candidate.manifest, position).await {
                    Ok(replayed) => {
                        return Ok(OpenState {
                            state: replayed.state,
                            generation_base_seq: candidate.manifest.generation_base_seq,
                            generation_base_bytes: candidate.manifest.generation_base_bytes,
                            checkpoint: candidate.manifest.checkpoint,
                            projection_status: ProjectionStatus::Current,
                            source: ReplaySource::Checkpoint,
                            tail_bytes: position.through_event_log_bytes.get() - replayed.through_event_log_bytes.get(),
                        });
                    }
                    Err(error) => {
                        checkpoint_failed = true;
                        trace_checkpoint_fallback(tracer, error.name());
                    }
                }
            }
        } else {
            checkpoint_failed = true;
            trace_checkpoint_fallback(tracer, "StaleEventFileFingerprint");
        }
    }

    let state = replay_boundary(&log, position)?;
    if let Some(candidate) = &candidate {
        if state_matches_manifest(&state, &candidate.manifest) {
            return Ok(OpenState {
                state,
                generation_base_seq: candidate.manifest.generation_base_seq,
                generation_base_bytes: candidate.manifest.generation_base_bytes,
                checkpoint: if checkpoint_failed {
                    None
                } else {
                    candidate.manifest.checkpoint
                },
                projection_status: if checkpoint_failed {
                    ProjectionStatus::Stale
                } else {
                    ProjectionStatus::Current
                },
                source: ReplaySource::EventLog,
                tail_bytes: position.through_event_log_bytes.get(),
            });
        }
        trace_checkpoint_fallback(tracer, "ManifestStateMismatch");
    }

    Ok(OpenState {
        state,
        generation_base_seq: position.through_seq,
        generation_base_bytes: position.through_event_log_bytes,
        checkpoint: None,
        projection_status: ProjectionStatus::Stale,
        source: ReplaySource::EventLog,
        tail_bytes: position.through_event_log_bytes.get(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DeleteError {
    #[error(transparent)]
    Marker(#[from] MarkerError),
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
}

/// Why the authority a session was started under could not be settled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthorityResolutionError {
    /// There is a half written authority and this run was not asked to settle it.
    #[error("the session's authority is half written and this run may not settle it")]
    BoundaryUnavailable,
    /// The authority appeared while this run was concluding it had not.
    #[error("it cannot be told whether this session was ever started")]
    StartIndeterminate,
    /// The start never happened, and what it left behind has been swept up.
    #[error("there is no session under that name")]
    NotFound,
    /// What is written beside the log could not be read or is not the runtime's.
    #[error(transparent)]
    Marker(#[from] MarkerError),
    /// Something watching the run stopped it.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
}

impl From<DeleteError> for AuthorityResolutionError {
    fn from(error: DeleteError) -> Self {
        match error {
            DeleteError::Marker(error) => Self::Marker(error),
            DeleteError::Interrupted(error) => Self::Interrupted(error),
        }
    }
}

/// Removes a session's own file and makes the removal durable.
///
/// A file that is not there is a removal that already happened, because every
/// caller here is finishing something a stopped run began.
pub(crate) async fn delete_and_sync(
    dir: &dyn PrivateDirHandle,
    name: &str,
    crash_points: &dyn CrashPoints,
    boundary: Option<Boundary>,
) -> Result<(), DeleteError> {
    match dir.remove_child(&managed_leaf(name)?).await {
        Ok(()) | Err(HostFailureError::NotFound) => {}
        Err(HostFailureError::WrongKind | HostFailureError::Symlink) => {
            return Err(MarkerError::PathUnsafe.into());
        }
        Err(failure) => return Err(MarkerError::Host(failure).into()),
    }
    if let Some(point) = boundary {
        crash_points.at(point)?;
    }
    sync_dir(dir).await?;
    Ok(())
}

pub(crate) async fn sync_dir(dir: &dyn PrivateDirHandle) -> Result<(), MarkerError> {
    dir.sync().await.map_err(MarkerError::Host)
}

pub(crate) async fn validate_authority_target(
    dir: &dyn PrivateDirHandle,
    session_id: &SessionId,
    intent: &AuthorityIntent,
) -> Result<(), AuthorityResolutionError> {
    let marker = load_authority(dir, session_id).await?;
    let expected = match intent.kind {
        AuthorityKind::SessionCreate => AuthoritySource::NativeCreate,
        AuthorityKind::LegacyToV3 => AuthoritySource::LegacyMigration,
    };
    if marker.session_id != intent.session_id || marker.authority_id != intent.authority_id || marker.source != expected
    {
        return Err(MarkerError::InvalidFormat.into());
    }
    validate_live_position(dir, session_id, intent.proposed).await?;
    sync_dir(dir).await?;
    Ok(())
}

/// The authority a session stands under, finishing a half written one first.
///
/// A run that stopped between writing the intent and writing the authority left
/// the directory saying two things at once. This settles it: either the
/// authority is there and the intent is only litter, or it is not and the
/// session was never started at all.
///
/// # Errors
///
/// [`AuthorityResolutionError::BoundaryUnavailable`] when there is an intent and
/// this run was not asked to settle one, [`AuthorityResolutionError::NotFound`]
/// when the start never happened, and
/// [`AuthorityResolutionError::StartIndeterminate`] when the authority appeared
/// while this run was deciding it had not.
pub async fn resolve_authority_intent(
    writable: &WritableSessionDir,
    options: &Options,
) -> Result<AuthorityMarker, AuthorityResolutionError> {
    let dir = writable.store().handle().as_ref();
    let session_id = writable.session_id();

    if !entry_exists(dir, AUTHORITY_INTENT_FILE).await? {
        return Ok(load_authority(dir, session_id).await?);
    }
    if !options.resolve_authority_intent {
        return Err(AuthorityResolutionError::BoundaryUnavailable);
    }

    let intent = load_authority_intent(dir).await?;
    if intent.session_id != *session_id || intent.kind != AuthorityKind::SessionCreate {
        return Err(MarkerError::InvalidFormat.into());
    }

    if !entry_exists(dir, AUTHORITY_FILE).await? {
        sync_dir(dir).await?;
        if entry_exists(dir, AUTHORITY_FILE).await? {
            return Err(AuthorityResolutionError::StartIndeterminate);
        }
        delete_and_sync(dir, AUTHORITY_INTENT_FILE, options.crash_points.as_ref(), None).await?;
        return Err(AuthorityResolutionError::NotFound);
    }

    validate_authority_target(dir, session_id, &intent).await?;
    let marker = load_authority(dir, session_id).await?;
    delete_and_sync(dir, AUTHORITY_INTENT_FILE, options.crash_points.as_ref(), None).await?;
    Ok(marker)
}

/// Why the commit a session was publishing could not be settled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PublicationResolutionError {
    #[error("it cannot be told whether the session's last commit was published")]
    /// What the directory says and what the log says cannot be reconciled.
    CommitIndeterminate,
    /// What is written beside the log could not be read or is not the runtime's.
    #[error(transparent)]
    Marker(#[from] MarkerError),
    /// Something watching the run stopped it.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
    /// The session directory could not be written.
    #[error("the session directory could not be written: {0}")]
    Unavailable(#[from] DurableError),
}

impl From<DeleteError> for PublicationResolutionError {
    fn from(error: DeleteError) -> Self {
        match error {
            DeleteError::Marker(error) => Self::Marker(error),
            DeleteError::Interrupted(error) => Self::Interrupted(error),
        }
    }
}

impl From<ReplayError> for PublicationResolutionError {
    fn from(error: ReplayError) -> Self {
        Self::Marker(error.into())
    }
}

async fn open_log_for_write(dir: &dyn PrivateDirHandle) -> Result<Box<dyn PrivateFileHandle>, MarkerError> {
    let file = match dir.open_existing_child_file(&managed_leaf(EVENTS_FILE)?).await {
        Ok(Some(file)) => file,
        Ok(None) => return Err(MarkerError::NotFound),
        Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
            return Err(MarkerError::PathUnsafe);
        }
        Err(failure) => return Err(MarkerError::Host(failure)),
    };
    if !file.stat().await.map_err(MarkerError::Host)?.is_lone_file() {
        return Err(MarkerError::PathUnsafe);
    }
    Ok(file)
}

/// Whether the log still holds `position`, without refusing when it does not.
async fn recovery_validation(
    log: &dyn PrivateFileHandle,
    position: CommitPosition,
) -> Result<RecoveryValidation, MarkerError> {
    let Ok(wanted) = usize::try_from(position.through_event_log_bytes.get()) else {
        return Ok(RecoveryValidation::Invalid);
    };
    let bytes = log.read_range(0, wanted).await.map_err(MarkerError::Host)?;
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(RecoveryValidation::Invalid);
    };
    Ok(validate_commit_position_for_recovery(&text, position)?)
}

async fn require_valid_recovery_position(
    log: &dyn PrivateFileHandle,
    position: CommitPosition,
) -> Result<(), MarkerError> {
    match recovery_validation(log, position).await? {
        RecoveryValidation::Valid => Ok(()),
        RecoveryValidation::Invalid => Err(MarkerError::InvalidFormat),
    }
}

pub(crate) async fn rollback_tail(log: &mut dyn PrivateFileHandle, prior: CommitPosition) -> Result<(), MarkerError> {
    log.set_length(prior.through_event_log_bytes.get())
        .await
        .map_err(MarkerError::Host)?;
    log.sync().await.map_err(MarkerError::Host)
}

/// Cuts the log back to `prior` and makes that the boundary it stands at.
pub(crate) async fn rollback_publication_to_prior(
    writable: &WritableSessionDir,
    log: &mut dyn PrivateFileHandle,
    prior: CommitPosition,
    options: &Options,
) -> Result<(), PublicationResolutionError> {
    let store = writable.store();
    let dir = store.handle().as_ref();
    let watermark = DecodedWatermark {
        session_id: writable.session_id().clone(),
        position: prior,
    };
    let bytes = watermark.encode().map_err(|_| MarkerError::InvalidFormat)?;
    let name = managed_leaf(&watermark_name(prior.log_generation))?;

    rollback_tail(log, prior).await?;
    store.replace(&name, bytes.as_bytes()).await?;
    validate_live_position(dir, writable.session_id(), prior).await?;
    if entry_exists(dir, PUBLICATION_INTENT_FILE).await? {
        delete_and_sync(dir, PUBLICATION_INTENT_FILE, options.crash_points.as_ref(), None).await?;
    }
    Ok(())
}

async fn truncate_to_prior(log: &mut dyn PrivateFileHandle, prior: CommitPosition) -> Result<(), MarkerError> {
    let length = log.stat().await.map_err(MarkerError::Host)?.size;
    if length < prior.through_event_log_bytes.get() {
        return Err(MarkerError::InvalidFormat);
    }
    if length > prior.through_event_log_bytes.get() {
        rollback_tail(log, prior).await?;
    }
    Ok(())
}

/// Where the log stands, finishing a commit that was half published first.
///
/// A run that stopped between writing what it was about to publish and
/// publishing it left the directory holding two answers. This picks the one the
/// log itself supports, cutting the log back to the earlier boundary when the
/// later one never landed, and sweeps the record of the attempt away.
///
/// # Errors
///
/// [`PublicationResolutionError::CommitIndeterminate`] when the log stands
/// somewhere neither boundary names, and [`MarkerError`] when what is written
/// beside the log cannot be read.
pub async fn resolve_publication_intent(
    writable: &WritableSessionDir,
    options: &Options,
    tracer: &Tracer,
) -> Result<CommitPosition, PublicationResolutionError> {
    let store = writable.store().clone();
    let dir = store.handle().as_ref();
    let session_id = writable.session_id();

    if !entry_exists(dir, PUBLICATION_INTENT_FILE).await? {
        return Ok(load_current_position(dir, session_id).await?);
    }
    let intent = load_publication_intent(dir).await?;
    if intent.session_id != *session_id {
        return Err(MarkerError::InvalidFormat.into());
    }

    let generation = live_generation(dir).await?;
    let chosen = match intent.kind {
        PublicationKind::WatermarkAdvance => {
            if generation != intent.prior.log_generation || generation != intent.proposed.log_generation {
                return Err(PublicationResolutionError::CommitIndeterminate);
            }
            let mut log = open_log_for_write(dir).await?;
            let current = load_watermark_position(dir, session_id, generation).await?;
            if current == intent.proposed {
                options.crash_points.at(Boundary::BeforeRecoveryProposedValidation)?;
                match recovery_validation(log.as_ref(), intent.proposed).await? {
                    RecoveryValidation::Valid => intent.proposed,
                    RecoveryValidation::Invalid => {
                        options.crash_points.at(Boundary::BeforeRecoveryPriorValidation)?;
                        require_valid_recovery_position(log.as_ref(), intent.prior).await?;
                        trace_log!(
                            tracer,
                            TRACE_SCOPE,
                            "event=publication_recovery_rollback reason=invalid_proposed proposed_seq={} proposed_bytes={} prior_seq={} prior_bytes={}",
                            intent.proposed.through_seq,
                            intent.proposed.through_event_log_bytes,
                            intent.prior.through_seq,
                            intent.prior.through_event_log_bytes
                        );
                        rollback_publication_to_prior(writable, log.as_mut(), intent.prior, options).await?;
                        return Ok(intent.prior);
                    }
                }
            } else if current == intent.prior {
                options.crash_points.at(Boundary::BeforeRecoveryPriorValidation)?;
                require_valid_recovery_position(log.as_ref(), intent.prior).await?;
                truncate_to_prior(log.as_mut(), intent.prior).await?;
                require_valid_recovery_position(log.as_ref(), intent.prior).await?;
                intent.prior
            } else {
                return Err(PublicationResolutionError::CommitIndeterminate);
            }
        }
        PublicationKind::LogGenerationReplace => {
            if generation == intent.proposed.log_generation {
                validate_live_position(dir, session_id, intent.proposed).await?;
                intent.proposed
            } else if generation == intent.prior.log_generation {
                let mut log = open_log_for_write(dir).await?;
                let current = load_and_validate_watermark(dir, session_id, generation).await.ok();
                if current != Some(intent.prior) {
                    return Err(PublicationResolutionError::CommitIndeterminate);
                }
                truncate_to_prior(log.as_mut(), intent.prior).await?;
                validate_commit_position(dir, session_id, intent.prior).await?;
                intent.prior
            } else {
                return Err(PublicationResolutionError::CommitIndeterminate);
            }
        }
    };

    sync_dir(dir).await?;
    delete_and_sync(dir, PUBLICATION_INTENT_FILE, options.crash_points.as_ref(), None).await?;
    Ok(chosen)
}

/// What a commit is about to move a session to.
///
/// Nothing ever picks one of them without the rest, so they travel together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPreparation {
    /// The session the commit belongs to.
    pub session_id: SessionId,
    /// Where the session stood before this commit.
    pub previous_workspace_root: WorkspaceRoot,
    /// Where the session stands once this commit lands.
    pub next_workspace_root: WorkspaceRoot,
    /// How long the side effect may wait for the commit lock.
    pub commit_lock_deadline: Duration,
}

/// Why something riding along with a commit could not be carried out.
///
/// The word is the whole of what a caller does with it, so the word is what this carries.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the commit's side effect failed: {name}")]
pub struct CommitLifecycleError {
    name: String,
}

impl CommitLifecycleError {
    /// A refusal a trace line will spell as `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }

    /// The word a trace line uses for this refusal.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Something kept in step with a session's commits.
///
/// A commit that has been prepared is either published or aborted, never both and never
/// neither.
#[async_trait::async_trait]
pub trait CommitLifecycle: Send + Sync {
    /// Readies whatever the commit is about to disturb.
    ///
    /// A commit whose preparation fails does not happen.
    ///
    /// # Errors
    ///
    /// Returns [`CommitLifecycleError`] when the side effect cannot be readied.
    async fn prepare(&mut self, commit: &CommitPreparation) -> Result<(), CommitLifecycleError> {
        let _ = commit;
        Ok(())
    }

    /// Whether what this keeps in step already names `session_id` in
    /// `workspace_root`, so a commit that only keeps the session's books can
    /// leave it be. Saying `false` is always safe: the commit then carries it.
    async fn already_names(&self, session_id: &SessionId, workspace_root: &WorkspaceRoot) -> bool {
        let _ = (session_id, workspace_root);
        false
    }

    /// Readies the side effect under this operation's cancellation domain.
    ///
    /// # Errors
    ///
    /// Returns [`CommitLifecycleError`] when the side effect cannot be readied.
    async fn prepare_with_cancel(
        &mut self,
        commit: &CommitPreparation,
        cancel: &CancelToken,
    ) -> Result<(), CommitLifecycleError> {
        let _ = cancel;
        self.prepare(commit).await
    }

    /// Carries the landed commit through to whatever was readied for it.
    ///
    /// # Errors
    ///
    /// Returns [`CommitLifecycleError`] when the side effect could not be
    /// carried out. The commit has already landed by then, so the caller
    /// records the failure and carries on.
    async fn publish(&mut self, state: &DurableSessionState) -> Result<(), CommitLifecycleError> {
        let _ = state;
        Ok(())
    }

    /// Puts back whatever `prepare` disturbed, for a commit that did not land.
    fn abort(&mut self) {}
}

/// Whether two sessions would be written down as exactly the same bytes.
///
/// A commit compares what it is about to write with what is already there, and
/// the record is the only thing either side can be held to: two sessions that
/// encode alike are the same session as far as anything reading the log is
/// concerned.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when either session contradicts
/// itself, which is what encoding one refuses to do.
pub fn durable_states_equal(
    first: &DurableSessionState,
    second: &DurableSessionState,
) -> Result<bool, SessionFormatError> {
    let mut written = String::new();
    let first_summary = encode_state(&mut written, first)?;
    written.clear();
    let second_summary = encode_state(&mut written, second)?;
    Ok(first_summary.encoded_bytes == second_summary.encoded_bytes && first_summary.digest == second_summary.digest)
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "log_open_tests.rs"]
mod open_tests;
