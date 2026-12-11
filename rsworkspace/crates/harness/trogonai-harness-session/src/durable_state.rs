//! What a session is, once everything written down about it has been read back.

use std::num::{NonZeroU64, NonZeroUsize};

use trogonai_harness_permissions::session_state::{
    LEGACY_SCHEMA_VERSION, SCHEMA_VERSION, SessionPermissions, validate_schema,
};
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::history::{HistoryTurn, InterruptedHistoryTurn, InterruptedTerminalReason};
use trogonai_harness_types::{
    ContentHash, ExecutionMemory, ModelId, ModelRecoveryAction, ModelRecoveryCause, SessionId, UnixMillis, UserTurn,
    WorkId,
};

use crate::context_history::{ContextHistoryError, prepare_compacted_history, raw_history_turn_count};
use crate::durable::{DurableBytes, validate_model};
use crate::layout::WorkspaceRoot;
use crate::stored_session::SessionFormatError;
use crate::turn_authority::TurnAuthority;

/// How the model is being asked to answer, as the session records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableSessionPreferences {
    /// The model the next turn goes to.
    pub model: ModelId,
    /// How hard it is being asked to think.
    pub effort: ReasoningEffort,
    /// Whether the fast route was asked for.
    pub fast_mode: bool,
    /// Explicit premium latency preference.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
    /// The provider the session was moved to, when it was moved.
    ///
    /// Absent until a provider is chosen for the session itself: the session
    /// then runs on whatever provider the process resuming it starts with.
    ///
    /// Boxed: a provider's inline identity is larger than everything else
    /// here, and most sessions record none.
    pub provider: Option<Box<trogonai_harness_types::ProviderId>>,
}

impl DurableSessionPreferences {
    /// The preferences a session starts with, given the model it starts on.
    #[must_use]
    pub fn new(model: ModelId) -> Self {
        Self {
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model,
            effort: ReasoningEffort::default(),
            fast_mode: false,
            provider: None,
        }
    }
}

/// What is known about the tool call a cut-off turn had in flight.
///
/// The distinction is the whole reason a checkpoint is kept rather than the
/// turn being replayed: a call that provably never ran can be retried, and one
/// that may have run cannot be, because running it twice is a side effect
/// nobody asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecoveryToolState {
    /// The turn had no tool call in flight.
    #[default]
    None,
    /// The call was never handed to the provider.
    ProvenUnexecuted,
    /// The call ran and its result was recorded.
    Confirmed,
    /// The call may or may not have run.
    Uncertain,
}

impl RecoveryToolState {
    /// The name this is written under in a session file.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ProvenUnexecuted => "proven_unexecuted",
            Self::Confirmed => "confirmed",
            Self::Uncertain => "uncertain",
        }
    }

    /// What a session file named, if it named one of these.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "none" => Some(Self::None),
            "proven_unexecuted" => Some(Self::ProvenUnexecuted),
            "confirmed" => Some(Self::Confirmed),
            "uncertain" => Some(Self::Uncertain),
            _ => None,
        }
    }
}

/// How many times a turn may still be sent to a provider.
///
/// They are one value here, so the states that check would have refused cannot be built: a
/// maximum of zero, more consumed than allowed, and a reservation held out when there is no
/// attempt left to spend it on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderAttempts {
    max: NonZeroUsize,
    consumed: usize,
    outstanding_reservation: bool,
}

impl ProviderAttempts {
    /// A budget nothing has been spent from yet.
    #[must_use]
    pub const fn new(max: NonZeroUsize) -> Self {
        Self {
            max,
            consumed: 0,
            outstanding_reservation: false,
        }
    }

    /// A budget as it was written down, or `None` if it contradicts itself.
    #[must_use]
    pub const fn restored(max: NonZeroUsize, consumed: usize, outstanding_reservation: bool) -> Option<Self> {
        if consumed > max.get() || (outstanding_reservation && consumed >= max.get()) {
            return None;
        }
        Some(Self {
            max,
            consumed,
            outstanding_reservation,
        })
    }

    /// The most attempts this turn may spend.
    #[must_use]
    pub const fn max(self) -> NonZeroUsize {
        self.max
    }

    /// How many have been spent.
    #[must_use]
    pub const fn consumed(self) -> usize {
        self.consumed
    }

    /// Whether an attempt is held out for a send already under way.
    #[must_use]
    pub const fn outstanding_reservation(self) -> bool {
        self.outstanding_reservation
    }

    /// How many attempts are left.
    #[must_use]
    pub const fn remaining(self) -> usize {
        self.max.get() - self.consumed
    }
}

/// Whether a cut-off turn may still be resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryCheckpointDisposition {
    /// The turn may be taken up again with host authority.
    Continuable,
    /// The route is kept only as history; nothing may resume through it.
    HistoryOnly,
}

impl RecoveryCheckpointDisposition {
    /// The name this goes by on disk.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Continuable => "continuable",
            Self::HistoryOnly => "history_only",
        }
    }
}

/// A turn that was cut off, kept so it can be taken up again.
///
/// Nothing here is ever shown to the model as history. It is control state: a
/// resumed checkpoint has to be granted authority by the host before anything
/// is sent, because the machine it is being resumed on may not be the machine
/// that wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryCheckpoint {
    /// Whether this checkpoint may still be resumed.
    pub disposition: RecoveryCheckpointDisposition,
    /// Which turn was in flight.
    pub turn_id: NonZeroU64,
    /// What the user had asked.
    pub user: UserTurn,
    /// What the model had said, as far as it got.
    pub assistant_source: DurableBytes,
    /// What the turn had already done to the workspace.
    pub execution: ExecutionMemory,
    /// Why the turn stopped.
    pub cause: ModelRecoveryCause,
    /// What the runtime decided to do about it.
    pub action: ModelRecoveryAction,
    /// What is known about the tool call that was in flight.
    pub tool_state: RecoveryToolState,
    /// The provider, model, and credential the turn was routed through.
    pub authority: TurnAuthority,
    /// Whether the fast route was asked for.
    pub requested_fast_mode: bool,
    /// Whether the fast route was the one taken.
    pub fast_mode: bool,
    /// What is left of this turn's provider budget.
    pub attempts: ProviderAttempts,
}

impl RecoveryCheckpoint {
    /// The model the turn was routed to.
    #[must_use]
    pub fn route_model(&self) -> &trogonai_harness_types::ModelId {
        &self.authority.model
    }
}

impl RecoveryCheckpoint {
    /// The user turn and uncommitted response suffix this checkpoint borrows.
    ///
    /// Nothing else the checkpoint remembers travels with it: this is the history
    /// shape a resumed run replays before it asks the host for authority again.
    #[must_use]
    pub fn interrupted_turn(&self) -> HistoryTurn {
        let assistant = self.assistant_source.as_str().filter(|text| !text.is_empty());
        HistoryTurn::from(InterruptedHistoryTurn {
            definition: None,
            user: self.user.clone(),
            assistant: assistant.map(str::to_owned),
            tool_call: None,
            completed_tool_names: Vec::new(),
            execution: self.execution.clone(),
            cancelled_command: None,
            terminal_reason: InterruptedTerminalReason::Failed,
            cancellation_origin: trogonai_harness_types::CancellationOrigin::Turn,
        })
    }

    /// The turn a new prompt leaves in history in place of this checkpoint.
    ///
    /// A person who answers an interrupted session with something new has
    /// chosen not to continue it, but what they asked and what the turn did
    /// still happened: dropping them would leave the model, and the log,
    /// without the request a later turn may refer to or the work it started.
    ///
    /// A call that was running when the session stopped is answered as
    /// possibly executed, so the model sees the call and knows not to assume
    /// either outcome. Text the model had only partly streamed is left out: an
    /// interrupted turn's assistant text is shown to the model as its own words,
    /// history has no entry the model is not shown, and that text was kept only
    /// so a continuation could pick up where it stopped, which a new prompt
    /// gives up.
    #[must_use]
    pub fn superseded_turn(&self) -> HistoryTurn {
        let mut execution = self.execution.clone();
        crate::turn::answer_interrupted_calls(&mut execution);
        HistoryTurn::from(InterruptedHistoryTurn {
            definition: None,
            user: self.user.clone(),
            assistant: None,
            tool_call: None,
            completed_tool_names: Vec::new(),
            execution,
            cancelled_command: None,
            terminal_reason: InterruptedTerminalReason::Failed,
            cancellation_origin: trogonai_harness_types::CancellationOrigin::Turn,
        })
    }
}

/// Every turn of a session, and where the model's own view of it begins.
///
/// A compaction does not delete turns: it leaves them in place and moves the start of what the
/// model is shown. They are one value here, so an index past the end cannot be built.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DurableHistory {
    turns: Vec<HistoryTurn>,
    context_start: usize,
}

impl DurableHistory {
    /// Every turn, with the model shown all of them.
    #[must_use]
    pub fn new(turns: Vec<HistoryTurn>) -> Self {
        Self {
            turns,
            context_start: 0,
        }
    }

    /// History as it was written down, or `None` if the start is past the end.
    #[must_use]
    pub fn restored(turns: Vec<HistoryTurn>, context_start: usize) -> Option<Self> {
        if context_start > turns.len() {
            return None;
        }
        Some(Self { turns, context_start })
    }

    /// Every turn the session has, oldest first.
    #[must_use]
    pub fn turns(&self) -> &[HistoryTurn] {
        &self.turns
    }

    /// Every turn, for changing what one of them records about itself.
    ///
    /// The turns can be rewritten but not added to or dropped, because how many
    /// there are is what decides which of them the model is shown.
    pub fn turns_mut(&mut self) -> &mut [HistoryTurn] {
        &mut self.turns
    }

    /// The turns the model is shown.
    #[must_use]
    pub fn context(&self) -> &[HistoryTurn] {
        &self.turns[self.context_start..]
    }

    /// Where the model's view begins.
    #[must_use]
    pub const fn context_start(&self) -> usize {
        self.context_start
    }

    /// How many turns there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.turns.len()
    }

    /// Whether the session has no turns.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Records another turn.
    pub fn push(&mut self, turn: HistoryTurn) {
        self.turns.push(turn);
    }

    /// Moves the start of what the model is shown.
    ///
    /// Answers `false`, and moves nothing, for a start past the last turn.
    pub fn start_context_at(&mut self, start: usize) -> bool {
        if start > self.turns.len() {
            return false;
        }
        self.context_start = start;
        true
    }

    /// Folds the model's view into `summary`: records the turn still being
    /// answered, if any, then the summary and the turns `cut` keeps, and starts
    /// the model's view at the summary. Every earlier turn stays on record.
    ///
    /// # Errors
    ///
    /// Returns [`ContextHistoryError::InvalidContextHistoryStart`], changing
    /// nothing, when `cut` names turns or steps the view does not have.
    pub fn compact(
        &mut self,
        summary: trogonai_harness_types::history::CompactedSummaryHistoryTurn,
        active_prefix: Option<trogonai_harness_types::history::AssistantHistoryTurn>,
        cut: Option<trogonai_harness_types::history::ContextHistoryCut>,
    ) -> Result<(), ContextHistoryError> {
        let prefix = active_prefix.map(|prefix| HistoryTurn::Assistant(Box::new(prefix)));
        let compacted = match cut {
            Some(cut) => {
                let mut view = self.context().to_vec();
                view.extend(prefix.clone());
                let raw = raw_history_turn_count(&view);
                if cut.turns > raw || (cut.turns == raw && (cut.tool_steps != 0 || cut.steering != 0)) {
                    return Err(ContextHistoryError::InvalidContextHistoryStart);
                }
                prepare_compacted_history(&view, summary, cut)?
            }
            None => vec![HistoryTurn::CompactedSummary(summary)],
        };
        self.turns.extend(prefix);
        self.context_start = self.turns.len();
        self.turns.extend(compacted);
        Ok(())
    }

    /// Every turn, released from the history.
    #[must_use]
    pub fn into_turns(self) -> Vec<HistoryTurn> {
        self.turns
    }
}

/// Authoritative component payloads, with explicit missing-image tombstones.
pub type ComponentImageAvailability = std::collections::BTreeMap<String, Option<Vec<u8>>>;

/// A whole session, as the thing that stores it holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct DurableSessionState {
    /// Component image payloads published with the conversation archive.
    pub component_images: ComponentImageAvailability,
    /// What the session is called.
    pub id: SessionId,
    /// The project it was started in.
    pub origin_workspace_root: WorkspaceRoot,
    /// The project it is being continued in.
    pub workspace_root: WorkspaceRoot,
    /// When it was started.
    pub created_at: UnixMillis,
    /// When it was last written.
    pub updated_at: UnixMillis,
    /// The language it is being held in.
    pub conversation_language: ConversationLanguage,
    /// How the model is being asked to answer.
    pub preferences: DurableSessionPreferences,
    /// Every turn, and where the model's view of them begins.
    pub history: DurableHistory,
    /// Everything the session has sent, in tokens.
    pub total_input_tokens: u64,
    /// Everything it has been sent back, in tokens.
    pub total_output_tokens: u64,
    /// Provider replies durably accepted, independent of history publication.
    pub reply_usage: crate::reply_usage::ReplyUsageState,
    /// The task contract the session is held to, its baseline and the claims spent.
    pub task_contract: crate::task_contract::TaskContractState,
    /// The transcript the last accepted, hook-replaced model call was sent.
    pub adopted_transcript: crate::adopted_transcript::AdoptedTranscriptState,
    /// What a person has agreed to for the rest of the session.
    pub permission_state: SessionPermissions,
    /// The last ordinary turn tied to durable work a manager owns.
    ///
    /// A control-only marker, never part of what the model is shown.
    pub last_subagent_work_id: Option<WorkId>,
    /// True only for a parent-owned subagent session.
    pub subagent_child: bool,
    /// The turn that was cut off, when one was.
    pub recovery_checkpoint: Option<RecoveryCheckpoint>,
}

impl DurableSessionState {
    /// Attachments referenced by committed history and the unfinished prompt.
    pub fn image_attachments(&self) -> impl DoubleEndedIterator<Item = &trogonai_harness_types::ImageAttachment> {
        self.history
            .turns()
            .iter()
            .filter_map(|turn| turn.user())
            .flat_map(|user| &user.images)
            .chain(
                self.recovery_checkpoint
                    .iter()
                    .flat_map(|checkpoint| &checkpoint.user.images),
            )
    }

    /// A session with nothing in it yet.
    #[must_use]
    pub fn new(
        id: SessionId,
        workspace_root: WorkspaceRoot,
        created_at: UnixMillis,
        preferences: DurableSessionPreferences,
    ) -> Self {
        Self {
            component_images: Default::default(),
            id,
            origin_workspace_root: workspace_root.clone(),
            workspace_root,
            created_at,
            updated_at: created_at,
            conversation_language: ConversationLanguage::default(),
            preferences,
            history: DurableHistory::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            reply_usage: Default::default(),
            task_contract: Default::default(),
            adopted_transcript: Default::default(),
            permission_state: SessionPermissions::new(),
            last_subagent_work_id: None,
            subagent_child: false,
            recovery_checkpoint: None,
        }
    }

    /// Moves a legacy route checkpoint into history and drops resumable authority.
    ///
    /// Returns `true` when a history-only checkpoint was archived, and `false`
    /// when there was nothing to archive or the checkpoint may still be resumed.
    pub fn archive_legacy_recovery(&mut self) -> bool {
        let Some(checkpoint) = self.recovery_checkpoint.take() else {
            return false;
        };
        if checkpoint.disposition != RecoveryCheckpointDisposition::HistoryOnly {
            self.recovery_checkpoint = Some(checkpoint);
            return false;
        }
        self.history.push(checkpoint.interrupted_turn());
        true
    }

    /// Checks what the types cannot.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] for a moment before the epoch,
    /// a model name that could not be sent or shown as it is spelled, or a
    /// ledger that contradicts itself.
    pub fn validate(&self) -> Result<(), SessionFormatError> {
        if self.created_at.as_millis() < 0 || self.updated_at.as_millis() < 0 {
            return Err(SessionFormatError::Malformed);
        }
        validate_model(self.preferences.model.as_str())?;
        if let Some(checkpoint) = &self.recovery_checkpoint {
            validate_model(checkpoint.authority.model.as_str())?;
        }
        Ok(())
    }

    /// Checks what [`Self::validate`] does, and permission schema 1 without migration.
    ///
    /// # Errors
    ///
    /// Returns [`SessionFormatError::Malformed`] for the same faults as
    /// [`Self::validate`], or for permission rules that do not match the schema
    /// version stored on disk.
    pub fn validate_legacy(&self) -> Result<(), SessionFormatError> {
        self.validate()?;
        let expected = if self.permission_state.schema_version() == LEGACY_SCHEMA_VERSION {
            LEGACY_SCHEMA_VERSION
        } else {
            SCHEMA_VERSION
        };
        validate_schema(&self.permission_state, expected).map_err(|_| SessionFormatError::Malformed)
    }
}

/// What reading a stored session may not exceed.
///
/// A record is read before anything about it is known, including whether the
/// machine that wrote it was trogonai. These bound what one file can make a reader
/// hold, so a corrupt or hostile length is refused rather than allocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    /// The most turns one session may hold.
    pub max_history_turns: usize,
    /// The most bytes any single stored value may hold.
    pub max_value_bytes: usize,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_history_turns: usize::MAX,
            max_value_bytes: usize::MAX / 2,
        }
    }
}

/// What a session was written as, for the writer to check against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeSummary {
    /// How many bytes were written.
    pub encoded_bytes: usize,
    /// The digest of those bytes.
    pub digest: ContentHash,
}

impl EncodeSummary {
    /// Measures what was written.
    #[must_use]
    pub fn of(encoded: &[u8]) -> Self {
        Self {
            encoded_bytes: encoded.len(),
            digest: ContentHash::of(encoded),
        }
    }
}

#[cfg(test)]
#[path = "durable_state_tests.rs"]
mod tests;
