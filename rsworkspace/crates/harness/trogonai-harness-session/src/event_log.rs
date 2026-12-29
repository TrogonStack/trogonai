//! What a session's log says happened, one frame at a time.
//!
//! Two rules hold the log together. Frames are numbered without gaps within one
//! run of the log, so a reader that skipped a line cannot mistake the rest for a
//! continuation; and a run of the log is named, so two logs at the same number
//! cannot be mistaken for each other.
//!
//! A session that has grown too long is not rewritten in place. The whole state
//! is written into the log again as a bounded run of frames, opened by one that
//! says how many bytes and which digest to expect and closed by one that says
//! the same again. A reader that reaches the end without the closing frame knows
//! the replacement never finished, and says where to cut the log back to.

pub use crate::constants::EVENT_FRAME_MAX_BYTES;
use crate::constants::EVENT_LOG_FILE_SCHEMA_VERSION as SCHEMA_VERSION;
pub use crate::constants::RAW_STATE_CHUNK_BYTES;
use crate::format_requirement::FormatRequirement;
use std::fmt;
use std::num::NonZeroU64;

use serde_json::{Map, Value};
use trogonai_harness_host::Entropy;
use trogonai_harness_permissions::session_state::SessionPermissions;
use trogonai_harness_text::base64;
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ContentHash, ModelId, SessionId, WorkId};

use crate::durable::{
    exact_object, parse_conversation_language, require_object, validate_model, validate_workspace_root,
};
use crate::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState, RecoveryCheckpoint,
};
use crate::durable_state_codec::{
    decode_legacy_state, encode_state, parse_recovery_checkpoint, recovery_checkpoint_json,
};
use crate::durable_turn::{durable_turn_json, parse_durable_turn};
use crate::layout::WorkspaceRoot;
use crate::stored_session::SessionFormatError;
use crate::turn::{WorkIdAssociation, copy_work_id_to_turn, decide_work_id_association};

/// Why a frame could not be written or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventLogError {
    /// The line is not an event frame this runtime wrote.
    #[error("the line is not an event frame trogonai can read")]
    InvalidFrame,
    /// One frame holds more bytes than a frame may.
    #[error("the frame holds more bytes than one frame may")]
    FrameTooLarge,
    /// The log ends part way through a frame.
    #[error("the log ends part way through a frame")]
    TruncatedFrame,
    /// The frame says it was written under a schema this runtime does not read.
    #[error("the frame is written under a schema this trogonai does not read")]
    UnsupportedSchema,
    /// The frame does not continue the log it was read from.
    #[error("the frame does not continue the log it was read from")]
    NonContiguousSequence,
    /// The frame belongs to another run of the log.
    #[error("the frame belongs to another run of the log")]
    GenerationChanged,
    /// The frames that replace a session's state are not a replacement the runtime wrote.
    #[error("the state replacement is not one trogonai wrote")]
    InvalidReplacement,
    /// The frame would change what session this is.
    #[error("the event would change which session this is")]
    ImmutableSessionIdentity,
    /// The log holds events for a session that was never started in it.
    #[error("the log holds events for a session it never started")]
    MissingSessionStarted,
    /// The reduction was asked to begin somewhere no log begins.
    #[error("the reduction was asked to begin where no log does")]
    InvalidReductionStart,
    /// What the frame carries is not a session record.
    #[error(transparent)]
    State(#[from] SessionFormatError),
}

/// What names one run of a log, or one frame within it.
///
/// The same sixteen bytes name three different things: which run of the log a
/// frame belongs to, which frame it is, and which replacement it takes part in.
/// They are one type because they are one wire shape, written as lowercase hex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventIdentifier([u8; 16]);

impl EventIdentifier {
    /// Bytes an identifier is written as.
    pub const BYTES: usize = 16;

    /// Wraps the bytes of an identifier.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; Self::BYTES]) -> Self {
        Self(bytes)
    }

    /// The bytes behind it.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; Self::BYTES] {
        &self.0
    }

    /// Reads an identifier back from how it is written.
    ///
    /// Only the spelling this writes is read: lowercase hex, of exactly the
    /// length an identifier has. An identifier with two spellings would let two
    /// readers disagree about whether two frames belong together.
    #[must_use]
    pub fn parse(hex: &str) -> Option<Self> {
        parse_hex::<{ Self::BYTES }>(hex).map(Self)
    }

    /// A name no other run of a log has been given.
    ///
    /// Runs of a log are not numbered from one, because two sessions written on
    /// two machines would then hand out the same name to two different runs.
    /// They are drawn instead, wide enough that nobody draws one twice.
    #[must_use]
    pub fn generate(entropy: &dyn Entropy) -> Self {
        let mut bytes = [0u8; Self::BYTES];
        entropy.fill(&mut bytes);
        Self(bytes)
    }
}

impl fmt::Display for EventIdentifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// What one frame says happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A session came into being.
    SessionStarted,
    /// What the next turn is sent as changed.
    PreferencesChanged,
    /// The session was moved to another project.
    WorkspaceRebound,
    /// A turn was finished and written down.
    HistoryTurnCommitted,
    /// A usage snapshot an old session saved. Replays as nothing.
    UsageCheckpointed,
    /// A completed provider reply reports usage independently of its turn.
    ReplyUsageRecorded,
    /// The task contract the session is held to, its baseline and the claims spent.
    TaskContractRecorded,
    /// A model call the provider accepted was sent a replaced transcript.
    TranscriptAdopted,
    /// A turn was cut off, and what was left of it was kept.
    RecoveryCheckpointSet,
    /// What was left of a cut-off turn is no longer wanted.
    RecoveryCheckpointCleared,
    /// A whole-state replacement began.
    StateReplacementStarted,
    /// One part of a replacement's state.
    StateReplacementChunk,
    /// A whole-state replacement finished.
    StateReplacementCommitted,
}

impl Kind {
    /// How the frame spells this.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SessionStarted => "session_started",
            Self::PreferencesChanged => "preferences_changed",
            Self::WorkspaceRebound => "workspace_rebound",
            Self::HistoryTurnCommitted => "history_turn_committed",
            Self::UsageCheckpointed => "usage_checkpointed",
            Self::ReplyUsageRecorded => "reply_usage",
            Self::TaskContractRecorded => "task_contract",
            Self::TranscriptAdopted => "transcript_adopted",
            Self::RecoveryCheckpointSet => "recovery_checkpoint_set",
            Self::RecoveryCheckpointCleared => "recovery_checkpoint_cleared",
            Self::StateReplacementStarted => "state_replacement_started",
            Self::StateReplacementChunk => "state_replacement_chunk",
            Self::StateReplacementCommitted => "state_replacement_committed",
        }
    }

    /// What this spelling names, when it names one.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "session_started" => Some(Self::SessionStarted),
            "preferences_changed" => Some(Self::PreferencesChanged),
            "workspace_rebound" => Some(Self::WorkspaceRebound),
            "history_turn_committed" => Some(Self::HistoryTurnCommitted),
            "usage_checkpointed" => Some(Self::UsageCheckpointed),
            "reply_usage" => Some(Self::ReplyUsageRecorded),
            "task_contract" => Some(Self::TaskContractRecorded),
            "transcript_adopted" => Some(Self::TranscriptAdopted),
            "recovery_checkpoint_set" => Some(Self::RecoveryCheckpointSet),
            "recovery_checkpoint_cleared" => Some(Self::RecoveryCheckpointCleared),
            "state_replacement_started" => Some(Self::StateReplacementStarted),
            "state_replacement_chunk" => Some(Self::StateReplacementChunk),
            "state_replacement_committed" => Some(Self::StateReplacementCommitted),
            _ => None,
        }
    }
}

/// Why a session's whole state was written into the log again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplacementReason {
    /// Older turns were folded into a summary.
    Compaction,
    /// The record was brought forward to the shape this runtime writes.
    Migration,
    /// The state was rebuilt after a crash.
    Recovery,
    /// The log itself was shortened, changing nothing about the session.
    LogCompaction,
}

impl ReplacementReason {
    /// How the frame spells this.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compaction => "compaction",
            Self::Migration => "migration",
            Self::Recovery => "recovery",
            Self::LogCompaction => "log_compaction",
        }
    }

    /// What this spelling names, when it names one.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "compaction" => Some(Self::Compaction),
            "migration" => Some(Self::Migration),
            "recovery" => Some(Self::Recovery),
            "log_compaction" => Some(Self::LogCompaction),
            _ => None,
        }
    }
}

/// A session came into being.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionStarted {
    /// What the session is called.
    pub id: SessionId,
    /// When it was started.
    pub created_at: UnixMillis,
    /// The project it was started in.
    pub origin_workspace_root: WorkspaceRoot,
    /// The project it is being held in.
    pub workspace_root: WorkspaceRoot,
    /// The language it is being held in.
    pub conversation_language: ConversationLanguage,
    /// What the first turn is sent as.
    pub preferences: DurableSessionPreferences,
    /// Whether this session is a subagent child of another session.
    pub subagent_child: bool,
}

/// What the next turn is sent as changed.
///
/// Only what changed is carried, so replaying the frame against a session that
/// has since changed something else leaves that something else alone.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreferencesChanged {
    /// The model the next turn goes to, when that is what changed.
    pub model: Option<ModelId>,
    /// How hard it is being asked to think, when that is what changed.
    pub effort: Option<ReasoningEffort>,
    /// Whether it is being answered fast, when that is what changed.
    pub fast_mode: Option<bool>,
    /// Explicit premium latency preference, including disable.
    pub service_tier: Option<trogonai_harness_types::service_tier::ServiceTierPreference>,
    /// The provider the next turn goes through, when that is what changed.
    pub provider: Option<Box<trogonai_harness_types::ProviderId>>,
}

/// The session was moved to another project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRebound {
    /// The project it was in.
    pub previous_workspace_root: WorkspaceRoot,
    /// The project it is in now.
    pub workspace_root: WorkspaceRoot,
}

/// A turn was finished and written down.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryTurnCommitted {
    /// The language the session is being held in, as of this turn.
    pub conversation_language: ConversationLanguage,
    /// Everything the session has sent, as of this turn.
    pub total_input_tokens: u64,
    /// Everything the session has been sent, as of this turn.
    pub total_output_tokens: u64,
    /// The work this turn belongs to, when it belongs to any.
    pub work_id: Option<WorkId>,
    /// The turn itself.
    pub turn: HistoryTurn,
}

/// A usage snapshot that sessions saved before `/usage` read provider
/// reports.
///
/// Old logs still hold these; they replay as nothing but the session's last
/// update, and the runtime no longer writes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsageCheckpointed;

/// A turn was cut off, and what was left of it was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryCheckpointSet {
    /// What was left of the turn.
    pub checkpoint: RecoveryCheckpoint,
}

/// A whole-state replacement began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateReplacementStarted {
    /// Which replacement this frame opens.
    pub replacement_id: EventIdentifier,
    /// Why the state is being written again.
    pub reason: ReplacementReason,
    /// How many bytes of state the chunks carry between them.
    pub encoded_bytes: u64,
    /// The digest of those bytes.
    pub digest: ContentHash,
    /// How many chunks carry them.
    pub chunk_count: u64,
}

/// One part of a replacement's state.
///
/// How many bytes the part holds and what they digest to are written beside it,
/// because a reader checks both before it trusts the part. Neither is carried
/// here: the bytes are the only thing a chunk is, and a stored count or digest
/// that disagreed with them would be a chunk with two meanings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateReplacementChunk {
    /// Which replacement this part belongs to.
    pub replacement_id: EventIdentifier,
    /// Which part of it this is, counting from zero.
    pub chunk_index: u64,
    /// The bytes themselves.
    pub bytes: Vec<u8>,
}

impl StateReplacementChunk {
    /// The digest of what this part carries.
    #[must_use]
    pub fn digest(&self) -> ContentHash {
        ContentHash::of(&self.bytes)
    }
}

/// A whole-state replacement finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateReplacementCommitted {
    /// Which replacement this frame closes.
    pub replacement_id: EventIdentifier,
    /// How many bytes of state were written.
    pub encoded_bytes: u64,
    /// The digest of those bytes.
    pub digest: ContentHash,
    /// How many chunks carried them.
    pub chunk_count: u64,
}

/// What one frame says happened, and what it says about it.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A session came into being.
    SessionStarted(SessionStarted),
    /// What the next turn is sent as changed.
    PreferencesChanged(PreferencesChanged),
    /// The session was moved to another project.
    WorkspaceRebound(WorkspaceRebound),
    /// A turn was finished and written down.
    HistoryTurnCommitted(HistoryTurnCommitted),
    /// A usage snapshot an old session saved. Replays as nothing.
    UsageCheckpointed(UsageCheckpointed),
    /// One accepted provider reply, retained before later work can be interrupted.
    ReplyUsageRecorded(crate::reply_usage::ReplyUsage),
    /// A snapshot of the task contract the session is held to.
    TaskContractRecorded(Box<crate::task_contract::TaskContractRecord>),
    /// The transcript an accepted model call was sent in place of the assembled one.
    TranscriptAdopted(Box<crate::adopted_transcript::AdoptedTranscriptRecord>),
    /// A turn was cut off, and what was left of it was kept.
    RecoveryCheckpointSet(Box<RecoveryCheckpointSet>),
    /// What was left of a cut-off turn is no longer wanted.
    RecoveryCheckpointCleared,
    /// A whole-state replacement began.
    StateReplacementStarted(StateReplacementStarted),
    /// One part of a replacement's state.
    StateReplacementChunk(StateReplacementChunk),
    /// A whole-state replacement finished.
    StateReplacementCommitted(StateReplacementCommitted),
}

impl Event {
    /// Whether this event only keeps the session's own books: reply usage and
    /// the recovery and usage checkpoints change nothing a session listing
    /// shows except the time.
    #[must_use]
    pub const fn only_keeps_books(&self) -> bool {
        matches!(
            self,
            Self::ReplyUsageRecorded(_)
                | Self::UsageCheckpointed(_)
                | Self::RecoveryCheckpointSet(_)
                | Self::RecoveryCheckpointCleared
        )
    }

    /// What this event is.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        match self {
            Self::SessionStarted(_) => Kind::SessionStarted,
            Self::PreferencesChanged(_) => Kind::PreferencesChanged,
            Self::WorkspaceRebound(_) => Kind::WorkspaceRebound,
            Self::HistoryTurnCommitted(_) => Kind::HistoryTurnCommitted,
            Self::UsageCheckpointed(_) => Kind::UsageCheckpointed,
            Self::ReplyUsageRecorded(_) => Kind::ReplyUsageRecorded,
            Self::TaskContractRecorded(_) => Kind::TaskContractRecorded,
            Self::TranscriptAdopted(_) => Kind::TranscriptAdopted,
            Self::RecoveryCheckpointSet(_) => Kind::RecoveryCheckpointSet,
            Self::RecoveryCheckpointCleared => Kind::RecoveryCheckpointCleared,
            Self::StateReplacementStarted(_) => Kind::StateReplacementStarted,
            Self::StateReplacementChunk(_) => Kind::StateReplacementChunk,
            Self::StateReplacementCommitted(_) => Kind::StateReplacementCommitted,
        }
    }
}

/// One line of the log: what happened, when, and where in the log it sits.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    /// Which run of the log this belongs to.
    pub log_generation: EventIdentifier,
    /// Which frame of that run this is.
    pub seq: NonZeroU64,
    /// What this frame is called.
    pub event_id: EventIdentifier,
    /// When it was written.
    pub timestamp: UnixMillis,
    /// What it says happened.
    pub event: Event,
}

impl Envelope {
    /// What this frame says happened.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.event.kind()
    }
}

/// Checks that frames arrive in one unbroken run of one log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequenceValidator {
    /// The run every frame so far belonged to, once one has been seen.
    pub generation: Option<EventIdentifier>,
    /// The number the next frame has to carry.
    pub next_seq: NonZeroU64,
}

impl Default for SequenceValidator {
    fn default() -> Self {
        Self {
            generation: None,
            next_seq: NonZeroU64::MIN,
        }
    }
}

impl SequenceValidator {
    /// Accepts the next frame, or says why it is not the next frame.
    ///
    /// # Errors
    ///
    /// Returns [`EventLogError::NonContiguousSequence`] when the frame does not
    /// carry the number that follows, and [`EventLogError::GenerationChanged`]
    /// when it belongs to another run of the log.
    pub fn validate(&mut self, envelope: &Envelope) -> Result<(), EventLogError> {
        if envelope.seq != self.next_seq {
            return Err(EventLogError::NonContiguousSequence);
        }
        match self.generation {
            Some(generation) if generation != envelope.log_generation => {
                return Err(EventLogError::GenerationChanged);
            }
            Some(_) => {}
            None => self.generation = Some(envelope.log_generation),
        }
        self.next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or(EventLogError::NonContiguousSequence)?;
        Ok(())
    }
}

/// Where the identifiers a replacement's frames are named by come from.
pub trait IdentifierSource {
    /// The next identifier, which no earlier frame was given.
    fn next(&mut self) -> EventIdentifier;
}

/// Identifiers for the frames of one replacement, counted from a drawn start.
///
/// The frames of a replacement are named in order, so a reader can tell which
/// of them came first without trusting the order they arrived in. Counting from
/// one would name the frames of every replacement the same, so the count starts
/// somewhere nobody can guess and only the steps between the names are fixed.
pub struct IdentifierSequence {
    value: u128,
}

impl IdentifierSequence {
    /// A sequence starting somewhere no other sequence starts.
    #[must_use]
    pub fn seeded(entropy: &dyn Entropy) -> Self {
        Self {
            value: u128::from_be_bytes(*EventIdentifier::generate(entropy).as_bytes()),
        }
    }

    /// A sequence starting at a named point, for a caller that has one already.
    #[must_use]
    pub const fn from_seed(seed: u128) -> Self {
        Self { value: seed }
    }
}

impl IdentifierSource for IdentifierSequence {
    fn next(&mut self) -> EventIdentifier {
        self.value = self.value.wrapping_add(1);
        EventIdentifier::from_bytes(self.value.to_be_bytes())
    }
}

/// What a replacement is written as.
pub struct ReplacementWriteOptions<'source> {
    /// The run of the log the frames belong to.
    pub log_generation: EventIdentifier,
    /// The number the first of them carries.
    pub first_seq: NonZeroU64,
    /// What this replacement is called.
    pub replacement_id: EventIdentifier,
    /// Where each frame's name comes from.
    pub event_ids: &'source mut dyn IdentifierSource,
    /// When the frames were written.
    pub timestamp: UnixMillis,
    /// Why the state is being written again.
    pub reason: ReplacementReason,
}

impl fmt::Debug for ReplacementWriteOptions<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReplacementWriteOptions")
            .field("log_generation", &self.log_generation)
            .field("first_seq", &self.first_seq)
            .field("replacement_id", &self.replacement_id)
            .field("timestamp", &self.timestamp)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// What writing a replacement wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplacementWriteSummary {
    /// How many bytes of state the chunks carry between them.
    pub encoded_bytes: u64,
    /// The digest of those bytes.
    pub digest: ContentHash,
    /// How many chunks carry them.
    pub chunk_count: u64,
    /// The number the closing frame carries.
    pub last_seq: NonZeroU64,
    /// What the closing frame is called.
    pub last_event_id: EventIdentifier,
}

/// Where in a log a reduction begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReductionStart {
    /// The run the frames have to belong to, when one is already known.
    pub generation: Option<EventIdentifier>,
    /// The number the first frame read has to carry.
    pub next_seq: NonZeroU64,
}

impl Default for ReductionStart {
    fn default() -> Self {
        Self {
            generation: None,
            next_seq: NonZeroU64::MIN,
        }
    }
}

/// How far through a log a reduction got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReductionBoundary {
    /// The run the last frame read belonged to.
    pub log_generation: EventIdentifier,
    /// The number it carried.
    pub seq: NonZeroU64,
    /// What it was called.
    pub event_id: EventIdentifier,
    /// How many bytes of the log had been read through it.
    pub byte_offset: u64,
}

/// What a log reduced to.
#[derive(Debug, Clone, PartialEq)]
pub struct Reduction {
    /// The session the frames add up to.
    pub state: DurableSessionState,
    /// Where to cut the log back to, when it ends in a replacement that never
    /// finished.
    pub truncate_from: Option<u64>,
    /// The last frame that counted towards the state.
    pub through: Option<ReductionBoundary>,
    /// How many bytes of the log were read.
    pub bytes_consumed: u64,
}

/// Writes one frame, ending in the newline that separates it from the next.
///
/// # Errors
///
/// Returns [`EventLogError`] when the frame says something a frame may not say,
/// or when it holds more bytes than one frame may.
pub fn encode_frame(envelope: &Envelope) -> Result<String, EventLogError> {
    encode_frame_requiring(envelope, event_requirement(&envelope.event))
}

fn event_requirement(event: &Event) -> crate::format_requirement::FormatRequirement {
    match event {
        Event::ReplyUsageRecorded(_) | Event::TaskContractRecorded(_) | Event::TranscriptAdopted(_) => {
            FormatRequirement::ExtendedExecution
        }
        Event::HistoryTurnCommitted(payload) => FormatRequirement::turn(&payload.turn),
        Event::RecoveryCheckpointSet(payload) => FormatRequirement::checkpoint(&payload.checkpoint),
        // A `preferences` object has long been allowed a provider, so a
        // session that only started on one stays readable by older readers.
        // The key is new on this frame alone.
        Event::PreferencesChanged(payload) if payload.provider.is_some() => FormatRequirement::ProviderChange,
        _ => FormatRequirement::Base,
    }
}

fn encode_frame_requiring(
    envelope: &Envelope,
    requirement: crate::format_requirement::FormatRequirement,
) -> Result<String, EventLogError> {
    validate_envelope(envelope)?;

    let mut out = String::new();
    out.push_str("{\"schema_version\":");
    out.push_str(
        &requirement
            .max(event_requirement(&envelope.event))
            .event_schema()
            .to_string(),
    );
    out.push_str(",\"log_generation\":\"");
    out.push_str(&envelope.log_generation.to_string());
    out.push_str("\",\"seq\":");
    out.push_str(&envelope.seq.to_string());
    out.push_str(",\"event_id\":\"");
    out.push_str(&envelope.event_id.to_string());
    out.push_str("\",\"timestamp_ms\":");
    out.push_str(&envelope.timestamp.as_millis().to_string());
    out.push_str(",\"kind\":");
    push_json_string(&mut out, envelope.kind().label());
    out.push_str(",\"payload\":");
    push_payload(&mut out, &envelope.event)?;
    out.push_str("}\n");

    if out.len() > EVENT_FRAME_MAX_BYTES {
        return Err(EventLogError::FrameTooLarge);
    }
    Ok(out)
}

/// Reads one frame back, newline and all.
///
/// # Errors
///
/// Returns [`EventLogError`] when the line is not one frame, is not a frame
/// this runtime wrote, or says something a frame may not say.
pub fn decode_frame(line: &str) -> Result<Envelope, EventLogError> {
    if line.len() > EVENT_FRAME_MAX_BYTES {
        return Err(EventLogError::FrameTooLarge);
    }
    let Some(body) = line.strip_suffix('\n') else {
        return Err(EventLogError::InvalidFrame);
    };
    if body.contains('\n') {
        return Err(EventLogError::InvalidFrame);
    }

    let document = crate::canonical_checkpoint::strict_json(body).map_err(|_| EventLogError::InvalidFrame)?;
    let root = exact_object(
        &document,
        &[
            "schema_version",
            "log_generation",
            "seq",
            "event_id",
            "timestamp_ms",
            "kind",
            "payload",
        ],
    )
    .map_err(|_| EventLogError::InvalidFrame)?;
    let schema = counted(field(root, "schema_version")?)?;
    let newest = crate::format_requirement::FormatRequirement::NEWEST.event_schema();
    if !(SCHEMA_VERSION..=newest).contains(&schema) {
        return Err(EventLogError::UnsupportedSchema);
    }
    let kind = Kind::parse(text(field(root, "kind")?)?).ok_or(EventLogError::InvalidFrame)?;
    let envelope = Envelope {
        log_generation: identifier(text(field(root, "log_generation")?)?)?,
        seq: NonZeroU64::new(counted(field(root, "seq")?)?).ok_or(EventLogError::InvalidFrame)?,
        event_id: identifier(text(field(root, "event_id")?)?)?,
        timestamp: UnixMillis::new(integer(field(root, "timestamp_ms")?)?),
        event: parse_payload(kind, field(root, "payload")?)?,
    };
    validate_envelope(&envelope)?;
    if schema < event_requirement(&envelope.event).event_schema() {
        return Err(EventLogError::InvalidFrame);
    }
    Ok(envelope)
}

/// Writes a session's whole state into the log as one bounded run of frames.
///
/// # Errors
///
/// Returns [`EventLogError`] when the session cannot be written down, or when
/// the run would not fit in the numbers a log counts with.
pub fn write_state_replacement(
    out: &mut String,
    state: &DurableSessionState,
    options: ReplacementWriteOptions<'_>,
) -> Result<ReplacementWriteSummary, EventLogError> {
    let ReplacementWriteOptions {
        log_generation,
        first_seq,
        replacement_id,
        event_ids,
        timestamp,
        reason,
    } = options;

    let requirement = crate::format_requirement::FormatRequirement::state(state);
    let mut encoded = String::new();
    let summary = encode_state(&mut encoded, state)?;
    if summary.encoded_bytes == 0 {
        return Err(EventLogError::InvalidReplacement);
    }
    let encoded_bytes = u64::try_from(summary.encoded_bytes).map_err(|_| EventLogError::InvalidReplacement)?;
    let chunk_count = u64::try_from(summary.encoded_bytes.div_ceil(RAW_STATE_CHUNK_BYTES))
        .map_err(|_| EventLogError::InvalidReplacement)?;

    out.push_str(&encode_frame_requiring(
        &Envelope {
            log_generation,
            seq: first_seq,
            event_id: event_ids.next(),
            timestamp,
            event: Event::StateReplacementStarted(StateReplacementStarted {
                replacement_id,
                reason,
                encoded_bytes,
                digest: summary.digest,
                chunk_count,
            }),
        },
        requirement,
    )?);

    for (index, chunk) in encoded.as_bytes().chunks(RAW_STATE_CHUNK_BYTES).enumerate() {
        let chunk_index = u64::try_from(index).map_err(|_| EventLogError::InvalidReplacement)?;
        out.push_str(&encode_frame_requiring(
            &Envelope {
                log_generation,
                seq: advanced(first_seq, chunk_index + 1)?,
                event_id: event_ids.next(),
                timestamp,
                event: Event::StateReplacementChunk(StateReplacementChunk {
                    replacement_id,
                    chunk_index,
                    bytes: chunk.to_vec(),
                }),
            },
            requirement,
        )?);
    }

    let last_seq = advanced(first_seq, chunk_count + 1)?;
    let last_event_id = event_ids.next();
    out.push_str(&encode_frame_requiring(
        &Envelope {
            log_generation,
            seq: last_seq,
            event_id: last_event_id,
            timestamp,
            event: Event::StateReplacementCommitted(StateReplacementCommitted {
                replacement_id,
                encoded_bytes,
                digest: summary.digest,
                chunk_count,
            }),
        },
        requirement,
    )?);

    Ok(ReplacementWriteSummary {
        encoded_bytes,
        digest: summary.digest,
        chunk_count,
        last_seq,
        last_event_id,
    })
}

/// Reads a whole log and says what session it adds up to.
///
/// # Errors
///
/// Returns [`EventLogError`] when a frame is not one this runtime wrote, the frames
/// do not run unbroken, or they do not begin with the session being started.
pub fn reduce_jsonl(source: &str, initial: Option<DurableSessionState>) -> Result<Reduction, EventLogError> {
    reduce_jsonl_from(source, initial, ReductionStart::default())
}

/// Reads the rest of a log onto a session already read.
///
/// # Errors
///
/// Returns [`EventLogError::InvalidReductionStart`] when asked to continue a
/// session that was never read, and otherwise what [`reduce_jsonl`] returns.
pub fn reduce_jsonl_from(
    source: &str,
    initial: Option<DurableSessionState>,
    start: ReductionStart,
) -> Result<Reduction, EventLogError> {
    let mut state = initial;
    if state.is_none() && (start.generation.is_some() || start.next_seq != NonZeroU64::MIN) {
        return Err(EventLogError::InvalidReductionStart);
    }
    let mut validator = SequenceValidator {
        generation: start.generation,
        next_seq: start.next_seq,
    };
    let mut frames = Frames::new(source);
    let mut byte_offset: u64 = 0;
    let mut through: Option<ReductionBoundary> = None;

    while let Some(line) = frames.next_line()? {
        let frame_start = byte_offset;
        byte_offset += frame_bytes(line)?;
        let envelope = decode_frame(line)?;
        validator.validate(&envelope)?;

        match envelope.kind() {
            Kind::StateReplacementStarted => {
                let prior = state.as_ref().ok_or(EventLogError::InvalidReplacement)?;
                match reduce_replacement(&mut frames, &mut validator, &mut byte_offset, &envelope, prior)? {
                    Some((replaced, boundary)) => {
                        state = Some(replaced);
                        through = Some(boundary);
                    }
                    None => {
                        return Ok(Reduction {
                            state: state.ok_or(EventLogError::MissingSessionStarted)?,
                            truncate_from: Some(frame_start),
                            through,
                            bytes_consumed: byte_offset,
                        });
                    }
                }
            }
            Kind::StateReplacementChunk | Kind::StateReplacementCommitted => {
                return Err(EventLogError::InvalidReplacement);
            }
            _ => {
                let Envelope {
                    log_generation,
                    seq,
                    event_id,
                    timestamp,
                    event,
                } = envelope;
                apply_delta(&mut state, timestamp, event)?;
                through = Some(ReductionBoundary {
                    log_generation,
                    seq,
                    event_id,
                    byte_offset,
                });
            }
        }
    }

    Ok(Reduction {
        state: state.ok_or(EventLogError::MissingSessionStarted)?,
        truncate_from: None,
        through,
        bytes_consumed: byte_offset,
    })
}

/// Applies one frame to a session the caller already holds.
///
/// The session is left as it was when the frame cannot be applied, so a caller
/// that keeps reading has not been handed a session half changed by a frame it
/// refused.
///
/// # Errors
///
/// Returns [`EventLogError`] when the frame is not the one expected, does not
/// continue the log, or is one of the frames a replacement is made of, which
/// are never applied one at a time.
pub fn apply_event_frame(
    state: &mut DurableSessionState,
    frame: &str,
    start: ReductionStart,
    expected_event_id: EventIdentifier,
) -> Result<ReductionBoundary, EventLogError> {
    let Some(generation) = start.generation else {
        return Err(EventLogError::InvalidReductionStart);
    };
    let frame_bytes = frame_bytes(frame)?;
    let envelope = decode_frame(frame)?;
    let mut validator = SequenceValidator {
        generation: Some(generation),
        next_seq: start.next_seq,
    };
    validator.validate(&envelope)?;
    if envelope.event_id != expected_event_id {
        return Err(EventLogError::InvalidFrame);
    }
    if matches!(
        envelope.kind(),
        Kind::SessionStarted
            | Kind::StateReplacementStarted
            | Kind::StateReplacementChunk
            | Kind::StateReplacementCommitted
    ) {
        return Err(EventLogError::InvalidFrame);
    }

    let Envelope {
        log_generation,
        seq,
        event_id,
        timestamp,
        event,
    } = envelope;
    apply_to(state, timestamp, event)?;
    Ok(ReductionBoundary {
        log_generation,
        seq,
        event_id,
        byte_offset: frame_bytes,
    })
}

/// Applies one semantic event to a session the caller already holds.
///
/// On failure the session is left as it was, so a caller that keeps reading
/// has not been handed a session half changed by an event it refused.
///
/// # Errors
///
/// Returns [`EventLogError`] when the event is not one a session may take.
pub fn apply_event_to_state(
    state: &mut DurableSessionState,
    event: Event,
    timestamp_ms: i64,
) -> Result<(), EventLogError> {
    let envelope = Envelope {
        log_generation: EventIdentifier::from_bytes([0; EventIdentifier::BYTES]),
        seq: NonZeroU64::MIN,
        event_id: EventIdentifier::from_bytes([0; EventIdentifier::BYTES]),
        timestamp: UnixMillis::new(timestamp_ms),
        event,
    };
    validate_envelope(&envelope)?;
    let mut current = Some(state.clone());
    apply_delta(&mut current, envelope.timestamp, envelope.event)?;
    *state = current.ok_or(EventLogError::MissingSessionStarted)?;
    Ok(())
}

/// The lines of a log, each ending in the newline that closes it.
struct Frames<'source> {
    rest: &'source str,
}

impl<'source> Frames<'source> {
    const fn new(source: &'source str) -> Self {
        Self { rest: source }
    }

    fn next_line(&mut self) -> Result<Option<&'source str>, EventLogError> {
        if self.rest.is_empty() {
            return Ok(None);
        }
        let Some(end) = self.rest.find('\n') else {
            return Err(EventLogError::TruncatedFrame);
        };
        if end > EVENT_FRAME_MAX_BYTES {
            return Err(EventLogError::FrameTooLarge);
        }
        let (line, rest) = self.rest.split_at(end + 1);
        self.rest = rest;
        Ok(Some(line))
    }
}

/// Reads the chunks of one replacement and the frame that closes it.
///
/// Answers `None` when the log ends before the replacement finished, which is
/// what a crash part way through writing one looks like.
fn reduce_replacement(
    frames: &mut Frames<'_>,
    validator: &mut SequenceValidator,
    byte_offset: &mut u64,
    start_envelope: &Envelope,
    prior: &DurableSessionState,
) -> Result<Option<(DurableSessionState, ReductionBoundary)>, EventLogError> {
    let Event::StateReplacementStarted(start) = &start_envelope.event else {
        return Err(EventLogError::InvalidReplacement);
    };
    let raw_chunk_bytes = u64::try_from(RAW_STATE_CHUNK_BYTES).map_err(|_| EventLogError::InvalidReplacement)?;
    if start.encoded_bytes == 0
        || start.chunk_count == 0
        || start.chunk_count != start.encoded_bytes.div_ceil(raw_chunk_bytes)
    {
        return Err(EventLogError::InvalidReplacement);
    }

    let mut assembled: Vec<u8> = Vec::new();
    let mut raw_total: u64 = 0;
    for chunk_index in 0..start.chunk_count {
        let Some(line) = read_or_truncated(frames)? else {
            return Ok(None);
        };
        *byte_offset += frame_bytes(line)?;
        let envelope = decode_frame(line)?;
        validator.validate(&envelope)?;
        if envelope.log_generation != start_envelope.log_generation {
            return Err(EventLogError::InvalidReplacement);
        }
        let Event::StateReplacementChunk(chunk) = &envelope.event else {
            return Err(EventLogError::InvalidReplacement);
        };
        let final_chunk = chunk_index + 1 == start.chunk_count;
        let expected_raw = if final_chunk {
            start.encoded_bytes - raw_total
        } else {
            raw_chunk_bytes
        };
        if chunk.replacement_id != start.replacement_id
            || chunk.chunk_index != chunk_index
            || frame_bytes_of(chunk.bytes.len())? != expected_raw
        {
            return Err(EventLogError::InvalidReplacement);
        }
        raw_total += expected_raw;
        assembled.extend_from_slice(&chunk.bytes);
    }
    if raw_total != start.encoded_bytes || ContentHash::of(&assembled) != start.digest {
        return Err(EventLogError::InvalidReplacement);
    }

    let replaced = std::str::from_utf8(&assembled).map_err(|_| EventLogError::InvalidReplacement)?;
    let replaced = decode_legacy_state(replaced, DecodeLimits::default())?;

    let Some(line) = read_or_truncated(frames)? else {
        return Ok(None);
    };
    *byte_offset += frame_bytes(line)?;
    let commit_envelope = decode_frame(line)?;
    validator.validate(&commit_envelope)?;
    let Event::StateReplacementCommitted(commit) = &commit_envelope.event else {
        return Err(EventLogError::InvalidReplacement);
    };
    if commit.replacement_id != start.replacement_id
        || commit.encoded_bytes != start.encoded_bytes
        || commit.chunk_count != start.chunk_count
        || commit.digest != start.digest
    {
        return Err(EventLogError::InvalidReplacement);
    }
    if replaced.id != prior.id
        || replaced.created_at != prior.created_at
        || replaced.origin_workspace_root != prior.origin_workspace_root
        || replaced.workspace_root != prior.workspace_root
        || replaced.updated_at != commit_envelope.timestamp
    {
        return Err(EventLogError::ImmutableSessionIdentity);
    }
    if start.reason == ReplacementReason::LogCompaction && commit_envelope.timestamp != prior.updated_at {
        return Err(EventLogError::InvalidReplacement);
    }
    if !replaced.reply_usage.retains(&prior.reply_usage)
        || !replaced.task_contract.retains(&prior.task_contract)
        || (start.reason != ReplacementReason::Compaction
            && !replaced.adopted_transcript.retains(&prior.adopted_transcript))
        || !crate::context_history::valid_adoption_replacement(prior, &replaced)
    {
        return Err(EventLogError::InvalidReplacement);
    }

    let boundary = ReductionBoundary {
        log_generation: commit_envelope.log_generation,
        seq: commit_envelope.seq,
        event_id: commit_envelope.event_id,
        byte_offset: *byte_offset,
    };
    Ok(Some((replaced, boundary)))
}

/// The next line, or nothing when the log ended part way through one.
fn read_or_truncated<'source>(frames: &mut Frames<'source>) -> Result<Option<&'source str>, EventLogError> {
    match frames.next_line() {
        Ok(line) => Ok(line),
        Err(EventLogError::TruncatedFrame) => Ok(None),
        Err(error) => Err(error),
    }
}

fn apply_delta(
    state: &mut Option<DurableSessionState>,
    timestamp: UnixMillis,
    event: Event,
) -> Result<(), EventLogError> {
    match event {
        Event::SessionStarted(payload) => {
            if state.is_some() {
                return Err(EventLogError::ImmutableSessionIdentity);
            }
            let started = DurableSessionState {
                component_images: Default::default(),
                id: payload.id,
                origin_workspace_root: payload.origin_workspace_root,
                workspace_root: payload.workspace_root,
                created_at: payload.created_at,
                updated_at: timestamp,
                conversation_language: payload.conversation_language,
                preferences: payload.preferences,
                history: DurableHistory::default(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                reply_usage: Default::default(),
                task_contract: Default::default(),
                adopted_transcript: Default::default(),
                permission_state: SessionPermissions::new(),
                last_subagent_work_id: None,
                subagent_child: payload.subagent_child,
                recovery_checkpoint: None,
            };
            started.validate()?;
            *state = Some(started);
            Ok(())
        }
        other => apply_to(
            state.as_mut().ok_or(EventLogError::MissingSessionStarted)?,
            timestamp,
            other,
        ),
    }
}

/// Applies one event to a session that already exists.
///
/// Everything that can be refused is refused before anything is changed, so a
/// refused event leaves the session exactly as it was.
fn apply_to(state: &mut DurableSessionState, timestamp: UnixMillis, event: Event) -> Result<(), EventLogError> {
    match event {
        Event::SessionStarted(_) => Err(EventLogError::ImmutableSessionIdentity),
        Event::PreferencesChanged(payload) => {
            if let Some(model) = &payload.model {
                validate_model(model.as_str())?;
            }
            if let Some(model) = payload.model {
                state.preferences.model = model;
            }
            if let Some(effort) = payload.effort {
                state.preferences.effort = effort;
            }
            if let Some(fast_mode) = payload.fast_mode {
                state.preferences.fast_mode = fast_mode;
            }
            if let Some(tier) = payload.service_tier {
                state.preferences.service_tier = tier;
            }
            if let Some(provider) = payload.provider {
                state.preferences.provider = Some(provider);
            }
            state.updated_at = timestamp;
            Ok(())
        }
        Event::WorkspaceRebound(payload) => {
            if payload.previous_workspace_root != state.workspace_root || payload.workspace_root == state.workspace_root
            {
                return Err(EventLogError::ImmutableSessionIdentity);
            }
            state.workspace_root = payload.workspace_root;
            state.updated_at = timestamp;
            Ok(())
        }
        Event::HistoryTurnCommitted(payload) => {
            let association = decide_work_id_association(&payload.turn, payload.work_id.as_ref())
                .map_err(|_| EventLogError::InvalidFrame)?;
            let mut turn = payload.turn;
            if association == WorkIdAssociation::CopyEvent {
                let work_id = payload.work_id.as_ref().ok_or(EventLogError::InvalidFrame)?;
                copy_work_id_to_turn(&mut turn, work_id).map_err(|_| EventLogError::InvalidFrame)?;
            }
            if let HistoryTurn::CompactedSummary(summary) = &turn {
                if summary.summary.trim().is_empty() {
                    return Err(EventLogError::InvalidFrame);
                }
                state.adopted_transcript = Default::default();
                state.history.start_context_at(state.history.len());
            }
            state.history.push(turn);
            state.conversation_language = payload.conversation_language;
            if state.reply_usage.is_empty() {
                state.total_input_tokens = payload.total_input_tokens;
                state.total_output_tokens = payload.total_output_tokens;
            }
            if let Some(work_id) = payload.work_id {
                state.last_subagent_work_id = Some(work_id);
            }
            state.recovery_checkpoint = None;
            state.updated_at = timestamp;
            Ok(())
        }
        Event::ReplyUsageRecorded(reply) => {
            let usage = reply.usage;
            if state
                .reply_usage
                .record(reply)
                .map_err(|_| EventLogError::InvalidFrame)?
            {
                state.total_input_tokens = state.total_input_tokens.saturating_add(usage.input_tokens.unwrap_or(0));
                state.total_output_tokens = state
                    .total_output_tokens
                    .saturating_add(usage.output_tokens.unwrap_or(0));
            }
            state.updated_at = timestamp;
            Ok(())
        }
        Event::TaskContractRecorded(record) => {
            state
                .task_contract
                .record(*record)
                .map_err(|_| EventLogError::InvalidFrame)?;
            state.updated_at = timestamp;
            Ok(())
        }
        Event::TranscriptAdopted(record) => {
            state.adopted_transcript.record(*record);
            state.updated_at = timestamp;
            Ok(())
        }
        Event::UsageCheckpointed(UsageCheckpointed) => {
            state.updated_at = timestamp;
            Ok(())
        }
        Event::RecoveryCheckpointSet(payload) => {
            state.recovery_checkpoint = Some(payload.checkpoint);
            state.updated_at = timestamp;
            Ok(())
        }
        Event::RecoveryCheckpointCleared => {
            state.recovery_checkpoint = None;
            state.updated_at = timestamp;
            Ok(())
        }
        Event::StateReplacementStarted(_) | Event::StateReplacementChunk(_) | Event::StateReplacementCommitted(_) => {
            Err(EventLogError::InvalidReplacement)
        }
    }
}

/// Checks what a frame says against what a frame may say.
fn validate_envelope(envelope: &Envelope) -> Result<(), EventLogError> {
    if envelope.timestamp.as_millis() < 0 {
        return Err(EventLogError::InvalidFrame);
    }
    match &envelope.event {
        Event::SessionStarted(payload) => {
            if payload.created_at.as_millis() < 0 {
                return Err(EventLogError::InvalidFrame);
            }
            validate_model(payload.preferences.model.as_str())?;
            Ok(())
        }
        Event::PreferencesChanged(payload) => {
            if payload.model.is_none()
                && payload.effort.is_none()
                && payload.fast_mode.is_none()
                && payload.service_tier.is_none()
                && payload.provider.is_none()
            {
                return Err(EventLogError::InvalidFrame);
            }
            // An unbound configured provider has no durable identity.
            if let Some(provider) = payload.provider.as_deref()
                && serde_json::to_string(provider).is_err()
            {
                return Err(EventLogError::InvalidFrame);
            }
            if let Some(model) = &payload.model {
                validate_model(model.as_str())?;
            }
            Ok(())
        }
        Event::WorkspaceRebound(_)
        | Event::ReplyUsageRecorded(_)
        | Event::TaskContractRecorded(_)
        | Event::TranscriptAdopted(_)
        | Event::UsageCheckpointed(UsageCheckpointed)
        | Event::RecoveryCheckpointCleared => Ok(()),
        Event::HistoryTurnCommitted(payload) => {
            decide_work_id_association(&payload.turn, payload.work_id.as_ref())
                .map_err(|_| EventLogError::InvalidFrame)?;
            Ok(())
        }
        Event::RecoveryCheckpointSet(payload) => {
            validate_model(payload.checkpoint.authority.model.as_str())?;
            Ok(())
        }
        Event::StateReplacementStarted(payload) => {
            if payload.encoded_bytes == 0 || payload.chunk_count == 0 {
                return Err(EventLogError::InvalidReplacement);
            }
            Ok(())
        }
        Event::StateReplacementChunk(payload) => {
            if payload.bytes.is_empty() || payload.bytes.len() > RAW_STATE_CHUNK_BYTES {
                return Err(EventLogError::InvalidReplacement);
            }
            Ok(())
        }
        Event::StateReplacementCommitted(payload) => {
            if payload.encoded_bytes == 0 || payload.chunk_count == 0 {
                return Err(EventLogError::InvalidReplacement);
            }
            Ok(())
        }
    }
}

fn push_payload(out: &mut String, event: &Event) -> Result<(), EventLogError> {
    match event {
        Event::SessionStarted(payload) => {
            out.push_str("{\"id\":");
            push_json_string(out, payload.id.as_str());
            out.push_str(",\"created_at_ms\":");
            out.push_str(&payload.created_at.as_millis().to_string());
            out.push_str(",\"origin_workspace_root\":");
            push_json_string(out, payload.origin_workspace_root.as_str());
            out.push_str(",\"workspace_root\":");
            push_json_string(out, payload.workspace_root.as_str());
            out.push_str(",\"conversation_language\":");
            push_json_string(out, payload.conversation_language.as_str());
            out.push_str(",\"preferences\":");
            crate::durable_state_codec::push_preferences(out, &payload.preferences);
            if payload.subagent_child {
                out.push_str(",\"subagent_child\":true");
            }
            out.push('}');
        }
        Event::PreferencesChanged(payload) => {
            out.push('{');
            // Each key that is present is preceded by a comma unless it is
            // the first one written.
            let mut wrote = false;
            let mut key = |out: &mut String, name: &str| {
                if std::mem::replace(&mut wrote, true) {
                    out.push(',');
                }
                push_json_string(out, name);
                out.push(':');
            };
            if let Some(model) = &payload.model {
                key(out, "model");
                push_json_string(out, model.as_str());
            }
            if let Some(effort) = &payload.effort {
                key(out, "effort");
                push_json_string(out, effort.label());
            }
            if let Some(fast_mode) = payload.fast_mode {
                key(out, "fast_mode");
                out.push_str(if fast_mode { "true" } else { "false" });
            }
            if let Some(tier) = payload.service_tier {
                key(out, "ultrafast_mode");
                out.push_str(if tier.enabled() { "true" } else { "false" });
            }
            if let Some(provider) = payload.provider.as_deref() {
                key(out, "provider");
                out.push_str(&serde_json::to_string(provider).map_err(|_| EventLogError::InvalidFrame)?);
            }
            out.push('}');
        }
        Event::WorkspaceRebound(payload) => {
            out.push_str("{\"previous_workspace_root\":");
            push_json_string(out, payload.previous_workspace_root.as_str());
            out.push_str(",\"workspace_root\":");
            push_json_string(out, payload.workspace_root.as_str());
            out.push('}');
        }
        Event::HistoryTurnCommitted(payload) => {
            out.push_str("{\"conversation_language\":");
            push_json_string(out, payload.conversation_language.as_str());
            out.push_str(",\"total_input_tokens\":");
            out.push_str(&payload.total_input_tokens.to_string());
            out.push_str(",\"total_output_tokens\":");
            out.push_str(&payload.total_output_tokens.to_string());
            out.push_str(",\"turn\":");
            push_value(out, &durable_turn_json(&payload.turn));
            if let Some(work_id) = &payload.work_id {
                out.push_str(",\"work_id\":");
                push_json_string(out, work_id.as_str());
            }
            out.push('}');
        }
        Event::ReplyUsageRecorded(reply) => out.push_str(&reply.json().to_string()),
        Event::TaskContractRecorded(record) => out.push_str(&record.json().to_string()),
        Event::TranscriptAdopted(record) => out.push_str(&record.json().to_string()),
        Event::UsageCheckpointed(UsageCheckpointed) => out.push_str("{\"usage\":null}"),
        Event::RecoveryCheckpointSet(payload) => {
            out.push_str("{\"checkpoint\":");
            push_value(out, &recovery_checkpoint_json(&payload.checkpoint));
            out.push('}');
        }
        Event::RecoveryCheckpointCleared => out.push_str("{}"),
        Event::StateReplacementStarted(payload) => {
            out.push_str("{\"replacement_id\":\"");
            out.push_str(&payload.replacement_id.to_string());
            out.push_str("\",\"reason\":");
            push_json_string(out, payload.reason.label());
            out.push_str(",\"encoded_bytes\":");
            out.push_str(&payload.encoded_bytes.to_string());
            out.push_str(",\"sha256\":\"");
            out.push_str(&payload.digest.to_string());
            out.push_str("\",\"chunk_count\":");
            out.push_str(&payload.chunk_count.to_string());
            out.push('}');
        }
        Event::StateReplacementChunk(payload) => {
            out.push_str("{\"replacement_id\":\"");
            out.push_str(&payload.replacement_id.to_string());
            out.push_str("\",\"chunk_index\":");
            out.push_str(&payload.chunk_index.to_string());
            out.push_str(",\"raw_bytes\":");
            out.push_str(&payload.bytes.len().to_string());
            out.push_str(",\"chunk_sha256\":\"");
            out.push_str(&payload.digest().to_string());
            out.push_str("\",\"base64\":\"");
            out.push_str(&base64::encode(&payload.bytes));
            out.push_str("\"}");
        }
        Event::StateReplacementCommitted(payload) => {
            out.push_str("{\"replacement_id\":\"");
            out.push_str(&payload.replacement_id.to_string());
            out.push_str("\",\"encoded_bytes\":");
            out.push_str(&payload.encoded_bytes.to_string());
            out.push_str(",\"sha256\":\"");
            out.push_str(&payload.digest.to_string());
            out.push_str("\",\"chunk_count\":");
            out.push_str(&payload.chunk_count.to_string());
            out.push('}');
        }
    }
    Ok(())
}

fn parse_session_started_object(value: &Value) -> Result<&Map<String, Value>, EventLogError> {
    const REQUIRED: &[&str] = &[
        "id",
        "created_at_ms",
        "origin_workspace_root",
        "workspace_root",
        "conversation_language",
        "preferences",
    ];
    const OPTIONAL: &[&str] = &["usage", "subagent_child"];
    let object = require_object(value).map_err(|_| EventLogError::InvalidFrame)?;
    if !REQUIRED.iter().all(|key| object.contains_key(*key)) {
        return Err(EventLogError::InvalidFrame);
    }
    if !object
        .keys()
        .all(|key| REQUIRED.contains(&key.as_str()) || OPTIONAL.contains(&key.as_str()))
    {
        return Err(EventLogError::InvalidFrame);
    }
    Ok(object)
}

fn parse_payload(kind: Kind, value: &Value) -> Result<Event, EventLogError> {
    match kind {
        Kind::SessionStarted => {
            let object = parse_session_started_object(value)?;
            let subagent_child = match object.get("subagent_child") {
                None => false,
                Some(Value::Bool(true)) => true,
                Some(Value::Bool(false)) => false,
                Some(_) => return Err(EventLogError::InvalidFrame),
            };
            Ok(Event::SessionStarted(SessionStarted {
                id: SessionId::new(text(field(object, "id")?)?).map_err(|_| EventLogError::InvalidFrame)?,
                created_at: UnixMillis::new(integer(field(object, "created_at_ms")?)?),
                origin_workspace_root: workspace_root(field(object, "origin_workspace_root")?)?,
                workspace_root: workspace_root(field(object, "workspace_root")?)?,
                conversation_language: parse_conversation_language(text(field(object, "conversation_language")?)?)
                    .map_err(|_| EventLogError::InvalidFrame)?,
                preferences: parse_preferences(field(object, "preferences")?)?,
                subagent_child,
            }))
        }
        Kind::PreferencesChanged => {
            let object = require_object(value).map_err(|_| EventLogError::InvalidFrame)?;
            if object.is_empty()
                || object.len() > 3 + usize::from(object.contains_key("provider"))
                || !object.keys().all(|key| {
                    matches!(
                        key.as_str(),
                        "model" | "effort" | "fast_mode" | "ultrafast_mode" | "provider"
                    )
                })
            {
                return Err(EventLogError::InvalidFrame);
            }
            let model = match object.get("model") {
                Some(stored) => Some(ModelId::new(text(stored)?).map_err(|_| EventLogError::InvalidFrame)?),
                None => None,
            };
            let effort = match object.get("effort") {
                Some(stored) => Some(
                    text(stored)?
                        .parse::<ReasoningEffort>()
                        .map_err(|_| EventLogError::InvalidFrame)?,
                ),
                None => None,
            };
            let fast_mode = match object.get("fast_mode") {
                Some(stored) => Some(flag(stored)?),
                None => None,
            };
            Ok(Event::PreferencesChanged(PreferencesChanged {
                service_tier: object
                    .get("ultrafast_mode")
                    .map(|value| {
                        flag(value).map(trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled)
                    })
                    .transpose()?,
                provider: object
                    .get("provider")
                    .map(|saved| {
                        trogonai_harness_types::provider::parse_saved(saved)
                            .map(Box::new)
                            .map_err(|_| EventLogError::InvalidFrame)
                    })
                    .transpose()?,
                model,
                effort,
                fast_mode,
            }))
        }
        Kind::WorkspaceRebound => {
            let object = exact_object(value, &["previous_workspace_root", "workspace_root"])
                .map_err(|_| EventLogError::InvalidFrame)?;
            Ok(Event::WorkspaceRebound(WorkspaceRebound {
                previous_workspace_root: workspace_root(field(object, "previous_workspace_root")?)?,
                workspace_root: workspace_root(field(object, "workspace_root")?)?,
            }))
        }
        Kind::HistoryTurnCommitted => {
            let source = require_object(value).map_err(|_| EventLogError::InvalidFrame)?;
            let object = if source.len() == 4 {
                exact_object(
                    value,
                    &[
                        "conversation_language",
                        "total_input_tokens",
                        "total_output_tokens",
                        "turn",
                    ],
                )
            } else {
                exact_object(
                    value,
                    &[
                        "conversation_language",
                        "total_input_tokens",
                        "total_output_tokens",
                        "turn",
                        "work_id",
                    ],
                )
            }
            .map_err(|_| EventLogError::InvalidFrame)?;
            let work_id = match object.get("work_id") {
                Some(stored) => Some(WorkId::new(text(stored)?).map_err(|_| EventLogError::InvalidFrame)?),
                None => None,
            };
            Ok(Event::HistoryTurnCommitted(HistoryTurnCommitted {
                conversation_language: parse_conversation_language(text(field(object, "conversation_language")?)?)
                    .map_err(|_| EventLogError::InvalidFrame)?,
                total_input_tokens: counted(field(object, "total_input_tokens")?)?,
                total_output_tokens: counted(field(object, "total_output_tokens")?)?,
                work_id,
                turn: parse_durable_turn(field(object, "turn")?).map_err(|_| EventLogError::InvalidFrame)?,
            }))
        }
        Kind::ReplyUsageRecorded => Ok(Event::ReplyUsageRecorded(
            crate::reply_usage::ReplyUsage::parse(value).ok_or(EventLogError::InvalidFrame)?,
        )),
        Kind::TaskContractRecorded => Ok(Event::TaskContractRecorded(Box::new(
            crate::task_contract::TaskContractRecord::parse(value).ok_or(EventLogError::InvalidFrame)?,
        ))),
        Kind::TranscriptAdopted => Ok(Event::TranscriptAdopted(Box::new(
            crate::adopted_transcript::AdoptedTranscriptRecord::parse(value).ok_or(EventLogError::InvalidFrame)?,
        ))),
        Kind::UsageCheckpointed => {
            exact_object(value, &["usage"]).map_err(|_| EventLogError::InvalidFrame)?;
            Ok(Event::UsageCheckpointed(UsageCheckpointed))
        }
        Kind::RecoveryCheckpointSet => {
            let object = exact_object(value, &["checkpoint"]).map_err(|_| EventLogError::InvalidFrame)?;
            Ok(Event::RecoveryCheckpointSet(Box::new(RecoveryCheckpointSet {
                checkpoint: parse_recovery_checkpoint(field(object, "checkpoint")?)
                    .map_err(|_| EventLogError::InvalidFrame)?,
            })))
        }
        Kind::RecoveryCheckpointCleared => {
            exact_object(value, &[]).map_err(|_| EventLogError::InvalidFrame)?;
            Ok(Event::RecoveryCheckpointCleared)
        }
        Kind::StateReplacementStarted => {
            let object = exact_object(
                value,
                &["replacement_id", "reason", "encoded_bytes", "sha256", "chunk_count"],
            )
            .map_err(|_| EventLogError::InvalidFrame)?;
            Ok(Event::StateReplacementStarted(StateReplacementStarted {
                replacement_id: identifier(text(field(object, "replacement_id")?)?)?,
                reason: ReplacementReason::parse(text(field(object, "reason")?)?).ok_or(EventLogError::InvalidFrame)?,
                encoded_bytes: counted(field(object, "encoded_bytes")?)?,
                digest: digest(text(field(object, "sha256")?)?)?,
                chunk_count: counted(field(object, "chunk_count")?)?,
            }))
        }
        Kind::StateReplacementChunk => {
            let object = exact_object(
                value,
                &["replacement_id", "chunk_index", "raw_bytes", "chunk_sha256", "base64"],
            )
            .map_err(|_| EventLogError::InvalidFrame)?;
            let bytes = base64::decode(text(field(object, "base64")?)?).map_err(|_| EventLogError::InvalidFrame)?;
            let chunk = StateReplacementChunk {
                replacement_id: identifier(text(field(object, "replacement_id")?)?)?,
                chunk_index: counted(field(object, "chunk_index")?)?,
                bytes,
            };
            if frame_bytes_of(chunk.bytes.len())? != counted(field(object, "raw_bytes")?)?
                || chunk.digest() != digest(text(field(object, "chunk_sha256")?)?)?
            {
                return Err(EventLogError::InvalidReplacement);
            }
            Ok(Event::StateReplacementChunk(chunk))
        }
        Kind::StateReplacementCommitted => {
            let object = exact_object(value, &["replacement_id", "encoded_bytes", "sha256", "chunk_count"])
                .map_err(|_| EventLogError::InvalidFrame)?;
            Ok(Event::StateReplacementCommitted(StateReplacementCommitted {
                replacement_id: identifier(text(field(object, "replacement_id")?)?)?,
                encoded_bytes: counted(field(object, "encoded_bytes")?)?,
                digest: digest(text(field(object, "sha256")?)?)?,
                chunk_count: counted(field(object, "chunk_count")?)?,
            }))
        }
    }
}

fn parse_preferences(value: &Value) -> Result<DurableSessionPreferences, EventLogError> {
    crate::durable_state_codec::parse_preferences(value).map_err(|_| EventLogError::InvalidFrame)
}

fn workspace_root(value: &Value) -> Result<WorkspaceRoot, EventLogError> {
    let raw = text(value)?;
    validate_workspace_root(raw).map_err(|_| EventLogError::InvalidFrame)?;
    WorkspaceRoot::new(raw).ok_or(EventLogError::InvalidFrame)
}

fn field<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Value, EventLogError> {
    object.get(key).ok_or(EventLogError::InvalidFrame)
}

fn text(value: &Value) -> Result<&str, EventLogError> {
    value.as_str().ok_or(EventLogError::InvalidFrame)
}

fn integer(value: &Value) -> Result<i64, EventLogError> {
    value.as_i64().ok_or(EventLogError::InvalidFrame)
}

fn counted(value: &Value) -> Result<u64, EventLogError> {
    value.as_u64().ok_or(EventLogError::InvalidFrame)
}

fn flag(value: &Value) -> Result<bool, EventLogError> {
    value.as_bool().ok_or(EventLogError::InvalidFrame)
}

fn push_json_string(out: &mut String, value: &str) {
    push_value(out, &Value::String(value.to_owned()));
}

fn push_value(out: &mut String, value: &Value) {
    out.push_str(&value.to_string());
}

fn identifier(hex: &str) -> Result<EventIdentifier, EventLogError> {
    EventIdentifier::parse(hex).ok_or(EventLogError::InvalidFrame)
}

fn digest(hex: &str) -> Result<ContentHash, EventLogError> {
    parse_hex::<32>(hex)
        .map(ContentHash::from_bytes)
        .ok_or(EventLogError::InvalidFrame)
}

/// Reads bytes back from the only spelling this writes them in.
pub(crate) fn parse_hex<const BYTES: usize>(hex: &str) -> Option<[u8; BYTES]> {
    if hex.len() != BYTES * 2 {
        return None;
    }
    let spelled = hex.as_bytes();
    let mut bytes = [0u8; BYTES];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let high = hex_digit(spelled[index * 2])?;
        let low = hex_digit(spelled[index * 2 + 1])?;
        *byte = (high << 4) | low;
    }
    Some(bytes)
}

fn hex_digit(spelled: u8) -> Option<u8> {
    match spelled {
        b'0'..=b'9' => Some(spelled - b'0'),
        b'a'..=b'f' => Some(spelled - b'a' + 10),
        _ => None,
    }
}

fn frame_bytes(frame: &str) -> Result<u64, EventLogError> {
    frame_bytes_of(frame.len())
}

fn frame_bytes_of(length: usize) -> Result<u64, EventLogError> {
    u64::try_from(length).map_err(|_| EventLogError::FrameTooLarge)
}

fn advanced(seq: NonZeroU64, by: u64) -> Result<NonZeroU64, EventLogError> {
    seq.checked_add(by).ok_or(EventLogError::InvalidReplacement)
}

#[cfg(test)]
#[path = "event_log_tests.rs"]
mod tests;
