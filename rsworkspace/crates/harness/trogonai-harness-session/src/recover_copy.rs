//! Building a whole second session out of one whose watermark cannot be read.
//!
//! A session whose watermark says nothing believable still has a manifest, and
//! the manifest names one exact boundary. Recovery reads the session as of that
//! boundary and writes it out again under a new name, leaving the damaged one
//! exactly as it was found. Nothing here repairs anything in place: the person
//! is given a second session that stands up to being read back, and keeps the
//! first to do what they like with.
//!
//! The new session is assembled in [`crate::recovery_staging`] and moved into
//! the sessions directory in one rename, so a recovery that stops halfway never
//! offers a half-written session back to anybody.

use crate::constants::RECOVER_COPY_COPY_CHUNK_BYTES as COPY_CHUNK_BYTES;
use crate::constants::RECOVER_COPY_TRACE_SCOPE as TRACE_SCOPE;
use crate::constants::{RECOVERABLE_SCHEMA_VERSION, RECOVERED_SESSION_ID_ATTEMPTS};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{DurableError, trace_log};
use trogonai_harness_images::{CaptureBudget, SnapshotDirectory, SnapshotUnavailableError};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::id::SessionId;
use trogonai_harness_types::{
    ArtifactHandle, CommandOutputReplay, CommandOutputReplayDescriptor, ContentHash, UnixMillis,
};

use crate::authority::{
    AuthorityClassification, AuthorityError, classify_authority, manifest_schema_version, read_optional_session_file,
};
use crate::child_store::{ChildStoreError, ManagedChildKind, ManagedFile, ManagedName, Mode, SessionChildCapability};
use crate::conversation_recovery::classify_conversation_recovery;
use crate::conversation_storage::{load_conversation_recovery_state, read_conversation_metadata};
use crate::durable_state::{DurableHistory, DurableSessionState};
use crate::event_log::ReplacementReason;
use crate::latest_publish::{HeldCommitWait, publish_recovered_latest_pointer};
use crate::layout::{self, generate_session_id, recovered_session_id};
use crate::log::{
    Boundary, BoundaryRecoveryError, FailedTailDisposition, MarkerError, Options, SessionOpenError,
    durable_states_equal, open_session_dir, recover_manifest_boundary, session_leaf,
};
use crate::log_markers::{MANIFEST_FILE, OpenMode};
use crate::own_names::fixed_leaf;
use crate::pristine::PristineDiscardDisposition;
use crate::projection::MANIFEST_MAX_BYTES;
use crate::recovery_staging::{RecoveryPromotionStatus, RecoveryStaging, RecoveryStagingError};
use crate::resume::Rebind;
use crate::start::StartError;
use crate::store::{IMAGE_DIR, SessionStore, resolve_snapshot_locators};
use crate::store_types::{ResumeOptions, SessionRecoveryResult, SessionRecoveryStatus};
use crate::stored_session::SessionFormatError;
use crate::writable::{ChildCapabilityUnavailableError, SessionHost, SessionResumeError, WritableSession};

/// Separates damaged recovery artifacts from operational read failures.
fn recovery_artifact_read_error(error: ChildStoreError) -> SessionRecoveryError {
    match error {
        ChildStoreError::NotFound => SessionRecoveryError::BoundaryInvalid,
        other => SessionRecoveryError::from(other),
    }
}

/// Why a session could not be recovered into a second one.
#[derive(Debug, thiserror::Error)]
pub enum SessionRecoveryError {
    /// The session was written by a runtime whose sessions this one cannot recover.
    #[error("only a session written under the current schema can be recovered")]
    RequiresCurrentSchema,
    /// The session was written under a schema this runtime does not read at all.
    #[error("the session was written under a schema this trogonai does not read")]
    UnsupportedSchema,
    /// What the session says about itself is not something a recovery can use.
    #[error("what the session says about itself cannot be recovered from")]
    BoundaryInvalid,
    /// Something was written and the runtime cannot say whether it is the whole of it.
    #[error("the recovered session may or may not be whole")]
    Indeterminate,
    /// The watermark stands, so there is nothing to recover.
    #[error("the session's watermark already stands")]
    NotNeeded,
    /// This run does not hold the session, so it may not read past its log.
    #[error("this run does not hold the session")]
    SessionBusy,
    /// An authority is half-written, so nobody may read past it yet.
    #[error("the session's authority is being written and cannot be read past yet")]
    AuthorityBoundaryUnavailable,
    /// Nobody can settle the commit boundary right now.
    #[error("the session's commit boundary cannot be settled right now")]
    CommitBoundaryUnavailable,
    /// The caller stopped waiting for the commit boundary.
    #[error("the wait for the session's commit boundary was stopped")]
    CommitLockCancelled,
    /// The session's directory would not open.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// The session would not be taken up for writing.
    #[error(transparent)]
    Resume(#[from] SessionResumeError),
    /// Who owns the session could not be told.
    #[error(transparent)]
    Authority(#[from] AuthorityError),
    /// The staging directory would not be held.
    #[error(transparent)]
    Staging(#[from] RecoveryStagingError),
    /// The session being written would not be brought into being.
    #[error(transparent)]
    Start(#[from] StartError),
    /// Something beside the log would not be copied.
    #[error(transparent)]
    ChildStore(#[from] ChildStoreError),
    /// The session being written no longer holds what is beside its log.
    #[error(transparent)]
    ChildCapability(#[from] ChildCapabilityUnavailableError),
    /// A recovered turn does not encode back into something comparable.
    #[error(transparent)]
    Format(#[from] SessionFormatError),
    /// The host could not be relied on.
    #[error(transparent)]
    Unavailable(#[from] DurableError),
}

impl From<crate::conversation_recovery::ConversationRecoveryError> for SessionRecoveryError {
    fn from(error: crate::conversation_recovery::ConversationRecoveryError) -> Self {
        match error {
            crate::conversation_recovery::ConversationRecoveryError::NotNeeded => Self::NotNeeded,
            crate::conversation_recovery::ConversationRecoveryError::BoundaryInvalid => Self::BoundaryInvalid,
            crate::conversation_recovery::ConversationRecoveryError::History(_)
            | crate::conversation_recovery::ConversationRecoveryError::Open(_) => Self::BoundaryInvalid,
        }
    }
}

impl From<BoundaryRecoveryError> for SessionRecoveryError {
    fn from(error: BoundaryRecoveryError) -> Self {
        match error {
            BoundaryRecoveryError::SessionBusy => Self::SessionBusy,
            BoundaryRecoveryError::RecoveryNotNeeded => Self::NotNeeded,
            BoundaryRecoveryError::CommitBoundaryUnavailable
            | BoundaryRecoveryError::Marker(MarkerError::CommitBoundaryUnavailable) => Self::CommitBoundaryUnavailable,
            BoundaryRecoveryError::CommitLockCancelled => Self::CommitLockCancelled,
            BoundaryRecoveryError::Unavailable(error) => Self::Unavailable(error),
            BoundaryRecoveryError::Marker(MarkerError::UnsupportedSchema) => Self::UnsupportedSchema,
            BoundaryRecoveryError::Marker(MarkerError::AuthorityBoundaryUnavailable) => {
                Self::AuthorityBoundaryUnavailable
            }
            BoundaryRecoveryError::Marker(MarkerError::PathUnsafe) => Self::Open(SessionOpenError::PathUnsafe),
            BoundaryRecoveryError::Marker(_) => Self::BoundaryInvalid,
        }
    }
}

/// One of the files a session keeps beside its log, and how it is named.
///
/// All three ask `artifact_digest` the same question and differ only in the suffix they pass
/// it, and which suffix a file has is a fact about which branch of the child store it sits in.
/// That is this crate's own fact, so it is spelled here once rather than reached for across
/// three crates this one cannot depend on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveredArtifact {
    /// Tool output too large to keep in the log.
    ToolResult,
    /// The framed output of a command, kept so it can be shown again.
    CommandReplay,
    /// The log a command wrote.
    CommandLog,
}

impl RecoveredArtifact {
    /// The branch of the child store this kind of file is filed in.
    #[must_use]
    pub const fn kind(self) -> ManagedChildKind {
        match self {
            Self::ToolResult => ManagedChildKind::ToolResults,
            Self::CommandReplay | Self::CommandLog => ManagedChildKind::CommandArtifacts,
        }
    }

    /// What every file of this kind is named with.
    #[must_use]
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::ToolResult => ".txt",
            Self::CommandReplay => ".bin",
            Self::CommandLog => ".log",
        }
    }

    /// Whether `handle` is named after the bytes it holds at all.
    #[must_use]
    pub fn seals_own_bytes(self, handle: &str) -> bool {
        ArtifactHandle::new(handle, self.suffix()).is_ok_and(|handle| handle.digest_hex().is_some())
    }

    /// Whether `handle` is named after exactly these bytes.
    #[must_use]
    pub fn names_bytes(self, handle: &str, digest: &ContentHash) -> bool {
        ArtifactHandle::new(handle, self.suffix()).is_ok_and(|handle| handle.matches_digest(digest))
    }
}

/// Whatever gives a recovered session its own copies of the images it refers to.
///
/// Two sessions cannot share one snapshot file, so every image a recovered turn
/// carries is copied into the new session's own directory and checked against
/// the digest recorded with it. Both halves of that need a filesystem, which
/// neither this crate nor [`trogonai_harness_images`] has, so the copier arrives from whoever
/// asked for the recovery.
///
/// The directory is handed to the copy rather than baked into the implementor,
/// for the same reason [`crate::resume::LegacyImageRepair`] takes one: which
/// session is being written is not known until the recovery is under way.
pub trait RecoveredSnapshots {
    /// Copies `attachment`'s snapshot into `images_dir`, keeping its id.
    ///
    /// # Errors
    ///
    /// [`SnapshotUnavailableError`] when the source cannot be read back and
    /// verified, which abandons the whole recovery.
    fn copy(
        &self,
        images_dir: &Path,
        attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError>;
}

/// Whatever reads a copied command replay back to prove its frames are whole.
///
/// A copy that matches the source byte for byte can still be a spool that was never finished
/// being written, and the frame format belongs to the crate that writes it rather than to this
/// one.
#[async_trait::async_trait]
pub trait RecoveredReplay: Send + Sync {
    /// Whether the framed output `descriptor` names reads through end to end.
    async fn reads_through(
        &self,
        target: &mut SessionChildCapability,
        descriptor: &CommandOutputReplayDescriptor,
    ) -> bool;
}

/// What a recovery needs that this crate cannot reach for itself.
///
/// The two seams are never chosen apart: a recovery either has a filesystem
/// under it or it does not.
pub struct RecoverySupport<'support> {
    /// Gives the recovered session its own copies of the images it refers to.
    pub snapshots: &'support dyn RecoveredSnapshots,
    /// Reads a copied command replay back to prove its frames are whole.
    pub replay: &'support dyn RecoveredReplay,
}

impl std::fmt::Debug for RecoverySupport<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RecoverySupport").finish_non_exhaustive()
    }
}

impl SessionStore {
    /// Writes a second session out of one whose watermark cannot be believed.
    ///
    /// The session that was read is left exactly as it was found. What comes
    /// back names both sessions and says how much of the new one the runtime can vouch
    /// for: a recovery that got all the way through and read itself back says
    /// so, one whose artifacts could not all be authenticated says that, and one
    /// that reached a point where the runtime cannot tell what is on disk says only that.
    ///
    /// # Errors
    ///
    /// See [`SessionRecoveryError`].
    pub async fn recover_session_copy(
        &self,
        session_id: &SessionId,
        options: &Options,
        support: &RecoverySupport<'_>,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<SessionRecoveryResult, SessionRecoveryError> {
        let readonly = PrivateStore::new(self.open_session_dir(session_id).await?);
        if read_conversation_metadata(&readonly)
            .await
            .map_err(|_| SessionRecoveryError::BoundaryInvalid)?
            .is_some_and(|metadata| metadata.needs_logical_reader())
        {
            return Err(SessionRecoveryError::BoundaryInvalid);
        }
        let source = self
            .root()
            .open_writable_session_dir(session_id, options.session_lock_deadline, host)
            .await?;
        let source_dir = source.store().handle().clone();
        let metadata = read_conversation_metadata(source.store())
            .await
            .map_err(|_| SessionRecoveryError::BoundaryInvalid)?;
        let mut recovered = if let Some(current) = metadata.as_ref() {
            if &current.id != session_id {
                return Err(SessionRecoveryError::BoundaryInvalid);
            }
            if current.subagent_child {
                return Err(SessionRecoveryError::Open(SessionOpenError::NotFound));
            }
            let recovery = match classify_conversation_recovery(source.store()).await {
                Ok(recovery) => recovery,
                Err(crate::conversation_recovery::ConversationRecoveryError::NotNeeded) => {
                    let _ = self
                        .load_read_only(session_id, &ResumeOptions::default(), host)
                        .await
                        .map_err(|_| SessionRecoveryError::NotNeeded)?;
                    return Err(SessionRecoveryError::NotNeeded);
                }
                Err(error) => return Err(error.into()),
            };
            load_conversation_recovery_state(source.store(), session_id, recovery.boundary)
                .await
                .map_err(|_| SessionRecoveryError::BoundaryInvalid)?
        } else {
            if classify_authority(source_dir.as_ref(), session_id).await? != AuthorityClassification::SchemaV3 {
                return Err(SessionRecoveryError::RequiresCurrentSchema);
            }
            let manifest = read_optional_session_file(source_dir.as_ref(), MANIFEST_FILE, MANIFEST_MAX_BYTES)
                .await
                .map_err(|_| SessionRecoveryError::BoundaryInvalid)?
                .ok_or(SessionRecoveryError::BoundaryInvalid)?;
            let schema = manifest_schema_version(&manifest).map_err(|_| SessionRecoveryError::BoundaryInvalid)?;
            if schema != RECOVERABLE_SCHEMA_VERSION {
                return Err(SessionRecoveryError::UnsupportedSchema);
            }
            recover_manifest_boundary(&source, options, host.clock.as_ref(), host.timer, host.cancel).await?
        };
        resolve_snapshot_locators(recovered.history.turns_mut(), self.root().display_root(), session_id)?;
        let mut source_children = SessionChildCapability::init(
            source_dir,
            layout::session_dir(self.root().display_root(), session_id)
                .to_string_lossy()
                .into_owned(),
            Mode::ReadOnly,
        )
        .await?;

        let source_id = recovered.id.clone();
        recovered.updated_at = recovered_updated_at(recovered.updated_at, host.clock.now());

        let staging_lock = self
            .acquire_recovery_staging_lock(options.session_lock_deadline, host)
            .await?;
        let staging = RecoveryStaging::open(self).await?;
        staging.clean_abandoned(host.tracer).await?;
        // The source stays locked for the whole loop, so no other recovery of it can claim one of
        // its derived names between the look and the rename.
        let names = (0..RECOVERED_SESSION_ID_ATTEMPTS)
            .map(|attempt| recovered_session_id(&source_id, attempt))
            .chain(std::iter::once_with(|| {
                generate_session_id(host.clock.as_ref(), host.entropy)
            }));
        let mut outcome = Ok(None);
        for recovered_id in names {
            let mut attempt = recovered.clone();
            attempt.id = recovered_id.clone();
            let initial = recovery_initial_state(&attempt);
            outcome = self
                .write_recovered_session(
                    Recovering {
                        staging: &staging,
                        source_children: &mut source_children,
                        recovered: &mut attempt,
                        initial,
                        source_id: &source_id,
                        recovered_id: &recovered_id,
                    },
                    options,
                    support,
                    wait,
                    host,
                )
                .await;
            if !matches!(outcome, Ok(None)) {
                break;
            }
        }
        staging.close(host.tracer).await;
        staging_lock.release();
        outcome?.ok_or_else(|| {
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "event=session_recovery_target_indeterminate stage=name"
            );
            SessionRecoveryError::Indeterminate
        })
    }

    /// Everything a recovery does once it holds the staging directory.
    ///
    /// A staged session is thrown away by an `async` call, which cannot be a drop, so the whole
    /// of it is one call whose caller closes the staging directory whatever happens. `None` means
    /// the name is held by a session that is not this recovery's untouched copy, and the staged
    /// session was thrown away so the caller can try the next name.
    async fn write_recovered_session(
        &self,
        recovering: Recovering<'_>,
        options: &Options,
        support: &RecoverySupport<'_>,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<Option<SessionRecoveryResult>, SessionRecoveryError> {
        let Recovering {
            staging,
            source_children,
            recovered,
            initial,
            source_id,
            recovered_id,
        } = recovering;
        let mut target = staging.start_session(initial, options, host).await?;
        let staged_images = image_snapshot_storage_dir(staging.root().display_root(), recovered_id);
        let target_images = image_snapshot_storage_dir(self.root().display_root(), recovered_id);

        let staged = async {
            copy_recovered_image_snapshots(&mut recovered.history, &staged_images, support.snapshots)?;
            rebase_recovered_image_snapshots(&mut recovered.history, &staged_images, &target_images)?;
            let unverified = copy_recovered_managed_children(
                &recovered.history,
                source_children,
                target.child_capability()?,
                support.replay,
            )
            .await?;
            Ok(unverified)
        }
        .await;
        let unverified_artifacts = match staged {
            Ok(unverified) => unverified,
            Err(error) => {
                discard_staged(staging, target, host).await;
                return Err(error);
            }
        };

        match self
            .settle_recovered_session(&mut target, recovered, options, host)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                discard_staged(staging, target, host).await;
                return Err(SessionRecoveryError::Indeterminate);
            }
            Err(error) => {
                discard_staged(staging, target, host).await;
                return Err(error);
            }
        }

        let (promotion, target) = match self.recovered_name(recovered_id, recovered, host).await {
            RecoveredName::Vacant => match staging.promote(self, recovered_id).await {
                Ok(promotion) => (promotion, Some(target)),
                Err(error) => {
                    let error = error.name();
                    trace_log!(
                        host.tracer,
                        TRACE_SCOPE,
                        "event=session_recovery_target_promotion_failed err={error}"
                    );
                    discard_staged(staging, target, host).await;
                    return Err(SessionRecoveryError::Indeterminate);
                }
            },
            RecoveredName::Untouched(updated_at) => {
                // An earlier run moved this very copy into place and stopped before pointing at
                // it. Nothing is deleted or overwritten: the staged twin goes, the copy is taken up.
                trace_log!(host.tracer, TRACE_SCOPE, "event=session_recovery_target_reused");
                discard_staged(staging, target, host).await;
                recovered.updated_at = updated_at;
                (RecoveryPromotionStatus::Promoted, None)
            }
            RecoveredName::Taken => {
                trace_log!(host.tracer, TRACE_SCOPE, "event=session_recovery_target_name_taken");
                discard_staged(staging, target, host).await;
                return Ok(None);
            }
        };
        let mut result = SessionRecoveryResult {
            source_session_id: source_id.clone(),
            recovered_session_id: recovered_id.clone(),
            history_len: recovered.history.turns().len(),
            status: SessionRecoveryStatus::Indeterminate,
        };
        if promotion == RecoveryPromotionStatus::Indeterminate {
            return Ok(Some(result));
        }

        options
            .crash_points
            .at(Boundary::BeforeRecoveryLatestPublication)
            .map_err(|_| SessionRecoveryError::Indeterminate)?;
        if publish_recovered_latest_pointer(self, recovered, source_id, wait, host)
            .await
            .is_err()
        {
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "event=session_recovery_target_indeterminate stage=latest"
            );
            return Ok(Some(result));
        }
        drop(target);

        let Ok(verified) = self
            .resume_exact_for_write(
                recovered_id,
                Rebind::Refused,
                &ResumeOptions::default(),
                wait,
                &crate::resume::NoImageRepair,
                host,
            )
            .await
        else {
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "event=session_recovery_target_indeterminate stage=verify"
            );
            return Ok(Some(result));
        };
        if !durable_states_equal(verified.state(), recovered)? {
            return Ok(Some(result));
        }
        result.status = if unverified_artifacts {
            SessionRecoveryStatus::RecoveredWithUnverifiedArtifacts
        } else {
            SessionRecoveryStatus::Recovered
        };
        Ok(Some(result))
    }

    /// Who holds the name a recovered session is about to be moved in under.
    ///
    /// A copy counts as this recovery's own only when [`is_recovery_of`] says so of what was just
    /// staged: anything a person has written to it since makes it theirs, and a copy whose image
    /// files no longer hold the recorded bytes is left alone for a fresh one under the next name.
    /// Whatever cannot be read, or cannot be told apart, is treated as theirs too, so the worst a
    /// wrong answer here costs is one more copy, never a lost one.
    async fn recovered_name(
        &self,
        recovered_id: &SessionId,
        recovered: &DurableSessionState,
        host: &SessionHost<'_>,
    ) -> RecoveredName {
        let (Ok(sessions), Ok(leaf)) = (self.root().require(), session_leaf(recovered_id.as_str())) else {
            return RecoveredName::Taken;
        };
        match sessions.handle().stat_child(&leaf).await {
            Ok(None) => return RecoveredName::Vacant,
            Ok(Some(_)) => {}
            Err(_) => return RecoveredName::Taken,
        }
        let Ok(existing) = self.load_read_only(recovered_id, &ResumeOptions::default(), host).await else {
            return RecoveredName::Taken;
        };
        if is_recovery_of(recovered, recovered_id, &existing, sessions, self.root().display_root()).await {
            return RecoveredName::Untouched(existing.updated_at);
        }
        RecoveredName::Taken
    }

    /// Writes the recovered session down and checks it still stands.
    ///
    /// Here a `false` answer means the same thing every time: throw the staged session away.
    async fn settle_recovered_session(
        &self,
        target: &mut WritableSession,
        recovered: &DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<bool, SessionRecoveryError> {
        if let Err(error) = target
            .commit_state_replacement(
                recovered.clone(),
                ReplacementReason::Recovery,
                FailedTailDisposition::RollbackBeforeAdapterContinue,
                options,
                host,
            )
            .await
        {
            let error = error.name();
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "event=session_recovery_target_indeterminate stage=commit err={error}"
            );
            target.require_namespace_confirmation();
            if target.validate_resume_boundary(options, host).await.is_err() {
                return Ok(false);
            }
        }
        if !durable_states_equal(target.state(), recovered)? {
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "event=session_recovery_target_indeterminate stage=compare"
            );
            return Ok(false);
        }
        if let Err(error) = target.validate_resume_boundary(options, host).await {
            let error = error.name();
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "event=session_recovery_target_indeterminate stage=validate err={error}"
            );
            return Ok(false);
        }
        Ok(true)
    }
}

/// Whether `copy` reads back as what a recovery of the source writes under `name`.
///
/// The one rule for a copy an earlier recovery left: a recovery takes it up, and `doctor` reports
/// it, only when this holds. The states are equal except for when the copy was written, which is
/// its own, and where its image files sit: `doctor` judges a source whose images have not been
/// moved, so an image's file is judged by the bytes the copy holds rather than by its path.
pub(crate) async fn is_recovery_of(
    recovered: &DurableSessionState,
    name: &SessionId,
    copy: &DurableSessionState,
    sessions: &PrivateStore,
    sessions_dir: &Path,
) -> bool {
    let mut expected = recovered.clone();
    expected.id = name.clone();
    expected.updated_at = copy.updated_at;
    let mut compared = copy.clone();
    forget_image_paths(&mut expected);
    forget_image_paths(&mut compared);
    durable_states_equal(&compared, &expected).unwrap_or(false) && images_hold(sessions, sessions_dir, copy).await
}

/// Keeps only that an image has a file, not where it is.
fn forget_image_paths(state: &mut DurableSessionState) {
    for turn in state.history.turns_mut() {
        let Some(user) = turn.user_mut() else {
            continue;
        };
        for image in &mut user.images {
            if let Some(path) = image.snapshot_path.as_mut() {
                IMAGE_DIR.clone_into(path);
            }
        }
    }
}

/// Whether every image `copy` records has, in the copy's own directory, the bytes it records.
async fn images_hold(sessions: &PrivateStore, sessions_dir: &Path, copy: &DurableSessionState) -> bool {
    let images: Vec<_> = copy
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::user)
        .flat_map(|user| &user.images)
        .filter(|image| image.snapshot_path.is_some())
        .collect();
    if images.is_empty() {
        return true;
    }
    let Some(directory) = image_directory(sessions, sessions_dir, &copy.id).await else {
        return false;
    };
    for image in images {
        if directory
            .load_verified(image, &CaptureBudget::unbounded())
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

/// The images directory of one session, opened without creating anything.
async fn image_directory(sessions: &PrivateStore, sessions_dir: &Path, id: &SessionId) -> Option<SnapshotDirectory> {
    let session = open_session_dir(sessions.handle().as_ref(), id, OpenMode::ReadOnly)
        .await
        .ok()?;
    let images = session.open_child_dir(&fixed_leaf(IMAGE_DIR)).await.ok()??;
    Some(SnapshotDirectory::new(
        images,
        image_snapshot_storage_dir(sessions_dir, id),
    ))
}

/// What sits under the name a recovered session is about to be moved in under.
enum RecoveredName {
    /// Nothing: the staged session is moved in.
    Vacant,
    /// An earlier run's copy of the same source, unwritten since, last dated as given.
    Untouched(UnixMillis),
    /// A session that is not this recovery's to take up.
    Taken,
}

/// One recovery, from the moment the staging directory is held.
///
/// Everything here travels together for exactly as long as the staging
/// directory is open, and none of it is ever chosen apart from the rest.
struct Recovering<'a> {
    /// The directory the new session is assembled in.
    staging: &'a RecoveryStaging,
    /// What sits beside the damaged session's log.
    source_children: &'a mut SessionChildCapability,
    /// The whole of what was read, as it will be written again.
    recovered: &'a mut DurableSessionState,
    /// What the new session is before anything is written into it.
    initial: DurableSessionState,
    /// The damaged session that was read.
    source_id: &'a SessionId,
    /// The new session being written.
    recovered_id: &'a SessionId,
}

/// Throws away a staged session, saying so when it would not go.
async fn discard_staged(staging: &RecoveryStaging, target: WritableSession, host: &SessionHost<'_>) {
    let disposition = staging.discard(target, host.tracer).await;
    if disposition != PristineDiscardDisposition::Discarded {
        let disposition = disposition.label();
        trace_log!(
            host.tracer,
            TRACE_SCOPE,
            "event=session_recovery_staged_target_cleanup disposition={disposition}"
        );
    }
}

/// When a recovered session says it was last written.
///
/// It is the moment the recovery runs, and never earlier than a millisecond after the session it
/// was read from. The copy is then always the later of the two, so walking the directories for the
/// project's last session lands on it whether or not the latest pointer was ever written: a run
/// stopped before the pointer, or a pointer lost afterwards, no longer leaves the choice to how two
/// random names happen to sort.
pub(crate) fn recovered_updated_at(source: UnixMillis, now: std::time::SystemTime) -> UnixMillis {
    let after_source = UnixMillis::new(source.as_millis().saturating_add(1));
    UnixMillis::from_system_time(now).map_or(after_source, |now| now.max(after_source))
}

/// The session a recovery starts from before it writes anything into it.
///
/// A recovered session is brought into being empty and then has the whole of
/// what was read written into it in one replacement, so what it starts as is
/// everything about the session that is not a turn.
pub(crate) fn recovery_initial_state(recovered: &DurableSessionState) -> DurableSessionState {
    DurableSessionState {
        origin_workspace_root: recovered.origin_workspace_root.clone(),
        updated_at: recovered.updated_at,
        conversation_language: recovered.conversation_language.clone(),
        ..DurableSessionState::new(
            recovered.id.clone(),
            recovered.workspace_root.clone(),
            recovered.created_at,
            recovered.preferences.clone(),
        )
    }
}

/// Gives every image a recovered turn carries its own file.
pub(crate) fn copy_recovered_image_snapshots(
    history: &mut DurableHistory,
    target_images: &Path,
    snapshots: &dyn RecoveredSnapshots,
) -> Result<(), SessionRecoveryError> {
    for turn in history.turns_mut() {
        let Some(user) = turn.user_mut() else {
            continue;
        };
        for image in &mut user.images {
            if image.snapshot_path.is_none() {
                continue;
            }
            let copied = snapshots
                .copy(target_images, image)
                .map_err(|_| SessionRecoveryError::BoundaryInvalid)?;
            *image = copied;
        }
    }
    Ok(())
}

/// Points every copied image at where its file will be once it is moved.
///
/// The images are written where the session is being assembled and the session
/// is moved as a whole, so what the turns say about them has to name where they
/// will end up rather than where they are. Anything that is not in the staging
/// directory was not put there by the copy above, and is refused.
pub(crate) fn rebase_recovered_image_snapshots(
    history: &mut DurableHistory,
    staged_images: &Path,
    target_images: &Path,
) -> Result<(), SessionRecoveryError> {
    for turn in history.turns_mut() {
        let Some(user) = turn.user_mut() else {
            continue;
        };
        for image in &mut user.images {
            let Some(staged) = image.snapshot_path.as_deref() else {
                continue;
            };
            let staged = Path::new(staged);
            if staged.parent() != Some(staged_images) {
                return Err(SessionRecoveryError::BoundaryInvalid);
            }
            let leaf = staged.file_name().ok_or(SessionRecoveryError::BoundaryInvalid)?;
            image.snapshot_path = Some(target_images.join(leaf).to_string_lossy().into_owned());
        }
    }
    Ok(())
}

/// Copies everything the recovered turns refer to beside the log.
///
/// Answers whether anything came across that runtime cannot authenticate: a file
/// whose handle is not named after its own bytes was written by a runtime that did
/// not seal them, and copying it faithfully is the most that can be said of it.
pub(crate) async fn copy_recovered_managed_children(
    history: &DurableHistory,
    source: &mut SessionChildCapability,
    target: &mut SessionChildCapability,
    replay: &dyn RecoveredReplay,
) -> Result<bool, SessionRecoveryError> {
    let mut unverified = false;
    for turn in history.turns() {
        if let Some(execution) = turn.execution() {
            for step in &execution.tool_steps {
                for result in &step.tool_results {
                    if let Some(handle) = result.memory.output().handle() {
                        copy_recovered_managed_child(
                            source,
                            target,
                            RecoveredArtifact::ToolResult,
                            handle,
                            Some(result.memory.stored_output_bytes()),
                        )
                        .await?;
                    }
                    if let Some(available) = result.memory.command_output_replay() {
                        unverified |= copy_recovered_command_replay(source, target, available, replay).await?;
                    }
                }
            }
        }
        let HistoryTurn::Interrupted(interrupted) = turn else {
            continue;
        };
        let Some(presentation) = &interrupted.cancelled_command else {
            continue;
        };
        if let Some(available) = &presentation.output_replay {
            unverified |= copy_recovered_command_replay(source, target, available, replay).await?;
        }
        if let Some(handle) = &presentation.command_artifact_handle {
            let sealed = RecoveredArtifact::CommandLog.seals_own_bytes(handle);
            copy_recovered_managed_child(source, target, RecoveredArtifact::CommandLog, handle, None).await?;
            unverified |= !sealed;
        }
    }
    Ok(unverified)
}

/// Copies one command's framed output and reads the copy back.
async fn copy_recovered_command_replay(
    source: &mut SessionChildCapability,
    target: &mut SessionChildCapability,
    output: &CommandOutputReplay,
    replay: &dyn RecoveredReplay,
) -> Result<bool, SessionRecoveryError> {
    let Some(descriptor) = output.descriptor() else {
        return Ok(false);
    };
    let sealed = RecoveredArtifact::CommandReplay.seals_own_bytes(&descriptor.handle);
    copy_recovered_managed_child(
        source,
        target,
        RecoveredArtifact::CommandReplay,
        &descriptor.handle,
        Some(descriptor.framed_bytes),
    )
    .await?;
    if !replay.reads_through(target, descriptor).await {
        return Err(SessionRecoveryError::BoundaryInvalid);
    }
    Ok(!sealed)
}

/// Copies one file from beside one session's log to beside another's.
///
/// A file already at the name is not an error: a recovery that stopped after
/// writing it and was run again would find its own work. It is accepted only
/// when it is the same bytes, which is what makes running the recovery twice
/// the same as running it once.
async fn copy_recovered_managed_child(
    source: &mut SessionChildCapability,
    target: &mut SessionChildCapability,
    artifact: RecoveredArtifact,
    handle: &str,
    expected_bytes: Option<usize>,
) -> Result<(), SessionRecoveryError> {
    let kind = artifact.kind();
    let name = ManagedName::new(handle).map_err(|_| SessionRecoveryError::BoundaryInvalid)?;
    let source_file = match source.open_file_read_only(kind, &name).await {
        Ok(file) => file,
        Err(ChildStoreError::NotFound) => return Err(SessionRecoveryError::BoundaryInvalid),
        Err(error) => return Err(error.into()),
    };
    let source_size = source_file.stat().await?.size;
    if let Some(expected) = expected_bytes
        && u64::try_from(expected).is_ok_and(|expected| expected != source_size)
    {
        return Err(SessionRecoveryError::BoundaryInvalid);
    }

    let mut target_file = match target.create_exclusive_file(kind, &name).await {
        Ok(file) => file,
        Err(ChildStoreError::AlreadyExists) => {
            let existing = target.open_file_read_only(kind, &name).await?;
            if existing.stat().await?.size != source_size {
                return Err(SessionRecoveryError::BoundaryInvalid);
            }
            let digest = managed_file_digest(&source_file, source_size).await?;
            if managed_file_digest(&existing, source_size).await? != digest {
                return Err(SessionRecoveryError::BoundaryInvalid);
            }
            return validate_recovered_managed_child_digest(artifact, handle, &digest);
        }
        Err(error) => return Err(error.into()),
    };

    let copied = copy_managed_bytes(&source_file, &mut target_file, source_size).await;
    let digest = match copied {
        Ok(digest) => digest,
        Err(error) => {
            drop(target_file);
            let _ = target.delete(kind, &name).await;
            return Err(error);
        }
    };
    let settled = async {
        validate_recovered_managed_child_digest(artifact, handle, &digest)?;
        let written = target.open_file_read_only(kind, &name).await?;
        if managed_file_digest(&written, source_size).await? == digest {
            Ok(())
        } else {
            Err(SessionRecoveryError::BoundaryInvalid)
        }
    }
    .await;
    if let Err(error) = settled {
        let _ = target.delete(kind, &name).await;
        return Err(error);
    }
    Ok(())
}

/// Writes `size` bytes of `source` into `target`, digesting them on the way.
async fn copy_managed_bytes(
    source: &ManagedFile,
    target: &mut ManagedFile,
    size: u64,
) -> Result<ContentHash, SessionRecoveryError> {
    let mut offset = 0;
    let mut hasher = Sha256::new();
    while offset < size {
        let chunk = chunk_len(size - offset);
        let bytes = source
            .read_range(offset, chunk)
            .await
            .map_err(recovery_artifact_read_error)?;
        if bytes.is_empty() {
            return Err(SessionRecoveryError::BoundaryInvalid);
        }
        hasher.update(&bytes);
        target.write_all(&bytes).await?;
        offset += bytes.len() as u64;
    }
    target.sync().await?;
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

/// What one file beside a log hashes to, read `size` bytes at a time.
async fn managed_file_digest(file: &ManagedFile, size: u64) -> Result<ContentHash, SessionRecoveryError> {
    let mut offset = 0;
    let mut hasher = Sha256::new();
    while offset < size {
        let chunk = chunk_len(size - offset);
        let bytes = file
            .read_range(offset, chunk)
            .await
            .map_err(recovery_artifact_read_error)?;
        if bytes.is_empty() {
            return Err(SessionRecoveryError::BoundaryInvalid);
        }
        hasher.update(&bytes);
        offset += bytes.len() as u64;
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

/// How much of what is left to read is asked for at once.
fn chunk_len(remaining: u64) -> usize {
    usize::try_from(remaining).map_or(COPY_CHUNK_BYTES, |remaining| remaining.min(COPY_CHUNK_BYTES))
}

/// Refuses a copy whose handle says it should hash to something else.
///
/// A tool result is always named after its own bytes, so one that is not is a
/// handle that never named this file. The two kinds of command artifact were
/// not always sealed, so an unsealed one is copied and reported rather than
/// refused, and only a sealed one that disagrees is a boundary nobody can use.
fn validate_recovered_managed_child_digest(
    artifact: RecoveredArtifact,
    handle: &str,
    digest: &ContentHash,
) -> Result<(), SessionRecoveryError> {
    let refuse = match artifact {
        RecoveredArtifact::ToolResult => !artifact.names_bytes(handle, digest),
        RecoveredArtifact::CommandReplay | RecoveredArtifact::CommandLog => {
            artifact.seals_own_bytes(handle) && !artifact.names_bytes(handle, digest)
        }
    };
    if refuse {
        return Err(SessionRecoveryError::BoundaryInvalid);
    }
    Ok(())
}

/// Where one session's images are kept, wherever its sessions directory is.
///
/// That branch needs a filesystem, and pairs two optionals that are only ever both present or
/// both absent, so it is left to the caller that has the host: the question this answers is
/// only the one about a session that is on disk.
#[must_use]
pub fn image_snapshot_storage_dir(sessions_dir: &Path, session_id: &SessionId) -> PathBuf {
    layout::session_dir(sessions_dir, session_id).join(IMAGE_DIR)
}

#[cfg(test)]
#[path = "recover_copy_tests.rs"]
mod tests;
