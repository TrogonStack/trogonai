//! Portable session replay over acknowledged, host-owned opaque storage.
//!
//! Restoring a journal never dispatches calls or grants effect authority. Hosts
//! must submit resumed turns through the existing captured authority and tool
//! admission paths. This seam is independent of native session event logs.

mod bootstrap;
mod codec;
mod constants;
mod history;
mod images;
mod script;
mod state;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::external_work::{ExternalDelivery, ExternalDispatchTransition, ExternalReceipt, ExternalRegistration};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use trogonai_harness_host::journal::{
    JournalCursor, JournalId, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
};
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::memory::ImageUnavailableCause;
use trogonai_harness_types::{
    ModelId, PersistedToolResult, PersistedToolStatus, ToolCall, ToolCallId, ToolImage, ToolName,
};

pub use history::{HistoryReplacement, HistoryWitness};
pub use script::{
    ChangeEnding, MAX_SCRIPT_ANSWERS, RecordedAnswer, RecordedChange, RecordedStep, ScriptAnswer, ScriptChangeEnd,
    ScriptChangeStart, ScriptDivergence, ScriptRecord, ScriptStart,
};

pub use state::{AcceptedInput, InputDisposition, JournalState, OpenTurn};

use crate::constants::{BLOB_CONCURRENCY, IMAGES_NOT_KEPT_NOTICE, MAX_RESULT_IMAGE_BYTES};
pub use crate::constants::{MAX_EVENT_BYTES, MAX_INPUTS};

/// A durable input identity, distinct from a session or turn identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JournalInputId(JournalId);

impl JournalInputId {
    /// Validates an input identity using the journal namespace bounds.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        JournalId::new(value).map(Self)
    }

    /// The input identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A stable host turn identity preserved independently of its numeric position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JournalTurnId(JournalId);

impl JournalTurnId {
    /// Validates a stable host turn identity.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        JournalId::new(value).map(Self)
    }

    /// The stable host identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Where an accepted input is intended to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    /// Guidance for the current open turn.
    Steer,
    /// A prompt for a subsequent turn.
    FollowUp,
}

/// A caller operation identity retained as data, never permission authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct JournalOperationId(String);

impl JournalOperationId {
    /// Validates the existing typed operation contract.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        trogonai_harness_contracts::OperationId::new(value)
            .map(|id| Self(id.as_str().to_owned()))
            .map_err(|_| JournalStoreError::Invalid)
    }

    /// The caller-selected operation identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&trogonai_harness_contracts::OperationId> for JournalOperationId {
    fn from(id: &trogonai_harness_contracts::OperationId) -> Self {
        Self(id.as_str().to_owned())
    }
}

impl TryFrom<String> for JournalOperationId {
    type Error = JournalStoreError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<JournalOperationId> for String {
    fn from(value: JournalOperationId) -> Self {
        value.0
    }
}

/// An input that can be acknowledged only after its event is durable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalInput {
    /// Its durable deduplication identity.
    pub id: JournalInputId,
    /// Optional operation binding retained across steering replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<JournalOperationId>,
    /// Its destination.
    pub kind: InputKind,
    /// Its text, retained verbatim through placement or withdrawal.
    pub text: String,
}

/// A durable open-turn checkpoint and identities placed by that progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalProgress {
    /// The captured turn, including authority, images, and provider budget.
    pub checkpoint: RecoveryCheckpoint,
    /// Previously accepted inputs incorporated into this checkpoint.
    pub placed: Vec<JournalInputId>,
    /// Optional provider model annotation.
    pub model: Option<ModelId>,
    /// Stable host identity, set on the turn's first progress.
    pub turn_id: Option<JournalTurnId>,
}

/// An image kept beside the journal and named by the digest of its data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredImage {
    /// The digest of the image's base64 data.
    pub sha256: ImageDigest,
    /// The image media type.
    pub mime_type: String,
}

/// The lowercase hex SHA-256 digest of an image's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageDigest(ContentHash);

impl ImageDigest {
    fn of(image: &ToolImage) -> Self {
        Self(ContentHash::of(image.data.as_bytes()))
    }

    const fn content(&self) -> &ContentHash {
        &self.0
    }
}

impl TryFrom<String> for ImageDigest {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        ContentHash::parse(&value)
            .map(Self)
            .ok_or_else(|| "not a SHA-256 digest".to_owned())
    }
}

impl From<ImageDigest> for String {
    fn from(value: ImageDigest) -> Self {
        value.0.to_string()
    }
}

/// A finished call's result as the model sees it.
///
/// Images are named by digest in the stored event when the journal's store
/// keeps blobs; an event written without that carries them inline.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalToolResult {
    /// The announced call it answers.
    #[serde(rename = "id")]
    pub call: ToolCallId,
    /// The tool that ran.
    #[serde(rename = "name")]
    pub tool_name: ToolName,
    /// Whether it worked.
    pub status: PersistedToolStatus,
    /// The text the model is shown.
    pub output: String,
    /// The images the model is shown beside the text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ToolImage>,
    /// The images the stored event names instead of carrying.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stored_images: Vec<StoredImage>,
    #[serde(skip)]
    images_lost: Option<ImageUnavailableCause>,
}

impl PartialEq for JournalToolResult {
    fn eq(&self, other: &Self) -> bool {
        self.call == other.call
            && self.tool_name == other.tool_name
            && self.status == other.status
            && self.output == other.output
            && self.stored_images == other.stored_images
            && (!self.stored_images.is_empty() || self.images == other.images)
    }
}

impl Eq for JournalToolResult {}

impl JournalToolResult {
    /// A finished call's result. The journal decides on append how its images
    /// are kept.
    #[must_use]
    pub const fn new(
        call: ToolCallId,
        tool_name: ToolName,
        status: PersistedToolStatus,
        output: String,
        images: Vec<ToolImage>,
    ) -> Self {
        Self {
            call,
            tool_name,
            status,
            output,
            images,
            stored_images: Vec::new(),
            images_lost: None,
        }
    }

    /// The result as written: images a stored event names are not repeated.
    fn named(&self) -> Self {
        let mut named = self.clone();
        if !named.stored_images.is_empty() {
            named.images.clear();
        }
        named
    }

    /// Keeps only as many inline images as one event can carry and says in the
    /// text when some were left out.
    fn fitted(mut self) -> Self {
        let offered = self.images.len();
        let mut kept = Vec::with_capacity(offered);
        let mut bytes = 0_usize;
        for image in self.images {
            let size = image.data.len().saturating_add(image.mime_type.len());
            if bytes.saturating_add(size) > MAX_RESULT_IMAGE_BYTES {
                break;
            }
            bytes += size;
            kept.push(image);
        }
        if kept.len() < offered {
            self.output.push_str(IMAGES_NOT_KEPT_NOTICE);
        }
        self.images = kept;
        self
    }

    fn persisted(&self) -> PersistedToolResult {
        let mut result = PersistedToolResult::new(
            self.call.clone(),
            self.tool_name.clone(),
            self.status,
            self.output.clone(),
        );
        if let Some(cause) = self.images_lost {
            result.memory = result.memory.marking_images_unavailable_because(Some(cause));
        } else if !self.images.is_empty() {
            result.memory = result.memory.carrying(self.images.clone());
        }
        result
    }
}

/// A portable journal event payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEvent {
    /// Versioned subscription lifecycle, intake and exact application accounting.
    SubscriptionChanged(crate::external_subscription::SubscriptionChange),
    /// Retains claim-authorized dispatch evidence without changing the original request.
    ExternalDispatchChanged(ExternalDispatchTransition),
    /// Binds an external producer to an existing tool intent under host authority.
    ExternalOperationRegistered(ExternalRegistration),
    /// Durably accepts a producer completion without executing the turn.
    ExternalResultAccepted(ExternalDelivery),
    /// Applies one retained completion through the current worker claim.
    ExternalResultApplied(ExternalReceipt),
    /// A completed provider reply retained before subsequent effects.
    ReplyUsage(trogonai_harness_session::reply_usage::ReplyUsage),
    /// Ends the current turn and appends history.
    TurnCommitted(HistoryTurn),
    /// Stores recoverable progress before publishing it.
    TurnProgress(Box<JournalProgress>),
    /// Records intent before the caller admits and dispatches tool effects.
    ToolIntent(Vec<ToolCall>),
    /// Records an explicit rerun while preserving unresolved intent on restart.
    ToolRerun(ToolCallId),
    /// Records a finished call so a restart answers it without the next progress.
    ToolResult(JournalToolResult),
    /// A code-mode program under an announced call started, reading this time.
    ScriptStarted(ScriptStart),
    /// A code-mode program was given this answer, so a rerun can give it again.
    ScriptAnswered(ScriptAnswer),
    /// A code-mode program is about to change a file. Written before the change
    /// can take effect, so a restart knows it may have.
    ScriptChangeStarted(ScriptChangeStart),
    /// How a change a code-mode program started ended, and what it was told.
    ScriptChangeEnded(ScriptChangeEnd),
    /// A rerun of a code-mode program left what an earlier run recorded.
    ScriptDiverged(ScriptDivergence),
    /// Ends an open turn without adding history.
    TurnProgressCleared,
    /// Replaces committed history without discarding pending inputs.
    HistoryReplaced(Vec<HistoryTurn>),
    /// Replaces model context over an authenticated source projection.
    ContextCompacted(Box<HistoryReplacement>),
    /// Durably accepts an input.
    InputAccepted(JournalInput),
    /// Withdraws a pending input before placement.
    InputWithdrawn(JournalInputId),
    /// Preserves an open turn for handoff rather than ending it.
    TurnYielded,
}

/// Why journal replay or persistence failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JournalError {
    /// An event or snapshot names an unsupported format version.
    #[error("unsupported portable journal version")]
    UnsupportedVersion,
    /// Sequence, turn, or snapshot-tail positions disagree.
    #[error("invalid portable journal order")]
    Order,
    /// An event or snapshot violates the replay contract.
    #[error("invalid portable journal event")]
    Invalid,
    /// An event, history, input set, or load exceeds protocol bounds.
    #[error("portable journal too large")]
    TooLarge,
    /// An append or checkpoint did not finish with a valid acknowledgement.
    #[error("portable journal must be reopened")]
    Poisoned,
    /// The store could not confirm an append it may have stored, so the event
    /// may be durable. The journal must be reopened to learn which.
    #[error("portable journal write was not acknowledged and may have been stored")]
    Unacknowledged,
    /// The open turn has a tool call with no result, so a new prompt cannot
    /// start until the turn is resumed or the call is rerun.
    #[error("open turn has an unresolved tool call `{0}`; resume the turn or rerun the call first")]
    UnresolvedToolCall(ToolCallId),
    /// The host rejected or failed the operation.
    #[error(transparent)]
    Store(#[from] JournalStoreError),
}

impl JournalError {
    /// Whether the failed write may still have been stored, so sending it
    /// again may repeat it.
    #[must_use]
    pub const fn outcome_unknown(&self) -> bool {
        matches!(self, Self::Unacknowledged)
    }
}

/// A serialized journal owner. Failed or cancelled writes poison this owner.
pub struct Journal {
    store: Arc<dyn JournalStore>,
    id: JournalId,
    cursor: JournalCursor,
    state: JournalState,
    poisoned: bool,
    /// Turn blobs known to be durable: acknowledged by this owner, or named by
    /// the acknowledged snapshot it opened, which is written only after its blobs.
    /// Unlike `digests` it survives a history rewrite, so turns a rewrite
    /// keeps are not uploaded again.
    stored_turns: HashSet<ContentHash>,
    digests: DigestCache,
}

/// Digests of the history prefix last snapshotted by reference, in order, and
/// the history rewrite count they describe.
#[derive(Default)]
struct DigestCache {
    rewrites: u64,
    turns: Vec<ContentHash>,
}

impl DigestCache {
    /// The cached prefix, emptied first when history was rewritten since it was
    /// taken, whether by an append or by replay on open.
    fn current(&mut self, state: &JournalState) -> &[ContentHash] {
        let rewrites = state.history_rewrites.count();
        if self.rewrites != rewrites {
            *self = Self {
                rewrites,
                turns: Vec::new(),
            };
        }
        &self.turns
    }
}

impl Journal {
    /// Loads and validates a bounded complete snapshot-tail without effects.
    pub async fn open(store: Arc<dyn JournalStore>, id: JournalId) -> Result<Self, JournalError> {
        Self::open_knowing(store, id, &JournalState::default()).await
    }

    async fn open_knowing(
        store: Arc<dyn JournalStore>,
        id: JournalId,
        known: &JournalState,
    ) -> Result<Self, JournalError> {
        let bounds = LoadBounds::default();
        let load = store.load(&id, bounds).await?;
        let bytes = load
            .events
            .iter()
            .try_fold(load.snapshot.as_ref().map_or(0, Vec::len), |sum, event| {
                sum.checked_add(event.len())
            })
            .ok_or(JournalError::TooLarge)?;
        if bytes > bounds.bytes() || load.events.len() > bounds.events() {
            return Err(JournalError::TooLarge);
        }
        let snapshot = load.snapshot.as_deref().map(codec::parse_snapshot).transpose()?;
        let events = load
            .events
            .into_iter()
            .map(|bytes| codec::ParsedEvent::parse(&bytes))
            .collect::<Result<Vec<_>, _>>()?;
        // Every blob the snapshot and the tail name, fetched in one pass.
        let mut named: Vec<ContentHash> = events
            .iter()
            .flat_map(|event| event.digests().iter().copied())
            .collect();
        if let Some(codec::ParsedSnapshot::Reference(manifest)) = &snapshot {
            named.extend(manifest.digests());
        }
        let blobs = fetch_turns(store.as_ref(), &id, &named).await?;
        let blob = |digest: &ContentHash| blobs.get(digest).map(Vec::as_slice);
        // Named by acknowledged records, which are written only after their blobs.
        let stored_turns: HashSet<_> = named.into_iter().collect();
        let mut digests = DigestCache::default();
        let mut state = match snapshot {
            None => JournalState::default(),
            Some(codec::ParsedSnapshot::Inline(state)) => *state,
            Some(codec::ParsedSnapshot::Reference(manifest)) => {
                let turns = manifest.digests().to_vec();
                let state = manifest.decode(blob)?;
                // The digests describe the decoded snapshot, whose rewrite count
                // starts at zero; replaying the tail may rewrite it.
                digests = DigestCache { rewrites: 0, turns };
                state
            }
        };
        for event in events {
            let (sequence, turn, event, images) = event.decode(blob)?;
            if state.sequence.successor()? != sequence || state.turn != turn {
                return Err(JournalError::Order);
            }
            let previous = state.clone_without_history();
            state.apply(&event)?;
            state.apply_image_event(&previous, &event, images)?;
            state.sequence = sequence;
        }
        codec::validate_state(&state)?;
        if state.sequence != load.cursor.sequence {
            return Err(JournalError::Order);
        }
        restore_images(store.as_ref(), &id, &mut state, known).await?;
        Ok(Self {
            store,
            id,
            cursor: load.cursor,
            state,
            poisoned: false,
            stored_turns,
            digests,
        })
    }

    /// The acknowledged replay state. It grants no effect authority.
    #[must_use]
    pub const fn state(&self) -> &JournalState {
        &self.state
    }

    /// Whether an unacknowledged write or known fence requires reopening.
    #[must_use]
    pub const fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Stops further writes when the host reports that this writer is fenced.
    pub fn fence(&mut self) {
        self.poisoned = true;
    }

    /// Incorporates independently accepted queue inputs without replacing execution progress.
    pub async fn merge_inputs(&mut self) -> Result<(), JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        let latest = Self::open_knowing(self.store.clone(), self.id.clone(), &self.state).await?;
        self.validate_input_extension(&latest)?;
        *self = latest;
        Ok(())
    }

    fn validate_input_extension(&mut self, latest: &Self) -> Result<(), JournalError> {
        if latest.cursor.epoch != self.cursor.epoch {
            self.fence();
            return Err(JournalStoreError::Fenced.into());
        }
        let Some(external_events) = self.state.external_intake_extension_events(&latest.state) else {
            self.fence();
            return Err(JournalError::Order);
        };
        if latest.state.turn != self.state.turn
            || latest.state.history != self.state.history
            || latest.state.history_images != self.state.history_images
            || latest.state.context_start != self.state.context_start
            || latest.state.projections != self.state.projections
            || latest.state.reply_usage != self.state.reply_usage
            || latest.state.open != self.state.open
            || latest.state.last_turn_id != self.state.last_turn_id
            || !latest.state.inputs.starts_with(&self.state.inputs)
            || latest.cursor.sequence.get().checked_sub(self.cursor.sequence.get())
                != Some((latest.state.inputs.len().saturating_sub(self.state.inputs.len())) as u64 + external_events)
            || latest.state.inputs[self.state.inputs.len().min(latest.state.inputs.len())..]
                .iter()
                .any(|input| {
                    input.disposition != InputDisposition::Pending
                        || input.input.kind != InputKind::FollowUp
                        || input.turn != self.state.turn
                })
        {
            self.fence();
            return Err(JournalError::Order);
        }
        Ok(())
    }

    /// Rebases a claimed writer over concurrent input intake with bounded retries.
    /// Uncertain acknowledgements still poison the owner and require explicit reopening.
    pub async fn append_merging_inputs(&mut self, event: JournalEvent) -> Result<JournalCursor, JournalError> {
        self.merge_inputs().await?;
        for _ in 0..4 {
            match self.append(event.clone()).await {
                Err(JournalError::Store(JournalStoreError::Fenced | JournalStoreError::ConflictingAppend)) => {
                    let latest = Self::open_knowing(self.store.clone(), self.id.clone(), &self.state).await?;
                    self.validate_input_extension(&latest)?;
                    if latest.cursor.sequence <= self.cursor.sequence {
                        return Err(JournalStoreError::Fenced.into());
                    }
                    *self = latest;
                }
                result => return result,
            }
        }
        self.fence();
        Err(JournalStoreError::Fenced.into())
    }

    /// Validates and durably appends before exposing the new state or receipt.
    /// A tool intent receipt is a persistence barrier, not tool admission.
    pub async fn append(&mut self, event: JournalEvent) -> Result<JournalCursor, JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        let event = match event {
            JournalEvent::ToolResult(result) => JournalEvent::ToolResult(self.keep_images(result).await),
            event => event,
        };
        let images = self.prepare_event_images(&event).await?;
        let event = codec::durable_form(&event);
        let expected_receipt = self.cursor.successor()?;
        let bytes = self.event_bytes(expected_receipt.sequence, &event, &images).await?;
        let mut change = Change::begin(&mut self.state);
        let replaced = change.state.apply_replacing(&event)?;
        change.replaced(replaced);
        change
            .state
            .apply_image_event(&change.saved, &event, (!images.is_empty()).then_some(images))?;
        restore_images(self.store.as_ref(), &self.id, change.state, &change.saved).await?;
        change.state.sequence = expected_receipt.sequence;
        codec::validate_state(change.state)?;
        self.poisoned = true;
        let receipt = self
            .store
            .append(&self.id, self.cursor, &bytes)
            .await
            .map_err(|error| match error {
                JournalStoreError::Unavailable => JournalError::Unacknowledged,
                error => error.into(),
            })?;
        if receipt != expected_receipt {
            return Err(JournalError::Order);
        }
        change.commit();
        self.cursor = receipt;
        self.poisoned = false;
        Ok(receipt)
    }

    /// The event's bytes. A history replacement larger than the store's record
    /// size, or written once the session already has turn blobs, names its turns
    /// as blobs, stored first; other events are always inline.
    async fn event_bytes(
        &mut self,
        sequence: JournalSequence,
        event: &JournalEvent,
        images: &images::EventImages,
    ) -> Result<Vec<u8>, JournalError> {
        if !matches!(event, JournalEvent::HistoryReplaced(_)) {
            return codec::encode_event_with_images(sequence, self.state.turn, event, images);
        }
        // Once turns are blobs they stay blobs, so a rewrite does not encode the
        // whole history inline first only to discard it.
        let inline = if self.stored_turns.is_empty() {
            match codec::encode_event_with_images(sequence, self.state.turn, event, images) {
                Ok(bytes) if bytes.len() <= self.store.max_record_bytes() => return Ok(bytes),
                Err(error) if error != JournalError::TooLarge => return Err(error),
                inline => Some(inline),
            }
        } else {
            None
        };
        let reference = codec::encode_history_replaced_by_reference(sequence, self.state.turn, event, images)?;
        match store_turns(self.store.as_ref(), &self.id, &mut self.stored_turns, &reference.blobs).await {
            Ok(()) => Ok(reference.bytes),
            Err(JournalStoreError::BlobsUnsupported) => {
                inline.unwrap_or(Err(JournalStoreError::BlobsUnsupported.into()))
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn prepare_event_images(&self, event: &JournalEvent) -> Result<images::EventImages, JournalError> {
        let open: Vec<_> = self
            .state
            .open
            .iter()
            .flat_map(|open| open.results.iter().chain(&open.images))
            .map(JournalToolResult::named)
            .collect();
        let mut bytes = 0;
        match event {
            JournalEvent::TurnProgress(progress) => Ok(vec![
                self.keep_execution_images(&progress.checkpoint.execution, &open, &mut bytes)
                    .await?,
            ]),
            JournalEvent::TurnCommitted(turn) => Ok(vec![match turn.execution() {
                Some(execution) => self.keep_execution_images(execution, &open, &mut bytes).await?,
                None => Vec::new(),
            }]),
            JournalEvent::HistoryReplaced(history) => {
                let known: Vec<_> = self.state.image_evidence().map(JournalToolResult::named).collect();
                let mut retained = Vec::with_capacity(history.len());
                for turn in history {
                    retained.push(match turn.execution() {
                        Some(execution) => self.keep_execution_images(execution, &known, &mut bytes).await?,
                        None => Vec::new(),
                    });
                }
                Ok(retained)
            }
            _ => Ok(Vec::new()),
        }
    }

    async fn keep_execution_images(
        &self,
        execution: &trogonai_harness_types::ExecutionMemory,
        known: &[JournalToolResult],
        bytes: &mut usize,
    ) -> Result<Vec<JournalToolResult>, JournalError> {
        let mut retained = Vec::new();
        for result in execution.tool_steps.iter().flat_map(|step| &step.tool_results) {
            let mut matching = known.iter().filter(|record| {
                images::same_result(record, result)
                    && (!record.stored_images.is_empty() || !record.images.is_empty())
                    && (result.memory.images().is_empty() || images::same_images(record, result.memory.images()))
            });
            if let Some(record) = matching.next() {
                if matching.any(|other| other != record) {
                    return Err(JournalError::Invalid);
                }
                charge_images(bytes, &record.images)?;
                retained.push(record.named());
            } else if !result.memory.images().is_empty() {
                if known.iter().any(|record| {
                    images::same_result(record, result)
                        && (!record.stored_images.is_empty() || !record.images.is_empty())
                }) {
                    return Err(JournalError::Invalid);
                }
                let record = self
                    .keep_images(JournalToolResult::new(
                        result.call.clone(),
                        result.tool_name.clone(),
                        result.status,
                        result.output.clone(),
                        result.memory.images().to_vec(),
                    ))
                    .await;
                if record.output != result.output {
                    return Err(JournalError::TooLarge);
                }
                charge_images(bytes, &record.images)?;
                retained.push(record.named());
            }
        }
        Ok(retained)
    }

    /// Stores a result's images beside the journal so its event can name them,
    /// or, when the store keeps no blobs, keeps what one event can carry.
    async fn keep_images(&self, mut result: JournalToolResult) -> JournalToolResult {
        if result.images.is_empty() || !result.stored_images.is_empty() {
            return result;
        }
        let mut named = Vec::with_capacity(result.images.len());
        for image in &result.images {
            let digest = ImageDigest::of(image);
            if self
                .store
                .put_blob(&self.id, digest.content(), image.data.as_bytes())
                .await
                .is_err()
            {
                return result.fitted();
            }
            named.push(StoredImage {
                sha256: digest,
                mime_type: image.mime_type.clone(),
            });
        }
        result.stored_images = named;
        result
    }

    /// Compacts the acknowledged prefix, preserving open turns and every input.
    pub async fn snapshot(&mut self) -> Result<(), JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        let bytes = self.snapshot_bytes().await?;
        self.poisoned = true;
        self.store.checkpoint(&self.id, self.cursor, &bytes).await?;
        self.poisoned = false;
        Ok(())
    }

    /// The inline snapshot when it is small, otherwise a manifest written after
    /// every turn blob it names is acknowledged. A store without blobs keeps the
    /// inline form and its [`MAX_EVENT_BYTES`] bound.
    async fn snapshot_bytes(&mut self) -> Result<Vec<u8>, JournalError> {
        let known = self.digests.current(&self.state);
        // Once turns are blobs they stay blobs, so a checkpoint does not encode
        // the whole history inline first. Until then the inline result is also
        // the fallback for a store that turns out to keep no blobs.
        let fallback = if self.stored_turns.is_empty() {
            match codec::encode_snapshot(&self.state) {
                Ok(bytes) if bytes.len() <= self.store.max_record_bytes() => return Ok(bytes),
                Err(error) if error != JournalError::TooLarge => return Err(error),
                inline => Some(inline),
            }
        } else {
            None
        };
        let reference = codec::encode_snapshot_by_reference(&self.state, known)?;
        match store_turns(self.store.as_ref(), &self.id, &mut self.stored_turns, &reference.blobs).await {
            Ok(()) => {}
            Err(JournalStoreError::BlobsUnsupported) => {
                return fallback.unwrap_or(Err(JournalStoreError::BlobsUnsupported.into()));
            }
            // Nothing was checkpointed: the owner stays usable and may retry.
            Err(error) => return Err(error.into()),
        }
        self.digests
            .turns
            .extend(reference.blobs.iter().map(|(digest, _)| *digest));
        Ok(reference.bytes)
    }
}

/// An event applied to the state in place, undone unless committed. On an error,
/// and when the append future is dropped mid-write, the acknowledged state comes
/// back: everything but history from a light copy, and history by truncating
/// what an append added, or from what a rewrite handed back.
struct Change<'a> {
    state: &'a mut JournalState,
    saved: JournalState,
    undo: Option<HistoryUndo>,
}

enum HistoryUndo {
    Truncate(usize),
    Restore(Vec<HistoryTurn>),
}

impl<'a> Change<'a> {
    fn begin(state: &'a mut JournalState) -> Self {
        Self {
            saved: state.clone_without_history(),
            undo: Some(HistoryUndo::Truncate(state.history.len())),
            state,
        }
    }

    /// Records what [`JournalState::apply_replacing`] handed back.
    fn replaced(&mut self, previous: Option<Vec<HistoryTurn>>) {
        match previous {
            Some(previous) => self.undo = Some(HistoryUndo::Restore(previous)),
            // A rewrite that handed nothing back could not be undone by truncation.
            None => debug_assert_eq!(self.state.history_rewrites.count(), self.saved.history_rewrites.count()),
        }
    }

    fn commit(mut self) {
        self.undo = None;
    }
}

impl Drop for Change<'_> {
    fn drop(&mut self) {
        let Some(undo) = self.undo.take() else {
            return;
        };
        let mut history = std::mem::take(&mut self.state.history);
        match undo {
            HistoryUndo::Truncate(len) => history.truncate(len),
            HistoryUndo::Restore(previous) => history = previous,
        }
        *self.state = std::mem::take(&mut self.saved);
        self.state.history = history;
    }
}

/// Stores the turn blobs not known to be durable, each digest once, recording
/// every acknowledged one even when another fails.
async fn store_turns(
    store: &dyn JournalStore,
    id: &JournalId,
    stored: &mut HashSet<ContentHash>,
    blobs: &[codec::TurnBlob],
) -> Result<(), JournalStoreError> {
    let pending: HashMap<_, _> = blobs
        .iter()
        .filter(|(digest, _)| !stored.contains(digest))
        .map(|(digest, bytes)| (*digest, bytes.as_slice()))
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    // A named future rather than a closure over borrowed arguments keeps the
    // append future `Send` for callers that need it.
    let mut pending = pending.into_iter();
    let mut running = futures_util::stream::FuturesUnordered::new();
    let mut failure = None;
    loop {
        while running.len() < BLOB_CONCURRENCY {
            let Some((digest, bytes)) = pending.next() else {
                break;
            };
            running.push(put_turn(store, id, digest, bytes));
        }
        let Some((digest, result)) = running.next().await else {
            break;
        };
        match result {
            Ok(()) => {
                stored.insert(digest);
            }
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

async fn put_turn(
    store: &dyn JournalStore,
    id: &JournalId,
    digest: ContentHash,
    bytes: &[u8],
) -> (ContentHash, Result<(), JournalStoreError>) {
    (digest, store.put_blob(id, &digest, bytes).await)
}

/// Fetches every named turn blob. A missing one fails the open: history is
/// never reconstructed around a hole.
async fn fetch_turns(
    store: &dyn JournalStore,
    id: &JournalId,
    digests: &[ContentHash],
) -> Result<HashMap<ContentHash, Vec<u8>>, JournalError> {
    let unique: HashSet<_> = digests.iter().copied().collect();
    // The closure form is fine here because each item is an owned digest; over
    // borrowed bytes it makes the future not `Send` (see `store_turns`).
    stream::iter(unique)
        .map(|digest| async move {
            let bytes = store.get_blob(id, &digest).await?.ok_or(JournalError::Invalid)?;
            Ok::<_, JournalError>((digest, bytes))
        })
        .buffer_unordered(BLOB_CONCURRENCY)
        .try_collect()
        .await
}

/// Restores images only through their retained result and journal binding.
/// An image the store no longer
/// has is reported to the model as missing rather than failing the reopen.
async fn restore_images(
    store: &dyn JournalStore,
    id: &JournalId,
    state: &mut JournalState,
    known: &JournalState,
) -> Result<(), JournalError> {
    let mut restored_bytes = 0usize;
    for result in state.image_results_mut() {
        if result.stored_images.is_empty() || !result.images.is_empty() {
            charge_images(&mut restored_bytes, &result.images)?;
            continue;
        }
        if let Some(held) = known
            .image_evidence()
            .find(|held| **held == *result && (!held.images.is_empty() || held.images_lost.is_some()))
        {
            charge_images(&mut restored_bytes, &held.images)?;
            result.images.clone_from(&held.images);
            result.images_lost = held.images_lost;
            continue;
        }
        let mut images = Vec::with_capacity(result.stored_images.len());
        let mut lost = None;
        for stored in &result.stored_images {
            let bytes = store.get_blob(id, stored.sha256.content()).await?;
            let data = match bytes {
                None => {
                    lost = Some(ImageUnavailableCause::Missing);
                    break;
                }
                Some(bytes) if ContentHash::of(&bytes) != *stored.sha256.content() => {
                    lost = Some(ImageUnavailableCause::Corrupt);
                    break;
                }
                Some(bytes) => String::from_utf8(bytes).ok(),
            };
            let Some(data) = data else {
                lost = Some(ImageUnavailableCause::Corrupt);
                break;
            };
            charge_image(&mut restored_bytes, data.len(), stored.mime_type.len())?;
            images.push(ToolImage {
                data,
                mime_type: stored.mime_type.clone(),
            });
        }
        if lost.is_some() {
            images.clear();
        }
        result.images = images;
        result.images_lost = lost;
    }
    for retained in &state.history_images {
        if let Some(execution) = state
            .history
            .get_mut(retained.turn)
            .and_then(HistoryTurn::execution_mut)
        {
            images::overlay(execution, &retained.results);
        }
    }
    state.validate_images()
}

fn charge_image(total: &mut usize, data: usize, mime: usize) -> Result<(), JournalError> {
    *total = total
        .checked_add(data)
        .and_then(|bytes| bytes.checked_add(mime))
        .filter(|bytes| *bytes <= trogonai_harness_host::journal::MAX_LOAD_BYTES)
        .ok_or(JournalError::TooLarge)?;
    Ok(())
}

fn charge_images(total: &mut usize, images: &[ToolImage]) -> Result<(), JournalError> {
    for image in images {
        charge_image(total, image.data.len(), image.mime_type.len())?;
    }
    Ok(())
}
