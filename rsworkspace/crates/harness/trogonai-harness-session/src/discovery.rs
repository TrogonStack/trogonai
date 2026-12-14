//! Which stored sessions are worth offering, and why the rest were passed over.
//!
//! What a `doctor` run makes of a whole store is not here: it is in
//! [`crate::doctor`], which walks the sessions directory and calls what is here
//! once it has each session open.

use crate::constants::DISCOVERY_TRACE_SCOPE as TRACE_SCOPE;
use crate::constants::LEGACY_HEAD_BYTES;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{PrivateFileHandle, PrivateStore};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ConversationLanguage, SessionId};

use crate::authority::{
    AuthorityClassification, AuthorityError, EVENT_LOG_SCHEMA_VERSION, LEGACY_MANIFEST_FILE, classify_authority,
    entry_exists_relative, event_file_stat, load_authority_marker, manifest_schema_version, open_session_file,
    read_optional_session_file, require_authority_fence_absent,
};
use crate::conversation_frame::{ConversationEventKind, ConversationFrameError, decode_conversation_frame};
use crate::display_metadata::DisplayMetadata;
use crate::durable_state::DurableSessionState;
use crate::layout::WorkspaceRoot;
use crate::log::SessionOpenError;
use crate::log_markers::{AUTHORITY_FILE, EVENTS_FILE, MANIFEST_FILE, OpenMode, cleanup_candidate_generation};
use crate::projection::{MANIFEST_MAX_BYTES, Manifest, decode_manifest, is_manifest_stale};
use crate::replay::{CommitPosition, ReplayError, read_line_at};
use crate::session_metadata::{
    MAX_SESSION_METADATA_BYTES, SessionMetadata, SessionMetadataError, decode_session_metadata,
};
use crate::store_types::{
    AUTOMATIC_LEGACY_MAX_BYTES, DiscoveryCause, DoctorDiagnostic, DoctorInspectionOptions, DoctorIssueKind,
    ProjectionState, SessionSummary, StorageFormat,
};
use crate::stored_session::{SchemaVersion, SessionFormatError, StoredSummary, parse_session_summary};

/// Which question discovery was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryMode {
    /// Every session that can be shown, whether or not it can be written to.
    ReadOnlyList,
    /// The most recent readable session on the machine.
    GlobalReadOnlyLast,
    /// The most recent session of this project that can be continued.
    WorkspaceWritableLast,
}

impl DiscoveryMode {
    /// How the mode is spelled in a trace line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnlyList => "read_only_list",
            Self::GlobalReadOnlyLast => "global_read_only_last",
            Self::WorkspaceWritableLast => "workspace_writable_last",
        }
    }
}

/// What became of one candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryOutcome {
    /// It is the one being answered with.
    Selected,
    /// It stays a candidate, despite what was found.
    Retained,
    /// It was read and does not belong in the answer.
    Excluded,
    /// It was not read at all.
    Skipped,
}

impl DiscoveryOutcome {
    /// How the outcome is spelled in a trace line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Retained => "retained",
            Self::Excluded => "excluded",
            Self::Skipped => "skipped",
        }
    }
}

/// Why a candidate could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryFailure {
    /// The cached projection is behind the log.
    ProjectionStale,
    /// A handover between owners is in progress.
    AuthorityBoundaryUnavailable,
    /// There is nothing at the path the session should be at.
    NotFound,
    /// The session is written in a schema this runtime does not know.
    UnsupportedSchema,
    /// The legacy snapshot is too large to open automatically.
    LegacyTooLarge,
    /// The session's path escapes the sessions directory.
    SessionPathUnsafe,
    /// A file inside the session escapes the session's directory.
    DurablePathUnsafe,
    /// Something else went wrong, under the name it went wrong by.
    Unreadable(&'static str),
}

impl DiscoveryFailure {
    /// How the failure is spelled in a trace line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ProjectionStale => "SessionProjectionStale",
            Self::AuthorityBoundaryUnavailable => "SessionAuthorityBoundaryUnavailable",
            Self::NotFound => "SessionNotFound",
            Self::UnsupportedSchema => "UnsupportedSessionSchema",
            Self::LegacyTooLarge => "LegacySessionTooLarge",
            Self::SessionPathUnsafe => "SessionPathUnsafe",
            Self::DurablePathUnsafe => "DurablePathUnsafe",
            Self::Unreadable(name) => name,
        }
    }

    /// Why discovery passed this candidate over.
    #[must_use]
    pub const fn cause(self) -> DiscoveryCause {
        match self {
            Self::ProjectionStale => DiscoveryCause::Listable,
            Self::AuthorityBoundaryUnavailable => DiscoveryCause::AuthorityTransition,
            Self::NotFound => DiscoveryCause::MissingManifest,
            Self::UnsupportedSchema => DiscoveryCause::UnsupportedSchema,
            Self::LegacyTooLarge => DiscoveryCause::LegacyTooLarge,
            Self::SessionPathUnsafe | Self::DurablePathUnsafe => DiscoveryCause::UnsafePath,
            Self::Unreadable(_) => DiscoveryCause::InvalidManifest,
        }
    }

    /// Whether the candidate survives the failure.
    ///
    /// A projection behind its log still describes the session well enough to
    /// list it, so it is the one failure that does not remove a candidate.
    #[must_use]
    pub const fn outcome(self) -> DiscoveryOutcome {
        match self {
            Self::ProjectionStale => DiscoveryOutcome::Retained,
            _ => DiscoveryOutcome::Excluded,
        }
    }
}

/// A session that can be shown but not necessarily continued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOnlyCandidate {
    /// What a listing shows for it.
    pub summary: SessionSummary,
    /// The shape it was found in.
    pub storage: StorageFormat,
    /// How its cached projection stands against its log.
    pub projection_state: ProjectionState,
}

/// A session that can be continued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritableCandidate {
    /// Which session it is.
    pub id: SessionId,
    /// The project it is filed under.
    pub workspace_root: WorkspaceRoot,
    /// When it was last written.
    pub updated_at: UnixMillis,
    /// The shape it was found in.
    pub storage: StorageFormat,
    /// How its cached projection stands against its log.
    pub projection_state: ProjectionState,
}

/// What a legacy snapshot says about itself before it becomes a summary.
///
/// A legacy snapshot carries no display metadata, so this is everything a
/// listing can know about one without replaying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyCandidateSummary {
    /// Which session it is.
    pub id: SessionId,
    /// The project it is filed under, if it named one.
    pub workspace_root: Option<WorkspaceRoot>,
    /// When it was started.
    pub created_at: UnixMillis,
    /// When it was last written.
    pub updated_at: UnixMillis,
    /// The language the conversation is being held in.
    pub conversation_language: ConversationLanguage,
    /// How many turns it holds.
    pub history_len: usize,
    /// Which of the two snapshot formats it is.
    pub schema: SchemaVersion,
}

impl LegacyCandidateSummary {
    /// What a listing shows for this snapshot.
    #[must_use]
    pub fn into_session_summary(self) -> SessionSummary {
        let mut summary = SessionSummary::new(self.id, self.created_at, self.updated_at, self.history_len);
        summary.workspace_root = self.workspace_root;
        summary.conversation_language = self.conversation_language;
        summary
    }
}

/// A `doctor` finding about `session_id`, sized when the kind is about a size.
#[must_use]
pub fn doctor_diagnostic(session_id: SessionId, kind: DoctorIssueKind, bytes: Option<u64>) -> DoctorDiagnostic {
    let diagnostic = DoctorDiagnostic::new(session_id, kind);
    match bytes {
        Some(bytes) => diagnostic.with_bytes(bytes),
        None => diagnostic,
    }
}

/// A `doctor` finding about how much a log has grown since it was compacted.
#[must_use]
pub fn doctor_growth_diagnostic(
    session_id: SessionId,
    kind: DoctorIssueKind,
    bytes: u64,
    growth_bytes: u64,
    growth_frames: u64,
) -> DoctorDiagnostic {
    DoctorDiagnostic::new(session_id, kind)
        .with_bytes(bytes)
        .with_growth(growth_bytes, growth_frames)
}

/// A `doctor` finding about a log that has grown past what is worth replaying.
///
/// `None` when the log has not grown that far, and also when the committed
/// position belongs to a different run of the log than the manifest counts:
/// growth is measured from where this run began, and a position from another
/// run has no distance from that.
#[must_use]
pub fn compaction_growth_diagnostic(
    session_id: &SessionId,
    manifest: &Manifest,
    committed_position: &CommitPosition,
    has_failed_compaction: bool,
    options: DoctorInspectionOptions,
) -> Option<DoctorDiagnostic> {
    if manifest.log_generation != committed_position.log_generation {
        return None;
    }
    let bytes = committed_position.through_event_log_bytes.get();
    let growth_bytes = bytes.saturating_sub(manifest.generation_base_bytes.get());
    let growth_frames = committed_position
        .through_seq
        .get()
        .saturating_sub(manifest.generation_base_seq.get());
    if growth_bytes < options.compaction_byte_threshold && growth_frames < options.compaction_frame_threshold {
        return None;
    }
    let kind = if has_failed_compaction {
        DoctorIssueKind::CanonicalLogCompactionFailed
    } else {
        DoctorIssueKind::CanonicalLogCompactionOverdue
    };
    Some(doctor_growth_diagnostic(
        session_id.clone(),
        kind,
        bytes,
        growth_bytes,
        growth_frames,
    ))
}

/// A `doctor` finding about a session directory still holding a file from a run
/// of its log that is over.
///
/// One finding however many such files there are: the answer a person acts on
/// is that the directory has something to sweep up, not how much.
#[must_use]
pub fn cleanup_candidate_diagnostic<'a>(
    session_id: &SessionId,
    manifest: &Manifest,
    names: impl IntoIterator<Item = &'a str>,
) -> Option<DoctorDiagnostic> {
    let leftover = names
        .into_iter()
        .any(|name| cleanup_candidate_generation(name).is_some_and(|generation| generation != manifest.log_generation));
    leftover.then(|| doctor_diagnostic(session_id.clone(), DoctorIssueKind::CleanupCandidate, None))
}

/// What a listing shows for a session that has been read.
#[must_use]
pub fn summary_from_state(state: &DurableSessionState) -> SessionSummary {
    let display = DisplayMetadata::derive_from_history(state.history.turns());
    SessionSummary {
        id: state.id.clone(),
        workspace_root: Some(state.workspace_root.clone()),
        origin_workspace_root: Some(state.origin_workspace_root.clone()),
        title: display.is_present().then(|| display.title().to_owned()),
        preview: display.preview().map(str::to_owned),
        display_metadata_present: display.is_present(),
        created_at_ms: state.created_at,
        updated_at_ms: state.updated_at,
        conversation_language: state.conversation_language.clone(),
        history_len: state.history.len(),
        has_checkpoint: false,
        has_managed_children: false,
    }
}

/// The shape a snapshot written in `schema` was found in.
#[must_use]
pub const fn storage_format_for_legacy(schema: SchemaVersion) -> StorageFormat {
    match schema {
        SchemaVersion::V1 => StorageFormat::LegacyV1,
        SchemaVersion::V2 => StorageFormat::LegacyV2,
    }
}

/// Whether `candidate` was written after `current`.
///
/// Two sessions can be written in the same millisecond, and the answer still has
/// to be one of them, so the later id wins the tie. Which one that is does not
/// matter; that the same pair always answers the same way does.
#[must_use]
pub fn writable_candidate_newer(candidate: &WritableCandidate, current: &WritableCandidate) -> bool {
    if candidate.updated_at != current.updated_at {
        return candidate.updated_at.as_millis() > current.updated_at.as_millis();
    }
    candidate.id.as_str() > current.id.as_str()
}

/// One candidate, and what discovery made of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryEvent<'candidate> {
    /// Which question discovery was asked.
    pub mode: DiscoveryMode,
    /// The candidate this is about, named as it was found.
    pub session_id: &'candidate str,
    /// The shape it was found in, when that was established.
    pub storage: Option<StorageFormat>,
    /// How its projection stands, when that was established.
    pub projection: Option<ProjectionState>,
    /// Why it was kept, skipped, or chosen.
    pub cause: DiscoveryCause,
    /// What became of it.
    pub outcome: DiscoveryOutcome,
    /// What went wrong, when something did.
    pub failure: Option<DiscoveryFailure>,
}

/// Records what discovery made of one candidate.
pub fn log_discovery(tracer: &Tracer, event: &DiscoveryEvent<'_>) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "session discovery mode={} cause={} storage_format={} projection_state={} validated_candidate_id={} outcome={} error={}",
        event.mode.as_str(),
        event.cause.as_str(),
        event.storage.map_or("unknown", StorageFormat::as_str),
        event.projection.map_or("unknown", ProjectionState::as_str),
        event.session_id,
        event.outcome.as_str(),
        event.failure.map_or("none", DiscoveryFailure::name)
    );
}

/// Records a candidate that could not be read, and what that cost it.
pub fn log_discovery_error(
    tracer: &Tracer,
    mode: DiscoveryMode,
    session_id: &str,
    storage: Option<StorageFormat>,
    projection: Option<ProjectionState>,
    failure: DiscoveryFailure,
) {
    log_discovery(
        tracer,
        &DiscoveryEvent {
            mode,
            session_id,
            storage,
            projection,
            cause: failure.cause(),
            outcome: failure.outcome(),
            failure: Some(failure),
        },
    );
}

/// What a session directory could not be shown as.
#[derive(Debug, thiserror::Error)]
pub enum CandidateError {
    /// The directory does not hold a session anybody may read as this one.
    #[error(transparent)]
    Authority(#[from] AuthorityError),
    /// The session names a schema this runtime does not read.
    #[error("the session is written in a schema trogonai does not read")]
    UnsupportedSchema,
    /// The snapshot holds more bytes than the runtime opens without being asked twice.
    #[error("the snapshot holds more bytes than trogonai opens on its own")]
    LegacyTooLarge,
}

impl From<SessionFormatError> for CandidateError {
    fn from(error: SessionFormatError) -> Self {
        match error {
            SessionFormatError::Malformed => AuthorityError::Malformed.into(),
            SessionFormatError::UnsupportedSchema { .. } => Self::UnsupportedSchema,
        }
    }
}

impl From<&AuthorityError> for DiscoveryFailure {
    fn from(error: &AuthorityError) -> Self {
        match error {
            AuthorityError::NotFound => Self::NotFound,
            AuthorityError::BoundaryUnavailable => Self::AuthorityBoundaryUnavailable,
            AuthorityError::PathUnsafe => Self::DurablePathUnsafe,
            AuthorityError::Malformed
            | AuthorityError::MigrationTooLarge
            | AuthorityError::MigrationIndeterminate
            | AuthorityError::IntentCleanupPending
            | AuthorityError::Host(_) => Self::Unreadable(error.name()),
        }
    }
}

impl From<AuthorityError> for DiscoveryFailure {
    fn from(error: AuthorityError) -> Self {
        Self::from(&error)
    }
}

impl From<CandidateError> for DiscoveryFailure {
    fn from(error: CandidateError) -> Self {
        match error {
            CandidateError::Authority(authority) => authority.into(),
            CandidateError::UnsupportedSchema => Self::UnsupportedSchema,
            CandidateError::LegacyTooLarge => Self::LegacyTooLarge,
        }
    }
}

impl From<&SessionOpenError> for DiscoveryFailure {
    fn from(error: &SessionOpenError) -> Self {
        match error {
            SessionOpenError::NotFound => Self::NotFound,
            SessionOpenError::PathUnsafe => Self::SessionPathUnsafe,
            _ => Self::Unreadable(error.name()),
        }
    }
}

impl From<SessionOpenError> for DiscoveryFailure {
    fn from(error: SessionOpenError) -> Self {
        Self::from(&error)
    }
}

/// What a listing can say about the session in `session_dir`.
///
/// Which of the two shapes the directory is in is decided first and by the
/// directory alone, because a snapshot read as a manifest and a manifest read as
/// a snapshot are both sessions nobody has.
///
/// # Errors
///
/// Returns [`CandidateError`] when the directory holds no session of that name,
/// holds one written in a shape this runtime does not read, or cannot be read at all.
pub async fn classify_read_only_candidate(
    session_dir: &PrivateStore,
    session_id: &SessionId,
) -> Result<ReadOnlyCandidate, CandidateError> {
    if let Some(metadata) = read_conversation_metadata(session_dir).await? {
        return classify_conversation_candidate(session_dir, session_id, metadata).await;
    }
    match classify_authority(session_dir.handle().as_ref(), session_id).await? {
        AuthorityClassification::SchemaV3 => classify_schema_v3_candidate(session_dir, session_id).await,
        AuthorityClassification::Legacy => classify_legacy_candidate(session_dir, session_id).await,
    }
}

/// What a listing can say about a session in the conversation format.
///
/// # Errors
///
/// Returns [`CandidateError`] when the directory does not describe the named
/// session or its log cannot be read.
pub async fn classify_conversation_candidate(
    session_dir: &PrivateStore,
    session_id: &SessionId,
    metadata: SessionMetadata,
) -> Result<ReadOnlyCandidate, CandidateError> {
    if metadata.id != *session_id {
        return Err(AuthorityError::Malformed.into());
    }
    let dir = session_dir.handle().as_ref();
    let event_stat = event_file_stat(dir, EVENTS_FILE).await?;
    let (history_len, has_checkpoint, updated_at_ms) =
        scan_conversation_log(session_dir, &event_stat, metadata.updated_at_ms).await?;
    let display_metadata_present = metadata.title.is_some();
    Ok(ReadOnlyCandidate {
        summary: SessionSummary {
            id: metadata.id,
            workspace_root: Some(metadata.workspace_root),
            origin_workspace_root: Some(metadata.origin_workspace_root),
            title: metadata.title,
            preview: None,
            display_metadata_present,
            created_at_ms: UnixMillis::new(metadata.created_at_ms),
            updated_at_ms: UnixMillis::new(updated_at_ms),
            conversation_language: metadata.conversation_language,
            history_len,
            has_checkpoint,
            has_managed_children: false,
        },
        storage: StorageFormat::Conversation,
        projection_state: ProjectionState::Current,
    })
}

/// The writable facts for a conversation-format session in this project.
///
/// # Errors
///
/// Returns [`CandidateError`] when the metadata does not match the session or
/// the log cannot be read.
pub async fn writable_conversation_candidate(
    session_dir: &PrivateStore,
    session_id: &SessionId,
    metadata: SessionMetadata,
    workspace_root: &WorkspaceRoot,
) -> Result<WritableCandidate, CandidateError> {
    if metadata.id != *session_id {
        return Err(AuthorityError::Malformed.into());
    }
    let mut updated_at_ms = metadata.updated_at_ms;
    if metadata.workspace_root == *workspace_root {
        let dir = session_dir.handle().as_ref();
        let event_stat = event_file_stat(dir, EVENTS_FILE).await?;
        if event_stat.size > 0
            && let Some(event_updated_at_ms) = conversation_log_mtime_hint(session_dir, &event_stat).await?
        {
            updated_at_ms = updated_at_ms.max(event_updated_at_ms);
        }
    }
    Ok(WritableCandidate {
        id: metadata.id,
        workspace_root: metadata.workspace_root,
        updated_at: UnixMillis::new(updated_at_ms),
        storage: StorageFormat::Conversation,
        projection_state: ProjectionState::Current,
    })
}

/// Identifies a fenced legacy candidate without recovering it.
///
/// # Errors
///
/// Returns [`AuthorityError::BoundaryUnavailable`] when the directory is
/// mid-handover and names no snapshot to read.
pub async fn fenced_legacy_writable_candidate(
    session_dir: &PrivateStore,
    session_id: &SessionId,
    fallback_workspace: &WorkspaceRoot,
) -> Result<WritableCandidate, CandidateError> {
    let dir = session_dir.handle().as_ref();
    let name = if entry_exists_relative(dir, LEGACY_MANIFEST_FILE).await? {
        LEGACY_MANIFEST_FILE
    } else if entry_exists_relative(dir, MANIFEST_FILE).await? {
        MANIFEST_FILE
    } else {
        return Err(AuthorityError::BoundaryUnavailable.into());
    };
    let Some(file) = open_session_file(dir, name, OpenMode::ReadOnly).await? else {
        return Err(AuthorityError::BoundaryUnavailable.into());
    };
    let stat = file.stat().await.map_err(AuthorityError::from)?;
    if stat.size > AUTOMATIC_LEGACY_MAX_BYTES {
        return Err(CandidateError::LegacyTooLarge);
    }
    let head = legacy_summary(file.as_ref(), stat.size).await?;
    if &head.id != session_id {
        return Err(AuthorityError::Malformed.into());
    }
    let workspace = head.workspace_root.unwrap_or_else(|| fallback_workspace.clone());
    Ok(WritableCandidate {
        id: head.id,
        workspace_root: workspace,
        updated_at: head.updated_at,
        storage: storage_format_for_legacy(head.schema_version),
        projection_state: ProjectionState::Stale,
    })
}

pub(crate) async fn read_conversation_metadata(
    session_dir: &PrivateStore,
) -> Result<Option<SessionMetadata>, CandidateError> {
    let dir = session_dir.handle().as_ref();
    let bytes = match read_optional_session_file(dir, MANIFEST_FILE, MAX_SESSION_METADATA_BYTES).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(AuthorityError::Malformed) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let text = str::from_utf8(&bytes).map_err(|_| AuthorityError::Malformed)?;
    match decode_session_metadata(text) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(
            SessionMetadataError::UnsupportedSchema | SessionMetadataError::Invalid | SessionMetadataError::TooLarge,
        ) => Ok(None),
    }
}

async fn scan_conversation_log(
    session_dir: &PrivateStore,
    event_stat: &crate::projection::EventFileStat,
    metadata_updated_at_ms: i64,
) -> Result<(usize, bool, i64), CandidateError> {
    let (history_len, has_checkpoint, event_updated_at_ms) =
        scan_conversation_log_for_mtime(session_dir, event_stat, metadata_updated_at_ms).await?;
    let updated_at_ms = if history_len == 0 && !has_checkpoint {
        metadata_updated_at_ms
    } else {
        metadata_updated_at_ms.max(event_updated_at_ms)
    };
    Ok((history_len, has_checkpoint, updated_at_ms))
}

async fn scan_conversation_log_for_mtime(
    session_dir: &PrivateStore,
    event_stat: &crate::projection::EventFileStat,
    _metadata_updated_at_ms: i64,
) -> Result<(usize, bool, i64), CandidateError> {
    let event_updated_at_ms = event_mtime_ms(event_stat);
    if event_stat.size == 0 {
        return Ok((0, false, event_updated_at_ms));
    }
    let text = read_conversation_log_text(session_dir, event_stat).await?;
    let mut offset = 0u64;
    let mut canonical = crate::canonical_checkpoint::Scan::default();
    let mut history_len = 0usize;
    let mut has_checkpoint = false;
    while offset < event_stat.size {
        let line = match read_line_at(&text, offset, event_stat.size) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(ReplayError::TruncatedEventFrame) => break,
            Err(_) => return Err(AuthorityError::Malformed.into()),
        };
        canonical
            .observe(line.bytes)
            .map_err(|_| CandidateError::from(AuthorityError::Malformed))?;
        let frame = decode_conversation_frame(line.bytes).map_err(conversation_frame_error)?;
        match frame.event {
            ConversationEventKind::ContextCheckpoint => has_checkpoint = true,
            ConversationEventKind::TurnCompleted | ConversationEventKind::Interrupted => {
                history_len = history_len.checked_add(1).ok_or(AuthorityError::Malformed)?;
            }
            ConversationEventKind::ComponentPublication
            | ConversationEventKind::ReplyUsage
            | ConversationEventKind::TaskContract
            | ConversationEventKind::TranscriptAdopted
            | ConversationEventKind::User
            | ConversationEventKind::Assistant
            | ConversationEventKind::ToolCall
            | ConversationEventKind::ToolResult
            | ConversationEventKind::ContextState
            | ConversationEventKind::ExternalObservation
            | ConversationEventKind::ExternalObservations
            | ConversationEventKind::Steering => {}
        }
        offset = line.next_offset;
    }
    canonical
        .finish()
        .map_err(|_| CandidateError::from(AuthorityError::Malformed))?;
    Ok((history_len, has_checkpoint, event_updated_at_ms))
}

async fn conversation_log_mtime_hint(
    session_dir: &PrivateStore,
    event_stat: &crate::projection::EventFileStat,
) -> Result<Option<i64>, CandidateError> {
    let text = read_conversation_log_text(session_dir, event_stat).await?;
    let mut offset = 0u64;
    while offset < event_stat.size {
        let line = match read_line_at(&text, offset, event_stat.size) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(ReplayError::TruncatedEventFrame) => break,
            Err(_) => return Err(AuthorityError::Malformed.into()),
        };
        let frame = decode_conversation_frame(line.bytes).map_err(conversation_frame_error)?;
        if matches!(
            frame.event,
            ConversationEventKind::TurnCompleted
                | ConversationEventKind::Interrupted
                | ConversationEventKind::ContextCheckpoint
        ) {
            return Ok(Some(event_mtime_ms(event_stat)));
        }
        offset = line.next_offset;
    }
    Ok(None)
}

async fn read_conversation_log_text(
    session_dir: &PrivateStore,
    event_stat: &crate::projection::EventFileStat,
) -> Result<String, CandidateError> {
    let dir = session_dir.handle().as_ref();
    let Some(file) = open_session_file(dir, EVENTS_FILE, OpenMode::ReadOnly).await? else {
        return Err(AuthorityError::NotFound.into());
    };
    let bytes = file
        .read_all(usize::try_from(event_stat.size).map_err(|_| CandidateError::LegacyTooLarge)?)
        .await
        .map_err(AuthorityError::from)?;
    str::from_utf8(&bytes)
        .map(|text| text.to_owned())
        .map_err(|_| AuthorityError::Malformed.into())
}

fn event_mtime_ms(event_stat: &crate::projection::EventFileStat) -> i64 {
    i64::try_from(event_stat.mtime_ns / 1_000_000).unwrap_or(i64::MAX)
}

fn conversation_frame_error(error: ConversationFrameError) -> CandidateError {
    match error {
        ConversationFrameError::FrameTooLarge => CandidateError::LegacyTooLarge,
        ConversationFrameError::InvalidFrame | ConversationFrameError::TruncatedFrame => {
            AuthorityError::Malformed.into()
        }
    }
}

/// What a listing can say about a session in the current format.
///
/// The marker, the manifest and the name of the directory all have to agree
/// about which session this is and which run of the log owns it. A manifest left
/// behind by a run that no longer owns the directory describes a log that is no
/// longer there.
///
/// The sidecar is read for what to call the session, and only for that: where
/// the session started is the manifest's to say, and the sidecar's answer is
/// left where it lies.
///
/// # Errors
///
/// Returns [`CandidateError::UnsupportedSchema`] when the manifest names another
/// schema, and an [`AuthorityError`] when the three do not agree or the log
/// cannot be looked at.
pub async fn classify_schema_v3_candidate(
    session_dir: &PrivateStore,
    session_id: &SessionId,
) -> Result<ReadOnlyCandidate, CandidateError> {
    let dir = session_dir.handle().as_ref();
    let Some(marker) = load_authority_marker(dir).await? else {
        return Err(AuthorityError::Malformed.into());
    };
    if &marker.session_id != session_id {
        return Err(AuthorityError::Malformed.into());
    }

    let Some(bytes) = read_optional_session_file(dir, MANIFEST_FILE, MANIFEST_MAX_BYTES).await? else {
        return Err(AuthorityError::NotFound.into());
    };
    if let Ok(version) = manifest_schema_version(&bytes)
        && version != EVENT_LOG_SCHEMA_VERSION
    {
        return Err(CandidateError::UnsupportedSchema);
    }
    let text = str::from_utf8(&bytes).map_err(|_| AuthorityError::Malformed)?;
    let manifest = decode_manifest(text).map_err(|_| AuthorityError::Malformed)?;
    if &manifest.id != session_id || manifest.authority_id != marker.authority_id {
        return Err(AuthorityError::Malformed.into());
    }
    let history_len = usize::try_from(manifest.history_len).map_err(|_| AuthorityError::Malformed)?;

    let current = event_file_stat(dir, EVENTS_FILE).await?;
    let projection_state = if is_manifest_stale(&manifest, &current) {
        ProjectionState::Stale
    } else {
        ProjectionState::Current
    };
    require_authority_fence_absent(dir, session_id).await?;

    let display = DisplayMetadata::read_sidecar_or_fallback(session_dir)
        .await
        .map_err(AuthorityError::from)?;
    Ok(ReadOnlyCandidate {
        summary: SessionSummary {
            id: manifest.id,
            workspace_root: Some(manifest.workspace_root),
            origin_workspace_root: Some(manifest.origin_workspace_root),
            title: display.is_present().then(|| display.title().to_owned()),
            preview: display.preview().map(str::to_owned),
            display_metadata_present: display.is_present(),
            created_at_ms: manifest.created_at,
            updated_at_ms: manifest.updated_at,
            conversation_language: manifest.conversation_language,
            history_len,
            has_checkpoint: false,
            has_managed_children: false,
        },
        storage: StorageFormat::SchemaV3,
        projection_state,
    })
}

/// What a listing can say about a session still in its older single file.
///
/// A snapshot is everything the session is, so nothing about it can be behind
/// anything else and its projection is current by construction.
///
/// # Errors
///
/// Returns [`CandidateError::LegacyTooLarge`] for a snapshot longer than one the runtime
/// opens on its own, [`CandidateError::UnsupportedSchema`] for one written under
/// a schema this runtime does not read, and an [`AuthorityError`] when the directory
/// names another session or is being written.
pub async fn classify_legacy_candidate(
    session_dir: &PrivateStore,
    session_id: &SessionId,
) -> Result<ReadOnlyCandidate, CandidateError> {
    let dir = session_dir.handle().as_ref();
    if entry_exists_relative(dir, AUTHORITY_FILE).await? {
        return Err(AuthorityError::Malformed.into());
    }
    let Some(file) = open_session_file(dir, MANIFEST_FILE, OpenMode::ReadOnly).await? else {
        return Err(AuthorityError::NotFound.into());
    };
    let size = file.stat().await.map_err(AuthorityError::from)?.size;
    if size > AUTOMATIC_LEGACY_MAX_BYTES {
        return Err(CandidateError::LegacyTooLarge);
    }

    let head = legacy_summary(file.as_ref(), size).await?;
    if &head.id != session_id {
        return Err(AuthorityError::Malformed.into());
    }
    require_authority_fence_absent(dir, session_id).await?;

    let legacy = LegacyCandidateSummary {
        id: head.id,
        workspace_root: head.workspace_root,
        created_at: head.created_at,
        updated_at: head.updated_at,
        conversation_language: head.conversation_language,
        history_len: head.history_len,
        schema: head.schema_version,
    };
    let storage = storage_format_for_legacy(legacy.schema);
    Ok(ReadOnlyCandidate {
        summary: legacy.into_session_summary(),
        storage,
        projection_state: ProjectionState::Current,
    })
}

/// The head of a snapshot, read without reading all of it where that is enough.
///
/// Nothing here parses from a stream, so the head is taken from the front of the file, and only
/// a snapshot that keeps its head past that is read whole. What the caller measured bounds the
/// whole read, so it is never larger than the check it already passed.
async fn legacy_summary(file: &dyn PrivateFileHandle, size: u64) -> Result<StoredSummary, CandidateError> {
    let whole = usize::try_from(size).map_err(|_| CandidateError::LegacyTooLarge)?;
    let head = file
        .read_range(0, whole.min(LEGACY_HEAD_BYTES))
        .await
        .map_err(AuthorityError::from)?;
    if head.len() == whole {
        let text = str::from_utf8(&head).map_err(|_| AuthorityError::Malformed)?;
        return Ok(parse_session_summary(text)?);
    }
    if let Ok(text) = str::from_utf8(&head)
        && let Ok(summary) = parse_session_summary(text)
    {
        return Ok(summary);
    }
    let bytes = file.read_all(whole).await.map_err(AuthorityError::from)?;
    let text = str::from_utf8(&bytes).map_err(|_| AuthorityError::Malformed)?;
    Ok(parse_session_summary(text)?)
}

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
