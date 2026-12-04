//! Session persistence, resume handoff, preferences, and picker state.
//!
//! Platform work remains outside these state machines: callers execute
//! [`SessionPageRequest`] with `trogonai-harness-session` and feed the result back through
//! [`SessionPickerRuntime::complete`].

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_config::{
    CommitAttempt, CommitOutcome, ConfigSource, LegacyCleanup, ModelPreferencePatch, SettingsModel,
    StoreError as SettingsStoreError, UserSettingsPatch,
};
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_session::log::{FailedTailDisposition, Options as SessionLogOptions};
use trogonai_harness_session::resume::{LegacyImageRepair, WritableResumeError};
use trogonai_harness_session::runtime::{InvalidContextHistoryStart, RestoredSession, SessionRuntime};
use trogonai_harness_session::writable::commit::{CheckpointDemand, CommitError};
use trogonai_harness_session::writable::{SessionHost, SessionStartError};
use trogonai_harness_session::{
    DisplayMetadata, DurableHistory, DurableSessionPreferences, DurableSessionState, Event, HeldCommitWait,
    HistoryTurnCommitted, InvalidSessionListLimit, InvalidSessionListLimitError, LoadState, PreferencesChanged,
    RecoveryCheckpoint, RecoveryCheckpointSet, ReplacementReason, ResumableSessionContinuation, ResumableSessionPage,
    ResumeFailure, ResumeOptions, ResumeTarget, SESSION_LIST_MAX_LIMIT, SessionListScope, SessionStore, SessionSummary,
    list_resumable_search_page, set_indexed_title,
};
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::command_replay::{Capture, ReplaySpoolStore};
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::{
    CancelledCommandPresentation, FinishedPrompt, FinishedTool, HistoryTurn, MenuStep, ModelId, ReasoningEffort,
    SessionId, ToolLifecycleId, ToolOutcomeKind, UnixMillis, Window, WorkId,
};
use trogonai_harness_upgrade::revision::is_valid_revision;
use trogonai_harness_upgrade::update_notes;
use trogonai_harness_upgrade::version::normalize_version;

use crate::input_completion_runtime::{SessionPicker as SessionPickerBehavior, sync_session_picker_window_start};

pub use crate::constants::{DEFAULT_CANCELLED_COMMAND_REPLAY_INLINE_LIMIT, DEFAULT_RESUME_PAGE_LIMIT};
use crate::constants::{SESSION_PICKER_CACHE_TTL, SESSION_PICKER_QUERY_CAP};

/// How background tasks are treated while changing the active session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundSessionPolicy {
    /// Keep workspace tasks available to the replacement session.
    CarryForward,
    /// Stop and forget tasks owned by the old session.
    StopAndForget,
}

/// Why a live session transition is being evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveSessionTransitionEvent {
    /// A replacement session requested a background-task policy.
    Request(BackgroundSessionPolicy),
    /// The active turn finished and a deferred policy may apply.
    Settle,
}

/// What a live session transition evaluation decided to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveSessionTransitionAction {
    /// Apply the requested policy immediately.
    ApplyNow(BackgroundSessionPolicy),
    /// Cancel the active turn and defer the policy until it settles.
    CancelAndDefer,
    /// Apply a policy that was deferred while a turn was processing.
    ApplyPending(BackgroundSessionPolicy),
    /// No state change is required.
    None,
}

/// The pending policy and action produced by [`decide_live_session_transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveSessionTransitionDecision {
    /// The policy waiting for the active turn to finish, if any.
    pub pending_policy: Option<BackgroundSessionPolicy>,
    /// The action the caller should take next.
    pub action: LiveSessionTransitionAction,
}

/// Decides how a requested session replacement interacts with an active turn.
#[must_use]
pub const fn decide_live_session_transition(
    cooperative: bool,
    processing: bool,
    pending_policy: Option<BackgroundSessionPolicy>,
    event: LiveSessionTransitionEvent,
) -> LiveSessionTransitionDecision {
    match event {
        LiveSessionTransitionEvent::Request(policy) => {
            if !cooperative || !processing {
                LiveSessionTransitionDecision {
                    pending_policy: None,
                    action: LiveSessionTransitionAction::ApplyNow(policy),
                }
            } else if pending_policy.is_none() {
                LiveSessionTransitionDecision {
                    pending_policy: Some(policy),
                    action: LiveSessionTransitionAction::CancelAndDefer,
                }
            } else {
                LiveSessionTransitionDecision {
                    pending_policy: Some(policy),
                    action: LiveSessionTransitionAction::None,
                }
            }
        }
        LiveSessionTransitionEvent::Settle => {
            if processing {
                LiveSessionTransitionDecision {
                    pending_policy,
                    action: LiveSessionTransitionAction::None,
                }
            } else if let Some(policy) = pending_policy {
                LiveSessionTransitionDecision {
                    pending_policy: None,
                    action: LiveSessionTransitionAction::ApplyPending(policy),
                }
            } else {
                LiveSessionTransitionDecision {
                    pending_policy: None,
                    action: LiveSessionTransitionAction::None,
                }
            }
        }
    }
}

/// Whether a history turn reached memory and any configured durable store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryAppendOutcome {
    /// The turn did not reach the live history or a durable store.
    Uncommitted,
    /// The durable boundary, when configured, landed before live history.
    Committed,
    /// Live history committed after durable persistence definitely refused it.
    CommittedWithPersistenceFailure(String),
}

/// Failure policy for a history transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryAppendMode {
    /// Propagate durable persistence failures.
    Strict,
    /// Report a definite durability refusal as uncommitted.
    VisualEpoch,
    /// Preserve a rendered turn in live history after a definite persistence refusal.
    FinishedPrompt,
}

/// Facts needed to describe an upgrade resume notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeNotice {
    /// The version label the installed build carries.
    pub version: String,
    /// Which channel the installed build came from.
    pub channel: trogonai_harness_types::Channel,
    /// The revision that was running before the upgrade, when known.
    pub previous_revision: String,
    /// The revision that was installed.
    pub revision: String,
}

/// Writes the upgrade resume notice body, including an optional notes link.
///
/// # Errors
///
/// Returns [`std::fmt::Error`] when the destination hyperlink cannot be rendered.
pub fn write_upgrade_notice_body(upgrade: &UpgradeNotice, out: &mut impl std::fmt::Write) -> std::fmt::Result {
    out.write_str("trogonai-agent has been updated to ")?;
    if upgrade.channel == trogonai_harness_types::Channel::Dev && is_valid_revision(&upgrade.revision) {
        let short_len = upgrade.revision.len().min(12);
        write!(
            out,
            "dev {} (v{})",
            &upgrade.revision[..short_len],
            normalize_version(&upgrade.version)
        )?;
    } else {
        write!(out, "v{}", normalize_version(&upgrade.version))?;
    }
    if let Some(destination) = update_notes::destination(
        upgrade.channel,
        &upgrade.version,
        &upgrade.previous_revision,
        &upgrade.revision,
    ) {
        out.write_char(' ')?;
        destination.write_hyperlink_label(out).map_err(|_| std::fmt::Error)?;
    }
    Ok(())
}

/// A cached resume view staged for publication.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResumeViewStage {
    /// No safe cached view was staged.
    #[default]
    None,
    /// The transcript entry containing the staged view.
    Ready(u32),
}

/// Why the next image identifier could not be recovered from resumed history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResumedHistoryImageIdError {
    /// The restored history does not contain a valid image catalog.
    #[error(transparent)]
    Catalog(#[from] trogonai_harness_images::ImageCatalogError),
    /// The restored catalog has no identifier left after its maximum.
    #[error(transparent)]
    Bounds(#[from] trogonai_harness_images::ImageIdBoundsError),
}

/// Finds the identifier immediately after every image restored from history.
///
/// # Errors
///
/// Returns [`ResumedHistoryImageIdError`] when history contains an invalid
/// catalog or its greatest image already has [`usize::MAX`] as its identifier.
pub fn next_image_id_for_resumed_history(history: &[HistoryTurn]) -> Result<usize, ResumedHistoryImageIdError> {
    let catalog = trogonai_harness_images::ImageCatalog::collect(history, &[])?;
    Ok(trogonai_harness_images::calculate_next_image_id(catalog.attachments())?.next_id)
}

/// Whether the resume picker lists this project or every project.
pub type SessionPickerScope = SessionListScope;

/// Why shutdown should preserve a resumable session identifier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResumeHandoffIntent {
    /// Ordinary shutdown, with no relaunch expected.
    #[default]
    None,
    /// A relaunch was requested.
    Requested,
    /// An upgrade requested a relaunch.
    UpgradeRequested,
}

/// The ordered result of evaluating a requested resume handoff.
///
/// Per-variant data keeps a session identifier out of states that cannot
/// produce a handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResumeHandoffState {
    /// No relaunch asked to preserve the session.
    NotRequested,
    /// A relaunch was requested without a writable session.
    MissingWritableSession,
    /// An ordinary relaunch found a pristine session.
    PristineSession,
    /// The writable session still has a degraded tail.
    DegradedSession,
    /// The session is safe to hand to a relaunch.
    Ready {
        /// The exact session the next process should resume.
        session_id: SessionId,
    },
}

impl ResumeHandoffState {
    /// Classifies handoff facts, checking guards in priority order.
    #[must_use]
    pub fn from_facts(intent: ResumeHandoffIntent, writable_session: Option<(&SessionId, bool, bool)>) -> Self {
        if intent == ResumeHandoffIntent::None {
            return Self::NotRequested;
        }
        let Some((session_id, is_pristine, has_unresolved_degraded_tail)) = writable_session else {
            return Self::MissingWritableSession;
        };
        if is_pristine && intent != ResumeHandoffIntent::UpgradeRequested {
            return Self::PristineSession;
        }
        if has_unresolved_degraded_tail {
            return Self::DegradedSession;
        }
        Self::Ready {
            session_id: session_id.clone(),
        }
    }
}

/// Whether handoff evaluation produced a session safe to resume.
#[must_use]
pub const fn should_create_resume_handoff(state: &ResumeHandoffState) -> bool {
    match state {
        ResumeHandoffState::NotRequested
        | ResumeHandoffState::MissingWritableSession
        | ResumeHandoffState::PristineSession
        | ResumeHandoffState::DegradedSession => false,
        ResumeHandoffState::Ready { .. } => true,
    }
}

/// An owned instruction for the next process to resume one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeHandoff {
    session_id: SessionId,
}

impl ResumeHandoff {
    /// Takes a successful handoff evaluation.
    #[must_use]
    pub fn from_state(state: ResumeHandoffState) -> Option<Self> {
        match state {
            ResumeHandoffState::NotRequested
            | ResumeHandoffState::MissingWritableSession
            | ResumeHandoffState::PristineSession
            | ResumeHandoffState::DegradedSession => None,
            ResumeHandoffState::Ready { session_id } => Some(Self { session_id }),
        }
    }

    /// The exact session the next process should resume.
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        &self.session_id
    }
}

/// What shutdown produced for the next process and whether it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShutdownOutcome {
    /// A session the relaunch should resume, when one was safe to hand off.
    pub handoff: Option<ResumeHandoff>,
    /// Why shutdown failed after a handoff was prepared, when it did.
    pub failure: Option<String>,
}

/// A change applied to both live session preferences and user defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPreferencePatch {
    /// A replacement model.
    pub model: Option<SettingsModel>,
    /// A replacement reasoning effort.
    pub effort: Option<ReasoningEffort>,
    /// A replacement inference mode.
    pub fast_mode: Option<bool>,
}

impl SessionPreferencePatch {
    fn user_settings_patch(&self) -> UserSettingsPatch {
        UserSettingsPatch {
            model_preference: self.model.clone().map(|model| ModelPreferencePatch {
                provider: ProviderId::Gateway,
                model,
            }),
            effort: self.effort.clone(),
            fast_mode: self.fast_mode,
            ..UserSettingsPatch::default()
        }
    }
}

/// Why a host-provided session store could not answer an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostSessionStoreError {
    /// This host does not provide durable sessions.
    #[error("the host session store is unavailable")]
    Unavailable,
    /// The requested session is not valid durable session data.
    #[error("the host session is invalid")]
    InvalidSession,
    /// The session is larger than the host accepts.
    #[error("the host session is too large")]
    SessionTooLarge,
    /// The revision supplied to a commit is no longer current.
    #[error("the host session changed before it could be committed")]
    RevisionConflict,
    /// The host refused a load.
    #[error("the host session could not be loaded")]
    LoadFailed,
    /// The host refused a commit.
    #[error("the host session could not be committed")]
    CommitFailed,
    /// The host refused a listing.
    #[error("the host sessions could not be listed")]
    ListFailed,
}

/// A host-backed session and the revision needed for its next commit.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedHostSession {
    /// Decoded durable session state.
    pub state: DurableSessionState,
    /// Opaque host revision bytes.
    pub revision: Vec<u8>,
}

/// One session offered by a host-backed listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSessionMetadata {
    /// Session identifier accepted by the durable codec.
    pub id: SessionId,
    /// Last host-observed update time.
    pub updated_at: UnixMillis,
}

/// Browser or embedder-owned durable session behavior.
///
/// This is local application behavior, like the completion layer's
/// `SessionPicker` contract. The host supplies storage; this unit owns the
/// meaning of a session, its revision, and its listing metadata.
pub trait HostSessionStore {
    /// Loads one session and its opaque revision, or reports that it is absent.
    fn load(&self, id: &SessionId) -> Result<Option<LoadedHostSession>, HostSessionStoreError>;

    /// Commits a whole snapshot against the revision previously loaded.
    fn commit(
        &self,
        state: &DurableSessionState,
        expected_revision: Option<&[u8]>,
    ) -> Result<Vec<u8>, HostSessionStoreError>;

    /// Lists the sessions this host offers for resume.
    fn list(&self) -> Result<Vec<HostSessionMetadata>, HostSessionStoreError>;
}

/// Failure while applying the session half of a preference commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreferenceSessionError {
    /// Startup preferences have not been installed.
    #[error(transparent)]
    Preferences(#[from] PreferencePatchError),
    /// A browser or embedder store refused the snapshot.
    #[error(transparent)]
    HostStore(#[from] HostSessionStoreError),
    /// The writable event log refused the preference event.
    #[error("the writable session refused the preference change")]
    WritableSession,
}

/// Outcome of committing one runtime preference patch.
///
/// Variants preserve all four combinations without success flags beside optional errors.
#[derive(Debug, PartialEq, Eq)]
pub enum PreferenceCommitResult {
    /// Both the user defaults and live session accepted the change.
    Complete {
        /// What writing the user settings changed.
        settings: CommitOutcome,
    },
    /// User settings succeeded, but the session write did not.
    SessionFailed {
        /// What writing the user settings changed.
        settings: CommitOutcome,
        /// Why the live session did not accept the change.
        error: PreferenceSessionError,
    },
    /// The session accepted the change, but user settings did not.
    SettingsFailed {
        /// Why the settings file did not accept the change.
        error: SettingsStoreError,
        /// Recovery artifacts left by legacy-field cleanup.
        cleanup: LegacyCleanup,
    },
    /// Neither independent write accepted the change.
    BothFailed {
        /// Why the settings file did not accept the change.
        settings_error: SettingsStoreError,
        /// Recovery artifacts left by legacy-field cleanup.
        cleanup: LegacyCleanup,
        /// Why the live session did not accept the change.
        session_error: PreferenceSessionError,
    },
}

impl PreferenceCommitResult {
    /// Combines the settings attempt with the session write result.
    #[must_use]
    pub fn from_parts(settings: CommitAttempt, session: Result<(), PreferenceSessionError>) -> Self {
        match (settings, session) {
            (CommitAttempt::Answered(settings), Ok(())) => Self::Complete { settings },
            (CommitAttempt::Answered(settings), Err(error)) => Self::SessionFailed { settings, error },
            (CommitAttempt::Failed(failure), Ok(())) => Self::SettingsFailed {
                error: failure.error,
                cleanup: failure.cleanup,
            },
            (CommitAttempt::Failed(failure), Err(session_error)) => Self::BothFailed {
                settings_error: failure.error,
                cleanup: failure.cleanup,
                session_error,
            },
        }
    }
}

/// Why a live preference patch could not be applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreferencePatchError {
    /// Startup preferences have not been installed yet.
    #[error("session preferences are unavailable")]
    SessionPreferencesUnavailable,
}

/// Why native session lifecycle orchestration could not finish.
#[derive(Debug, thiserror::Error)]
pub enum NativeSessionError {
    /// No native session store was installed.
    #[error("native session persistence is unavailable")]
    StoreUnavailable,
    /// A new writable session could not be started.
    #[error(transparent)]
    Start(#[from] SessionStartError),
    /// A persisted session could not be resumed for writing.
    #[error(transparent)]
    Resume(#[from] WritableResumeError),
    /// The writable session could not converge on a durable boundary.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

/// Why final native-state settlement could not reach a known boundary.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeSettlementError {
    /// The caller had no whole-state snapshot for a required replacement.
    #[error("the current session state is required to settle native persistence")]
    CurrentStateRequired,
    /// The session store refused the settlement.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

/// What happened while a native writable session was closed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NativeSessionCloseOutcome {
    /// A relaunch handoff, only when settlement reached a valid boundary.
    pub handoff: Option<ResumeHandoff>,
    /// Why final state settlement failed, while close still proceeded.
    pub settlement_error: Option<NativeSettlementError>,
    /// Why the final checkpoint failed, while close still proceeded.
    pub checkpoint_error: Option<CommitError>,
}

/// Why a durable state could not be projected from the live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CurrentStateError {
    /// Neither a native nor host-backed session is active.
    #[error("there is no active durable session")]
    NoActiveSession,
}

/// Why an accepted history turn could not reach durable persistence.
#[derive(Debug, thiserror::Error)]
pub enum HistoryCommitError {
    /// No active durable state was available after a writable was found.
    #[error(transparent)]
    CurrentState(#[from] CurrentStateError),
    /// The native event log refused the commit.
    #[error(transparent)]
    Native(#[from] CommitError),
    /// The host-backed store refused the snapshot.
    #[error(transparent)]
    Host(#[from] HostSessionStoreError),
}

/// Why a durable session could not be installed into the live runtime.
#[derive(Debug, thiserror::Error)]
pub enum SessionHydrationError {
    /// Restored image identifiers were invalid or exhausted.
    #[error(transparent)]
    ImageIds(#[from] ResumedHistoryImageIdError),
    /// The restored context boundary was past the restored history.
    #[error(transparent)]
    Context(#[from] InvalidContextHistoryStart),
}

/// Why a session title could not be persisted.
#[derive(Debug, thiserror::Error)]
pub enum RenameSessionError {
    /// The requested title is not valid.
    #[error(transparent)]
    Title(#[from] SessionTitleError),
    /// No native writable session is active.
    #[error("there is no active session to rename")]
    NoActiveSession,
    /// The display sidecar could not be written.
    #[error(transparent)]
    Sidecar(#[from] trogonai_harness_session::WriteSidecarError),
}

/// Why a user-supplied session title cannot be installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SessionTitleError {
    /// ASCII whitespace was the whole title.
    #[error("the session title is empty")]
    Empty,
    /// The title is larger than the display sidecar accepts.
    #[error("the session title is too long")]
    TooLong,
    /// The title contains an ASCII control byte.
    #[error("the session title contains a control character")]
    Invalid,
}

/// Validates and trims a session title.
///
/// Only ASCII space, tab, carriage return, and newline are trimmed; Unicode whitespace remains
/// part of the title.
pub fn validate_session_title(raw: &str) -> Result<&str, SessionTitleError> {
    let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.is_empty() {
        return Err(SessionTitleError::Empty);
    }
    if trimmed.len() > trogonai_harness_session::display_metadata::MAX_TITLE_BYTES {
        return Err(SessionTitleError::TooLong);
    }
    if trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(SessionTitleError::Invalid);
    }
    Ok(trimmed)
}

struct PendingCancelledCommand {
    lifecycle_id: ToolLifecycleId,
    capture: Capture,
    cancelled: bool,
    completed: bool,
    command_artifact_handle: Option<String>,
}

impl std::fmt::Debug for PendingCancelledCommand {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingCancelledCommand")
            .field("lifecycle_id", &self.lifecycle_id)
            .field("capture", &self.capture)
            .field("cancelled", &self.cancelled)
            .field("completed", &self.completed)
            .field("command_artifact_handle", &self.command_artifact_handle)
            .finish()
    }
}

/// Coordinates partial command output with an interrupted history turn.
///
/// `ToolLifecycleId` is owned directly.
#[derive(Debug, Default)]
pub struct CancelledCommandRuntime {
    pending: Option<PendingCancelledCommand>,
}

impl CancelledCommandRuntime {
    async fn discard_pending(&mut self) {
        if let Some(mut pending) = self.pending.take() {
            pending.capture.discard().await;
        }
    }

    async fn ensure_pending(
        &mut self,
        lifecycle_id: &ToolLifecycleId,
        spool: Option<Arc<dyn ReplaySpoolStore>>,
    ) -> &mut PendingCancelledCommand {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.lifecycle_id != *lifecycle_id)
        {
            self.discard_pending().await;
        }
        self.pending.get_or_insert_with(|| PendingCancelledCommand {
            lifecycle_id: lifecycle_id.clone(),
            capture: Capture::new(DEFAULT_CANCELLED_COMMAND_REPLAY_INLINE_LIMIT, spool),
            cancelled: false,
            completed: false,
            command_artifact_handle: None,
        })
    }

    /// Records command output only after the presentation callback accepted it.
    pub async fn record_applied_output(
        &mut self,
        lifecycle_id: &ToolLifecycleId,
        stream: Stream,
        bytes: &[u8],
        spool: Option<Arc<dyn ReplaySpoolStore>>,
    ) {
        self.ensure_pending(lifecycle_id, spool)
            .await
            .capture
            .append_accepted(stream, bytes)
            .await;
    }

    /// Records a terminal command event, discarding ordinary or non-command
    /// candidates immediately.
    pub async fn record_terminal(&mut self, terminal: &FinishedTool, captured_command: bool) {
        if !captured_command
            || !matches!(
                terminal.outcome.kind,
                ToolOutcomeKind::Cancelled | ToolOutcomeKind::Unknown
            )
        {
            if self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.lifecycle_id == terminal.id)
            {
                self.discard_pending().await;
            }
            return;
        }

        let pending = self.ensure_pending(&terminal.id, None).await;
        pending.cancelled = true;
        pending.command_artifact_handle = terminal.command_artifact_handle.clone();
    }

    /// Seals output after the command-output stream reports completion.
    pub async fn record_output_complete(&mut self, lifecycle_id: &ToolLifecycleId) {
        let Some(pending) = self
            .pending
            .as_mut()
            .filter(|pending| pending.lifecycle_id == *lifecycle_id)
        else {
            return;
        };
        pending.capture.seal().await;
        pending.completed = true;
    }

    /// Enriches the matching interrupted command turn with durable replay data.
    pub async fn enrich_interrupted_turn(&mut self, mut turn: HistoryTurn) -> HistoryTurn {
        let Some(mut pending) = self.pending.take() else {
            return turn;
        };
        let matches = match &turn {
            HistoryTurn::Interrupted(interrupted) => interrupted.tool_call.as_ref().is_some_and(|call| {
                pending.cancelled
                    && pending.completed
                    && call.id == pending.lifecycle_id.call
                    && trogonai_harness_contracts::is_captured_command_call(call.name.as_str(), &call.arguments_json)
            }),
            HistoryTurn::CompactedSummary(_) | HistoryTurn::Assistant(_) => false,
        };
        if !matches {
            pending.capture.discard().await;
            return turn;
        }

        let output_replay = pending.capture.retain().await;
        if let HistoryTurn::Interrupted(interrupted) = &mut turn {
            interrupted.cancelled_command = Some(CancelledCommandPresentation {
                output_replay,
                command_artifact_handle: pending.command_artifact_handle.take(),
            });
        }
        pending.capture.release_retained().await;
        turn
    }

    /// Deletes any replay candidate still owned by the application runtime.
    pub async fn clear(&mut self) {
        self.discard_pending().await;
    }
}

/// Application-owned session persistence state that does not perform I/O.
///
/// Platform I/O remains behind `trogonai-harness-session` and the injected host-store
/// behavior; this value owns both session handles and the interaction state.
pub struct PersistenceState<H> {
    store: Option<SessionStore>,
    writable: Option<NativeWritableSession>,
    host_store: Option<H>,
    host_session: Option<LoadedHostSession>,
    session_picker: SessionPickerRuntime,
    workspace_preferences: Option<DurableSessionPreferences>,
    session_preferences: Option<DurableSessionPreferences>,
    process_model_override: Option<ModelId>,
    degraded_warning_emitted: bool,
    resume_handoff_intent: ResumeHandoffIntent,
    pending_live_session_policy: Option<BackgroundSessionPolicy>,
    shutdown_failure: Option<String>,
    cancelled_commands: CancelledCommandRuntime,
    session_title: Option<String>,
}
/// Persistence for surfaces whose host stores remain local to their executor.
pub type Persistence = PersistenceState<Rc<dyn HostSessionStore>>;

/// A native session cannot install an executor-local host store.
pub enum NoHostSessionStore {}

impl std::ops::Deref for NoHostSessionStore {
    type Target = dyn HostSessionStore;
    fn deref(&self) -> &Self::Target {
        match *self {}
    }
}

/// Native persistence with the same session state and no local host-store seam.
pub type NativePersistence = PersistenceState<NoHostSessionStore>;

impl<H> Default for PersistenceState<H> {
    fn default() -> Self {
        Self {
            store: Default::default(),
            writable: Default::default(),
            host_store: Default::default(),
            host_session: Default::default(),
            session_picker: Default::default(),
            workspace_preferences: Default::default(),
            session_preferences: Default::default(),
            process_model_override: Default::default(),
            degraded_warning_emitted: Default::default(),
            resume_handoff_intent: Default::default(),
            pending_live_session_policy: Default::default(),
            shutdown_failure: Default::default(),
            cancelled_commands: Default::default(),
            session_title: Default::default(),
        }
    }
}

impl Persistence {
    /// Installs the browser or embedder session behavior.
    pub fn install_host_store(&mut self, store: Rc<dyn HostSessionStore>) {
        self.host_store = Some(store);
    }
}

impl<H> std::fmt::Debug for PersistenceState<H> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Persistence")
            .field("store", &self.store)
            .field("writable", &self.writable)
            .field("host_store", &self.host_store.is_some())
            .field("host_session", &self.host_session)
            .field("session_picker", &self.session_picker)
            .field("workspace_preferences", &self.workspace_preferences)
            .field("session_preferences", &self.session_preferences)
            .field("process_model_override", &self.process_model_override)
            .field("degraded_warning_emitted", &self.degraded_warning_emitted)
            .field("resume_handoff_intent", &self.resume_handoff_intent)
            .field("pending_live_session_policy", &self.pending_live_session_policy)
            .field("shutdown_failure", &self.shutdown_failure)
            .field("cancelled_commands", &self.cancelled_commands)
            .field("session_title", &self.session_title)
            .finish()
    }
}

impl<H: std::ops::Deref<Target = dyn HostSessionStore>> PersistenceState<H> {
    /// Installs the native session store assembled by the application root.
    pub fn install_store(&mut self, store: SessionStore) {
        self.store = Some(store);
    }

    /// Native session store, when this runtime has durable filesystem sessions.
    #[must_use]
    pub const fn store(&self) -> Option<&SessionStore> {
        self.store.as_ref()
    }

    /// Resumes a native session and installs it only after loading succeeds.
    ///
    /// Keeping the current writable until the requested session is ready
    /// prevents a failed resume from destroying the active session.
    pub async fn resume_native_session(
        &mut self,
        target: &ResumeTarget,
        options: &ResumeOptions,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
    ) -> Result<(), NativeSessionError> {
        let store = self.store.as_ref().ok_or(NativeSessionError::StoreUnavailable)?;
        let writable = store
            .resume_target_for_write(target, options, images, wait, host)
            .await?;
        self.session_preferences = Some(writable.state().preferences.clone());
        self.writable = Some(NativeWritableSession::from_conversation(writable));
        Ok(())
    }

    /// Replaces the writable session, returning the previous owner.
    pub fn replace_writable(&mut self, writable: Option<NativeWritableSession>) -> Option<NativeWritableSession> {
        std::mem::replace(&mut self.writable, writable)
    }

    /// Writable native session currently owned by the application.
    #[must_use]
    pub fn writable(&self) -> Option<&NativeWritableSession> {
        self.writable.as_ref()
    }

    /// Writable native session currently owned by the application.
    pub fn writable_mut(&mut self) -> Option<&mut NativeWritableSession> {
        self.writable.as_mut()
    }

    /// Retries an unresolved native tail against a current whole-state snapshot.
    pub async fn converge_degraded_tail(
        &mut self,
        current_state: DurableSessionState,
        options: &SessionLogOptions,
        host: &SessionHost<'_>,
    ) -> Result<(), NativeSessionError> {
        let Some(writable) = self.writable.as_mut() else {
            return Ok(());
        };
        if writable.degraded_tail().is_none() {
            return Ok(());
        }
        writable
            .retry_degraded_with_state_replacement(current_state, options, host)
            .await?;
        self.degraded_warning_emitted = false;
        Ok(())
    }

    /// Settles, checkpoints, and releases the native writable session.
    pub async fn close_native_session(
        &mut self,
        current_state: Option<DurableSessionState>,
        options: &SessionLogOptions,
        host: &SessionHost<'_>,
    ) -> NativeSessionCloseOutcome {
        let intent = self.take_resume_handoff_intent();
        let Some(mut writable) = self.writable.take() else {
            return NativeSessionCloseOutcome::default();
        };

        let mut settlement_error = None;
        if writable.degraded_tail().is_some() {
            match current_state.clone() {
                Some(state) => {
                    if let Err(error) = writable
                        .retry_degraded_with_state_replacement(state, options, host)
                        .await
                    {
                        settlement_error = Some(error.into());
                    } else {
                        self.degraded_warning_emitted = false;
                    }
                }
                None => {
                    settlement_error = Some(NativeSettlementError::CurrentStateRequired);
                }
            }
        }
        if settlement_error.is_none() && writable.needs_final_state_replacement() {
            match current_state {
                Some(state) => {
                    if let Err(error) = writable
                        .commit_state_replacement(
                            state,
                            ReplacementReason::Compaction,
                            FailedTailDisposition::RetryExpectedTail,
                            options,
                            host,
                        )
                        .await
                    {
                        settlement_error = Some(error.into());
                    }
                }
                None => {
                    settlement_error = Some(NativeSettlementError::CurrentStateRequired);
                }
            }
        }
        if settlement_error.is_none() {
            writable.publish_listing_if_behind(options, host).await;
        }
        if settlement_error.is_none()
            && intent != ResumeHandoffIntent::None
            && let Err(error) = writable.validate_resume_boundary(options, host).await
        {
            settlement_error = Some(error.into());
        }
        let checkpoint_error = writable
            .write_checkpoint_if_due(CheckpointDemand::EnsurePresent, options, host)
            .await
            .err();
        let handoff = if settlement_error.is_none() {
            ResumeHandoff::from_state(ResumeHandoffState::from_facts(
                intent,
                Some((
                    writable.active_id(),
                    writable.is_pristine_started(),
                    writable.degraded_tail().is_some(),
                )),
            ))
        } else {
            None
        };
        NativeSessionCloseOutcome {
            handoff,
            settlement_error,
            checkpoint_error,
        }
    }

    /// Loads and owns one host-backed session.
    pub fn load_host_session(&mut self, id: &SessionId) -> Result<bool, HostSessionStoreError> {
        let store = self.host_store.as_ref().ok_or(HostSessionStoreError::Unavailable)?;
        self.host_session = store.load(id)?;
        Ok(self.host_session.is_some())
    }

    /// Installs one host snapshot and its matching compare-and-swap revision.
    pub fn install_loaded_host_session(&mut self, session: LoadedHostSession) {
        self.host_session = Some(session);
    }

    /// Starts a fresh host-backed session with no expected revision.
    pub fn install_fresh_host_session(&mut self, state: DurableSessionState) {
        self.host_session = Some(LoadedHostSession {
            state,
            revision: Vec::new(),
        });
    }

    /// Commits the currently owned host snapshot and advances its revision.
    pub fn commit_host_session(&mut self) -> Result<(), HostSessionStoreError> {
        let store = self.host_store.as_ref().ok_or(HostSessionStoreError::Unavailable)?;
        let session = self
            .host_session
            .as_ref()
            .ok_or(HostSessionStoreError::InvalidSession)?;
        let expected_revision = (!session.revision.is_empty()).then_some(session.revision.as_slice());
        let mut state = session.state.clone();
        if let Some(preferences) = &self.session_preferences {
            state.preferences = preferences.clone();
        }
        let revision = store.commit(&state, expected_revision)?;
        let session = self.host_session.as_mut().expect("the session was borrowed above");
        session.state = state;
        session.revision = revision;
        Ok(())
    }

    /// Lists host-backed sessions without changing the active one.
    pub fn list_host_sessions(&self) -> Result<Vec<HostSessionMetadata>, HostSessionStoreError> {
        self.host_store
            .as_ref()
            .ok_or(HostSessionStoreError::Unavailable)?
            .list()
    }

    /// Active session identifier, preferring the writable native session.
    #[must_use]
    pub fn active_session_id(&self) -> Option<&SessionId> {
        if let Some(writable) = &self.writable {
            return Some(writable.active_id());
        }
        self.host_session.as_ref().map(|session| &session.state.id)
    }

    /// Child storage authority belonging to the active native session.
    pub fn child_capability(&mut self) -> Option<&mut SessionChildCapability> {
        self.writable.as_mut()?.child_capability().ok()
    }

    /// Session picker state and page coordination.
    #[must_use]
    pub const fn session_picker(&self) -> &SessionPickerRuntime {
        &self.session_picker
    }

    /// Mutable session picker state and page coordination.
    pub const fn session_picker_mut(&mut self) -> &mut SessionPickerRuntime {
        &mut self.session_picker
    }

    /// Title shown for the active session.
    #[must_use]
    pub fn cached_session_title(&self) -> Option<&str> {
        self.session_title.as_deref()
    }

    /// Derives and freezes the title from the first usable prompt.
    pub fn ensure_cached_session_title(&mut self, history: &[HistoryTurn]) {
        if self.session_title.is_some() {
            return;
        }
        let display = trogonai_harness_session::display_metadata::DisplayMetadata::derive_from_history(history);
        if display.is_present() {
            self.session_title = Some(display.title().to_owned());
        }
    }

    /// Projects the live session into the whole state durable stores accept.
    pub fn snapshot_current_state(
        &self,
        session: &mut SessionRuntime,
        total_input_tokens: u64,
        total_output_tokens: u64,
        updated_at: UnixMillis,
    ) -> Result<DurableSessionState, CurrentStateError> {
        let mut state = self
            .writable
            .as_ref()
            .map(|writable| writable.state().clone())
            .or_else(|| self.host_session.as_ref().map(|host| host.state.clone()))
            .ok_or(CurrentStateError::NoActiveSession)?;
        state.updated_at = updated_at;
        state.conversation_language = session.conversation_language().clone();
        state.history = DurableHistory::restored(session.snapshot_history(), session.context_history_start())
            .expect("the runtime owns a context start inside its own history");
        state.total_input_tokens = total_input_tokens;
        state.total_output_tokens = total_output_tokens;
        state.permission_state = session.permissions().clone();
        if let Some(preferences) = &self.session_preferences {
            state.preferences = preferences.clone();
        }
        Ok(state)
    }

    /// Restores canonical history, permissions, usage-facing preferences, and
    /// the next image identifier before presentation replay begins.
    pub fn hydrate_resumed_session(
        &mut self,
        session: &mut SessionRuntime,
        state: &DurableSessionState,
    ) -> Result<usize, SessionHydrationError> {
        let next_image_id = next_image_id_for_resumed_history(state.history.turns())?;
        session.restore(
            RestoredSession::new(state.conversation_language.clone(), state.history.turns().to_vec())
                .with_context_history_start(state.history.context_start())
                .with_permissions(state.permission_state.clone()),
        )?;
        self.session_preferences = Some(state.preferences.clone());
        if let Some(writable) = &mut self.writable {
            writable.mark_resume_view_stale();
        }
        Ok(next_image_id)
    }

    fn finish_after_definite_persistence_failure(
        &mut self,
        session: &mut SessionRuntime,
        prepared: HistoryTurn,
        error: &HistoryCommitError,
    ) -> HistoryAppendOutcome {
        let reason = error.to_string();
        session.commit_prepared_history_entry(prepared);
        self.ensure_cached_session_title(session.history());
        self.degraded_warning_emitted = true;
        self.record_shutdown_failure(reason.clone());
        HistoryAppendOutcome::CommittedWithPersistenceFailure(reason)
    }

    /// Prepares a canonical turn, persists it, then commits it to live history.
    #[allow(clippy::too_many_arguments)]
    pub async fn append_history_turn(
        &mut self,
        session: &mut SessionRuntime,
        turn: HistoryTurn,
        total_input_tokens: u64,
        total_output_tokens: u64,
        work_id: Option<WorkId>,
        timestamp: UnixMillis,
        mode: HistoryAppendMode,
        options: &SessionLogOptions,
        host: &SessionHost<'_>,
    ) -> Result<HistoryAppendOutcome, HistoryCommitError> {
        let prepared = session.prepare_history_entry(self.cancelled_commands.enrich_interrupted_turn(turn).await);

        if self.writable.is_none() && self.host_session.is_none() {
            session.commit_prepared_history_entry(prepared);
            self.ensure_cached_session_title(session.history());
            return Ok(HistoryAppendOutcome::Committed);
        }
        let mut current = match self.snapshot_current_state(session, total_input_tokens, total_output_tokens, timestamp)
        {
            Ok(current) => current,
            Err(error) => {
                let error = HistoryCommitError::from(error);
                return match mode {
                    HistoryAppendMode::Strict => Err(error),
                    HistoryAppendMode::VisualEpoch => Ok(HistoryAppendOutcome::Uncommitted),
                    HistoryAppendMode::FinishedPrompt => {
                        Ok(self.finish_after_definite_persistence_failure(session, prepared, &error))
                    }
                };
            }
        };
        current.history = DurableHistory::restored(
            session.snapshot_history_with_prepared_entry(&prepared),
            session.context_history_start(),
        )
        .expect("a prepared append preserves the live context boundary");

        if self.host_session.is_some() {
            let previous = self
                .host_session
                .as_ref()
                .expect("the host session was checked above")
                .state
                .clone();
            self.host_session
                .as_mut()
                .expect("the host session was checked above")
                .state = current.clone();
            if let Err(error) = self.commit_host_session() {
                self.host_session
                    .as_mut()
                    .expect("the host session was checked above")
                    .state = previous;
                let error = HistoryCommitError::from(error);
                return match mode {
                    HistoryAppendMode::Strict => Err(error),
                    HistoryAppendMode::VisualEpoch => Ok(HistoryAppendOutcome::Uncommitted),
                    HistoryAppendMode::FinishedPrompt => {
                        Ok(self.finish_after_definite_persistence_failure(session, prepared, &error))
                    }
                };
            }
        }

        let Some(writable) = self.writable.as_mut() else {
            session.commit_prepared_history_entry(prepared);
            self.ensure_cached_session_title(session.history());
            return Ok(HistoryAppendOutcome::Committed);
        };
        if writable.degraded_tail().is_some() {
            if let Err(error) = writable
                .retry_degraded_with_state_replacement(current.clone(), options, host)
                .await
            {
                self.degraded_warning_emitted = true;
                let error = HistoryCommitError::from(error);
                return match mode {
                    HistoryAppendMode::Strict => Err(error),
                    HistoryAppendMode::VisualEpoch => Ok(HistoryAppendOutcome::Uncommitted),
                    HistoryAppendMode::FinishedPrompt if history_commit_is_uncertain(&error) => Err(error),
                    HistoryAppendMode::FinishedPrompt => {
                        Ok(self.finish_after_definite_persistence_failure(session, prepared, &error))
                    }
                };
            }
            self.degraded_warning_emitted = false;
            session.commit_prepared_history_entry(prepared);
            self.ensure_cached_session_title(session.history());
            return Ok(HistoryAppendOutcome::Committed);
        }
        self.degraded_warning_emitted = false;

        let mut prepared = prepared;
        if let Err(error) = writable.prepare_history_turn_for_commit(&mut prepared).await {
            self.degraded_warning_emitted = true;
            let error = HistoryCommitError::from(error);
            return match mode {
                HistoryAppendMode::Strict => Err(error),
                HistoryAppendMode::VisualEpoch => Ok(HistoryAppendOutcome::Uncommitted),
                HistoryAppendMode::FinishedPrompt => {
                    Ok(self.finish_after_definite_persistence_failure(session, prepared, &error))
                }
            };
        }
        let event = Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: session.conversation_language().clone(),
            total_input_tokens,
            total_output_tokens,
            work_id,
            turn: prepared.clone(),
        });
        let outcome = match writable
            .append_event(
                event,
                timestamp,
                FailedTailDisposition::RetryExpectedTail,
                options,
                host,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(CommitError::Format(trogonai_harness_session::EventLogError::FrameTooLarge)) => writable
                .commit_state_replacement(
                    current,
                    ReplacementReason::Compaction,
                    FailedTailDisposition::RetryExpectedTail,
                    options,
                    host,
                )
                .await
                .map(|_| ())
                .map_err(HistoryCommitError::from),
            Err(error) => {
                self.degraded_warning_emitted = true;
                let error = HistoryCommitError::from(error);
                match mode {
                    HistoryAppendMode::Strict => Err(error),
                    HistoryAppendMode::VisualEpoch => return Ok(HistoryAppendOutcome::Uncommitted),
                    HistoryAppendMode::FinishedPrompt if history_commit_is_uncertain(&error) => Err(error),
                    HistoryAppendMode::FinishedPrompt => {
                        return Ok(self.finish_after_definite_persistence_failure(session, prepared, &error));
                    }
                }
            }
        };
        if let Err(error) = outcome {
            self.degraded_warning_emitted = true;
            return match mode {
                HistoryAppendMode::Strict => Err(error),
                HistoryAppendMode::VisualEpoch => Ok(HistoryAppendOutcome::Uncommitted),
                HistoryAppendMode::FinishedPrompt if history_commit_is_uncertain(&error) => Err(error),
                HistoryAppendMode::FinishedPrompt => {
                    Ok(self.finish_after_definite_persistence_failure(session, prepared, &error))
                }
            };
        }
        session.commit_prepared_history_entry(prepared);
        self.ensure_cached_session_title(session.history());
        Ok(HistoryAppendOutcome::Committed)
    }

    /// Adds a finished prompt and transfers snapshot ownership only after its
    /// history transaction commits.
    #[allow(clippy::too_many_arguments)]
    pub async fn append_finished_prompt(
        &mut self,
        session: &mut SessionRuntime,
        finished: &FinishedPrompt,
        total_input_tokens: u64,
        total_output_tokens: u64,
        work_id: Option<WorkId>,
        timestamp: UnixMillis,
        mode: HistoryAppendMode,
        options: &SessionLogOptions,
        host: &SessionHost<'_>,
    ) -> Result<HistoryAppendOutcome, HistoryCommitError> {
        let outcome = self
            .append_history_turn(
                session,
                finished.turn.clone(),
                total_input_tokens,
                total_output_tokens,
                work_id,
                timestamp,
                mode,
                options,
                host,
            )
            .await;
        match outcome {
            Ok(
                outcome @ (HistoryAppendOutcome::Committed | HistoryAppendOutcome::CommittedWithPersistenceFailure(_)),
            ) => {
                finished.accept_snapshot_files();
                Ok(outcome)
            }
            Ok(HistoryAppendOutcome::Uncommitted) => Ok(HistoryAppendOutcome::Uncommitted),
            Err(error @ HistoryCommitError::Native(CommitError::Indeterminate))
            | Err(error @ HistoryCommitError::Native(CommitError::CompactionIndeterminate)) => {
                finished.accept_snapshot_files();
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Persists the turn recovery may continue.
    pub async fn set_recovery_checkpoint(
        &mut self,
        checkpoint: RecoveryCheckpoint,
        timestamp: UnixMillis,
        mut current_state: DurableSessionState,
        options: &SessionLogOptions,
        host: &SessionHost<'_>,
    ) -> Result<(), NativeSessionError> {
        let Some(writable) = self.writable.as_mut() else {
            return Err(NativeSessionError::StoreUnavailable);
        };
        if writable.degraded_tail().is_some() {
            writable
                .retry_degraded_with_state_replacement(current_state.clone(), options, host)
                .await?;
        }
        let event = Event::RecoveryCheckpointSet(Box::new(RecoveryCheckpointSet {
            checkpoint: checkpoint.clone(),
        }));
        match writable
            .append_event(
                event,
                timestamp,
                FailedTailDisposition::RetryExpectedTail,
                options,
                host,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(CommitError::Format(trogonai_harness_session::EventLogError::FrameTooLarge)) => {
                current_state.recovery_checkpoint = Some(checkpoint);
                writable
                    .commit_state_replacement(
                        current_state,
                        ReplacementReason::Compaction,
                        FailedTailDisposition::RetryExpectedTail,
                        options,
                        host,
                    )
                    .await?;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Current recovery checkpoint, detached from the writable owner.
    #[must_use]
    pub fn snapshot_recovery_checkpoint(&self) -> Option<RecoveryCheckpoint> {
        self.writable
            .as_ref()
            .and_then(|writable| writable.state().recovery_checkpoint.clone())
    }

    /// Compacts model context and persists the new whole-state boundary only
    /// when the context start moved.
    #[allow(clippy::too_many_arguments)]
    pub async fn compact_history(
        &mut self,
        session: &mut SessionRuntime,
        total_input_tokens: u64,
        total_output_tokens: u64,
        timestamp: UnixMillis,
        options: &SessionLogOptions,
        host: &SessionHost<'_>,
    ) -> Result<bool, NativeSessionError> {
        let previous = session.context_history_start();
        session.force_compaction();
        if session.context_history_start() == previous || self.writable.is_none() {
            return Ok(false);
        }
        let current = self
            .snapshot_current_state(session, total_input_tokens, total_output_tokens, timestamp)
            .map_err(|_| NativeSessionError::StoreUnavailable)?;
        let writable = self.writable.as_mut().expect("the writable was checked above");
        if writable.degraded_tail().is_some() {
            writable
                .retry_degraded_with_state_replacement(current.clone(), options, host)
                .await?;
        }
        writable
            .commit_state_replacement(
                current,
                ReplacementReason::Compaction,
                FailedTailDisposition::RetryExpectedTail,
                options,
                host,
            )
            .await?;
        Ok(true)
    }

    /// Renames the active native session in its sidecar and listing index.
    ///
    /// Index failure is best effort because the sidecar remains authoritative.
    pub async fn rename_active_session(&mut self, raw: &str) -> Result<(), RenameSessionError> {
        let title = validate_session_title(raw)?.to_owned();
        self.session_title = Some(title.clone());
        let writable = self.writable.as_ref().ok_or(RenameSessionError::NoActiveSession)?;
        let existing = DisplayMetadata::read_sidecar_or_fallback(writable.store())
            .await
            .unwrap_or_default();
        let renamed = DisplayMetadata::Present {
            title: title.clone(),
            preview: existing.preview().map(str::to_owned),
            origin_workspace_root: existing
                .origin_workspace_root()
                .map(str::to_owned)
                .or_else(|| Some(writable.state().origin_workspace_root.as_str().to_owned())),
        };
        renamed.write_sidecar(writable.store()).await?;
        if let Some(store) = &self.store {
            let _ = set_indexed_title(store, writable.active_id(), &title).await;
        }
        Ok(())
    }

    /// Preferences inherited by new sessions in this workspace.
    #[must_use]
    pub const fn workspace_preferences(&self) -> Option<&DurableSessionPreferences> {
        self.workspace_preferences.as_ref()
    }

    /// Preferences currently governing the live session.
    #[must_use]
    pub const fn session_preferences(&self) -> Option<&DurableSessionPreferences> {
        self.session_preferences.as_ref()
    }

    /// Process-level model override, when one outranks persisted preferences.
    #[must_use]
    pub const fn process_model_override(&self) -> Option<&ModelId> {
        self.process_model_override.as_ref()
    }

    /// Installs the preference state used at startup.
    pub fn configure_startup_preferences(
        &mut self,
        configured: DurableSessionPreferences,
        source: ConfigSource,
        selected_model: ModelId,
    ) {
        replace_preferences(&mut self.workspace_preferences, &configured);
        replace_preferences(&mut self.session_preferences, &configured);
        self.process_model_override = match source {
            ConfigSource::CompiledDefault
            | ConfigSource::UserGlobal
            | ConfigSource::Project
            | ConfigSource::UserWorkspace => None,
            ConfigSource::ProcessOverride => Some(selected_model),
        };
    }

    /// Applies a patch to the live session before any user-default commit.
    pub fn apply_runtime_preferences(
        &mut self,
        patch: &SessionPreferencePatch,
    ) -> Result<UserSettingsPatch, PreferencePatchError> {
        apply_preference_patch(&mut self.session_preferences, patch)?;
        Ok(patch.user_settings_patch())
    }

    /// Appends the live preference change to the writable event log.
    ///
    /// A degraded tail is converged first so the new event never writes past an unresolved
    /// boundary.
    pub async fn append_writable_preference_event(
        &mut self,
        patch: &SessionPreferencePatch,
        timestamp: UnixMillis,
        current_state: DurableSessionState,
        options: &SessionLogOptions,
        host: &SessionHost<'_>,
    ) -> Result<(), PreferenceSessionError> {
        let Some(writable) = self.writable.as_mut() else {
            return Ok(());
        };
        if writable.degraded_tail().is_some() {
            writable
                .retry_degraded_with_state_replacement(current_state, options, host)
                .await
                .map_err(|_| PreferenceSessionError::WritableSession)?;
            self.degraded_warning_emitted = false;
        }
        writable
            .append_event(
                Event::PreferencesChanged(PreferencesChanged {
                    provider: None,
                    service_tier: None,
                    model: patch.model.as_ref().map(|model| model.model_id().clone()),
                    effort: patch.effort.clone(),
                    fast_mode: patch.fast_mode,
                }),
                timestamp,
                FailedTailDisposition::RetryExpectedTail,
                options,
                host,
            )
            .await
            .map(|_| ())
            .map_err(|_| {
                self.degraded_warning_emitted = true;
                PreferenceSessionError::WritableSession
            })
    }

    /// Applies a successfully committed patch to workspace defaults.
    pub fn apply_committed_workspace_preferences(
        &mut self,
        patch: &SessionPreferencePatch,
    ) -> Result<(), PreferencePatchError> {
        apply_preference_patch(&mut self.workspace_preferences, patch)
    }

    /// Whether the persistence warning has already been shown.
    #[must_use]
    pub const fn degraded_warning_emitted(&self) -> bool {
        self.degraded_warning_emitted
    }

    /// Requests an ordinary relaunch handoff.
    pub const fn request_resume_handoff(&mut self) {
        self.resume_handoff_intent = ResumeHandoffIntent::Requested;
    }

    /// Requests an upgrade relaunch handoff.
    pub const fn request_upgrade_resume_handoff(&mut self) {
        self.resume_handoff_intent = ResumeHandoffIntent::UpgradeRequested;
    }

    /// Consumes the pending handoff request.
    pub const fn take_resume_handoff_intent(&mut self) -> ResumeHandoffIntent {
        let intent = self.resume_handoff_intent;
        self.resume_handoff_intent = ResumeHandoffIntent::None;
        intent
    }

    /// Applies one live-session transition decision to persistence state.
    pub fn apply_live_session_transition(
        &mut self,
        cooperative: bool,
        processing: bool,
        event: LiveSessionTransitionEvent,
    ) -> LiveSessionTransitionAction {
        let decision = decide_live_session_transition(cooperative, processing, self.pending_live_session_policy, event);
        self.pending_live_session_policy = decision.pending_policy;
        decision.action
    }

    /// Pending background-task policy waiting for the active turn to finish.
    #[must_use]
    pub const fn pending_live_session_policy(&self) -> Option<BackgroundSessionPolicy> {
        self.pending_live_session_policy
    }

    /// Records a shutdown failure after handoff preparation.
    pub fn record_shutdown_failure(&mut self, reason: impl Into<String>) {
        self.shutdown_failure = Some(reason.into());
    }

    /// Consumes a persistence failure recorded for orderly shutdown reporting.
    pub fn take_shutdown_failure(&mut self) -> Option<String> {
        self.shutdown_failure.take()
    }
}

fn history_commit_is_uncertain(error: &HistoryCommitError) -> bool {
    matches!(
        error,
        HistoryCommitError::Native(CommitError::Indeterminate | CommitError::CompactionIndeterminate)
    )
}

fn replace_preferences(target: &mut Option<DurableSessionPreferences>, source: &DurableSessionPreferences) {
    *target = Some(source.clone());
}

fn apply_preference_patch(
    target: &mut Option<DurableSessionPreferences>,
    patch: &SessionPreferencePatch,
) -> Result<(), PreferencePatchError> {
    let current = target
        .as_mut()
        .ok_or(PreferencePatchError::SessionPreferencesUnavailable)?;
    if let Some(model) = &patch.model {
        current.model = model.model_id().clone();
    }
    if let Some(effort) = &patch.effort {
        current.effort = effort.clone();
    }
    if let Some(fast_mode) = patch.fast_mode {
        current.fast_mode = fast_mode;
    }
    Ok(())
}

/// Owned state displayed by the resume picker.
#[derive(Debug, Default)]
pub struct SessionPicker {
    active: bool,
    load_state: LoadState,
    generation: u64,
    has_more: bool,
    loading_more: bool,
    summaries: Vec<SessionSummary>,
    selected: usize,
    window_start: usize,
    scope: SessionPickerScope,
    query: String,
    selection_failure: Option<ResumeFailure>,
    retained_selection: Option<SessionId>,
}

impl SessionPicker {
    /// Whether the picker currently owns the composer surface.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// How far loading has progressed.
    #[must_use]
    pub const fn load_state(&self) -> LoadState {
        self.load_state
    }

    /// Whether a continuation page is being loaded.
    #[must_use]
    pub const fn is_loading_more(&self) -> bool {
        self.loading_more
    }

    /// Whether more sessions exist beyond the loaded page.
    #[must_use]
    pub const fn has_more(&self) -> bool {
        self.has_more
    }

    /// Scope represented by the current rows.
    #[must_use]
    pub const fn scope(&self) -> SessionPickerScope {
        self.scope
    }

    /// Loaded summaries before query filtering.
    #[must_use]
    pub fn summaries(&self) -> &[SessionSummary] {
        &self.summaries
    }

    /// Selected display row.
    #[must_use]
    pub const fn selected(&self) -> usize {
        self.selected
    }

    /// First session row currently visible.
    #[must_use]
    pub const fn window_start(&self) -> usize {
        self.window_start
    }

    /// Failure shown beside the selected session, if any.
    #[must_use]
    pub const fn selection_failure(&self) -> Option<ResumeFailure> {
        self.selection_failure
    }

    /// Records why the selected session could not be resumed.
    pub const fn set_selection_failure(&mut self, failure: ResumeFailure) {
        self.selection_failure = Some(failure);
    }

    /// ID of the selected resumable session.
    #[must_use]
    pub fn selected_id(&self) -> Option<&SessionId> {
        if !self.active || self.load_state != LoadState::Ready {
            return None;
        }
        if self.selected >= self.filtered_item_count() {
            return None;
        }
        trogonai_harness_session::summary_at(&self.summaries, self.query(), self.selected).map(|summary| &summary.id)
    }

    /// Whether the picker is actively waiting for its initial page.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.active && self.load_state == LoadState::Loading
    }

    /// Current session search text.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Replaces the search text and resets selection-dependent state.
    pub fn set_query(&mut self, query: &str) {
        self.query.clear();
        self.query.push_str(trogonai_harness_text::boundary::prefix_by_bytes(
            query,
            SESSION_PICKER_QUERY_CAP,
        ));
        self.selected = 0;
        self.window_start = 0;
        self.selection_failure = None;
    }

    /// Number of loaded sessions left by the current query.
    #[must_use]
    pub fn filtered_item_count(&self) -> usize {
        trogonai_harness_session::filtered_count(&self.summaries, self.query())
    }

    /// Number of selectable rows, including the load-more action.
    #[must_use]
    pub fn navigation_item_count(&self) -> usize {
        self.filtered_item_count() + usize::from(self.has_more)
    }

    fn is_load_more_selected(&self) -> bool {
        self.active
            && self.load_state == LoadState::Ready
            && self.has_more
            && self.selected == self.filtered_item_count()
    }

    fn move_visible_items(&mut self, step: MenuStep, visible_items: u16) -> bool {
        if !self.active || self.load_state != LoadState::Ready {
            return false;
        }
        self.selection_failure = None;
        let count = self.navigation_item_count();
        if count == 0 {
            return true;
        }
        self.selected %= count;
        match step {
            MenuStep::Previous => {
                self.selected = self.selected.saturating_sub(1);
            }
            MenuStep::Next => {
                self.selected = (self.selected + 1).min(count - 1);
            }
        }
        self.sync_window_start(visible_items);
        true
    }

    /// Repairs the session window after movement or a page replacement.
    pub fn sync_window_start(&mut self, visible_items: u16) {
        let session_count = self.filtered_item_count();
        let action_items = u16::from(self.has_more && visible_items > 0);
        let visible_sessions = visible_items.saturating_sub(action_items);
        if session_count == 0 || visible_sessions == 0 {
            self.window_start = 0;
            return;
        }
        if self.selected >= session_count {
            self.window_start = session_count.saturating_sub(visible_sessions as usize);
            return;
        }
        self.window_start =
            Window::scrolled_to(self.window_start, session_count, self.selected, visible_sessions).start();
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn append_page(&mut self, summaries: &[SessionSummary]) {
        self.summaries.extend(
            summaries
                .iter()
                .filter(|summary| {
                    summary.history_len != 0 || summary.has_managed_children || summary.is_named_without_turns()
                })
                .cloned(),
        );
    }

    fn replace_page(&mut self, page: &ResumableSessionPage) {
        self.summaries.clear();
        self.append_page(&page.summaries);
    }

    fn restore_retained_selection(&mut self) {
        let Some(retained) = self.retained_selection.take() else {
            return;
        };
        let query = self.query.as_str();
        if let Some(index) = self
            .summaries
            .iter()
            .filter(|summary| trogonai_harness_session::filtered_count(std::slice::from_ref(summary), query) == 1)
            .position(|summary| summary.id == retained)
        {
            self.selected = index;
        }
    }
}

#[derive(Clone, Debug, Default)]
struct SessionPickerPageCache {
    active_id: Option<SessionId>,
    limit: usize,
    loaded_at: Duration,
    page: Option<ResumableSessionPage>,
}

impl SessionPickerPageCache {
    fn matches(&self, active_id: Option<&SessionId>, limit: usize) -> bool {
        self.page.is_some() && self.limit >= limit && self.active_id.as_ref() == active_id
    }

    fn is_fresh(&self, now: Duration) -> bool {
        self.page.is_some() && now >= self.loaded_at && now - self.loaded_at <= SESSION_PICKER_CACHE_TTL
    }

    fn install(
        &mut self,
        page: &ResumableSessionPage,
        active_id: Option<&SessionId>,
        limit: usize,
        loaded_at: Duration,
    ) {
        *self = Self {
            active_id: active_id.cloned(),
            limit,
            loaded_at,
            page: Some(page.clone()),
        };
    }
}

/// An owned request for one resumable-session page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPageRequest {
    generation: u64,
    scope: SessionPickerScope,
    active_id: Option<SessionId>,
    continuation: Option<ResumableSessionContinuation>,
    limit: usize,
    query: String,
}

impl SessionPageRequest {
    /// Generation that must still own the picker when this request completes.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Scope to pass to `trogonai_harness_session::list_resumable_page`.
    #[must_use]
    pub const fn scope(&self) -> SessionPickerScope {
        self.scope
    }

    /// Active session excluded from the listing.
    #[must_use]
    pub const fn active_id(&self) -> Option<&SessionId> {
        self.active_id.as_ref()
    }

    /// Position immediately before the requested page.
    #[must_use]
    pub const fn continuation(&self) -> Option<&ResumableSessionContinuation> {
        self.continuation.as_ref()
    }

    /// Maximum number of sessions requested.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }

    /// Search text every listed session must match; empty lists them all.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }
}

/// Executes one picker request against the requested session-list scope.
///
/// # Errors
///
/// Returns [`InvalidSessionListLimit`] when the request's page size is outside
/// the session store's supported range.
pub async fn list_resumable_page_for_scope(
    store: &SessionStore,
    request: &SessionPageRequest,
    host: &SessionHost<'_>,
) -> Result<ResumableSessionPage, InvalidSessionListLimit> {
    if request.limit == 0 || request.limit > SESSION_LIST_MAX_LIMIT {
        return Err(InvalidSessionListLimitError);
    }
    let scoped = store.clone().showing(request.limit);
    list_resumable_search_page(
        &scoped,
        request.scope,
        request.continuation.clone(),
        request.active_id.clone(),
        &request.query,
        host,
    )
    .await
}

#[derive(Debug, Default)]
struct SessionPickerLoad {
    active: Option<SessionPageRequest>,
    pending: Option<SessionPageRequest>,
    dispatch: Option<SessionPageRequest>,
    abandoned_generation: Option<u64>,
    next_generation: u64,
}

impl SessionPickerLoad {
    fn allocate_generation(&mut self) -> u64 {
        if self.next_generation == 0 {
            self.next_generation = 1;
        }
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        if self.next_generation == 0 {
            self.next_generation = 1;
        }
        generation
    }

    fn schedule(&mut self, request: SessionPageRequest) {
        if self.active.is_some() {
            self.pending = Some(request);
            return;
        }
        self.dispatch = Some(request.clone());
        self.active = Some(request);
    }

    fn cancel_generation(&mut self, generation: u64) {
        if self
            .active
            .as_ref()
            .is_some_and(|request| request.generation == generation)
        {
            self.abandoned_generation = Some(generation);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|request| request.generation == generation)
        {
            self.pending = None;
        }
    }

    fn matching_initial_generation(
        &self,
        scope: SessionPickerScope,
        active_id: Option<&SessionId>,
        limit: usize,
        query: &str,
    ) -> Option<u64> {
        self.active
            .as_ref()
            .filter(|request| {
                self.abandoned_generation != Some(request.generation)
                    && initial_request_matches(request, scope, active_id, limit, query)
            })
            .or_else(|| {
                self.pending
                    .as_ref()
                    .filter(|request| initial_request_matches(request, scope, active_id, limit, query))
            })
            .map(|request| request.generation)
    }

    fn finish(&mut self, generation: u64) -> Option<SessionPageRequest> {
        let active = self.active.take()?;
        if active.generation != generation {
            self.active = Some(active);
            return None;
        }
        if self.abandoned_generation == Some(generation) {
            self.abandoned_generation = None;
        }
        if let Some(next) = self.pending.take() {
            self.dispatch = Some(next.clone());
            self.active = Some(next);
        }
        Some(active)
    }

    fn take_dispatch(&mut self) -> Option<SessionPageRequest> {
        self.dispatch.take()
    }
}

fn initial_request_matches(
    request: &SessionPageRequest,
    scope: SessionPickerScope,
    active_id: Option<&SessionId>,
    limit: usize,
    query: &str,
) -> bool {
    request.continuation.is_none()
        && request.scope == scope
        && request.limit >= limit
        && request.active_id.as_ref() == active_id
        && request.query == query
}

/// Result of feeding a page-load completion into the picker state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageCompletion {
    /// The page belonged to the currently visible picker and was applied.
    Applied,
    /// The page was cached, but no longer belonged to the visible picker.
    Stale,
    /// The generation was not the load currently in flight.
    Unknown,
}

/// Session-picker state plus page caches and load coordination.
#[derive(Debug, Default)]
pub struct SessionPickerRuntime {
    picker: SessionPicker,
    loader: SessionPickerLoad,
    current_cache: SessionPickerPageCache,
    all_cache: SessionPickerPageCache,
    active_id: Option<SessionId>,
    page_limit: usize,
}

impl SessionPickerRuntime {
    /// Picker state used by presentation code.
    #[must_use]
    pub const fn picker(&self) -> &SessionPicker {
        &self.picker
    }

    /// Opens a picker, using a matching cached page before requesting a refresh.
    pub fn open(
        &mut self,
        scope: SessionPickerScope,
        query: &str,
        active_id: Option<&SessionId>,
        terminal_rows: u16,
        now: Duration,
    ) {
        if self.picker.load_state != LoadState::Ready {
            self.loader.cancel_generation(self.picker.generation);
        }
        self.picker.reset();
        self.picker.active = true;
        self.picker.load_state = LoadState::Loading;
        self.picker.scope = scope;
        self.picker.set_query(query);

        let limit = resume_page_limit_for_rows(terminal_rows);
        self.active_id = active_id.cloned();
        self.page_limit = limit;
        let cache = self.cache(scope);
        let cache_visible = query.is_empty() && cache.matches(active_id, limit);
        let cache_fresh = cache_visible && cache.is_fresh(now);
        let cached_page = cache.page.clone().filter(|_| cache_visible);
        if let Some(page) = cached_page {
            self.picker.replace_page(&page);
            self.picker.has_more = page.has_more;
            self.picker.load_state = LoadState::Ready;
            if cache_fresh {
                self.picker.generation = self.loader.allocate_generation();
                return;
            }
        }

        let query = self.picker.query().to_owned();
        if let Some(generation) = self.loader.matching_initial_generation(scope, active_id, limit, &query) {
            self.picker.generation = generation;
            return;
        }
        let request = SessionPageRequest {
            generation: self.loader.allocate_generation(),
            scope,
            active_id: active_id.cloned(),
            continuation: None,
            limit,
            query,
        };
        self.picker.generation = request.generation;
        self.loader.schedule(request);
    }

    /// Re-lists the open picker for the composer's current text, so the search
    /// covers every saved session in scope and not only the loaded pages.
    ///
    /// A listing still in flight is abandoned, and the rows on screen keep
    /// their selection by id when the matching session is listed again.
    pub fn search(&mut self, query: &str, now: Duration) {
        if !self.picker.active {
            return;
        }
        let retained = self.picker.selected_id().cloned();
        self.loader.cancel_generation(self.picker.generation);
        self.picker.set_query(query);
        self.picker.retained_selection = retained;
        self.picker.has_more = false;
        self.picker.loading_more = false;

        let scope = self.picker.scope;
        let limit = self.page_limit;
        let query = self.picker.query().to_owned();
        let active_id = self.active_id.clone();
        let cache = self.cache(scope);
        if query.is_empty() && cache.matches(active_id.as_ref(), limit) {
            let fresh = cache.is_fresh(now);
            if let Some(page) = cache.page.clone() {
                self.picker.replace_page(&page);
                self.picker.has_more = page.has_more;
                self.picker.load_state = LoadState::Ready;
                self.picker.restore_retained_selection();
                if fresh {
                    self.picker.generation = self.loader.allocate_generation();
                    return;
                }
            }
        }
        if let Some(generation) = self
            .loader
            .matching_initial_generation(scope, active_id.as_ref(), limit, &query)
        {
            self.picker.generation = generation;
            return;
        }
        let request = SessionPageRequest {
            generation: self.loader.allocate_generation(),
            scope,
            active_id,
            continuation: None,
            limit,
            query,
        };
        self.picker.generation = request.generation;
        self.loader.schedule(request);
    }

    /// Queues stale or absent caches for both picker scopes without opening it.
    pub fn prime(&mut self, active_id: Option<&SessionId>, terminal_rows: u16, now: Duration) {
        let limit = resume_page_limit_for_rows(terminal_rows);
        for scope in [SessionPickerScope::CurrentWorkspace, SessionPickerScope::AllWorkspaces] {
            let cache = self.cache(scope);
            if cache.matches(active_id, limit) && cache.is_fresh(now) {
                continue;
            }
            if self
                .loader
                .matching_initial_generation(scope, active_id, limit, "")
                .is_some()
            {
                continue;
            }
            let request = SessionPageRequest {
                generation: self.loader.allocate_generation(),
                scope,
                active_id: active_id.cloned(),
                continuation: None,
                limit,
                query: String::new(),
            };
            self.loader.schedule(request);
        }
    }

    /// Returns the next request the host should execute.
    pub fn take_page_request(&mut self) -> Option<SessionPageRequest> {
        self.loader.take_dispatch()
    }

    /// Applies a successful page, rejecting stale generations after caching
    /// initial pages so prewarming still benefits a later open.
    pub fn complete(
        &mut self,
        generation: u64,
        page: &ResumableSessionPage,
        now: Duration,
        visible_items: u16,
    ) -> PageCompletion {
        let Some(request) = self.loader.finish(generation) else {
            return PageCompletion::Unknown;
        };
        if request.continuation.is_none() && request.query.is_empty() {
            self.cache_mut(request.scope)
                .install(page, request.active_id.as_ref(), request.limit, now);
        }
        if !self.picker.active || self.picker.generation != request.generation {
            return PageCompletion::Stale;
        }

        let selected_load_more =
            request.continuation.is_some() && self.picker.selected == self.picker.filtered_item_count();
        let previous_filtered_count = self.picker.filtered_item_count();
        if request.continuation.is_none() {
            self.picker.replace_page(page);
            self.picker.restore_retained_selection();
        } else {
            self.picker.append_page(&page.summaries);
        }
        self.picker.has_more = page.has_more;
        self.picker.loading_more = false;
        self.picker.load_state = LoadState::Ready;
        if selected_load_more {
            self.picker.selected = selection_after_loaded_page(
                previous_filtered_count,
                self.picker.filtered_item_count(),
                self.picker.has_more,
            );
        }
        sync_session_picker_window_start(self, visible_items);
        PageCompletion::Applied
    }

    /// Marks a failed request without replacing cached rows already on screen.
    pub fn fail(&mut self, generation: u64) -> PageCompletion {
        let Some(request) = self.loader.finish(generation) else {
            return PageCompletion::Unknown;
        };
        if !self.picker.active || self.picker.generation != request.generation {
            return PageCompletion::Stale;
        }
        if request.continuation.is_some() {
            self.picker.loading_more = false;
        } else if self.picker.load_state != LoadState::Ready {
            self.picker.load_state = LoadState::Failed;
        }
        PageCompletion::Applied
    }

    /// Activates the load-more row. An in-flight page still consumes the action.
    pub fn load_more(&mut self) -> bool {
        if !self.picker.is_load_more_selected() {
            return false;
        }
        if self.picker.loading_more {
            return true;
        }
        self.schedule_more();
        true
    }

    /// Cancels the picker and abandons an unfinished initial generation.
    pub fn cancel(&mut self) {
        if self.picker.load_state != LoadState::Ready {
            self.loader.cancel_generation(self.picker.generation);
        }
        self.picker.reset();
    }

    fn maybe_prefetch_more(&mut self) {
        if !self.picker.active || self.picker.load_state != LoadState::Ready {
            return;
        }
        if !self.picker.has_more || self.picker.loading_more {
            return;
        }
        if self.picker.summaries.is_empty() {
            return;
        }
        if self.picker.selected + 1 < self.picker.filtered_item_count() {
            return;
        }
        self.schedule_more();
    }

    fn schedule_more(&mut self) {
        let Some(last) = self.picker.summaries.last() else {
            return;
        };
        let request = SessionPageRequest {
            generation: self.picker.generation,
            scope: self.picker.scope,
            active_id: self.active_id.clone(),
            continuation: Some(ResumableSessionContinuation {
                updated_at_ms: last.updated_at_ms,
                id: last.id.clone(),
            }),
            limit: self.page_limit.max(DEFAULT_RESUME_PAGE_LIMIT),
            query: self.picker.query().to_owned(),
        };
        self.picker.loading_more = true;
        self.loader.schedule(request);
    }

    fn cache(&self, scope: SessionPickerScope) -> &SessionPickerPageCache {
        match scope {
            SessionPickerScope::CurrentWorkspace => &self.current_cache,
            SessionPickerScope::AllWorkspaces => &self.all_cache,
        }
    }

    fn cache_mut(&mut self, scope: SessionPickerScope) -> &mut SessionPickerPageCache {
        match scope {
            SessionPickerScope::CurrentWorkspace => &mut self.current_cache,
            SessionPickerScope::AllWorkspaces => &mut self.all_cache,
        }
    }
}

impl SessionPickerBehavior for SessionPickerRuntime {
    fn is_active(&self) -> bool {
        self.picker.active
    }

    fn item_count(&self) -> usize {
        self.picker.navigation_item_count()
    }

    fn move_visible(&mut self, step: MenuStep, visible_items: u16) -> bool {
        let moved = self.picker.move_visible_items(step, visible_items);
        self.maybe_prefetch_more();
        moved
    }

    fn reset_window_start(&mut self) {
        self.picker.window_start = 0;
    }

    fn sync_window_start(&mut self, visible_items: u16) {
        self.picker.sync_window_start(visible_items);
    }
}

/// Page size that fills the resume screen while retaining useful short pages.
#[must_use]
pub fn resume_page_limit_for_rows(rows: u16) -> usize {
    usize::from(rows.saturating_sub(7)).max(DEFAULT_RESUME_PAGE_LIMIT)
}

fn selection_after_loaded_page(previous_filtered_count: usize, filtered_count: usize, has_more: bool) -> usize {
    if filtered_count > previous_filtered_count {
        return previous_filtered_count;
    }
    if has_more {
        return filtered_count;
    }
    filtered_count.saturating_sub(1)
}

#[cfg(test)]
mod tests;
