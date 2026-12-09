//! How a frame becomes part of a session.
//!
//! What a caller decides is what becomes of a tail that reached the log and
//! never became the boundary: keep it and write exactly those bytes again, or
//! take it back off so the caller may go on with something else. That is the
//! whole of [`FailedTailDisposition`], and it is why a failed commit answers
//! either "degraded" or "indeterminate" rather than with what went wrong.

use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_host::PrivateFileHandle;
use trogonai_harness_host::private_state::{DurableError, LockError};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::time::UnixMillis;

use crate::durable_state::DurableSessionState;
use crate::event_log::{
    Envelope, Event, EventIdentifier, EventLogError, IdentifierSequence, ReductionStart, ReplacementReason,
    ReplacementWriteOptions, SessionStarted, apply_event_frame, encode_frame, write_state_replacement,
};
use crate::layout::WorkspaceRoot;
use crate::log::{
    AuthorityResolutionError, Boundary, CommitLifecycleError, CommitPreparation, FailedTail, FailedTailDisposition,
    FailedTailKind, InterruptedError, LockKind, MarkerError, Options, PublicationResolutionError, SessionLockError,
    SessionOpenError, commit_lock_name, create_managed_file, delete_and_sync, entry_exists, load_current_position,
    load_current_position_reference, managed_leaf, marker_open_failure, open_managed_file, read_log_through,
    resolve_authority_intent, resolve_publication_intent, rollback_publication_to_prior, rollback_tail, sync_dir,
    validate_live_position,
};
use crate::log_markers::{
    CHECKPOINT_FILE, DecodedWatermark, EVENTS_FILE, OpenMode, PUBLICATION_INTENT_FILE, ProjectionStatus,
    PublicationIntent, PublicationKind, watermark_name,
};
use crate::projection::{Checkpoint, ManifestCheckpoint, ProjectionError, encode_checkpoint};
use crate::replay::{CommitPosition, ReplayError, replay_boundary, scan_commit_position};
use crate::writable::{SessionHost, TRACE_SCOPE, WritableSession, replace_at_boundary, write_manifest_projection};

/// Why a commit did not become part of the session.
///
/// The two answers a caller acts on are the first two.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommitError {
    /// The frames reached the log and are not part of the session.
    ///
    /// The log is back where it was, or the tail is being kept to be written
    /// again. Either way nothing else has to be undone.
    #[error("the session's last write reached the log and was not published")]
    Degraded,
    /// It cannot be told whether the commit landed.
    #[error("it cannot be told whether the session's last commit landed")]
    Indeterminate,
    /// A compaction named a cut its history does not have.
    #[error("the compaction keeps turns the session does not have")]
    InvalidCompactionCut,
    /// The log could not be written down again in a shorter form.
    #[error("the session's log could not be shortened")]
    CompactionFailed,
    /// A proposed context checkpoint contains no summary text.
    #[error("the compaction summary contains no text; existing history was retained")]
    EmptyCompactionSummary,
    /// It cannot be told what the log holds after an attempt to shorten it.
    #[error("it cannot be told what the session's log now holds")]
    CompactionIndeterminate,
    /// The frame could not be written down, or does not continue the log.
    #[error(transparent)]
    Format(#[from] EventLogError),
    /// Something beside the log could not be read, or does not describe it.
    #[error(transparent)]
    Marker(#[from] MarkerError),
    /// One of the directory's locks could not be taken.
    #[error(transparent)]
    Lock(#[from] SessionLockError),
    /// A start that stopped halfway could not be settled.
    #[error(transparent)]
    Authority(#[from] AuthorityResolutionError),
    /// A commit that stopped halfway could not be settled.
    #[error(transparent)]
    Publication(#[from] PublicationResolutionError),
    /// The session directory would not take a write.
    #[error("the session directory would not take the write: {0}")]
    Unavailable(#[from] DurableError),
    /// Whatever rides along with the commit refused to be readied for it.
    #[error(transparent)]
    Lifecycle(#[from] CommitLifecycleError),
    /// What a reader may start from could not be written beside the log.
    #[error("what a reader may start from could not be written beside the log")]
    ProjectionsUnwritable,
    /// Something watching the run stopped it.
    #[error(transparent)]
    Interrupted(#[from] InterruptedError),
}

impl CommitError {
    /// The word a trace line uses for this refusal.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Degraded => "SessionPersistenceDegraded",
            Self::Indeterminate => "SessionCommitIndeterminate",
            Self::InvalidCompactionCut => "InvalidCompactionCut",
            Self::CompactionFailed => "SessionLogCompactionFailed",
            Self::EmptyCompactionSummary => "EmptyCompactionSummary",
            Self::CompactionIndeterminate => "SessionLogCompactionIndeterminate",
            Self::Format(_) => "InvalidSessionFormat",
            Self::Marker(error) => error.name(),
            Self::Lock(error) => error.name(),
            Self::Authority(_) => "SessionAuthorityIndeterminate",
            Self::Publication(_) => "SessionCommitIndeterminate",
            Self::Unavailable(error) => error.name(),
            Self::Lifecycle(_) => "SessionCommitLifecycleFailed",
            Self::ProjectionsUnwritable => "SessionProjectionWriteFailed",
            Self::Interrupted(_) => "Interrupted",
        }
    }
}

impl From<SessionOpenError> for CommitError {
    fn from(error: SessionOpenError) -> Self {
        Self::Marker(marker_open_failure(error))
    }
}

impl From<LockError> for CommitError {
    fn from(error: LockError) -> Self {
        Self::Lock(error.into())
    }
}

impl From<ReplayError> for CommitError {
    fn from(error: ReplayError) -> Self {
        Self::Marker(error.into())
    }
}

/// Whether a checkpoint is wanted even when not enough frames have passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointDemand {
    /// Take one only once the log has grown by the interval it was given.
    WhenDue,
    /// Take one now if there is none, however short the log still is.
    EnsurePresent,
}

impl WritableSession {
    /// Writes one frame and makes it the boundary the session stands at.
    ///
    /// # Errors
    ///
    /// See [`CommitError`].
    pub async fn append_event(
        &mut self,
        event: Event,
        timestamp: UnixMillis,
        failed_tail: FailedTailDisposition,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<CommitPosition, CommitError> {
        let keeps_books = event.only_keeps_books();
        let preserves_pristine_start = keeps_books && !matches!(event, Event::ReplyUsageRecorded(_));
        let replacement_was_pending = self.state_replacement_pending;
        let next_workspace_root = match &event {
            Event::WorkspaceRebound(payload) => payload.workspace_root.clone(),
            _ => self.state.workspace_root.clone(),
        };
        // A tool step writes several bookkeeping frames, and rewriting the index
        // and the latest pointer for each costs a handful of synced writes. They
        // wait for the next commit that changes the listing, or for the run to
        // settle, so the latest session is the one that last changed it.
        let defers_listing = keeps_books && self.commit_lifecycle.is_some();

        self.state_replacement_pending = true;
        if defers_listing {
            self.listing_behind = true;
        } else {
            self.prepare_commit_lifecycle(&next_workspace_root, options, host.cancel)
                .await?;
        }
        let written = append_event_impl(self, event, timestamp, failed_tail, options, host).await;
        if let Err(error) = written {
            self.abort_commit_lifecycle();
            return Err(error);
        }
        if !preserves_pristine_start {
            self.freshly_started = false;
        }
        let lifecycle_published = defers_listing || self.publish_commit_lifecycle(host.tracer).await;
        if let Err(error) = maintain_canonical_log_after_commit(self, options, host).await {
            self.state_replacement_pending = true;
            return Err(error);
        }
        if lifecycle_published {
            self.state_replacement_pending = self.state_replacement_pending && replacement_was_pending;
        } else {
            self.state_replacement_pending = true;
        }
        Ok(self.position)
    }

    /// Writes the whole session down again and makes that the boundary.
    ///
    /// # Errors
    ///
    /// See [`CommitError`].
    pub async fn commit_state_replacement(
        &mut self,
        state: DurableSessionState,
        reason: ReplacementReason,
        failed_tail: FailedTailDisposition,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<CommitPosition, CommitError> {
        if !state.reply_usage.retains(&self.state.reply_usage)
            || !state.task_contract.retains(&self.state.task_contract)
        {
            return Err(crate::event_log::EventLogError::InvalidReplacement.into());
        }
        let next_workspace_root = state.workspace_root.clone();

        self.state_replacement_pending = true;
        self.prepare_commit_lifecycle(&next_workspace_root, options, host.cancel)
            .await?;
        let written = commit_state_replacement_impl(self, state, reason, failed_tail, options, host).await;
        if let Err(error) = written {
            self.abort_commit_lifecycle();
            return Err(error);
        }
        self.freshly_started = false;
        let lifecycle_published = self.publish_commit_lifecycle(host.tracer).await;
        if let Err(error) = maintain_canonical_log_after_commit(self, options, host).await {
            self.state_replacement_pending = true;
            return Err(error);
        }
        if !lifecycle_published {
            self.state_replacement_pending = true;
        }
        Ok(self.position)
    }

    /// Readies whatever rides along with this session's commits.
    pub(super) async fn prepare_commit_lifecycle(
        &mut self,
        next_workspace_root: &WorkspaceRoot,
        options: &Options,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<(), CommitLifecycleError> {
        let commit = CommitPreparation {
            session_id: self.active_id.clone(),
            previous_workspace_root: self.state.workspace_root.clone(),
            next_workspace_root: next_workspace_root.clone(),
            commit_lock_deadline: options.commit_lock_deadline,
        };
        let Some(lifecycle) = self.commit_lifecycle.as_mut() else {
            return Ok(());
        };
        lifecycle.prepare_with_cancel(&commit, cancel).await
    }

    /// Writes what a reader may start from, when the log has grown enough.
    ///
    /// # Errors
    ///
    /// See [`CommitError`].
    pub async fn write_checkpoint_if_due(
        &mut self,
        demand: CheckpointDemand,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        confirm_writable_namespace(self, options, host).await?;
        let wanted = checkpoint_due(self, options.checkpoint_interval)
            || (demand == CheckpointDemand::EnsurePresent && !self.has_current_checkpoint());
        if !wanted {
            return Ok(());
        }
        match write_checkpoint_projection(self).await {
            Ok(()) => {}
            Err(CheckpointRefusal::TooLarge) => return Ok(()),
            Err(CheckpointRefusal::Unwritable) => return Err(CommitError::ProjectionsUnwritable),
        }
        write_manifest_projection(self, host.tracer)
            .await
            .map_err(|_| CommitError::ProjectionsUnwritable)?;
        self.projection_status = ProjectionStatus::Current;
        Ok(())
    }

    /// Brings the index and the latest pointer up to the session, when
    /// bookkeeping commits have moved it on since they were last written.
    ///
    /// A run calls this as it settles, so the next resume of the latest session
    /// finds a pointer that names this session as it now stands. A catch-up
    /// that cannot take the boundary is traced and leaves the ready pointer
    /// behind; one whose publish fails leaves it pending, as any commit whose
    /// publish fails does. Either way a resume finds the session by walking the
    /// directories.
    pub async fn publish_listing_if_behind(&mut self, options: &Options, host: &SessionHost<'_>) {
        if !self.listing_behind {
            return;
        }
        let workspace_root = self.state.workspace_root.clone();
        // A run settles after it was cancelled too, and the commits being caught
        // up have already landed, so the wait for the boundary is bounded by the
        // commit lock deadline alone rather than by the run's cancellation.
        let settling = trogonai_harness_host::CancelToken::new();
        if let Err(error) = self.prepare_commit_lifecycle(&workspace_root, options, &settling).await {
            let error = error.name();
            trace_log!(
                host.tracer,
                TRACE_SCOPE,
                "event=latest_cache_prepare_failed err={error}"
            );
            return;
        }
        self.publish_commit_lifecycle(host.tracer).await;
    }

    /// Puts back whatever was readied for a commit that did not land.
    pub(super) fn abort_commit_lifecycle(&mut self) {
        if let Some(lifecycle) = self.commit_lifecycle.as_mut() {
            lifecycle.abort();
        }
    }
}

async fn append_event_impl(
    session: &mut WritableSession,
    event: Event,
    timestamp: UnixMillis,
    failed_tail: FailedTailDisposition,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<CommitPosition, CommitError> {
    prepare_canonical_write(session, options, host).await?;
    let event_id = EventIdentifier::generate(host.entropy);
    let envelope = Envelope {
        log_generation: session.position.log_generation,
        seq: session
            .position
            .through_seq
            .checked_add(1)
            .ok_or(MarkerError::InvalidFormat)?,
        event_id,
        timestamp,
        event,
    };
    let frame = encode_frame(&envelope)?;
    let seq = envelope.seq;
    let prepared = prepare_failed_tail(
        session,
        frame.into_bytes(),
        seq,
        event_id,
        FailedTailKind::Event(event_id),
    )?;
    publish_prepared_tail(session, prepared, failed_tail, options, host).await
}

async fn commit_state_replacement_impl(
    session: &mut WritableSession,
    state: DurableSessionState,
    reason: ReplacementReason,
    failed_tail: FailedTailDisposition,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<CommitPosition, CommitError> {
    prepare_canonical_write(session, options, host).await?;
    if !state.reply_usage.retains(&session.state.reply_usage)
        || !state.task_contract.retains(&session.state.task_contract)
    {
        return Err(crate::event_log::EventLogError::InvalidReplacement.into());
    }
    let mut frames = String::new();
    let mut ids = IdentifierSequence::seeded(host.entropy);
    let replacement_id = EventIdentifier::generate(host.entropy);
    let summary = write_state_replacement(
        &mut frames,
        &state,
        ReplacementWriteOptions {
            log_generation: session.position.log_generation,
            first_seq: session
                .position
                .through_seq
                .checked_add(1)
                .ok_or(MarkerError::InvalidFormat)?,
            replacement_id,
            event_ids: &mut ids,
            timestamp: state.updated_at,
            reason,
        },
    )?;
    let prepared = prepare_failed_tail(
        session,
        frames.into_bytes(),
        summary.last_seq,
        summary.last_event_id,
        FailedTailKind::StateReplacement(crate::log::FailedStateReplacement {
            replacement_id,
            final_event_id: summary.last_event_id,
        }),
    )?;
    publish_prepared_tail(session, prepared, failed_tail, options, host).await
}

/// Refuses a write onto a log that already holds a tail nobody agreed to.
async fn prepare_canonical_write(
    session: &mut WritableSession,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), CommitError> {
    if session.degraded_tail.is_some() {
        return Err(CommitError::Degraded);
    }
    confirm_writable_namespace(session, options, host).await
}

/// Works out where the frames would leave the log, and what they digest to.
fn prepare_failed_tail(
    session: &WritableSession,
    frames: Vec<u8>,
    last_seq: NonZeroU64,
    last_event_id: EventIdentifier,
    kind: FailedTailKind,
) -> Result<FailedTail, CommitError> {
    let prior = session.position;
    let grown = u64::try_from(frames.len())
        .ok()
        .and_then(|len| prior.through_event_log_bytes.get().checked_add(len))
        .and_then(NonZeroU64::new)
        .ok_or(MarkerError::InvalidFormat)?;
    let sha256 = ContentHash::of(&frames);
    Ok(FailedTail {
        prior,
        proposed: CommitPosition {
            log_generation: prior.log_generation,
            through_seq: last_seq,
            through_event_id: last_event_id,
            through_event_log_bytes: grown,
        },
        kind,
        bytes: frames,
        sha256,
    })
}

/// Publishes a prepared tail, keeping it when the next attempt has to repeat it.
pub(super) async fn publish_prepared_tail(
    session: &mut WritableSession,
    prepared: FailedTail,
    failed_tail: FailedTailDisposition,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<CommitPosition, CommitError> {
    let published = publish_frames(session, &prepared, failed_tail, options, host).await;
    match published {
        Ok(position) => {
            session.state_replacement_pending = matches!(prepared.kind, FailedTailKind::Event(_));
            Ok(position)
        }
        Err(error) => {
            if failed_tail == FailedTailDisposition::RetryExpectedTail
                && matches!(error, CommitError::Degraded | CommitError::Indeterminate)
            {
                session.degraded_tail = Some(prepared);
            }
            Err(error)
        }
    }
}

/// Writes the frames, announces the boundary they make, and makes it current.
///
/// The whole of the ordering lives here. The frames reach storage before
/// anything says they are the boundary; the saying-so reaches storage before
/// the watermark moves; the watermark is checked against the log before either
/// is believed; and the saying-so is swept up last, so a run that stops leaves
/// the directory holding a question recovery knows how to answer.
async fn publish_frames(
    session: &mut WritableSession,
    prepared: &FailedTail,
    failed_tail: FailedTailDisposition,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<CommitPosition, CommitError> {
    let prior = prepared.prior;
    let proposed = prepared.proposed;
    let frames = prepared.bytes.as_slice();
    let session_id = session.log.session_id().clone();
    let store = session.log.store().clone();
    let dir = Arc::clone(store.handle());

    let mut log = open_managed_file(dir.as_ref(), EVENTS_FILE, OpenMode::Writable).await?;
    let current_length = log.stat().await.map_err(MarkerError::Host)?.size;
    let mut reused_tail = false;
    if current_length == proposed.through_event_log_bytes.get() {
        let existing = log
            .read_range(prior.through_event_log_bytes.get(), frames.len())
            .await
            .map_err(MarkerError::Host)?;
        reused_tail = existing == frames;
    }
    if !reused_tail {
        if current_length < prior.through_event_log_bytes.get() {
            return Err(MarkerError::InvalidFormat.into());
        }
        if current_length > prior.through_event_log_bytes.get() {
            log.set_length(prior.through_event_log_bytes.get())
                .await
                .map_err(DurableError::NotWritten)?;
            log.sync().await.map_err(DurableError::Indeterminate)?;
        }
        if log.write_at(prior.through_event_log_bytes.get(), frames).await.is_err() {
            return Err(handle_pre_intent_failure(log.as_mut(), prior, failed_tail).await);
        }
    }
    if options.crash_points.at(Boundary::AfterEventAppend).is_err() {
        return Err(handle_pre_intent_failure(log.as_mut(), prior, failed_tail).await);
    }
    if log.sync().await.is_err() {
        return Err(handle_pre_intent_failure(log.as_mut(), prior, failed_tail).await);
    }
    if options.crash_points.at(Boundary::AfterEventSync).is_err() {
        return Err(handle_pre_intent_failure(log.as_mut(), prior, failed_tail).await);
    }

    options.crash_points.locking(LockKind::Commit);
    let taken = store
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await;
    let _commit_lock = match taken {
        Ok(lock) => lock,
        Err(error) => {
            return Err(match failed_tail {
                FailedTailDisposition::RetryExpectedTail => CommitError::Degraded,
                FailedTailDisposition::RollbackBeforeAdapterContinue => {
                    if rollback_tail(log.as_mut(), prior).await.is_err() {
                        CommitError::Indeterminate
                    } else {
                        CommitError::from(error)
                    }
                }
            });
        }
    };

    let current = load_current_position_reference(dir.as_ref(), &session_id).await;
    let Ok(current) = current else {
        return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
    };
    let intent_present = current == prior && entry_exists(dir.as_ref(), PUBLICATION_INTENT_FILE).await?;
    if current != prior || intent_present {
        return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
    }

    let intent = PublicationIntent {
        session_id: session_id.clone(),
        operation_id: EventIdentifier::generate(host.entropy),
        kind: PublicationKind::WatermarkAdvance,
        prior,
        proposed,
    };
    let intent_bytes = intent.encode().map_err(|_| MarkerError::InvalidFormat)?;
    let watermark_bytes = DecodedWatermark {
        session_id: session_id.clone(),
        position: proposed,
    }
    .encode()
    .map_err(|_| MarkerError::InvalidFormat)?;
    let name = managed_leaf(&watermark_name(proposed.log_generation))?;

    if store
        .replace(&managed_leaf(PUBLICATION_INTENT_FILE)?, intent_bytes.as_bytes())
        .await
        .is_err()
    {
        return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
    }
    session.namespace_confirmation_required = true;
    if options.crash_points.at(Boundary::AfterCommitIntentSync).is_err() {
        return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
    }

    if replace_at_boundary(
        &store,
        &name,
        watermark_bytes.as_bytes(),
        options,
        Boundary::AfterWatermarkRename,
    )
    .await
    .is_err()
    {
        return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
    }
    session.resume_view_stale = true;

    match prepared.kind {
        FailedTailKind::Event(_) => {
            let published = load_current_position_reference(dir.as_ref(), &session_id).await;
            let Ok(published) = published else {
                return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
            };
            let matched = expected_tail_matches(session, prepared).await;
            let Ok(exact_tail) = matched else {
                return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
            };
            if published != proposed || !exact_tail {
                return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
            }
        }
        FailedTailKind::StateReplacement(_) => {
            if validate_live_position(dir.as_ref(), &session_id, proposed)
                .await
                .is_err()
            {
                return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
            }
        }
    }
    options
        .crash_points
        .at(Boundary::AfterTargetNamespaceSync)
        .map_err(|_| CommitError::Indeterminate)?;

    let mut replayed_state = None;
    match prepared.kind {
        FailedTailKind::Event(event_id) => {
            let start = ReductionStart {
                generation: Some(prior.log_generation),
                next_seq: match prior.through_seq.checked_add(1) {
                    Some(seq) => seq,
                    None => {
                        return Err(
                            handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await,
                        );
                    }
                },
            };
            let applied = std::str::from_utf8(frames)
                .ok()
                .map(|text| apply_event_frame(&mut session.state, text, start, event_id));
            if !matches!(applied, Some(Ok(_))) {
                return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
            }
        }
        FailedTailKind::StateReplacement(_) => {
            let text = read_log_through(dir.as_ref(), proposed.through_event_log_bytes).await;
            let replayed = match text {
                Ok(text) => replay_boundary(&text, proposed).ok(),
                Err(_) => None,
            };
            let Some(state) = replayed else {
                return Err(handle_publication_failure(session, log.as_mut(), prior, failed_tail, options).await);
            };
            replayed_state = Some(state);
        }
    }

    let cleanup_pending = delete_and_sync(
        dir.as_ref(),
        PUBLICATION_INTENT_FILE,
        options.crash_points.as_ref(),
        Some(Boundary::AfterCommitIntentRemove),
    )
    .await
    .is_err();
    session.position = proposed;
    if let Some(next_state) = replayed_state {
        session.state = next_state;
    }
    if !refresh_projections(session, options, host.tracer).await {
        session.projection_status = ProjectionStatus::Stale;
    }
    if cleanup_pending {
        session.projection_status = ProjectionStatus::Stale;
    } else {
        session.namespace_confirmation_required = false;
    }
    Ok(proposed)
}

/// What becomes of a tail nothing has yet been told about.
///
/// Nothing outside the log knows about these frames, so taking them back off is
/// enough to leave the session exactly where it was.
async fn handle_pre_intent_failure(
    log: &mut dyn PrivateFileHandle,
    prior: CommitPosition,
    failed_tail: FailedTailDisposition,
) -> CommitError {
    match failed_tail {
        FailedTailDisposition::RetryExpectedTail => CommitError::Degraded,
        FailedTailDisposition::RollbackBeforeAdapterContinue => {
            if rollback_tail(log, prior).await.is_err() {
                CommitError::Indeterminate
            } else {
                CommitError::Degraded
            }
        }
    }
}

/// What becomes of a tail the directory has already been told about.
async fn handle_publication_failure(
    session: &mut WritableSession,
    log: &mut dyn PrivateFileHandle,
    prior: CommitPosition,
    failed_tail: FailedTailDisposition,
    options: &Options,
) -> CommitError {
    if failed_tail == FailedTailDisposition::RetryExpectedTail {
        session.namespace_confirmation_required = true;
        return CommitError::Indeterminate;
    }
    let rolled = rollback_publication_to_prior(&session.log, log, prior, options).await;
    if rolled.is_err() {
        session.namespace_confirmation_required = true;
        return CommitError::Indeterminate;
    }
    session.namespace_confirmation_required = false;
    CommitError::Degraded
}

/// Whether the log holds exactly the tail that was prepared, and nothing else.
///
/// This is what makes a repeated attempt safe. A tail is only believed to have
/// landed if the bytes on disk are the prepared bytes, at the prepared offset,
/// digesting to the digest taken before they were written.
pub(super) async fn expected_tail_matches(session: &WritableSession, failed: &FailedTail) -> Result<bool, CommitError> {
    if session.position != failed.prior && session.position != failed.proposed {
        return Ok(false);
    }
    if failed.proposed.log_generation != failed.prior.log_generation {
        return Ok(false);
    }
    let grown = u64::try_from(failed.bytes.len())
        .ok()
        .and_then(|len| failed.prior.through_event_log_bytes.get().checked_add(len));
    if grown != Some(failed.proposed.through_event_log_bytes.get()) {
        return Ok(false);
    }
    if ContentHash::of(&failed.bytes) != failed.sha256 {
        return Ok(false);
    }
    let named = match failed.kind {
        FailedTailKind::Event(event_id) => event_id,
        FailedTailKind::StateReplacement(replacement) => replacement.final_event_id,
    };
    if named != failed.proposed.through_event_id {
        return Ok(false);
    }

    let dir = Arc::clone(session.log.store().handle());
    let log = open_managed_file(dir.as_ref(), EVENTS_FILE, OpenMode::ReadOnly).await?;
    let length = log.stat().await.map_err(MarkerError::Host)?.size;
    if length != failed.proposed.through_event_log_bytes.get() {
        return Ok(false);
    }
    let actual = log
        .read_range(failed.prior.through_event_log_bytes.get(), failed.bytes.len())
        .await
        .map_err(MarkerError::Host)?;
    Ok(actual == failed.bytes && ContentHash::of(&actual) == failed.sha256)
}

/// Settles a directory whose last commit left a claim nobody has confirmed.
///
/// A run that stopped between announcing a commit and sweeping the announcement
/// up left the session standing somewhere the handle in memory may not agree
/// with. Nothing may be written until the two agree again.
pub(crate) async fn confirm_writable_namespace(
    session: &mut WritableSession,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), CommitError> {
    if !session.namespace_confirmation_required {
        return Ok(());
    }
    options.crash_points.locking(LockKind::Commit);
    let store = session.log.store().clone();
    let dir = Arc::clone(store.handle());
    let _commit_lock = store
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await?;

    let marker = resolve_authority_intent(&session.log, options).await?;
    if marker.authority_id != session.authority_id {
        return Err(CommitError::Indeterminate);
    }
    let position = resolve_publication_intent(&session.log, options, host.tracer).await?;
    if position != session.position {
        let mut log = open_managed_file(dir.as_ref(), EVENTS_FILE, OpenMode::Writable).await?;
        let length = log.stat().await.map_err(MarkerError::Host)?.size;
        if length < position.through_event_log_bytes.get() {
            return Err(CommitError::Indeterminate);
        }
        if length > position.through_event_log_bytes.get() {
            log.set_length(position.through_event_log_bytes.get())
                .await
                .map_err(DurableError::NotWritten)?;
            log.sync().await.map_err(DurableError::Indeterminate)?;
        }
        drop(log);
        let text = read_log_through(dir.as_ref(), position.through_event_log_bytes).await?;
        let next_state = replay_boundary(&text, position)?;
        let generation_changed = position.log_generation != session.position.log_generation;
        session.state = next_state;
        session.position = position;
        session.resume_view_stale = true;
        if generation_changed {
            session.generation_base_seq = position.through_seq;
            session.generation_base_bytes = position.through_event_log_bytes;
            session.checkpoint = None;
        }
        session.projection_status = ProjectionStatus::Stale;
    }
    sync_dir(dir.as_ref()).await?;
    session.namespace_confirmation_required = false;
    Ok(())
}

/// Why a checkpoint was not written down beside the log.
enum CheckpointRefusal {
    /// The session holds more than a checkpoint may.
    ///
    /// This is not a reason to hold up a commit: a checkpoint only saves a
    /// replay, and a log with none replays from its start.
    TooLarge,
    /// The directory would not take the write.
    Unwritable,
}

/// Writes what a reader may start from instead of replaying the whole log.
///
/// Answers whether the projections beside the log now describe it.
async fn refresh_projections(session: &mut WritableSession, options: &Options, tracer: &Tracer) -> bool {
    if checkpoint_due(session, options.checkpoint_interval)
        && matches!(
            write_checkpoint_projection(session).await,
            Err(CheckpointRefusal::Unwritable)
        )
    {
        return false;
    }
    if write_manifest_projection(session, tracer).await.is_err() {
        return false;
    }
    session.projection_status = ProjectionStatus::Current;
    true
}

/// Whether enough frames have passed since the last checkpoint to take another.
fn checkpoint_due(session: &WritableSession, interval: u64) -> bool {
    if interval == 0 {
        return false;
    }
    let Some(checkpoint) = session.checkpoint.as_ref() else {
        return true;
    };
    session.position.through_seq.get().saturating_sub(checkpoint.seq.get()) >= interval
}

/// Writes the session down whole beside its log, so a reader may skip the log.
async fn write_checkpoint_projection(session: &mut WritableSession) -> Result<(), CheckpointRefusal> {
    let checkpoint = Checkpoint {
        session_id: session.log.session_id().clone(),
        log_generation: session.position.log_generation,
        through_seq: session.position.through_seq,
        through_event_id: session.position.through_event_id,
        through_event_log_bytes: session.position.through_event_log_bytes,
        state: session.state.clone(),
    };
    let bytes = encode_checkpoint(&checkpoint).map_err(|error| match error {
        ProjectionError::CheckpointTooLarge => CheckpointRefusal::TooLarge,
        _ => CheckpointRefusal::Unwritable,
    })?;
    let name = managed_leaf(CHECKPOINT_FILE).map_err(|_| CheckpointRefusal::Unwritable)?;
    session
        .log
        .store()
        .replace(&name, bytes.as_bytes())
        .await
        .map_err(|_| CheckpointRefusal::Unwritable)?;
    session.checkpoint = Some(ManifestCheckpoint {
        seq: session.position.through_seq,
        digest: ContentHash::of(bytes.as_bytes()),
    });
    Ok(())
}

/// Shortens the log if it has grown, without letting that hold up the commit.
///
/// A commit that landed stays landed even when the shortening afterwards did
/// not, so only the one refusal that leaves the log's contents unknown is
/// raised. The rest are written down once, and again only after a shortening
/// has succeeded in between.
pub(super) async fn maintain_canonical_log_after_commit(
    session: &mut WritableSession,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), CommitError> {
    if session.namespace_confirmation_required {
        return Ok(());
    }
    match compact_canonical_log_if_due(session, options, host).await {
        Ok(()) => {
            session.compaction_warning_active = false;
            Ok(())
        }
        Err(error) => {
            if !session.compaction_warning_active {
                let frame_growth = session
                    .position
                    .through_seq
                    .get()
                    .saturating_sub(session.generation_base_seq.get());
                let byte_growth = session
                    .position
                    .through_event_log_bytes
                    .get()
                    .saturating_sub(session.generation_base_bytes.get());
                let kind = error.name();
                let current_bytes = session.position.through_event_log_bytes.get();
                trace_log!(
                    host.tracer,
                    TRACE_SCOPE,
                    "event=canonical_log_compaction_failed kind={kind} current_bytes={current_bytes} growth_bytes={byte_growth} growth_frames={frame_growth}"
                );
                session.compaction_warning_active = true;
            }
            if matches!(error, CommitError::CompactionIndeterminate) {
                return Err(error);
            }
            Ok(())
        }
    }
}

/// Shortens the log when it has grown past what this session was told to keep.
async fn compact_canonical_log_if_due(
    session: &mut WritableSession,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), CommitError> {
    confirm_writable_namespace(session, options, host).await?;
    let frame_growth = session
        .position
        .through_seq
        .get()
        .saturating_sub(session.generation_base_seq.get());
    let byte_growth = session
        .position
        .through_event_log_bytes
        .get()
        .saturating_sub(session.generation_base_bytes.get());
    if frame_growth < options.compaction_frame_threshold && byte_growth < options.compaction_byte_threshold {
        return Ok(());
    }
    compact_canonical_log(session, options, host)
        .await
        .map_err(|error| match error {
            CommitError::CompactionIndeterminate => error,
            _ => CommitError::CompactionFailed,
        })
}

/// Writes the session down again as a new, short log and swaps it in.
///
/// Nothing about the session changes: the new log opens with the same start and
/// then says the whole of the state in one replacement, so replaying it lands
/// exactly where replaying the long one did. What changes is which run of the
/// log the directory is on, which is why the swap is announced the same way a
/// commit is.
async fn compact_canonical_log(
    session: &mut WritableSession,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), CommitError> {
    let store = session.log.store().clone();
    let dir = Arc::clone(store.handle());
    let session_id = session.log.session_id().clone();
    let new_generation = EventIdentifier::generate(host.entropy);

    let started = Envelope {
        log_generation: new_generation,
        seq: NonZeroU64::MIN,
        event_id: EventIdentifier::generate(host.entropy),
        timestamp: session.state.updated_at,
        event: Event::SessionStarted(SessionStarted {
            id: session.state.id.clone(),
            created_at: session.state.created_at,
            origin_workspace_root: session.state.origin_workspace_root.clone(),
            workspace_root: session.state.workspace_root.clone(),
            conversation_language: session.state.conversation_language.clone(),
            preferences: session.state.preferences.clone(),
            subagent_child: session.state.subagent_child,
        }),
    };
    let mut content = encode_frame(&started)?;
    let mut ids = IdentifierSequence::seeded(host.entropy);
    let replacement = write_state_replacement(
        &mut content,
        &session.state,
        ReplacementWriteOptions {
            log_generation: new_generation,
            first_seq: NonZeroU64::new(2).ok_or(MarkerError::InvalidFormat)?,
            replacement_id: EventIdentifier::generate(host.entropy),
            event_ids: &mut ids,
            timestamp: session.state.updated_at,
            reason: ReplacementReason::LogCompaction,
        },
    )?;

    let temp_name = format!("events.compact.{new_generation}.tmp");
    let mut temp = create_managed_file(dir.as_ref(), &temp_name).await?;
    temp.write_at(0, content.as_bytes())
        .await
        .map_err(DurableError::NotWritten)?;
    temp.sync().await.map_err(DurableError::Indeterminate)?;
    drop(temp);
    options.crash_points.at(Boundary::AfterCompactionTempSync)?;

    let proposed = CommitPosition {
        log_generation: new_generation,
        through_seq: replacement.last_seq,
        through_event_id: replacement.last_event_id,
        through_event_log_bytes: u64::try_from(content.len())
            .ok()
            .and_then(NonZeroU64::new)
            .ok_or(MarkerError::InvalidFormat)?,
    };
    scan_commit_position(&content, proposed)?;
    let watermark_bytes = DecodedWatermark {
        session_id: session_id.clone(),
        position: proposed,
    }
    .encode()
    .map_err(|_| MarkerError::InvalidFormat)?;
    store
        .replace(
            &managed_leaf(&watermark_name(new_generation))?,
            watermark_bytes.as_bytes(),
        )
        .await?;
    options.crash_points.at(Boundary::AfterCompactionWatermarkSync)?;

    options.crash_points.locking(LockKind::Commit);
    let _commit_lock = store
        .lock(
            &commit_lock_name(),
            options.commit_lock_deadline,
            host.clock.as_ref(),
            host.timer,
            host.cancel,
        )
        .await?;
    let current = load_current_position(dir.as_ref(), &session_id).await?;
    if current != session.position {
        return Err(CommitError::CompactionFailed);
    }
    let intent = PublicationIntent {
        session_id: session_id.clone(),
        operation_id: EventIdentifier::generate(host.entropy),
        kind: PublicationKind::LogGenerationReplace,
        prior: session.position,
        proposed,
    };
    let intent_bytes = intent.encode().map_err(|_| MarkerError::InvalidFormat)?;
    if entry_exists(dir.as_ref(), PUBLICATION_INTENT_FILE).await? {
        return Err(CommitError::CompactionIndeterminate);
    }
    store
        .replace(&managed_leaf(PUBLICATION_INTENT_FILE)?, intent_bytes.as_bytes())
        .await?;
    session.namespace_confirmation_required = true;
    options
        .crash_points
        .at(Boundary::AfterCompactionIntentSync)
        .map_err(|_| CommitError::CompactionIndeterminate)?;
    dir.rename_child(&managed_leaf(&temp_name)?, &managed_leaf(EVENTS_FILE)?)
        .await
        .map_err(|_| CommitError::CompactionIndeterminate)?;
    session.resume_view_stale = true;
    options
        .crash_points
        .at(Boundary::AfterCompactionLogRename)
        .map_err(|_| CommitError::CompactionIndeterminate)?;
    sync_dir(dir.as_ref())
        .await
        .map_err(|_| CommitError::CompactionIndeterminate)?;
    options
        .crash_points
        .at(Boundary::AfterCompactionNamespaceSync)
        .map_err(|_| CommitError::CompactionIndeterminate)?;
    validate_live_position(dir.as_ref(), &session_id, proposed)
        .await
        .map_err(|_| CommitError::CompactionIndeterminate)?;
    options
        .crash_points
        .at(Boundary::AfterCompactionLiveConfirmation)
        .map_err(|_| CommitError::CompactionIndeterminate)?;

    let cleanup_pending = delete_and_sync(
        dir.as_ref(),
        PUBLICATION_INTENT_FILE,
        options.crash_points.as_ref(),
        Some(Boundary::AfterCompactionIntentRemove),
    )
    .await
    .is_err();
    if cleanup_pending {
        session.projection_status = ProjectionStatus::Stale;
    } else {
        session.namespace_confirmation_required = false;
    }
    session.position = proposed;
    session.generation_base_seq = proposed.through_seq;
    session.generation_base_bytes = proposed.through_event_log_bytes;
    session.checkpoint = None;
    let live = read_log_through(dir.as_ref(), proposed.through_event_log_bytes).await?;
    session.state = replay_boundary(&live, proposed)?;
    let _ = write_checkpoint_projection(session).await;
    if write_manifest_projection(session, host.tracer).await.is_err() {
        session.projection_status = ProjectionStatus::Stale;
    }
    session.state_replacement_pending = false;
    Ok(())
}
