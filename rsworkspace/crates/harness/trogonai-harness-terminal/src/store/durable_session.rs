//! A single durable session's own slice of a store: its record, its open
//! journal handle, and the write path every mutation of either goes through.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the store that runs, a later slice, is the only caller that \
                  opens a DurableSession and drives it through a live \
                  ProfileStore; this module-scoped expectation stays fulfilled \
                  as long as any one item under it is still uncalled, so it \
                  must come out in the same change that wires the store's \
                  persistence path to it, not be trimmed item by item"
    )
)]

use std::future::Future;
use std::num::{NonZeroU8, NonZeroU64};
use std::pin::Pin;

use trogonai_harness_host::Entropy;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_session::child_store::{
    ChildStoreError, ManagedChildKind, ManagedFile, ManagedName, SessionChildCapability,
};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ProcessInstanceToken, SessionId};

use crate::attention::{ActorRole, Attention, AttentionState, InvalidAttentionStateError, WriteLease};
use crate::authority::{
    AllowedControls, AuthorityClaim, AuthorityGenerationExhaustedError, AuthorityGrant, HolderProof,
    OwnerCatalogAuthorityClaim, OwnerCatalogPrincipal, OwnerCatalogProof, ProcessOwner,
};
use crate::checkpoint::{
    CheckpointChecksum, CheckpointEnvelope, CheckpointMismatchError, ScreenRecovery, ScreenUnavailableReason,
};
use crate::cursor::{InvalidRawGapError, InvalidRawRangeError, RawCursor, RawGap, RawRange};
use crate::lifecycle::{Action, InvalidLifecycleTransitionError, Lifecycle, LifecycleEvent};
use crate::limits::MAX_CHECKPOINT_PAYLOAD_BYTES;
use crate::message::HostEvent;
use crate::render::Dimensions;
use crate::request::{SessionTimeout, StartPersistence};
use crate::result::{OutputPosition, ReturnOutcome, SessionFacts};
use crate::shell::{Backend, PersistenceLevel};
use crate::text::{AbsolutePath, NotAbsolutePathError};

use super::authority_store::{self, LoadAuthorityError, WriteAuthorityError};
use super::checkpoint_file::{
    Checkpoint, DecodeCheckpointError, checkpoint_reserve_bytes, contiguous_after_checkpoint, decode_checkpoint,
    encode_checkpoint,
};
use super::close_store::{
    LoadCloseTransactionError, WriteCloseTransactionError, delete_close_transaction, load_close_transaction,
    write_close_transaction,
};
use super::eviction::{is_completed, is_live};
use super::naming::{
    checkpoint_name, event_name, find_journal_file, indexed_artifact_id, journal_name, monitor_transaction_name,
    monitors_name,
};
use super::proof::{
    Authorization, InvalidAuthorityRecordError, close_initiator_verifier, proof_verifier, validate_recovery_authority,
    validate_recovery_principal,
};
use super::proof_store::{self, ReadProofError, read_proof};
use super::record_store::{SaveRecordError, save_record};
use super::recovery_evidence::takeover_owner_matches;
use super::takeover_reconciliation::reconcile_takeover_owner_record;
use super::{
    CHECKPOINT_HEADER_BYTES, CLOSE_TRANSACTION_SCHEMA_VERSION, CloseTransaction, DurableEvent, EVENT_RETENTION_LIMIT,
    EVENT_SCHEMA_VERSION, EventWire, FailurePoint, InvalidDurableEventError, InvalidPersistedTerminationError,
    InvalidRecordError, JournalFile, MAX_EVENT_BYTES, Options, PersistedTermination, Record,
};

/// Why a durable session could not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The record the session would have written does not hang together.
    #[error(transparent)]
    Record(#[from] InvalidRecordError),
    /// The session's private directory would not do what was asked of it.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
    /// The record could not be put down.
    #[error(transparent)]
    SaveRecord(#[from] SaveRecordError),
    /// The authority file could not be put down.
    #[error(transparent)]
    WriteAuthority(#[from] WriteAuthorityError),
    /// The authority file could not be read back.
    #[error(transparent)]
    LoadAuthority(#[from] LoadAuthorityError),
    /// A close transaction could not be read back.
    #[error(transparent)]
    LoadCloseTransaction(#[from] LoadCloseTransactionError),
    /// A close transaction could not be put down.
    #[error(transparent)]
    WriteCloseTransaction(#[from] WriteCloseTransactionError),
    /// The holder proof could not be read back.
    #[error(transparent)]
    ReadProof(#[from] ReadProofError),
    /// The authority on disk does not fit the record.
    #[error(transparent)]
    Authority(#[from] InvalidAuthorityRecordError),
    /// The lifecycle cannot take the step asked of it.
    #[error(transparent)]
    Lifecycle(#[from] InvalidLifecycleTransitionError),
    /// An event the session would write or has read does not hang together.
    #[error(transparent)]
    Event(#[from] InvalidDurableEventError),
    /// A gap the session would record does not hang together.
    #[error(transparent)]
    RawGap(#[from] InvalidRawGapError),
    /// A journal extent the session would record does not hang together.
    #[error(transparent)]
    RawRange(#[from] InvalidRawRangeError),
    /// A checkpoint payload is not the one its envelope describes.
    #[error(transparent)]
    Checkpoint(#[from] CheckpointMismatchError),
    /// The termination the session would record does not hang together.
    #[error(transparent)]
    Termination(#[from] InvalidPersistedTerminationError),
    /// A checkpoint file's bytes do not hold one this build reads back.
    #[error(transparent)]
    DecodeCheckpoint(#[from] DecodeCheckpointError),
    /// The session's authority has changed hands as many times as a
    /// generation counter can hold.
    #[error(transparent)]
    AuthorityGenerationExhausted(#[from] AuthorityGenerationExhaustedError),
    /// The session is not at the lifecycle stage this step needs.
    #[error("the session is not at a lifecycle stage this step applies to")]
    InvalidLifecycle,
    /// A close has been committed against this session and it takes no more writes.
    #[error("a close has already been committed against this session")]
    CloseIntentCommitted,
    /// No close transaction exists for a close to finish.
    #[error("no close transaction exists for this session to finish")]
    CloseIntentNotFound,
    /// A close transaction does not hang together with the record or
    /// authority it would apply to.
    #[error("the close transaction does not hang together with the session")]
    InvalidCloseTransaction,
    /// The session's authority has been revoked.
    #[error("the session's authority has been revoked")]
    AuthorityRevoked,
    /// The holder proof on disk does not verify against the authority.
    #[error("the holder proof does not verify against the authority record")]
    InvalidHolderProof,
    /// Somebody else holds the write lease this step needed.
    #[error("somebody else holds the write lease this step needed")]
    LeaseConflict,
    /// A claim needed a process owner to back its takeover and named none.
    #[error("the claim needed a process owner and named none")]
    InvalidAuthorityClaim,
    /// The checkpoint claims a cursor past the session's output, or what is
    /// on disk does not match what the record says was written.
    #[error("the checkpoint applies past the session's output")]
    InvalidCheckpoint,
    /// The record says the session has a saved screen, but its file is not
    /// on disk.
    #[error("the session's checkpoint file is missing")]
    MissingCheckpoint,
    /// A search was asked for with nothing to look for.
    #[error("a match pattern must not be empty")]
    InvalidMatchPattern,
    /// A read was asked for zero bytes.
    #[error("a read must ask for at least one byte")]
    InvalidReadLength,
    /// A read was asked for starting past the session's output.
    #[error("the requested cursor is past the session's output")]
    InvalidCursor,
    /// A journal segment the record names is not on disk.
    #[error("a journal segment the record names is missing")]
    MissingJournalSegment,
    /// A journal segment on disk is not the length the record says.
    #[error("a journal segment is not the length the record says")]
    CorruptJournalSegment,
    /// Every event id this session may use has been used.
    #[error("the session has used every event id")]
    EventIdExhausted,
    /// No event with the given id has been written yet.
    #[error("no event with that id has been written yet")]
    UnknownEventId,
    /// The record names an event that is not on disk.
    #[error("an event the record says exists is missing from disk")]
    MissingDurableEvent,
    /// A replay was asked for zero events, or more than the retention limit.
    #[error("a replay must ask for between one and the retention limit's worth of events")]
    InvalidEventReplayLimit,
    /// An event does not fit within the bytes an event may take.
    #[error("the event exceeds the bytes an event may take")]
    DurableEventTooLarge,
    /// The session or its profile has no room for what was asked.
    #[error("the session or its profile has no room for this")]
    CapacityExceeded,
    /// No journal file may be evicted as things stand.
    #[error("no journal file may be evicted as things stand")]
    InvalidEviction,
    /// The store could not carry out a write the session depends on.
    #[error("the terminal store could not carry out a write")]
    TerminalStoreFailed,
    /// A test-only failure was injected at this point.
    #[error("an injected failure at {0:?}")]
    InjectedFailure(FailurePoint),
    /// A test-only crash was injected at this point.
    #[error("an injected crash at {0:?}")]
    InjectedCrash(FailurePoint),
    /// The claim's authority does not admit this action.
    #[error("the claim's authority does not admit {0:?}")]
    ControlDenied(Action),
    /// The claim is not for the principal, or the hand-over, that is on
    /// file.
    #[error("that claim is not for the principal or hand-over on file")]
    PrincipalMismatch,
    /// The claim is not this authority's actor.
    #[error("that claim is not this authority's actor")]
    ActorRoleMismatch,
    /// The claim's hand-over is not the one presently in force.
    #[error("that claim's hand-over is not the one presently in force")]
    StaleAuthorityGeneration,
    /// An attention state a claim method would persist does not hang
    /// together.
    #[error(transparent)]
    Attention(#[from] InvalidAttentionStateError),
    /// A human takeover's workspace root is not one an owner-catalog entry
    /// can be filed under.
    #[error(transparent)]
    InvalidPrincipal(#[from] NotAbsolutePathError),
}

/// What a session asks of the profile it belongs to before taking more room.
pub trait ProfileCapacity {
    /// Whether the profile can still hold `additional_bytes` more on behalf of
    /// `session_id`.
    ///
    /// # Errors
    ///
    /// [`StoreError::CapacityExceeded`] when it cannot, and whatever else stops
    /// the profile from answering.
    fn ensure_profile_capacity<'a>(
        &'a self,
        session_id: &'a SessionId,
        additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>>;
}

/// Whether an owner-catalog claim is one its principal's authority still
/// backs.
#[async_trait::async_trait(?Send)]
pub trait OwnerCatalogVerifier {
    /// Whether `claim`'s authority still admits it.
    async fn verify_owner_catalog_claim(&self, claim: &OwnerCatalogAuthorityClaim) -> Result<(), StoreError>;
}

/// What a fresh durable session starts from.
#[derive(Debug)]
pub(crate) struct CreateInput {
    /// The session's own id.
    pub session_id: SessionId,
    /// The host the session runs on.
    pub host_identity: String,
    /// The shell the session runs.
    pub shell: String,
    /// Where the shell starts.
    pub cwd: String,
    /// The command the shell runs, if any.
    pub command: Option<String>,
    /// How long the session may run for, when it is opened with a limit.
    pub timeout_ms: Option<SessionTimeout>,
    /// How the session is backed.
    pub backend: Backend,
    /// The session's screen size.
    pub dimensions: Dimensions,
    /// The authority the session starts under.
    pub persistence: StartPersistence,
    /// When the session starts.
    pub now_ms: i64,
}

/// Where a recovered session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveredExecutionScope {
    /// The workspace the session's authority is rooted in.
    pub workspace_root: String,
}

/// How a close attempt ended.
#[derive(Debug)]
pub(crate) enum CloseCommitOutcome {
    /// Nothing about the session's close state changed; this stopped it.
    Previous(StoreError),
    /// A close transaction was found or written and its authority
    /// reconciled, ending with this error when reconciliation did not
    /// settle cleanly.
    Candidate(Option<StoreError>),
    /// A close transaction was found or written, but whether reconciling
    /// it completed could not be confirmed.
    Indeterminate(StoreError),
}

/// What a read into a session's raw output turned up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadPage {
    /// The bytes read, contiguous from `range`'s start when `range` is set.
    pub output: Vec<u8>,
    /// Where `output` sits in the session's raw output, or `None` when
    /// `output` is empty.
    pub range: Option<RawRange>,
    /// The gap the read ran into or already stood past, if any.
    pub gap: Option<RawGap>,
}

/// A stretch of a session's events, replayed for a reader that fell behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EventReplay {
    /// The events, in order.
    pub events: Vec<DurableEvent>,
    /// The event id through which events are missing.
    pub gap_through: u64,
    /// The event id the next event written will carry, once this replay has
    /// been read.
    pub next_event_id: u64,
}

/// One durable session's record and the handles that write it.
#[derive(Debug)]
pub(crate) struct DurableSession {
    record: Record,
    state: SessionChildCapability,
    /// A capability restricted to [`ManagedChildKind::TerminalProofs`],
    /// carried alongside `state` for a session `resume` built from a
    /// [`CapabilityRoute::State`]-restricted capability, which cannot reach
    /// the holder proof [`Self::load_recovery_execution_scope`] needs to
    /// read. `None` for a session `create` built: its own `state` is
    /// unrestricted and already reaches every route, the same one this
    /// field would open.
    ///
    /// [`CapabilityRoute::State`]: crate::store::profile_store::CapabilityRoute::State
    proofs: Option<SessionChildCapability>,
    journal: Option<ManagedFile>,
    options: Options,
    registered: bool,
}

/// What `record` says its terminal is right now.
#[expect(
    clippy::expect_used,
    reason = "a validated record's own fields never run past its cursor"
)]
pub(crate) fn facts_from_record(record: &Record) -> SessionFacts {
    let unread_range = (record.available_from.segment() == record.output_cursor.segment()
        && record.available_from < record.output_cursor)
        .then(|| RawRange::new(record.available_from, record.output_cursor).ok())
        .flatten();
    SessionFacts {
        session_id: record.session_id.clone(),
        lifecycle: record.lifecycle,
        attention: record.attention,
        backend: record.backend,
        persistence: PersistenceLevel::Durable,
        model_managed: true,
        timed_out: record.timed_out,
        output: OutputPosition::new(
            record.output_cursor,
            unread_range,
            record.raw_gap,
            record.screen_recovery,
        )
        .expect("a validated record's own fields never run past its cursor"),
        next_actions: AllowedControls::default(),
    }
}

fn first_cursor() -> RawCursor {
    RawCursor::new(NonZeroU64::MIN, 0)
}

fn cursor_with_offset(cursor: RawCursor, offset: u64) -> RawCursor {
    NonZeroU64::new(cursor.segment()).map_or(cursor, |segment| RawCursor::new(segment, offset))
}

fn empty_journal_file(file_id: u64, at: RawCursor) -> Result<JournalFile, StoreError> {
    Ok(JournalFile {
        file_id,
        range: RawRange::new(at, at)?,
        payload_bytes: 0,
        checksum: CheckpointChecksum::of(&[]),
    })
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

fn superseded_cleanup_generation(previous_generation: u64, previous_cleanup: Option<u64>) -> Option<u64> {
    if previous_generation == 0 {
        previous_cleanup
    } else {
        Some(previous_generation)
    }
}

/// Why a saved screen a recovery pass tried to load turned out unavailable,
/// when `error` says that at all.
#[must_use]
pub(crate) fn checkpoint_load_unavailable_reason(error: &StoreError) -> Option<ScreenUnavailableReason> {
    match error {
        StoreError::MissingCheckpoint => Some(ScreenUnavailableReason::Missing),
        StoreError::DecodeCheckpoint(DecodeCheckpointError::UnsupportedSchema { .. }) => {
            Some(ScreenUnavailableReason::UnsupportedSchema)
        }
        StoreError::DecodeCheckpoint(
            DecodeCheckpointError::Invalid
            | DecodeCheckpointError::ChecksumMismatch
            | DecodeCheckpointError::TooLarge(_),
        )
        | StoreError::InvalidCheckpoint => Some(ScreenUnavailableReason::Corrupt),
        _ => None,
    }
}

/// Whether a fault a recovery pass hit reading a session's authority or
/// holder proof back is one that names a genuinely broken record, rather
/// than a transient one worth retrying or letting through.
///
/// `error.SessionPathUnsafe` is [`ChildStoreError::PathUnsafe`], wherever it surfaces from:
/// directly, or wrapped in loading the authority or the proof.
#[must_use]
pub(crate) fn is_definitive_recovery_authority_error(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::LoadAuthority(LoadAuthorityError::NotFound | LoadAuthorityError::Invalid(_))
            | StoreError::Authority(_)
            | StoreError::ReadProof(ReadProofError::NotFound | ReadProofError::Invalid)
            | StoreError::InvalidHolderProof
            | StoreError::AuthorityRevoked
            | StoreError::Store(ChildStoreError::PathUnsafe)
            | StoreError::LoadAuthority(LoadAuthorityError::Store(ChildStoreError::PathUnsafe))
            | StoreError::ReadProof(ReadProofError::Store(ChildStoreError::PathUnsafe))
    )
}

impl DurableSession {
    /// Starts a fresh durable session, writing its journal, its holder proof,
    /// its authority and, last of all, its record.
    ///
    /// `entropy` fills the 16 bytes hex-encoded into the session's backend
    /// identity; `profile` is asked, before anything is written, whether the
    /// profile this session belongs to still has room for the checkpoint the
    /// session's screen size reserves.
    ///
    /// # Errors
    ///
    /// A [`StoreError`] naming whichever part of that could not be done.
    pub async fn create(
        mut state: SessionChildCapability,
        input: CreateInput,
        options: Options,
        entropy: &dyn Entropy,
        profile: &dyn ProfileCapacity,
    ) -> Result<Self, StoreError> {
        let reserve = checkpoint_reserve_bytes(input.dimensions);
        if reserve > options.per_session_limit {
            return Err(StoreError::CapacityExceeded);
        }
        profile.ensure_profile_capacity(&input.session_id, reserve).await?;

        let mut backend_identity_bytes = [0u8; 16];
        entropy.fill(&mut backend_identity_bytes);
        let backend_identity = trogonai_harness_types::hex::encode(&backend_identity_bytes);

        let grant = input.persistence.grant();
        let owner_session_id = grant.principal().durable_session_id.clone();
        let initial_cursor = first_cursor();
        let initial_file = empty_journal_file(1, initial_cursor)?;

        let record = Record {
            session_id: input.session_id.clone(),
            owner_session_id,
            host_identity: input.host_identity,
            backend_identity,
            shell: input.shell,
            cwd: input.cwd,
            command: input.command,
            timeout_ms: input.timeout_ms,
            timeout_at_ms: None,
            timed_out: false,
            backend: input.backend,
            lifecycle: Lifecycle::Starting,
            attention: AttentionState::idle(),
            dimensions: input.dimensions,
            pid: None,
            process_token: None,
            takeover_owner_pid: None,
            takeover_owner_process_token: None,
            output_cursor: initial_cursor,
            available_from: initial_cursor,
            raw_gap: None,
            raw_replay_exact: true,
            screen_recovery: ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
            checkpoint_payload_bytes: 0,
            journal_payload_bytes: 0,
            journal_files: vec![initial_file],
            journal_cleanup_through: 0,
            checkpoint_generation: 0,
            checkpoint_cleanup_generation: None,
            next_event_id: 1,
            acknowledged_event_id: 0,
            event_gap_through: 0,
            event_cleanup_through: 0,
            monitor_count: 0,
            authority_generation: grant.generation(),
            authority_revoked: false,
            termination: None,
            created_at_ms: input.now_ms,
            updated_at_ms: input.now_ms,
        };

        let journal_file_name = ManagedName::new(journal_name(&record.session_id, 1))?;
        let journal = state
            .create_exclusive_file(ManagedChildKind::TerminalState, &journal_file_name)
            .await?;
        journal.sync().await?;
        if options.fail_at == Some(FailurePoint::AfterJournalCreate) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterJournalCreate));
        }

        let proof = input.persistence.proof();
        proof_store::write_proof(&mut state, &record.session_id, &proof).await?;
        if options.fail_at == Some(FailurePoint::AfterProofWrite) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterProofWrite));
        }
        if options.fail_at == Some(FailurePoint::Grant) {
            return Err(StoreError::InjectedFailure(FailurePoint::Grant));
        }
        authority_store::write_authority(&mut state, &record.session_id, grant, &proof, false).await?;
        if options.fail_at == Some(FailurePoint::AfterAuthorityWrite) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterAuthorityWrite));
        }
        if options.fail_at == Some(FailurePoint::Start) {
            return Err(StoreError::InjectedFailure(FailurePoint::Start));
        }
        save_record(&mut state, &record).await?;

        Ok(Self {
            record,
            state,
            proofs: None,
            journal: Some(journal),
            options,
            registered: false,
        })
    }

    /// Resumes a session from its persisted `record`, without a journal file
    /// open yet.
    ///
    /// `proofs` is `Some` only for a session `ProfileStore` resumes on the tmux-recovery path,
    /// where `state` alone (restricted to [`ManagedChildKind::TerminalState`]) cannot reach the
    /// holder proof [`Self::load_recovery_execution_scope`] later needs to read.
    #[must_use]
    pub fn resume(
        record: Record,
        state: SessionChildCapability,
        proofs: Option<SessionChildCapability>,
        options: Options,
    ) -> Self {
        Self {
            record,
            state,
            proofs,
            journal: None,
            options,
            registered: false,
        }
    }

    /// Consumes a session whose child never started, handing back its record
    /// and its capability for `ProfileStore` to finish cleaning up whatever
    /// that start already wrote.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidLifecycle`] once the child has been marked
    /// started, or the session has moved past `Starting`.
    pub(crate) fn into_unreleased_start(self) -> Result<(Record, SessionChildCapability), StoreError> {
        if self.record.lifecycle != Lifecycle::Starting || self.record.pid.is_some() {
            return Err(StoreError::InvalidLifecycle);
        }
        Ok((self.record, self.state))
    }

    /// Reads up to `max_bytes` of the session's raw output, starting at
    /// `requested` or, when that has already been evicted, as near to it as
    /// output is still kept.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidReadLength`] when `max_bytes` is zero,
    /// [`StoreError::InvalidCursor`] when `requested` is past the session's
    /// output, and whatever stops a journal segment the record names from
    /// being read back.
    pub async fn read(&mut self, requested: RawCursor, max_bytes: usize) -> Result<ReadPage, StoreError> {
        if max_bytes == 0 {
            return Err(StoreError::InvalidReadLength);
        }
        if requested > self.record.output_cursor {
            return Err(StoreError::InvalidCursor);
        }
        let mut start = requested.max(self.record.available_from);
        let mut gap = (requested < start)
            .then(|| RawGap::new(requested, start).ok())
            .flatten();
        if let Some(raw_gap) = self.record.raw_gap
            && start >= raw_gap.missing_from()
            && start < raw_gap.available_from()
        {
            start = raw_gap.available_from();
            gap = Some(raw_gap);
        }
        if start == self.record.output_cursor {
            return Ok(ReadPage {
                output: Vec::new(),
                range: None,
                gap,
            });
        }
        let mut output = Vec::with_capacity(max_bytes);
        let mut cursor = start;
        while output.len() < max_bytes && cursor < self.record.output_cursor {
            if let Some(raw_gap) = self.record.raw_gap
                && cursor == raw_gap.missing_from()
            {
                break;
            }
            let index =
                find_journal_file(&self.record.journal_files, cursor).ok_or(StoreError::MissingJournalSegment)?;
            let extent = self.record.journal_files[index];
            let local_offset = cursor.offset() - extent.range.start().offset();
            let remaining_file = extent.payload_bytes - local_offset;
            let wanted = (max_bytes - output.len())
                .min(usize::try_from(remaining_file).map_err(|_| StoreError::InvalidReadLength)?);
            let name = ManagedName::new(journal_name(&self.record.session_id, extent.file_id))?;
            let file = match self
                .state
                .open_file_read_only(ManagedChildKind::TerminalState, &name)
                .await
            {
                Ok(file) => file,
                Err(ChildStoreError::NotFound) => return Err(StoreError::MissingJournalSegment),
                Err(error) => return Err(error.into()),
            };
            let bytes = file.read_range(local_offset, wanted).await?;
            if bytes.len() != wanted || bytes.is_empty() {
                return Err(StoreError::CorruptJournalSegment);
            }
            output.extend_from_slice(&bytes);
            let advanced = u64::try_from(bytes.len()).map_err(|_| StoreError::CorruptJournalSegment)?;
            cursor = cursor_with_offset(cursor, cursor.offset() + advanced);
        }
        let range = (!output.is_empty()).then(|| RawRange::new(start, cursor)).transpose()?;
        Ok(ReadPage { output, range, gap })
    }

    /// Whether `pattern` occurs in the output retained from `requested`
    /// onward.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidMatchPattern`] for an empty pattern, and
    /// [`StoreError::MissingJournalSegment`] or
    /// [`StoreError::CorruptJournalSegment`] when the journal files on disk do
    /// not match the record.
    pub async fn contains(&mut self, pattern: &[u8], requested: RawCursor) -> Result<bool, StoreError> {
        if pattern.is_empty() {
            return Err(StoreError::InvalidMatchPattern);
        }
        if requested > self.record.output_cursor {
            return Ok(false);
        }
        let mut cursor = requested.max(self.record.available_from);
        if let Some(gap) = self.record.raw_gap
            && cursor >= gap.missing_from()
            && cursor < gap.available_from()
        {
            cursor = gap.available_from();
        }
        let carry_len = pattern.len() - 1;
        let mut carry: Vec<u8> = Vec::with_capacity(carry_len);
        while cursor < self.record.output_cursor {
            if let Some(gap) = self.record.raw_gap
                && cursor == gap.missing_from()
            {
                carry.clear();
                cursor = gap.available_from();
                continue;
            }
            let index =
                find_journal_file(&self.record.journal_files, cursor).ok_or(StoreError::MissingJournalSegment)?;
            let extent = self.record.journal_files[index];
            let name = ManagedName::new(journal_name(&self.record.session_id, extent.file_id))?;
            let file = match self
                .state
                .open_file_read_only(ManagedChildKind::TerminalState, &name)
                .await
            {
                Ok(file) => file,
                Err(ChildStoreError::NotFound) => return Err(StoreError::MissingJournalSegment),
                Err(error) => return Err(error.into()),
            };
            let offset = cursor.offset() - extent.range.start().offset();
            let length =
                usize::try_from(extent.payload_bytes - offset).map_err(|_| StoreError::CorruptJournalSegment)?;
            let bytes = file.read_range(offset, length).await?;
            if bytes.len() != length {
                return Err(StoreError::CorruptJournalSegment);
            }
            let mut combined = Vec::with_capacity(carry.len() + bytes.len());
            combined.extend_from_slice(&carry);
            combined.extend_from_slice(&bytes);
            if contains_subslice(&combined, pattern) {
                return Ok(true);
            }
            let keep = combined.len().min(carry_len);
            carry.clear();
            carry.extend_from_slice(&combined[combined.len() - keep..]);
            cursor = extent.range.end();
        }
        Ok(false)
    }

    /// What the session looks like from outside.
    #[must_use]
    pub fn facts(&self) -> SessionFacts {
        facts_from_record(&self.record)
    }

    /// The durable session record, including backend identity, termination, process evidence,
    /// and checkpoint state.
    #[must_use]
    pub fn record(&self) -> &Record {
        &self.record
    }

    /// Appends `bytes` to the journal, rolling to a fresh segment file at the
    /// segment size and evicting checkpoint-covered files when the session or
    /// its profile would otherwise overflow.
    ///
    /// # Errors
    ///
    /// [`StoreError::CapacityExceeded`] when even after eviction there is no
    /// room, and whatever stops the bytes or the record from being written.
    pub async fn append(
        &mut self,
        bytes: &[u8],
        now: UnixMillis,
        profile: &dyn ProfileCapacity,
    ) -> Result<(), StoreError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.options.fail_at == Some(FailurePoint::Append) {
            return Err(StoreError::InjectedFailure(FailurePoint::Append));
        }
        let appended_len = u64::try_from(bytes.len()).map_err(|_| StoreError::CapacityExceeded)?;
        let reserve = checkpoint_reserve_bytes(self.record.dimensions);
        let mut session_after = self.session_bytes_after_append(appended_len, reserve)?;
        if session_after > self.options.per_session_limit {
            self.evict_live_covered_journals()
                .await
                .map_err(|_| StoreError::CapacityExceeded)?;
            session_after = self.session_bytes_after_append(appended_len, reserve)?;
            if session_after > self.options.per_session_limit {
                return Err(StoreError::CapacityExceeded);
            }
        }
        match profile
            .ensure_profile_capacity(&self.record.session_id, appended_len)
            .await
        {
            Ok(()) => {}
            Err(StoreError::CapacityExceeded) => {
                self.evict_live_covered_journals()
                    .await
                    .map_err(|_| StoreError::CapacityExceeded)?;
                profile
                    .ensure_profile_capacity(&self.record.session_id, appended_len)
                    .await?;
            }
            Err(error) => return Err(error),
        }

        let mut remaining = bytes;
        while !remaining.is_empty() {
            let current = self
                .record
                .journal_files
                .last()
                .copied()
                .ok_or(StoreError::TerminalStoreFailed)?;
            let space = self.options.segment_bytes.saturating_sub(current.payload_bytes);
            let chunk_limit = if space == 0 { self.options.segment_bytes } else { space };
            let write_len = usize::try_from(chunk_limit).map_or(remaining.len(), |limit| remaining.len().min(limit));
            self.append_journal_chunk(&remaining[..write_len], now).await?;
            remaining = &remaining[write_len..];
        }
        Ok(())
    }

    fn session_bytes_after_append(&self, appended_len: u64, reserve: u64) -> Result<u64, StoreError> {
        let retained_after = self
            .record
            .journal_payload_bytes
            .checked_add(appended_len)
            .ok_or(StoreError::CapacityExceeded)?;
        retained_after
            .checked_add(reserve.max(self.record.checkpoint_payload_bytes))
            .ok_or(StoreError::CapacityExceeded)
    }

    async fn append_journal_chunk(&mut self, bytes: &[u8], now: UnixMillis) -> Result<(), StoreError> {
        let mut replacement = None;
        let mut replacement_name = None;
        let written = self
            .write_journal_chunk(bytes, now, &mut replacement, &mut replacement_name)
            .await;
        if let Err(error) = &written {
            drop(replacement.take());
            if !matches!(error, StoreError::InjectedCrash(_))
                && let Some(name) = replacement_name.take()
            {
                let _ = self.state.delete(ManagedChildKind::TerminalState, &name).await;
            }
        }
        written
    }

    async fn write_journal_chunk(
        &mut self,
        bytes: &[u8],
        now: UnixMillis,
        replacement: &mut Option<ManagedFile>,
        replacement_name: &mut Option<ManagedName>,
    ) -> Result<(), StoreError> {
        let previous_files = self.record.journal_files.clone();
        let mut working = previous_files.clone();
        let resumes_reopened_journal = self.journal.is_none();
        let last = working.last().copied().ok_or(StoreError::TerminalStoreFailed)?;
        if resumes_reopened_journal || last.payload_bytes == self.options.segment_bytes {
            let next_id = last.file_id.checked_add(1).ok_or(StoreError::CapacityExceeded)?;
            working.push(empty_journal_file(next_id, self.record.output_cursor)?);
            let name = ManagedName::new(journal_name(&self.record.session_id, next_id))?;
            *replacement_name = Some(name.clone());
            let file = self
                .state
                .create_exclusive_file(ManagedChildKind::TerminalState, &name)
                .await?;
            file.sync().await?;
            *replacement = Some(file);
        }

        let file = match replacement.as_mut() {
            Some(file) => file,
            None => self.journal.as_mut().ok_or(StoreError::TerminalStoreFailed)?,
        };
        file.write_all(bytes).await?;
        file.sync().await?;
        if self.options.fail_at == Some(FailurePoint::AfterJournalSync) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterJournalSync));
        }

        let bytes_len = u64::try_from(bytes.len()).map_err(|_| StoreError::CapacityExceeded)?;
        let next_offset = self
            .record
            .output_cursor
            .offset()
            .checked_add(bytes_len)
            .ok_or(StoreError::CapacityExceeded)?;
        let extent_index = working.len() - 1;
        let extent = working[extent_index];
        let next_file_bytes = extent
            .payload_bytes
            .checked_add(bytes_len)
            .ok_or(StoreError::CapacityExceeded)?;
        let checksum = self.journal_checksum(extent.file_id, next_file_bytes).await?;
        working[extent_index] = JournalFile {
            file_id: extent.file_id,
            range: RawRange::new(
                extent.range.start(),
                cursor_with_offset(extent.range.end(), next_offset),
            )?,
            payload_bytes: next_file_bytes,
            checksum,
        };

        let previous_output_cursor = self.record.output_cursor;
        let previous_journal_bytes = self.record.journal_payload_bytes;
        let previous_updated_at_ms = self.record.updated_at_ms;
        let next_journal_bytes = previous_journal_bytes
            .checked_add(bytes_len)
            .ok_or(StoreError::CapacityExceeded)?;
        self.record.journal_files = working;
        self.record.output_cursor = cursor_with_offset(previous_output_cursor, next_offset);
        self.record.journal_payload_bytes = next_journal_bytes;
        self.record.updated_at_ms = now.as_millis();
        if save_record(&mut self.state, &self.record).await.is_err() {
            self.record.journal_files = previous_files;
            self.record.output_cursor = previous_output_cursor;
            self.record.journal_payload_bytes = previous_journal_bytes;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(StoreError::TerminalStoreFailed);
        }
        if let Some(file) = replacement.take() {
            self.journal = Some(file);
        }
        Ok(())
    }

    async fn journal_checksum(&mut self, file_id: u64, expected_bytes: u64) -> Result<CheckpointChecksum, StoreError> {
        let name = ManagedName::new(journal_name(&self.record.session_id, file_id))?;
        let file = self
            .state
            .open_file_read_only(ManagedChildKind::TerminalState, &name)
            .await?;
        let max_bytes = usize::try_from(expected_bytes).map_err(|_| StoreError::CapacityExceeded)?;
        let contents = file.read_to_end(max_bytes.saturating_add(1)).await?;
        if contents.len() != max_bytes {
            return Err(StoreError::CorruptJournalSegment);
        }
        Ok(CheckpointChecksum::of(&contents))
    }

    /// Marks the output from here to the start of the next segment as lost,
    /// folding any earlier gap into this one, and opens a fresh journal file
    /// there.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidLifecycle`] once the session is no longer live,
    /// and whatever stops the new file or the record from being written.
    pub async fn begin_raw_gap(&mut self, now: UnixMillis) -> Result<RawGap, StoreError> {
        if !is_live(self.record.lifecycle) {
            return Err(StoreError::InvalidLifecycle);
        }
        let next_segment = self
            .record
            .output_cursor
            .segment()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(StoreError::CapacityExceeded)?;
        let next_cursor = RawCursor::new(next_segment, 0);
        let collapse_previous_gap = self.record.raw_gap.is_some();
        let missing_from = if collapse_previous_gap {
            self.record.available_from
        } else {
            self.record.output_cursor
        };
        let gap = RawGap::new(missing_from, next_cursor)?;

        let previous_files = self.record.journal_files.clone();
        let last_file_id = previous_files
            .last()
            .map(|file| file.file_id)
            .ok_or(StoreError::TerminalStoreFailed)?;
        let next_file_id = last_file_id.checked_add(1).ok_or(StoreError::CapacityExceeded)?;
        let mut expanded = if collapse_previous_gap {
            Vec::with_capacity(1)
        } else {
            previous_files.clone()
        };
        expanded.push(empty_journal_file(next_file_id, next_cursor)?);

        let name = ManagedName::new(journal_name(&self.record.session_id, next_file_id))?;
        let journal = self
            .state
            .create_exclusive_file(ManagedChildKind::TerminalState, &name)
            .await?;
        if let Err(error) = journal.sync().await {
            drop(journal);
            let _ = self.state.delete(ManagedChildKind::TerminalState, &name).await;
            return Err(error.into());
        }

        let previous_output_cursor = self.record.output_cursor;
        let previous_available_from = self.record.available_from;
        let previous_gap = self.record.raw_gap;
        let previous_replay_exact = self.record.raw_replay_exact;
        let previous_journal_bytes = self.record.journal_payload_bytes;
        let previous_cleanup_through = self.record.journal_cleanup_through;
        let previous_recovery = self.record.screen_recovery;
        let previous_checkpoint_bytes = self.record.checkpoint_payload_bytes;
        let previous_generation = self.record.checkpoint_generation;
        let previous_cleanup_generation = self.record.checkpoint_cleanup_generation;
        let previous_updated_at_ms = self.record.updated_at_ms;

        self.record.journal_files = expanded;
        self.record.output_cursor = next_cursor;
        if collapse_previous_gap {
            self.record.available_from = next_cursor;
            self.record.journal_payload_bytes = 0;
            self.record.journal_cleanup_through = previous_cleanup_through.max(last_file_id);
        }
        self.record.raw_gap = Some(gap);
        self.record.raw_replay_exact = false;
        self.record.screen_recovery = ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap);
        self.record.checkpoint_payload_bytes = 0;
        self.record.checkpoint_generation = 0;
        self.record.checkpoint_cleanup_generation =
            superseded_cleanup_generation(previous_generation, previous_cleanup_generation);
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.journal_files = previous_files;
            self.record.output_cursor = previous_output_cursor;
            self.record.available_from = previous_available_from;
            self.record.raw_gap = previous_gap;
            self.record.raw_replay_exact = previous_replay_exact;
            self.record.journal_payload_bytes = previous_journal_bytes;
            self.record.journal_cleanup_through = previous_cleanup_through;
            self.record.screen_recovery = previous_recovery;
            self.record.checkpoint_payload_bytes = previous_checkpoint_bytes;
            self.record.checkpoint_generation = previous_generation;
            self.record.checkpoint_cleanup_generation = previous_cleanup_generation;
            self.record.updated_at_ms = previous_updated_at_ms;
            drop(journal);
            let _ = self.state.delete(ManagedChildKind::TerminalState, &name).await;
            return Err(error.into());
        }

        self.journal = Some(journal);
        let _ = self.retry_journal_cleanup().await;
        let _ = self.retry_checkpoint_cleanup().await;
        Ok(gap)
    }

    /// Records that the child exited as `termination` says.
    ///
    /// # Errors
    ///
    /// [`StoreError::CloseIntentCommitted`] once a close is under way,
    /// [`StoreError::Termination`] when `termination` does not hang together,
    /// and whatever stops the record or its event from being written.
    pub async fn persist_termination(
        &mut self,
        termination: PersistedTermination,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        self.reject_close_intent().await?;
        termination.validate()?;
        if self.options.fail_at == Some(FailurePoint::Finalization) {
            return Err(StoreError::InjectedFailure(FailurePoint::Finalization));
        }
        let previous_lifecycle = self.record.lifecycle;
        let previous_termination = self.record.termination;
        let previous_updated_at_ms = self.record.updated_at_ms;
        if matches!(self.record.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
            self.record.lifecycle = self.record.lifecycle.after(LifecycleEvent::ChildExited)?;
        }
        self.record.termination = Some(termination);
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.lifecycle = previous_lifecycle;
            self.record.termination = previous_termination;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        self.append_event(HostEvent::Lifecycle, now).await?;
        Ok(())
    }

    /// How the child ended, in the shape a wait reports, once it has ended.
    ///
    /// [`None`] while the session has yet to record a termination.
    ///
    /// A [`PersistedTermination`] that does not narrow to a
    /// [`ReturnOutcome`] cannot reach this: [`Record::validate`] refuses an
    /// exit status outside `0..=255` and a signal outside `1..=255` before a
    /// record is ever saved or loaded, so the narrowing below only ever
    /// discards what the record could not have held.
    #[must_use]
    pub fn termination_outcome(&self) -> Option<ReturnOutcome> {
        match self.record.termination? {
            PersistedTermination::Exited(code) => u8::try_from(code).ok().map(ReturnOutcome::Exited),
            PersistedTermination::Signal(signal) => u8::try_from(signal)
                .ok()
                .and_then(NonZeroU8::new)
                .map(ReturnOutcome::Signal),
        }
    }

    /// Records that the host running the child was lost, and lets go of the
    /// journal handle once the session has thereby completed.
    ///
    /// # Errors
    ///
    /// [`StoreError::CloseIntentCommitted`] once a close is under way, and
    /// whatever stops the record or its event from being written.
    pub async fn persist_lost(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        self.reject_close_intent().await?;
        if self.options.fail_at == Some(FailurePoint::Finalization) {
            return Err(StoreError::InjectedFailure(FailurePoint::Finalization));
        }
        let outcome = self.persist_lost_record(now).await;
        self.release_completed_handles();
        outcome
    }

    async fn persist_lost_record(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        let previous_lifecycle = self.record.lifecycle;
        let previous_updated_at_ms = self.record.updated_at_ms;
        if matches!(self.record.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
            self.record.lifecycle = self.record.lifecycle.after(LifecycleEvent::HostLost)?;
        }
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.lifecycle = previous_lifecycle;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        self.append_event(HostEvent::Lifecycle, now).await?;
        Ok(())
    }

    /// Moves a `Starting` or `Running` session straight to
    /// [`Lifecycle::Exited`], without a [`PersistedTermination`] and without
    /// appending an event; a no-op once the session already reached
    /// `Exited` or beyond.
    ///
    /// Exists for `ProfileStore::recover`'s `finalize_exited` disposition:
    /// that port cannot reach this session's private `state` capability
    /// itself, the way [`Self::persist_termination`] and [`Self::persist_lost`]
    /// do for their own dispositions.
    ///
    /// # Errors
    ///
    /// Whatever stops the record from being saved.
    pub(crate) async fn finalize_exited(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        if matches!(self.record.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
            let previous_lifecycle = self.record.lifecycle;
            let previous_updated_at_ms = self.record.updated_at_ms;
            self.record.lifecycle = self.record.lifecycle.after(LifecycleEvent::ChildExited)?;
            self.record.updated_at_ms = now.as_millis();
            if let Err(error) = save_record(&mut self.state, &self.record).await {
                self.record.lifecycle = previous_lifecycle;
                self.record.updated_at_ms = previous_updated_at_ms;
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// Records that the child started as `pid` under `token`.
    ///
    /// # Errors
    ///
    /// [`StoreError::CloseIntentCommitted`] once a close is under way,
    /// [`StoreError::InvalidLifecycle`] unless the session is still starting,
    /// and whatever stops the record or its event from being written.
    pub async fn mark_started(
        &mut self,
        pid: String,
        token: &ProcessInstanceToken,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        self.reject_close_intent().await?;
        if self.record.lifecycle != Lifecycle::Starting {
            return Err(StoreError::InvalidLifecycle);
        }
        let timeout_at_ms = match self.record.timeout_ms {
            None => None,
            Some(timeout) => {
                let millis = i64::try_from(timeout.millis()).map_err(|_| StoreError::CapacityExceeded)?;
                Some(
                    now.as_millis()
                        .checked_add(millis)
                        .ok_or(StoreError::CapacityExceeded)?,
                )
            }
        };
        let previous_pid = self.record.pid.take();
        let previous_token = self.record.process_token.take();
        let previous_lifecycle = self.record.lifecycle;
        let previous_timeout_at_ms = self.record.timeout_at_ms;
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.pid = Some(pid);
        self.record.process_token = Some(token.as_str().to_string());
        self.record.timeout_at_ms = timeout_at_ms;
        self.record.lifecycle = match self.record.lifecycle.after(LifecycleEvent::ChildStarted) {
            Ok(lifecycle) => lifecycle,
            Err(error) => {
                self.record.pid = previous_pid;
                self.record.process_token = previous_token;
                self.record.timeout_at_ms = previous_timeout_at_ms;
                return Err(error.into());
            }
        };
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.pid = previous_pid;
            self.record.process_token = previous_token;
            self.record.lifecycle = previous_lifecycle;
            self.record.timeout_at_ms = previous_timeout_at_ms;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        self.append_event(HostEvent::Lifecycle, now).await?;
        Ok(())
    }

    /// Records that the session was stopped for running past its timeout.
    ///
    /// Saying so twice is saying it once.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidLifecycle`] when the session has no deadline to
    /// have run past, and whatever stops the record from being saved.
    pub async fn mark_timed_out(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        if self.record.timed_out {
            return Ok(());
        }
        if self.record.timeout_at_ms.is_none() {
            return Err(StoreError::InvalidLifecycle);
        }
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.timed_out = true;
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.timed_out = false;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        Ok(())
    }

    /// When its timeout falls due, once the child has started.
    #[must_use]
    pub const fn timeout_at_ms(&self) -> Option<i64> {
        self.record.timeout_at_ms
    }

    /// How long it may run for, when it was opened with a limit.
    #[must_use]
    pub const fn timeout_ms(&self) -> Option<SessionTimeout> {
        self.record.timeout_ms
    }

    /// Saves a screen checkpoint under the next generation and retires the
    /// one before it.
    ///
    /// # Errors
    ///
    /// [`StoreError::Checkpoint`] when `payload` is not what `envelope`
    /// describes, [`StoreError::InvalidCheckpoint`] when it applies past the
    /// session's output, [`StoreError::CapacityExceeded`] when the session or
    /// its profile has no room, and whatever stops the bytes or the record
    /// from being written.
    pub async fn store_checkpoint(
        &mut self,
        envelope: CheckpointEnvelope,
        payload: &[u8],
        now: UnixMillis,
        profile: &dyn ProfileCapacity,
    ) -> Result<(), StoreError> {
        self.retry_checkpoint_cleanup().await?;
        envelope.verify(payload)?;
        if envelope.applied_cursor() > self.record.output_cursor {
            return Err(StoreError::InvalidCheckpoint);
        }
        if self.options.fail_at == Some(FailurePoint::CheckpointReplacement) {
            return Err(StoreError::InjectedFailure(FailurePoint::CheckpointReplacement));
        }
        let payload_len = u64::from(envelope.payload_len().get());
        let reserve = checkpoint_reserve_bytes(self.record.dimensions);
        let session_after = self
            .record
            .journal_payload_bytes
            .checked_add(reserve.max(payload_len))
            .ok_or(StoreError::CapacityExceeded)?;
        if session_after > self.options.per_session_limit {
            return Err(StoreError::CapacityExceeded);
        }
        let additional = reserve
            .max(payload_len)
            .saturating_sub(reserve.max(self.record.checkpoint_payload_bytes));
        profile
            .ensure_profile_capacity(&self.record.session_id, additional)
            .await?;

        let bytes = encode_checkpoint(&envelope, payload)?;
        let next_generation = self
            .record
            .checkpoint_generation
            .checked_add(1)
            .ok_or(StoreError::CapacityExceeded)?;
        let name = ManagedName::new(checkpoint_name(&self.record.session_id, next_generation))?;
        self.state
            .atomic_replace(ManagedChildKind::TerminalState, &name, &bytes)
            .await?;
        if self.options.fail_at == Some(FailurePoint::AfterCheckpointWrite) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCheckpointWrite));
        }

        let previous_recovery = self.record.screen_recovery;
        let previous_checkpoint_bytes = self.record.checkpoint_payload_bytes;
        let previous_generation = self.record.checkpoint_generation;
        let previous_cleanup_generation = self.record.checkpoint_cleanup_generation;
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.screen_recovery = ScreenRecovery::Available(envelope);
        self.record.checkpoint_payload_bytes = payload_len;
        self.record.checkpoint_generation = next_generation;
        self.record.checkpoint_cleanup_generation =
            superseded_cleanup_generation(previous_generation, previous_cleanup_generation);
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.screen_recovery = previous_recovery;
            self.record.checkpoint_payload_bytes = previous_checkpoint_bytes;
            self.record.checkpoint_generation = previous_generation;
            self.record.checkpoint_cleanup_generation = previous_cleanup_generation;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        if self.options.fail_at == Some(FailurePoint::AfterCheckpointRecord) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCheckpointRecord));
        }
        self.retry_checkpoint_cleanup().await
    }

    pub(crate) async fn retry_checkpoint_cleanup(&mut self) -> Result<(), StoreError> {
        let Some(generation) = self.record.checkpoint_cleanup_generation else {
            return Ok(());
        };
        let name = ManagedName::new(checkpoint_name(&self.record.session_id, generation))?;
        match self.state.delete(ManagedChildKind::TerminalState, &name).await {
            Ok(()) | Err(ChildStoreError::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
        self.record.checkpoint_cleanup_generation = None;
        save_record(&mut self.state, &self.record).await?;
        Ok(())
    }

    /// Records that the saved screen cannot be handed back, and why.
    ///
    /// A generation of zero already recorded as unavailable for the same
    /// reason is left alone rather than written down again.
    ///
    /// # Errors
    ///
    /// Whatever stops a pending checkpoint cleanup from being retried, or
    /// the record from being saved with its screen marked unavailable.
    pub(crate) async fn mark_screen_unavailable(
        &mut self,
        reason: ScreenUnavailableReason,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        if self.record.checkpoint_generation == 0
            && let ScreenRecovery::Unavailable(current) = self.record.screen_recovery
            && current == reason
        {
            return Ok(());
        }
        self.retry_checkpoint_cleanup().await?;
        let previous_recovery = self.record.screen_recovery;
        let previous_checkpoint_bytes = self.record.checkpoint_payload_bytes;
        let previous_generation = self.record.checkpoint_generation;
        let previous_cleanup_generation = self.record.checkpoint_cleanup_generation;
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.screen_recovery = ScreenRecovery::Unavailable(reason);
        self.record.checkpoint_payload_bytes = 0;
        self.record.checkpoint_generation = 0;
        self.record.checkpoint_cleanup_generation =
            superseded_cleanup_generation(previous_generation, previous_cleanup_generation);
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.screen_recovery = previous_recovery;
            self.record.checkpoint_payload_bytes = previous_checkpoint_bytes;
            self.record.checkpoint_generation = previous_generation;
            self.record.checkpoint_cleanup_generation = previous_cleanup_generation;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        self.retry_checkpoint_cleanup().await
    }

    /// The session's saved screen, when the record says it has one.
    ///
    /// # Errors
    ///
    /// [`StoreError::MissingCheckpoint`] when the record says the session has
    /// a saved screen but its file is not on disk, [`StoreError::InvalidCheckpoint`]
    /// when what is on disk does not match what the record says was written,
    /// and whatever stops the file from being read back or decoded.
    pub async fn load_checkpoint(&mut self) -> Result<Option<Checkpoint>, StoreError> {
        let envelope = match self.record.screen_recovery {
            ScreenRecovery::Unavailable(_) => return Ok(None),
            ScreenRecovery::Available(envelope) => envelope,
        };
        let name = ManagedName::new(checkpoint_name(
            &self.record.session_id,
            self.record.checkpoint_generation,
        ))?;
        let file = match self
            .state
            .open_file_read_only(ManagedChildKind::TerminalState, &name)
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Err(StoreError::MissingCheckpoint),
            Err(error) => return Err(error.into()),
        };
        let bytes = file
            .read_to_end(MAX_CHECKPOINT_PAYLOAD_BYTES + CHECKPOINT_HEADER_BYTES)
            .await?;
        let checkpoint = decode_checkpoint(&bytes)?;
        if checkpoint.envelope != envelope {
            return Err(StoreError::InvalidCheckpoint);
        }
        let payload_bytes = u64::try_from(checkpoint.payload.len()).map_err(|_| StoreError::InvalidCheckpoint)?;
        if payload_bytes != self.record.checkpoint_payload_bytes {
            return Err(StoreError::InvalidCheckpoint);
        }
        Ok(Some(checkpoint))
    }

    /// How far the session's output has got.
    pub fn output_cursor(&self) -> RawCursor {
        self.record.output_cursor
    }

    /// The output cursor a checkpoint is due at, when the output has moved a
    /// segment's worth past the last one.
    pub fn checkpoint_due_cursor(&self) -> Option<RawCursor> {
        let anchor = match self.record.screen_recovery {
            ScreenRecovery::Available(checkpoint) => checkpoint.applied_cursor(),
            ScreenRecovery::Unavailable(_) => first_cursor(),
        };
        let output = self.record.output_cursor;
        if anchor >= output {
            return None;
        }
        if anchor.segment() != output.segment() || output.offset() - anchor.offset() >= self.options.segment_bytes {
            return Some(output);
        }
        None
    }

    /// The earliest output cursor the session still retains.
    pub fn available_cursor(&self) -> RawCursor {
        self.record.available_from
    }

    /// Lets go of the journal handle once the session has completed.
    pub fn release_completed_handles(&mut self) {
        if !is_completed(self.record.lifecycle) {
            return;
        }
        self.journal = None;
    }

    /// Where the session's authority says it runs, once that authority and
    /// its holder proof read back and agree with the record.
    ///
    /// The authority reads back through `state`, same as every other call
    /// here does. The holder proof reads back through `proofs` when this
    /// session carries one (a session `resume` built, restricted to
    /// [`ManagedChildKind::TerminalState`], cannot reach it through `state`
    /// itself), and falls back to `state` otherwise (a session `create`
    /// built holds an unrestricted capability that already reaches it).
    ///
    /// # Errors
    ///
    /// [`StoreError::AuthorityRevoked`] once the authority is revoked,
    /// [`StoreError::InvalidHolderProof`] when the proof does not verify, and
    /// whatever stops either from reading back or fitting the record.
    pub async fn load_recovery_execution_scope(&mut self) -> Result<RecoveredExecutionScope, StoreError> {
        let authority = authority_store::load_authority(&mut self.state, &self.record.session_id).await?;
        validate_recovery_authority(&self.record, &authority)?;
        if authority.revoked {
            return Err(StoreError::AuthorityRevoked);
        }
        let proofs_capability = self.proofs.as_mut().unwrap_or(&mut self.state);
        let proof = read_proof(proofs_capability, &self.record.session_id).await?;
        let verifier = proof_verifier(&proof, &authority.grant);
        if verifier != authority.verifier {
            return Err(StoreError::InvalidHolderProof);
        }
        let principal = authority.grant.principal();
        Ok(RecoveredExecutionScope {
            workspace_root: principal.workspace_root.as_str().to_string(),
        })
    }

    /// Whether the session could take a checkpoint at `dimensions` without
    /// overflowing.
    ///
    /// # Errors
    ///
    /// [`StoreError::CapacityExceeded`] when it could not.
    pub fn check_resize_capacity(&self, dimensions: Dimensions) -> Result<(), StoreError> {
        let reserve = checkpoint_reserve_bytes(dimensions);
        let session_after = self
            .record
            .journal_payload_bytes
            .checked_add(reserve.max(self.record.checkpoint_payload_bytes))
            .ok_or(StoreError::CapacityExceeded)?;
        if session_after > self.options.per_session_limit {
            return Err(StoreError::CapacityExceeded);
        }
        Ok(())
    }

    /// Changes the session's screen size, giving up the saved screen along
    /// with it.
    ///
    /// # Errors
    ///
    /// [`StoreError::CapacityExceeded`] when the session or its profile has no
    /// room for a checkpoint at the new size, and whatever stops the record
    /// from being written.
    pub async fn resize(
        &mut self,
        dimensions: Dimensions,
        now: UnixMillis,
        profile: &dyn ProfileCapacity,
    ) -> Result<(), StoreError> {
        self.retry_checkpoint_cleanup().await?;
        self.check_resize_capacity(dimensions)?;
        let live = is_live(self.record.lifecycle);
        let checkpoint_bytes = self.record.checkpoint_payload_bytes;
        let previous_reserve = if live {
            checkpoint_reserve_bytes(self.record.dimensions).max(checkpoint_bytes)
        } else {
            checkpoint_bytes
        };
        let next_reserve = if live {
            checkpoint_reserve_bytes(dimensions).max(checkpoint_bytes)
        } else {
            checkpoint_bytes
        };
        profile
            .ensure_profile_capacity(&self.record.session_id, next_reserve.saturating_sub(previous_reserve))
            .await?;

        let previous_dimensions = self.record.dimensions;
        let previous_replay_exact = self.record.raw_replay_exact;
        let previous_recovery = self.record.screen_recovery;
        let previous_checkpoint_bytes = self.record.checkpoint_payload_bytes;
        let previous_generation = self.record.checkpoint_generation;
        let previous_cleanup_generation = self.record.checkpoint_cleanup_generation;
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.dimensions = dimensions;
        self.record.raw_replay_exact = false;
        self.record.screen_recovery = ScreenRecovery::Unavailable(ScreenUnavailableReason::ResizeUncheckpointed);
        self.record.checkpoint_payload_bytes = 0;
        self.record.checkpoint_generation = 0;
        self.record.checkpoint_cleanup_generation =
            superseded_cleanup_generation(previous_generation, previous_cleanup_generation);
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.dimensions = previous_dimensions;
            self.record.raw_replay_exact = previous_replay_exact;
            self.record.screen_recovery = previous_recovery;
            self.record.checkpoint_payload_bytes = previous_checkpoint_bytes;
            self.record.checkpoint_generation = previous_generation;
            self.record.checkpoint_cleanup_generation = previous_cleanup_generation;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        Ok(())
    }

    async fn reject_close_intent(&mut self) -> Result<(), StoreError> {
        if load_close_transaction(&mut self.state, &self.record.session_id)
            .await?
            .is_some()
        {
            return Err(StoreError::CloseIntentCommitted);
        }
        Ok(())
    }

    async fn append_event(&mut self, kind: HostEvent, now: UnixMillis) -> Result<u64, StoreError> {
        let event_id = self.record.next_event_id;
        self.write_event(kind, now).await?;
        if self.options.fail_at == Some(FailurePoint::AfterEventWrite) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterEventWrite));
        }
        let previous_updated_at_ms = self.record.updated_at_ms;
        let previous_gap_through = self.record.event_gap_through;
        self.record.next_event_id = event_id.checked_add(1).ok_or(StoreError::EventIdExhausted)?;
        if event_id > EVENT_RETENTION_LIMIT {
            self.record.event_gap_through = previous_gap_through.max(event_id - EVENT_RETENTION_LIMIT);
        }
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.next_event_id = event_id;
            self.record.event_gap_through = previous_gap_through;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        self.retry_event_cleanup().await?;
        Ok(event_id)
    }

    async fn write_event(&mut self, kind: HostEvent, now: UnixMillis) -> Result<(), StoreError> {
        let event = DurableEvent {
            id: self.record.next_event_id,
            kind,
            lifecycle: self.record.lifecycle,
            cursor: self.record.output_cursor,
            created_at_ms: now.as_millis(),
        };
        self.write_event_value(event).await
    }

    async fn write_event_value(&mut self, event: DurableEvent) -> Result<(), StoreError> {
        event.validate()?;
        let wire = EventWire {
            schema_version: EVENT_SCHEMA_VERSION,
            event,
        };
        #[expect(clippy::expect_used, reason = "an event writes down")]
        let bytes = serde_json::to_vec(&wire).expect("an event writes down");
        if bytes.len() > MAX_EVENT_BYTES {
            return Err(StoreError::DurableEventTooLarge);
        }
        let name = ManagedName::new(event_name(&self.record.session_id, event.id))?;
        self.state
            .atomic_replace(ManagedChildKind::TerminalState, &name, &bytes)
            .await?;
        Ok(())
    }

    async fn load_event(&mut self, event_id: u64) -> Result<Option<DurableEvent>, StoreError> {
        let name = ManagedName::new(event_name(&self.record.session_id, event_id))?;
        let file = match self
            .state
            .open_file_read_only(ManagedChildKind::TerminalState, &name)
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = file.read_to_end(MAX_EVENT_BYTES).await?;
        if bytes.len() > MAX_EVENT_BYTES {
            return Err(StoreError::DurableEventTooLarge);
        }
        let wire: EventWire = serde_json::from_slice(&bytes).map_err(|_| InvalidDurableEventError)?;
        if wire.schema_version != EVENT_SCHEMA_VERSION || wire.event.id != event_id {
            return Err(InvalidDurableEventError.into());
        }
        wire.event.validate()?;
        Ok(Some(wire.event))
    }

    /// Records that a reader has seen every event through `event_id`,
    /// letting go of whatever events that no longer needs.
    ///
    /// # Errors
    ///
    /// [`StoreError::UnknownEventId`] when no event with that id has been
    /// written yet, and whatever stops the record from being saved.
    pub async fn acknowledge(&mut self, event_id: u64, now: UnixMillis) -> Result<(), StoreError> {
        if event_id <= self.record.acknowledged_event_id {
            return self.retry_event_cleanup().await;
        }
        if event_id >= self.record.next_event_id {
            return Err(StoreError::UnknownEventId);
        }
        if self.options.fail_at == Some(FailurePoint::Acknowledgement) {
            return Err(StoreError::InjectedFailure(FailurePoint::Acknowledgement));
        }
        let previous_acknowledged = self.record.acknowledged_event_id;
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.acknowledged_event_id = event_id;
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.acknowledged_event_id = previous_acknowledged;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        if self.options.fail_at == Some(FailurePoint::AfterAcknowledgementRecord) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterAcknowledgementRecord));
        }
        self.retry_event_cleanup().await
    }

    /// Replays events after `after_event_id`, up to `max_events` of them.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidEventReplayLimit`] when `max_events` is zero or
    /// more than the retention limit, [`StoreError::EventIdExhausted`] when
    /// `after_event_id` or the id retention allows replaying from cannot
    /// advance by one more, and whatever stops an event from being read back.
    pub async fn replay_events(&mut self, after_event_id: u64, max_events: usize) -> Result<EventReplay, StoreError> {
        let max_events_u64 = u64::try_from(max_events).unwrap_or(u64::MAX);
        if max_events == 0 || max_events_u64 > EVENT_RETENTION_LIMIT {
            return Err(StoreError::InvalidEventReplayLimit);
        }
        let requested = after_event_id.checked_add(1).ok_or(StoreError::EventIdExhausted)?;
        let retained_after = self.record.acknowledged_event_id.max(self.record.event_gap_through);
        let mut id = requested.max(retained_after.checked_add(1).ok_or(StoreError::EventIdExhausted)?);
        let mut events = Vec::new();
        while id < self.record.next_event_id && events.len() < max_events {
            let event = self.load_event(id).await?.ok_or(StoreError::MissingDurableEvent)?;
            events.push(event);
            id += 1;
        }
        Ok(EventReplay {
            events,
            gap_through: self.record.event_gap_through,
            next_event_id: id.min(self.record.next_event_id),
        })
    }

    pub(crate) async fn retry_event_cleanup(&mut self) -> Result<(), StoreError> {
        let target = self.record.acknowledged_event_id.max(self.record.event_gap_through);
        if target <= self.record.event_cleanup_through {
            return Ok(());
        }
        let mut event_id = self.record.event_cleanup_through.saturating_add(1);
        while event_id <= target {
            let name = ManagedName::new(event_name(&self.record.session_id, event_id))?;
            match self.state.delete(ManagedChildKind::TerminalState, &name).await {
                Ok(()) | Err(ChildStoreError::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
            if event_id == target {
                break;
            }
            event_id += 1;
        }
        self.record.event_cleanup_through = target;
        save_record(&mut self.state, &self.record).await?;
        Ok(())
    }

    pub(crate) async fn retry_journal_cleanup(&mut self) -> Result<(), StoreError> {
        let through = self.record.journal_cleanup_through;
        if through == 0 {
            return Ok(());
        }
        let mut file_id = 1;
        while file_id <= through {
            let name = ManagedName::new(journal_name(&self.record.session_id, file_id))?;
            match self.state.delete(ManagedChildKind::TerminalState, &name).await {
                Ok(()) | Err(ChildStoreError::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
            if file_id == through {
                break;
            }
            file_id += 1;
        }
        self.record.journal_cleanup_through = 0;
        save_record(&mut self.state, &self.record).await?;
        Ok(())
    }

    pub(crate) async fn evict_live_covered_journals(&mut self) -> Result<(), StoreError> {
        if !is_live(self.record.lifecycle) {
            return Err(StoreError::InvalidEviction);
        }
        let ScreenRecovery::Available(checkpoint) = self.record.screen_recovery else {
            return Err(StoreError::InvalidEviction);
        };
        let files = &self.record.journal_files;
        let mut remove_count = 0;
        while remove_count + 1 < files.len() {
            let file = &files[remove_count];
            if file.payload_bytes != self.options.segment_bytes || file.range.end() > checkpoint.applied_cursor() {
                break;
            }
            remove_count += 1;
        }
        if remove_count == 0 {
            return Err(StoreError::InvalidEviction);
        }
        self.commit_journal_eviction(remove_count).await
    }

    async fn commit_journal_eviction(&mut self, remove_count: usize) -> Result<(), StoreError> {
        let previous_files = self.record.journal_files.clone();
        if remove_count == 0 || remove_count > previous_files.len() {
            return Err(StoreError::InvalidEviction);
        }
        let retained = previous_files[remove_count..].to_vec();
        let mut removed_bytes: u64 = 0;
        for file in &previous_files[..remove_count] {
            removed_bytes = removed_bytes
                .checked_add(file.payload_bytes)
                .ok_or(StoreError::CapacityExceeded)?;
        }
        let previous_available_from = self.record.available_from;
        let previous_gap = self.record.raw_gap;
        let previous_journal_bytes = self.record.journal_payload_bytes;
        let previous_cleanup_through = self.record.journal_cleanup_through;
        let new_available_from = retained
            .first()
            .map_or(self.record.output_cursor, |file| file.range.start());
        let gap = RawGap::new(previous_available_from, new_available_from)?;
        let next_journal_bytes = previous_journal_bytes
            .checked_sub(removed_bytes)
            .ok_or(StoreError::CapacityExceeded)?;
        let retained_empty = retained.is_empty();

        self.record.journal_files = retained;
        self.record.available_from = new_available_from;
        self.record.raw_gap = Some(gap);
        self.record.journal_payload_bytes = next_journal_bytes;
        self.record.journal_cleanup_through = previous_cleanup_through.max(previous_files[remove_count - 1].file_id);
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.journal_files = previous_files;
            self.record.available_from = previous_available_from;
            self.record.raw_gap = previous_gap;
            self.record.journal_payload_bytes = previous_journal_bytes;
            self.record.journal_cleanup_through = previous_cleanup_through;
            return Err(error.into());
        }
        if self.options.fail_at == Some(FailurePoint::AfterEvictionRecord) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterEvictionRecord));
        }
        if retained_empty {
            self.journal = None;
        }
        self.retry_journal_cleanup().await
    }

    /// Evicts every journal file a completed session still holds.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidEviction`] when the session is not completed or
    /// already has no journal payload to evict.
    pub(crate) async fn evict_completed_output(&mut self) -> Result<(), StoreError> {
        if !is_completed(self.record.lifecycle) || self.record.journal_payload_bytes == 0 {
            return Err(StoreError::InvalidEviction);
        }
        self.commit_journal_eviction(self.record.journal_files.len()).await
    }

    /// Gives up a completed session's saved checkpoint, marking its screen
    /// unavailable through retention eviction.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidEviction`] when the session is not completed or
    /// already has no checkpoint to evict.
    pub(crate) async fn evict_completed_checkpoint(&mut self) -> Result<(), StoreError> {
        if !is_completed(self.record.lifecycle) || self.record.checkpoint_payload_bytes == 0 {
            return Err(StoreError::InvalidEviction);
        }
        let previous_generation = self.record.checkpoint_generation;
        let previous_recovery = self.record.screen_recovery;
        let previous_bytes = self.record.checkpoint_payload_bytes;
        let previous_cleanup_generation = self.record.checkpoint_cleanup_generation;
        self.record.screen_recovery = ScreenRecovery::Unavailable(ScreenUnavailableReason::RetentionEvicted);
        self.record.checkpoint_payload_bytes = 0;
        self.record.checkpoint_generation = 0;
        self.record.checkpoint_cleanup_generation =
            superseded_cleanup_generation(previous_generation, previous_cleanup_generation);
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.screen_recovery = previous_recovery;
            self.record.checkpoint_payload_bytes = previous_bytes;
            self.record.checkpoint_generation = previous_generation;
            self.record.checkpoint_cleanup_generation = previous_cleanup_generation;
            return Err(error.into());
        }
        if self.options.fail_at == Some(FailurePoint::AfterEvictionRecord) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterEvictionRecord));
        }
        self.retry_checkpoint_cleanup().await
    }

    /// Brings the session's saved screen back in line with what is on disk,
    /// marking it unavailable when the load fails for a reason recognized as
    /// such, or when what was saved no longer covers everything back to
    /// [`Self::available_cursor`].
    ///
    /// # Errors
    ///
    /// Whatever stops a pending checkpoint cleanup from being retried, the
    /// checkpoint from loading for a reason
    /// [`checkpoint_load_unavailable_reason`] does not recognize, or the
    /// screen from being marked unavailable.
    pub(crate) async fn reconcile_checkpoint(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        self.retry_checkpoint_cleanup().await?;
        let checkpoint = match self.load_checkpoint().await {
            Ok(Some(checkpoint)) => checkpoint,
            Ok(None) => return Ok(()),
            Err(error) => {
                let Some(reason) = checkpoint_load_unavailable_reason(&error) else {
                    return Err(error);
                };
                return self.mark_screen_unavailable(reason, now).await;
            }
        };
        if !contiguous_after_checkpoint(
            &checkpoint.envelope,
            self.record.available_from,
            self.record.output_cursor,
        ) {
            self.mark_screen_unavailable(ScreenUnavailableReason::RawGap, now)
                .await?;
        }
        Ok(())
    }

    /// Brings the session's authority record back in line with what is on
    /// disk, reporting whether anything had to change.
    ///
    /// # Errors
    ///
    /// [`StoreError::Authority`] when the authority on disk names an older
    /// hand-over than the record's own, or says revoked when the record
    /// still trusts it, and whatever stops the authority from reading back,
    /// the record from validating against it, or the record from being
    /// saved.
    pub(crate) async fn reconcile_authority(&mut self) -> Result<bool, StoreError> {
        let authority = authority_store::load_authority(&mut self.state, &self.record.session_id).await?;
        validate_recovery_principal(&self.record, &authority)?;
        if authority.grant.generation() < self.record.authority_generation {
            return Err(StoreError::Authority(InvalidAuthorityRecordError));
        }
        if self.record.authority_revoked && !authority.revoked {
            return Err(StoreError::Authority(InvalidAuthorityRecordError));
        }
        let authority_matches = authority.grant.generation() == self.record.authority_generation
            && authority.revoked == self.record.authority_revoked;
        let revoked_takeover = authority.revoked
            && (self.record.attention.attention() == Attention::UserTakeover
                || self.record.attention.write_lease() == WriteLease::Human
                || self.record.takeover_owner_pid.is_some()
                || self.record.takeover_owner_process_token.is_some());
        if authority_matches && !revoked_takeover {
            validate_recovery_authority(&self.record, &authority)?;
            return Ok(false);
        }
        let previous_generation = self.record.authority_generation;
        let previous_revoked = self.record.authority_revoked;
        let previous_attention = self.record.attention;
        let previous_owner_pid = self.record.takeover_owner_pid.clone();
        let previous_owner_process_token = self.record.takeover_owner_process_token.clone();
        self.record.authority_generation = authority.grant.generation();
        self.record.authority_revoked = authority.revoked;
        if authority.revoked {
            self.record.attention = AttentionState::idle();
            self.record.takeover_owner_pid = None;
            self.record.takeover_owner_process_token = None;
        }
        let save_outcome: Result<(), StoreError> = if self.options.fail_at == Some(FailurePoint::ReconcileAuthority) {
            Err(StoreError::InjectedFailure(FailurePoint::ReconcileAuthority))
        } else {
            save_record(&mut self.state, &self.record)
                .await
                .map_err(StoreError::from)
        };
        if let Err(error) = save_outcome {
            self.record.authority_generation = previous_generation;
            self.record.authority_revoked = previous_revoked;
            self.record.attention = previous_attention;
            self.record.takeover_owner_pid = previous_owner_pid;
            self.record.takeover_owner_process_token = previous_owner_process_token;
            return Err(error);
        }
        validate_recovery_authority(&self.record, &authority)?;
        Ok(true)
    }

    /// Removes whatever journal or checkpoint file on disk the record no
    /// longer references, along with any monitor set or monitor transaction
    /// a build that still wrote them left behind, reporting whether anything
    /// had to go.
    ///
    /// # Errors
    ///
    /// Whatever stops a pending journal or checkpoint cleanup from being
    /// retried, the branch from being listed, or a stray file from being
    /// removed.
    pub(crate) async fn reconcile_unreferenced_artifacts(&mut self) -> Result<bool, StoreError> {
        self.retry_journal_cleanup().await?;
        self.retry_checkpoint_cleanup().await?;
        let names = self.state.iterate(ManagedChildKind::TerminalState).await?;
        let legacy_monitors = monitors_name(&self.record.session_id);
        let legacy_monitor_transaction = monitor_transaction_name(&self.record.session_id);
        let mut repaired = false;
        for name in names {
            if let Some(file_id) = indexed_artifact_id(name.as_str(), "journal", &self.record.session_id, ".bin") {
                if self.record.journal_files.iter().any(|file| file.file_id == file_id) {
                    continue;
                }
            } else if let Some(generation) =
                indexed_artifact_id(name.as_str(), "checkpoint", &self.record.session_id, ".bin")
            {
                if generation == self.record.checkpoint_generation {
                    continue;
                }
            } else if name.as_str() != legacy_monitors && name.as_str() != legacy_monitor_transaction {
                continue;
            }
            match self.state.delete(ManagedChildKind::TerminalState, &name).await {
                Ok(()) | Err(ChildStoreError::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
            repaired = true;
        }
        if self.record.monitor_count != 0 {
            self.record.monitor_count = 0;
            save_record(&mut self.state, &self.record).await?;
            repaired = true;
        }
        Ok(repaired)
    }

    /// Removes whatever event file on disk the record's own event id no
    /// longer covers, then advances the gap past whatever event in range
    /// will not load, reporting whether anything had to change.
    ///
    /// # Errors
    ///
    /// [`StoreError::EventIdExhausted`] when the cleanup target is already
    /// the largest id an event may carry, and whatever stops a pending event
    /// cleanup from being retried, the branch from being listed, a stray
    /// file from being removed, or the record from being saved.
    pub(crate) async fn reconcile_events(&mut self) -> Result<bool, StoreError> {
        self.retry_event_cleanup().await?;
        let names = self.state.iterate(ManagedChildKind::TerminalState).await?;
        let mut repaired = false;
        for name in names {
            let Some(id) = indexed_artifact_id(name.as_str(), "event", &self.record.session_id, ".json") else {
                continue;
            };
            if id < self.record.next_event_id {
                continue;
            }
            match self.state.delete(ManagedChildKind::TerminalState, &name).await {
                Ok(()) | Err(ChildStoreError::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
            repaired = true;
        }
        let cleanup_target = self.record.acknowledged_event_id.max(self.record.event_gap_through);
        let mut id = cleanup_target.checked_add(1).ok_or(StoreError::EventIdExhausted)?;
        let mut gap_through = self.record.event_gap_through;
        while id < self.record.next_event_id {
            match self.load_event(id).await {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => {
                    gap_through = id;
                    repaired = true;
                }
            }
            id += 1;
        }
        if gap_through != self.record.event_gap_through {
            self.record.event_gap_through = gap_through;
            save_record(&mut self.state, &self.record).await?;
            self.retry_event_cleanup().await?;
        }
        Ok(repaired)
    }

    /// Trims the session's journal files back to their longest valid
    /// trailing run, discarding whatever corrupted file sits before it and
    /// opening a gap over what that discards, reporting whether anything had
    /// to change.
    ///
    /// # Errors
    ///
    /// [`StoreError::CapacityExceeded`] when a file's own declared length,
    /// or the retained files' total, does not fit a host size, and whatever
    /// stops a pending journal or checkpoint cleanup from being retried, or
    /// the record from being saved.
    pub(crate) async fn reconcile_journals(&mut self) -> Result<bool, StoreError> {
        self.retry_journal_cleanup().await?;
        if self.record.journal_files.is_empty() {
            return Ok(false);
        }
        let mut valid = vec![false; self.record.journal_files.len()];
        let mut corrupted = false;
        for (index, extent) in self.record.journal_files.iter().enumerate() {
            let name = ManagedName::new(journal_name(&self.record.session_id, extent.file_id))?;
            let stat = match self.state.stat(ManagedChildKind::TerminalState, &name).await {
                Ok(stat) => stat,
                Err(_) => {
                    corrupted = true;
                    continue;
                }
            };
            if stat.size > extent.payload_bytes {
                if self
                    .state
                    .truncate(ManagedChildKind::TerminalState, &name, extent.payload_bytes)
                    .await
                    .is_err()
                {
                    corrupted = true;
                    continue;
                }
                corrupted = true;
            } else if stat.size < extent.payload_bytes {
                corrupted = true;
                continue;
            }
            let file = match self
                .state
                .open_file_read_only(ManagedChildKind::TerminalState, &name)
                .await
            {
                Ok(file) => file,
                Err(_) => {
                    corrupted = true;
                    continue;
                }
            };
            let expected = usize::try_from(extent.payload_bytes).map_err(|_| StoreError::CapacityExceeded)?;
            let bytes = match file.read_to_end(expected.saturating_add(1)).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    corrupted = true;
                    continue;
                }
            };
            let actual_checksum = CheckpointChecksum::of(&bytes);
            valid[index] = bytes.len() == expected && actual_checksum == extent.checksum;
            corrupted = corrupted || !valid[index];
        }
        if !corrupted {
            return Ok(false);
        }

        let mut first_retained = self.record.journal_files.len();
        while first_retained != 0 && valid[first_retained - 1] {
            first_retained -= 1;
        }
        let previous_files = std::mem::take(&mut self.record.journal_files);
        let retained = previous_files[first_retained..].to_vec();
        let mut retained_bytes: u64 = 0;
        for extent in &retained {
            retained_bytes = retained_bytes
                .checked_add(extent.payload_bytes)
                .ok_or(StoreError::CapacityExceeded)?;
        }
        let previous_available = self.record.available_from;
        let new_available = retained
            .first()
            .map_or(self.record.output_cursor, |file| file.range.start());
        self.record.journal_files = retained;
        self.record.available_from = new_available;
        if previous_available < new_available {
            self.record.raw_gap = Some(RawGap::new(previous_available, new_available)?);
        }
        self.record.journal_payload_bytes = retained_bytes;
        if first_retained != 0 {
            self.record.journal_cleanup_through = self
                .record
                .journal_cleanup_through
                .max(previous_files[first_retained - 1].file_id);
        }
        if let ScreenRecovery::Available(checkpoint) = self.record.screen_recovery
            && checkpoint.applied_cursor() < new_available
        {
            self.record.screen_recovery = ScreenRecovery::Unavailable(ScreenUnavailableReason::RawGap);
            self.record.checkpoint_cleanup_generation = Some(self.record.checkpoint_generation);
            self.record.checkpoint_generation = 0;
            self.record.checkpoint_payload_bytes = 0;
        }
        save_record(&mut self.state, &self.record).await?;
        self.retry_journal_cleanup().await?;
        self.retry_checkpoint_cleanup().await?;
        Ok(true)
    }

    fn close_failure_at(&self, point: FailurePoint) -> bool {
        self.options.fail_at == Some(point)
    }

    /// Writes `attention` down, carrying the session's current takeover
    /// owner forward when the new state still calls for one.
    ///
    /// # Errors
    ///
    /// Whatever stops the record from being saved.
    async fn persist_attention(&mut self, attention: AttentionState, now: UnixMillis) -> Result<(), StoreError> {
        if attention.write_lease() == WriteLease::Human {
            let pid = self.record.takeover_owner_pid.clone();
            let token = self.record.takeover_owner_process_token.clone();
            return self.persist_attention_state(attention, pid, token, now).await;
        }
        self.persist_attention_state(attention, None, None, now).await
    }

    /// Writes `attention` down together with `owner` as the session's
    /// takeover owner.
    ///
    /// # Errors
    ///
    /// Whatever stops the record from being saved.
    async fn persist_attention_with_owner(
        &mut self,
        attention: AttentionState,
        owner: &ProcessOwner,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        self.persist_attention_state(
            attention,
            Some(owner.pid().to_string()),
            Some(owner.token().to_string()),
            now,
        )
        .await
    }

    /// Writes `attention` and the takeover owner pair down together, or
    /// does nothing when neither has changed.
    ///
    /// # Errors
    ///
    /// Whatever stops the record from being saved, including a takeover
    /// owner pair that does not fit the attention state.
    async fn persist_attention_state(
        &mut self,
        attention: AttentionState,
        takeover_owner_pid: Option<String>,
        takeover_owner_process_token: Option<String>,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        if self.record.attention == attention
            && self.record.takeover_owner_pid == takeover_owner_pid
            && self.record.takeover_owner_process_token == takeover_owner_process_token
        {
            return Ok(());
        }
        let previous_attention = self.record.attention;
        let previous_owner_pid = self.record.takeover_owner_pid.clone();
        let previous_owner_process_token = self.record.takeover_owner_process_token.clone();
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.attention = attention;
        self.record.takeover_owner_pid = takeover_owner_pid;
        self.record.takeover_owner_process_token = takeover_owner_process_token;
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.attention = previous_attention;
            self.record.takeover_owner_pid = previous_owner_pid;
            self.record.takeover_owner_process_token = previous_owner_process_token;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        Ok(())
    }

    /// Confirms that `process_owner` is present and still matches the
    /// session's own takeover claim.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidAuthorityClaim`] when no process owner is
    /// given, and [`StoreError::LeaseConflict`] when the one given does not
    /// match the record's takeover owner.
    fn verify_takeover_owner(&self, process_owner: Option<&ProcessOwner>) -> Result<(), StoreError> {
        let Some(owner) = process_owner else {
            return Err(StoreError::InvalidAuthorityClaim);
        };
        if !takeover_owner_matches(&self.record, owner) {
            return Err(StoreError::LeaseConflict);
        }
        Ok(())
    }

    /// Clears the session's takeover claim and saves the result, if the
    /// process that made the claim can no longer be shown to hold it.
    ///
    /// # Errors
    ///
    /// Whatever stops the cleared record from being saved.
    async fn reconcile_takeover_owner(
        &mut self,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<bool, StoreError> {
        reconcile_takeover_owner_record(&mut self.state, processes, &mut self.record, now)
            .await
            .map_err(Into::into)
    }

    /// Ends the session's authority, advancing the generation on disk so a
    /// stale claim can never be honoured again, and clears whatever
    /// attention and takeover claim the session still carried.
    ///
    /// # Errors
    ///
    /// [`StoreError::InjectedFailure`] and [`StoreError::InjectedCrash`] at
    /// their respective test-only failure points, [`StoreError::AuthorityGenerationExhausted`]
    /// once the generation counter has run out, and whatever stops the
    /// authority file or the record from being read back or put down.
    #[expect(clippy::expect_used, reason = "a fixed all-ones holder proof is never all zeroes")]
    pub async fn revoke(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        if self.record.authority_revoked {
            return self.persist_attention(AttentionState::idle(), now).await;
        }
        if self.options.fail_at == Some(FailurePoint::Revoke) {
            return Err(StoreError::InjectedFailure(FailurePoint::Revoke));
        }
        let authority = authority_store::load_authority(&mut self.state, &self.record.session_id).await?;
        let next_generation = self.record.authority_generation.next()?;
        let previous_generation = self.record.authority_generation;
        let previous_revoked = self.record.authority_revoked;
        let previous_attention = self.record.attention;
        let previous_owner_pid = self.record.takeover_owner_pid.clone();
        let previous_owner_process_token = self.record.takeover_owner_process_token.clone();
        let previous_updated_at_ms = self.record.updated_at_ms;
        #[expect(
            clippy::expect_used,
            reason = "only the generation changed; the grant's controls and probes already validated"
        )]
        let grant = AuthorityGrant::new(
            authority.grant.principal().clone(),
            authority.grant.actor(),
            authority.grant.controls(),
            next_generation,
            authority.grant.repeated_probes().to_vec(),
        )
        .expect("only the generation changed; the grant's controls and probes already validated");
        authority_store::write_authority(
            &mut self.state,
            &self.record.session_id,
            &grant,
            &HolderProof::new([1u8; 32]).expect("nonzero"),
            true,
        )
        .await?;
        if self.options.fail_at == Some(FailurePoint::AfterAuthorityWrite) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterAuthorityWrite));
        }
        self.record.authority_generation = next_generation;
        self.record.authority_revoked = true;
        self.record.attention = AttentionState::idle();
        self.record.takeover_owner_pid = None;
        self.record.takeover_owner_process_token = None;
        self.record.updated_at_ms = now.as_millis();
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.authority_generation = previous_generation;
            self.record.authority_revoked = previous_revoked;
            self.record.attention = previous_attention;
            self.record.takeover_owner_pid = previous_owner_pid;
            self.record.takeover_owner_process_token = previous_owner_process_token;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        self.append_event(HostEvent::AuthorityRevoked, now).await?;
        Ok(())
    }

    /// Reads `claim` against the session's authority and answers with what
    /// it is allowed to ask, without asking anything.
    ///
    /// # Errors
    ///
    /// [`StoreError::AuthorityRevoked`] once the session's authority has
    /// been revoked, [`StoreError::PrincipalMismatch`] when the claim is not
    /// for the principal on file, [`StoreError::ActorRoleMismatch`] when the
    /// claim is not this authority's actor and neither a direct model
    /// observer nor a human takeover excuses that, [`StoreError::StaleAuthorityGeneration`]
    /// when the claim's hand-over is not the one presently in force,
    /// [`StoreError::ActorRoleMismatch`] again when a human takeover names
    /// no owner-catalog entry, [`StoreError::InvalidHolderProof`] when a
    /// non-takeover claim's proof does not verify, and whatever stops the
    /// authority from being read back or the takeover owner from being
    /// reconciled.
    async fn resolve_claim(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<Authorization, StoreError> {
        self.reconcile_takeover_owner(processes, now).await?;
        let authority = authority_store::load_authority(&mut self.state, &self.record.session_id).await?;
        if authority.revoked || self.record.authority_revoked {
            return Err(StoreError::AuthorityRevoked);
        }
        let grant = &authority.grant;
        let human_takeover = grant.actor() == ActorRole::Agent && claim.actor == ActorRole::Human;
        let controls = if human_takeover {
            AllowedControls::human_takeover()
        } else {
            grant.controls()
        };
        if grant.principal() != &claim.principal {
            return Err(StoreError::PrincipalMismatch);
        }
        if !human_takeover && grant.actor() != claim.actor {
            return Err(StoreError::ActorRoleMismatch);
        }
        if grant.generation() != claim.generation {
            return Err(StoreError::StaleAuthorityGeneration);
        }
        if human_takeover {
            let workspace_root = AbsolutePath::new(claim.principal.workspace_root.as_str())?;
            let principal = OwnerCatalogPrincipal {
                profile_user: claim.principal.profile_user.clone(),
                durable_session_id: claim.principal.durable_session_id.clone(),
                workspace_root,
                transport_role: claim.principal.transport_role,
            };
            #[expect(
                clippy::expect_used,
                reason = "a HolderProof's bytes are already an owner-catalog proof's bytes"
            )]
            let proof = OwnerCatalogProof::new(*claim.proof.bytes())
                .expect("a HolderProof's bytes are already an owner-catalog proof's bytes");
            let catalog_claim = OwnerCatalogAuthorityClaim {
                principal,
                actor: ActorRole::Human,
                proof,
            };
            catalog.verify_owner_catalog_claim(&catalog_claim).await?;
        } else {
            let actual = proof_verifier(&claim.proof, grant);
            if actual != authority.verifier {
                return Err(StoreError::InvalidHolderProof);
            }
        }
        Ok(Authorization {
            actor: claim.actor,
            controls,
        })
    }

    /// Confirms that `claim` may ask for `action`, without asking anything.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::authorize`] returns.
    pub(crate) async fn verify_claim(
        &mut self,
        claim: &AuthorityClaim,
        action: Action,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        self.authorize(claim, action, catalog, processes, now).await?;
        Ok(())
    }

    /// Resolves `claim` and confirms it is allowed to ask for `action`,
    /// additionally confirming a human claim's takeover owner when the
    /// session is presently under a human's write lease.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::resolve_claim`] returns,
    /// [`StoreError::ControlDenied`] when the resolved authorization does
    /// not admit `action`, and whatever [`Self::verify_takeover_owner`]
    /// returns when a human claim needs its takeover owner confirmed.
    pub(crate) async fn authorize(
        &mut self,
        claim: &AuthorityClaim,
        action: Action,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<Authorization, StoreError> {
        let authorization = self.resolve_claim(claim, catalog, processes, now).await?;
        if !authorization.controls.allows(action) {
            return Err(StoreError::ControlDenied(action));
        }
        if authorization.actor == ActorRole::Human && self.record.attention.write_lease() == WriteLease::Human {
            self.verify_takeover_owner(claim.process_owner.as_ref())?;
        }
        Ok(authorization)
    }

    /// Resolves `claim`, and gives it the write lease when nothing else
    /// holds it or it already holds it.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::resolve_claim`] returns, [`StoreError::LeaseConflict`]
    /// when somebody else holds the write lease, [`StoreError::ControlDenied`]
    /// when the resolved authorization does not admit writing,
    /// [`StoreError::InvalidAuthorityClaim`] when a human claim names no
    /// process owner, and whatever persisting the new attention state
    /// returns.
    pub(crate) async fn acquire_write_lease(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<Authorization, StoreError> {
        let authorization = self.resolve_claim(claim, catalog, processes, now).await?;
        let lease = match authorization.actor {
            ActorRole::Human => WriteLease::Human,
            ActorRole::Agent => WriteLease::Agent,
        };
        let current_lease = self.record.attention.write_lease();
        if current_lease != WriteLease::None && current_lease != lease {
            return Err(StoreError::LeaseConflict);
        }
        if !authorization.controls.allows(Action::Write) {
            return Err(StoreError::ControlDenied(Action::Write));
        }
        if authorization.actor == ActorRole::Human {
            let owner = claim.process_owner.clone().ok_or(StoreError::InvalidAuthorityClaim)?;
            if current_lease == WriteLease::Human && !takeover_owner_matches(&self.record, &owner) {
                return Err(StoreError::LeaseConflict);
            }
            #[expect(
                clippy::expect_used,
                reason = "a human takeover always pairs with a human write lease"
            )]
            let attention = AttentionState::new(Attention::UserTakeover, WriteLease::Human)
                .expect("a human takeover always pairs with a human write lease");
            self.persist_attention_with_owner(attention, &owner, now).await?;
        } else {
            let attention = AttentionState::new(self.record.attention.attention(), WriteLease::Agent)?;
            self.persist_attention(attention, now).await?;
        }
        Ok(authorization)
    }

    /// Resolves `claim` and cancels whatever attention or write lease the
    /// resolved actor holds.
    ///
    /// # Errors
    ///
    /// [`StoreError::InjectedFailure`] at its test-only failure point,
    /// whatever [`Self::resolve_claim`] returns, whatever
    /// [`Self::verify_takeover_owner`] returns when the actor is human and
    /// the session is presently under a human's write lease, and whatever
    /// persisting the cancelled attention state returns.
    pub(crate) async fn cancel_claim(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        if self.options.fail_at == Some(FailurePoint::Cancellation) {
            return Err(StoreError::InjectedFailure(FailurePoint::Cancellation));
        }
        let authorization = self.resolve_claim(claim, catalog, processes, now).await?;
        if authorization.actor == ActorRole::Human && self.record.attention.write_lease() == WriteLease::Human {
            self.verify_takeover_owner(claim.process_owner.as_ref())?;
        }
        let attention = self.record.attention.cancelled_by(authorization.actor);
        self.persist_attention(attention, now).await
    }

    /// Authorizes `claim` to write, then cancels whatever attention or
    /// write lease the resolved actor holds.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::authorize`] returns, [`StoreError::LeaseConflict`]
    /// when somebody else holds the write lease, and whatever persisting
    /// the cancelled attention state returns.
    pub(crate) async fn release_write_lease(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<Authorization, StoreError> {
        let authorization = self.authorize(claim, Action::Write, catalog, processes, now).await?;
        let lease = match authorization.actor {
            ActorRole::Human => WriteLease::Human,
            ActorRole::Agent => WriteLease::Agent,
        };
        let current_lease = self.record.attention.write_lease();
        if current_lease != WriteLease::None && current_lease != lease {
            return Err(StoreError::LeaseConflict);
        }
        let attention = self.record.attention.cancelled_by(authorization.actor);
        self.persist_attention(attention, now).await?;
        Ok(authorization)
    }

    /// Authorizes `claim` to write, and confirms it presently holds the
    /// write lease.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::authorize`] returns, and [`StoreError::LeaseConflict`]
    /// when the resolved actor does not presently hold the write lease.
    pub(crate) async fn authorize_write(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<Authorization, StoreError> {
        let authorization = self.authorize(claim, Action::Write, catalog, processes, now).await?;
        let lease = match authorization.actor {
            ActorRole::Human => WriteLease::Human,
            ActorRole::Agent => WriteLease::Agent,
        };
        if self.record.attention.write_lease() != lease {
            return Err(StoreError::LeaseConflict);
        }
        Ok(authorization)
    }

    /// Authorizes `claim` to wait, and, when it resolved to the agent,
    /// marks the session as waiting on the agent.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::authorize`] returns, and whatever persisting the
    /// new attention state returns.
    pub(crate) async fn begin_wait(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<Authorization, StoreError> {
        let authorization = self.authorize(claim, Action::Wait, catalog, processes, now).await?;
        if authorization.actor == ActorRole::Agent {
            let attention = AttentionState::new(Attention::AgentWait, self.record.attention.write_lease())?;
            self.persist_attention(attention, now).await?;
        }
        Ok(authorization)
    }

    /// Ends `actor`'s wait, moving the session back to the background when
    /// the agent was the one waiting, and cancelling whatever `actor` holds
    /// when `cancelled` is set.
    ///
    /// # Errors
    ///
    /// Whatever persisting the new attention state returns.
    #[expect(clippy::expect_used, reason = "an agent's wait never holds a human's write lease")]
    pub(crate) async fn finish_wait(
        &mut self,
        actor: ActorRole,
        cancelled: bool,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        let mut attention = self.record.attention;
        if actor == ActorRole::Agent && attention.attention() == Attention::AgentWait {
            attention = AttentionState::new(Attention::Background, attention.write_lease())
                .expect("an agent's wait never holds a human's write lease");
        }
        if cancelled {
            attention = attention.cancelled_by(actor);
        }
        self.persist_attention(attention, now).await
    }

    /// Authorizes `claim` to close the session, then revokes its authority.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::authorize`] returns, and whatever [`Self::revoke`]
    /// returns.
    pub(crate) async fn revoke_claim(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<(), StoreError> {
        self.authorize(claim, Action::Close, catalog, processes, now).await?;
        self.revoke(now).await
    }

    /// Starts closing the session under `claim`, or rejoins a close already
    /// in flight for the same initiator.
    pub(crate) async fn begin_close(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> CloseCommitOutcome {
        let existing = match load_close_transaction(&mut self.state, &self.record.session_id).await {
            Ok(existing) => existing,
            Err(error) => return CloseCommitOutcome::Indeterminate(error.into()),
        };
        if let Some(transaction) = existing {
            let Some(expected) = transaction.initiator_verifier else {
                return CloseCommitOutcome::Previous(StoreError::AuthorityRevoked);
            };
            if expected != close_initiator_verifier(claim) {
                return CloseCommitOutcome::Previous(StoreError::InvalidHolderProof);
            }
            return match self.reconcile_close_authority(&transaction).await {
                Ok(()) => CloseCommitOutcome::Candidate(None),
                Err(error) => CloseCommitOutcome::Candidate(Some(error)),
            };
        }
        if self.record.lifecycle == Lifecycle::Closed {
            return CloseCommitOutcome::Previous(StoreError::AuthorityRevoked);
        }
        if let Err(error) = self.authorize(claim, Action::Close, catalog, processes, now).await {
            return CloseCommitOutcome::Previous(error);
        }
        if self.close_failure_at(FailurePoint::Close) {
            return CloseCommitOutcome::Previous(StoreError::InjectedFailure(FailurePoint::Close));
        }
        let authority_generation = match self.record.authority_generation.next() {
            Ok(generation) => generation,
            Err(error) => return CloseCommitOutcome::Previous(error.into()),
        };
        let transaction = CloseTransaction {
            schema_version: CLOSE_TRANSACTION_SCHEMA_VERSION,
            updated_at_ms: now.as_millis(),
            initiator_verifier: Some(close_initiator_verifier(claim)),
            authority_generation,
            authority_event: DurableEvent {
                id: self.record.next_event_id,
                kind: HostEvent::AuthorityRevoked,
                lifecycle: self.record.lifecycle,
                cursor: self.record.output_cursor,
                created_at_ms: now.as_millis(),
            },
            lifecycle_event: None,
        };
        if let Err(error) = write_close_transaction(&mut self.state, &self.record.session_id, &transaction).await {
            return CloseCommitOutcome::Previous(error.into());
        }
        match self.reconcile_close_authority(&transaction).await {
            Ok(()) => CloseCommitOutcome::Candidate(None),
            Err(error) => CloseCommitOutcome::Candidate(Some(error)),
        }
    }

    /// Folds a close's authority-revoked or lifecycle event into the
    /// session's own event log, advancing `next_event_id` past it.
    ///
    /// A close transaction can be reconciled more than once against the same session, so this
    /// tolerates `event` already being on disk, as long as it reads back exactly as given;
    /// anything else, or a gap between what the record has already seen and `event`, means the
    /// transaction does not belong to this session.
    ///
    /// # Errors
    ///
    /// [`StoreError::EventIdExhausted`] once `event`'s id is the last one a
    /// counter can hold, [`StoreError::InvalidCloseTransaction`] when
    /// `event` conflicts with what the record or the event log already has,
    /// and whatever stops the event or the record from being written.
    async fn commit_close_event(&mut self, event: DurableEvent) -> Result<(), StoreError> {
        let next_event_id = event.id.checked_add(1).ok_or(StoreError::EventIdExhausted)?;
        if self.record.next_event_id < event.id {
            return Err(StoreError::InvalidCloseTransaction);
        }
        match self.load_event(event.id).await? {
            Some(persisted) if persisted == event => {}
            Some(_) => return Err(StoreError::InvalidCloseTransaction),
            None => {
                if self.record.next_event_id > event.id {
                    return Err(StoreError::InvalidCloseTransaction);
                }
                self.write_event_value(event).await?;
            }
        }
        if self.record.next_event_id >= next_event_id {
            return Ok(());
        }
        let previous_gap = self.record.event_gap_through;
        let previous_updated_at_ms = self.record.updated_at_ms;
        self.record.next_event_id = next_event_id;
        if event.id > EVENT_RETENTION_LIMIT {
            self.record.event_gap_through = self.record.event_gap_through.max(event.id - EVENT_RETENTION_LIMIT);
        }
        self.record.updated_at_ms = event.created_at_ms;
        if let Err(error) = save_record(&mut self.state, &self.record).await {
            self.record.next_event_id = event.id;
            self.record.event_gap_through = previous_gap;
            self.record.updated_at_ms = previous_updated_at_ms;
            return Err(error.into());
        }
        Ok(())
    }

    /// Brings the session's own authority and record into line with a close
    /// transaction, then folds the transaction's authority-revoked event
    /// into the event log.
    ///
    /// Like [`Self::revoke`], the bumped grant is written under the all-ones sentinel holder
    /// proof, since reconciling a close answers to nobody's claim.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidCloseTransaction`] when the authority on disk or
    /// the record has already moved past the generation `transaction`
    /// names, [`StoreError::InjectedCrash`] at its test-only failure
    /// points, and whatever stops the authority, the record or the event
    /// from being read back or put down.
    #[expect(clippy::expect_used, reason = "a fixed all-ones holder proof is never all zeroes")]
    async fn reconcile_close_authority(&mut self, transaction: &CloseTransaction) -> Result<(), StoreError> {
        let authority = authority_store::load_authority(&mut self.state, &self.record.session_id).await?;
        validate_recovery_principal(&self.record, &authority)?;
        if authority.grant.generation() > transaction.authority_generation {
            return Err(StoreError::InvalidCloseTransaction);
        }
        if authority.grant.generation() < transaction.authority_generation || !authority.revoked {
            #[expect(
                clippy::expect_used,
                reason = "only the generation changed; the grant's controls and probes already validated"
            )]
            let grant = AuthorityGrant::new(
                authority.grant.principal().clone(),
                authority.grant.actor(),
                authority.grant.controls(),
                transaction.authority_generation,
                authority.grant.repeated_probes().to_vec(),
            )
            .expect("only the generation changed; the grant's controls and probes already validated");
            authority_store::write_authority(
                &mut self.state,
                &self.record.session_id,
                &grant,
                &HolderProof::new([1u8; 32]).expect("nonzero"),
                true,
            )
            .await?;
        }
        if self.close_failure_at(FailurePoint::AfterCloseAuthorityWrite) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCloseAuthorityWrite));
        }
        if self.record.authority_generation > transaction.authority_generation {
            return Err(StoreError::InvalidCloseTransaction);
        }
        if self.record.authority_generation < transaction.authority_generation
            || !self.record.authority_revoked
            || self.record.attention != AttentionState::idle()
            || self.record.takeover_owner_pid.is_some()
            || self.record.takeover_owner_process_token.is_some()
        {
            let previous_generation = self.record.authority_generation;
            let previous_revoked = self.record.authority_revoked;
            let previous_attention = self.record.attention;
            let previous_owner_pid = self.record.takeover_owner_pid.clone();
            let previous_owner_process_token = self.record.takeover_owner_process_token.clone();
            let previous_updated_at_ms = self.record.updated_at_ms;
            self.record.authority_generation = transaction.authority_generation;
            self.record.authority_revoked = true;
            self.record.attention = AttentionState::idle();
            self.record.takeover_owner_pid = None;
            self.record.takeover_owner_process_token = None;
            self.record.updated_at_ms = transaction.updated_at_ms;
            if let Err(error) = save_record(&mut self.state, &self.record).await {
                self.record.authority_generation = previous_generation;
                self.record.authority_revoked = previous_revoked;
                self.record.attention = previous_attention;
                self.record.takeover_owner_pid = previous_owner_pid;
                self.record.takeover_owner_process_token = previous_owner_process_token;
                self.record.updated_at_ms = previous_updated_at_ms;
                return Err(error.into());
            }
        }
        if self.close_failure_at(FailurePoint::AfterCloseRecordWrite) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCloseRecordWrite));
        }
        self.commit_close_event(transaction.authority_event).await?;
        if self.close_failure_at(FailurePoint::AfterCloseAuthorityEvent) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCloseAuthorityEvent));
        }
        Ok(())
    }

    /// Reconciles the session's in-flight close transaction, if it has one,
    /// answering whether reconciliation found and closed one out.
    ///
    /// # Errors
    ///
    /// [`StoreError::InjectedFailure`] at its two test-only failure points,
    /// and whatever [`Self::reconcile_close_transaction_with_cleanup`]
    /// returns.
    pub(crate) async fn reconcile_close_transaction(&mut self, now: UnixMillis) -> Result<bool, StoreError> {
        if self.options.fail_at == Some(FailurePoint::BeforeCloseRecoveryOom) {
            return Err(StoreError::InjectedFailure(FailurePoint::BeforeCloseRecoveryOom));
        }
        if self.options.fail_at == Some(FailurePoint::BeforeCloseRecoveryCapability) {
            return Err(StoreError::InjectedFailure(FailurePoint::BeforeCloseRecoveryCapability));
        }
        self.reconcile_close_transaction_with_cleanup(now, false).await
    }

    /// Finishes a close whose transaction has already been reconciled,
    /// clearing it from disk and letting go of the session's completed
    /// handles.
    ///
    /// A session with no close transaction on disk and a lifecycle other than
    /// [`Lifecycle::Closed`] never asked to close in the first place, which is
    /// [`StoreError::CloseIntentNotFound`]; one already `Closed` has nothing left to reconcile,
    /// so this only lets go of its handles.
    ///
    /// # Errors
    ///
    /// [`StoreError::CloseIntentNotFound`] when no close transaction exists
    /// and the session never closed, and whatever
    /// [`Self::reconcile_close_transaction_with_cleanup`] returns.
    pub(crate) async fn finish_close(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        if self.reconcile_close_transaction_with_cleanup(now, true).await? {
            return Ok(());
        }
        if self.record.lifecycle != Lifecycle::Closed {
            return Err(StoreError::CloseIntentNotFound);
        }
        self.release_completed_handles();
        Ok(())
    }

    /// Brings the session's close transaction, if it has one, all the way
    /// through: reconciling authority, folding the closing lifecycle event
    /// into the log, and transitioning the record's own lifecycle to closed.
    ///
    /// Returns `false` when the session has no close transaction to reconcile.
    ///
    /// # Errors
    ///
    /// [`StoreError::InjectedCrash`] at its test-only failure points, and
    /// whatever stops the transaction from being read, the authority from
    /// being reconciled, the lifecycle event from being
    /// written or committed, the record from taking the close transition,
    /// or the transaction from being cleared.
    async fn reconcile_close_transaction_with_cleanup(
        &mut self,
        now: UnixMillis,
        cleanup_transaction: bool,
    ) -> Result<bool, StoreError> {
        let Some(mut transaction) = load_close_transaction(&mut self.state, &self.record.session_id).await? else {
            return Ok(false);
        };
        self.reconcile_close_authority(&transaction).await?;

        let lifecycle_event = if let Some(event) = transaction.lifecycle_event {
            event
        } else {
            let event = DurableEvent {
                id: self.record.next_event_id,
                kind: HostEvent::Lifecycle,
                lifecycle: Lifecycle::Closed,
                cursor: self.record.output_cursor,
                created_at_ms: now.as_millis(),
            };
            transaction.lifecycle_event = Some(event);
            write_close_transaction(&mut self.state, &self.record.session_id, &transaction).await?;
            event
        };

        if self.record.lifecycle != Lifecycle::Closed {
            let previous_lifecycle = self.record.lifecycle;
            let previous_updated_at_ms = self.record.updated_at_ms;
            self.record.lifecycle = self.record.lifecycle.after(LifecycleEvent::Close)?;
            self.record.updated_at_ms = now.as_millis();
            if let Err(error) = save_record(&mut self.state, &self.record).await {
                self.record.lifecycle = previous_lifecycle;
                self.record.updated_at_ms = previous_updated_at_ms;
                return Err(error.into());
            }
        }
        if self.close_failure_at(FailurePoint::AfterCloseLifecycleRecord) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCloseLifecycleRecord));
        }
        self.commit_close_event(lifecycle_event).await?;
        if self.close_failure_at(FailurePoint::AfterCloseLifecycleEvent) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCloseLifecycleEvent));
        }
        if !cleanup_transaction {
            return Ok(true);
        }
        delete_close_transaction(&mut self.state, &self.record.session_id).await?;
        self.release_completed_handles();
        if self.close_failure_at(FailurePoint::AfterCloseCleanup) {
            return Err(StoreError::InjectedCrash(FailurePoint::AfterCloseCleanup));
        }
        Ok(true)
    }

    /// Discards an invalid close transaction and writes a fresh,
    /// authority-only one in its place, then reconciles it.
    ///
    /// Called once a caller decides a close transaction it could not reconcile should be set
    /// aside rather than propagated: this bumps the authority generation past whatever the
    /// record or the authority on disk already carries, revokes authority under it, and lets
    /// [`Self::reconcile_close_transaction_with_cleanup`] carry the session the rest of the way
    /// to closed, leaving the fresh transaction on disk for a later [`Self::finish_close`] the
    /// same way [`Self::reconcile_close_transaction`] does.
    ///
    /// # Errors
    ///
    /// [`StoreError::AuthorityGenerationExhausted`] once no generation is
    /// left to hand out, and whatever stops the authority from being read,
    /// the transaction from being written, or reconciliation from
    /// completing.
    pub(crate) async fn isolate_invalid_close_transaction(&mut self, now: UnixMillis) -> Result<(), StoreError> {
        let authority = authority_store::load_authority(&mut self.state, &self.record.session_id).await?;
        validate_recovery_principal(&self.record, &authority)?;
        let authority_generation = self
            .record
            .authority_generation
            .max(authority.grant.generation())
            .next()?;
        let transaction = CloseTransaction {
            schema_version: CLOSE_TRANSACTION_SCHEMA_VERSION,
            updated_at_ms: now.as_millis(),
            initiator_verifier: None,
            authority_generation,
            authority_event: DurableEvent {
                id: self.record.next_event_id,
                kind: HostEvent::AuthorityRevoked,
                lifecycle: self.record.lifecycle,
                cursor: self.record.output_cursor,
                created_at_ms: now.as_millis(),
            },
            lifecycle_event: None,
        };
        write_close_transaction(&mut self.state, &self.record.session_id, &transaction).await?;
        self.reconcile_close_transaction_with_cleanup(now, false).await?;
        Ok(())
    }

    /// Whether the session has a close transaction still in flight.
    ///
    /// # Errors
    ///
    /// Whatever stops the close transaction from being read.
    pub(crate) async fn close_cleanup_pending(&mut self) -> Result<bool, StoreError> {
        Ok(load_close_transaction(&mut self.state, &self.record.session_id)
            .await?
            .is_some())
    }
}

/// A [`ProfileCapacity`] that never refuses additional bytes.
///
/// Production hosts use this when profile capacity is enforced elsewhere, or
/// when the interactive composition has not yet installed a bounded profile.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnlimitedProfileCapacity;

impl ProfileCapacity for UnlimitedProfileCapacity {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

/// An [`OwnerCatalogVerifier`] that admits every claim.
///
/// Used only when composition has no profile-backed catalog yet; a live
/// [`super::profile_store::ProfileStore`] is the production verifier once opened.
#[derive(Debug, Default, Clone, Copy)]
pub struct CatalogAlwaysAdmits;

#[async_trait::async_trait(?Send)]
impl OwnerCatalogVerifier for CatalogAlwaysAdmits {
    async fn verify_owner_catalog_claim(&self, _claim: &OwnerCatalogAuthorityClaim) -> Result<(), StoreError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
