//! What the runtime wrote down about a child, and how it reads back.
//!
//! Two things here are worth naming. The first is that reading is
//! *unforgiving*: an object with a key the schema does not define, an id that
//! is not an id, a sequence that skips, a receipt whose own name disagrees with
//! the identity written beside it, all read as "not a record the runtime wrote" rather
//! than being repaired. A record two readers could disagree about is worse than
//! no record, because the manager's whole replay story rests on the record
//! meaning exactly one thing.
//!
//! The second is that the ceiling is enforced by *dropping what is no longer
//! needed*, never by dropping what is still in play. Terminal queue entries go
//! first, and only those whose last transition was recorded under the current
//! generation; then the oldest committed issuance receipt, which closes the
//! replay window behind it; then the event prefix nothing points at any more.
//! Active work is never a candidate.

use std::time::Duration;

use serde_json::{Map, Value};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::private_state::PrivateFileLock;
use trogonai_harness_host::{CancelToken, Clock, HostFailureError, Timer};
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, SessionId};

use crate::child_worktree::ChildWorktree;
use crate::configuration::{ChildAccess, ChildIsolation, Configuration};
use crate::event::{Event, EventKind};
use crate::fingerprint::{OperationFingerprint, RequestFingerprint};
use crate::lifecycle::{Mode, State};
use crate::limits::{MAX_MESSAGE_BYTES, MAX_MILESTONES, MAX_MODEL_BYTES, MAX_STOP_CONDITIONS};
use crate::name::{OperationId, SubagentName};
use crate::notification::{NotificationPolicy, NotificationPolicyInput, StopCondition, TerminalEvents};
use crate::operation::{
    BoundOperationIdentity, OperationIdentityAuthority, OperationIdentitySource, OperationReceipt, OutcomeCode,
    ReceiptIdentity,
};
use crate::queue::{QueueStatus, QueuedMessage};
use crate::text::{CancellationReason, RootUserEvidence};
use crate::validation::within_bounded_text;

mod constants;

use constants::{
    ACCESS_FIELD, COMMON_FIELDS, CONFIGURATION_FIELDS, CURRENT_FIELDS, EVENT_FIELDS, ISOLATION_FIELD,
    LEGACY_CONFIGURATION_FIELDS, LEGACY_OPERATION_FIELDS, LEGACY_QUEUE_FIELDS, LEGACY_SCHEMA_VERSION,
    LIFECYCLE_CHANGED_FIELDS, LOCK_DEADLINE, LOCK_FILE, MANAGER_EPOCH_SCHEMA_VERSION, MAX_RECORD_BYTES,
    MESSAGE_QUEUED_FIELDS, MILESTONE_EMITTED_FIELDS, NOTIFICATION_FIELDS, OPERATION_FIELDS,
    PERMISSION_MODE_SCHEMA_VERSION, PROCESS_EPOCH_SCHEMA_VERSION, QUEUE_FIELDS, RECORD_FILE,
    RELATIONSHIP_CHANGED_FIELDS, ROOT_CONTEXT_QUEUE_FIELDS, ROOT_CONTEXT_SCHEMA_VERSION, SCHEMA_VERSION,
    TERMINAL_FIELDS, WORK_TRANSITION_FIELDS, WORKTREE_FIELD,
};

/// Everything the runtime knows about one child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Which child this is.
    pub child_id: SessionId,
    /// Which version of the child the events describe.
    pub generation: u64,
    /// Whose child it is, when it is anybody's.
    pub parent_id: Option<SessionId>,
    /// Whether it stops after one turn.
    pub mode: Mode,
    /// What it was set up to be.
    pub configuration: Configuration,
    /// What it is doing.
    pub state: State,
    /// What it was doing when it was archived.
    pub archived_from: Option<State>,
    /// What it has been asked to do and has not finished.
    pub queue: Vec<QueuedMessage>,
    /// What has happened to it, oldest first.
    pub events: Vec<Event>,
    /// What came of each thing the manager was asked to do.
    pub operations: Vec<OperationReceipt>,
    /// The sequence the next event will take.
    pub next_event_sequence: u64,
    /// How far a reader of the events has been told.
    pub notification_cursor: u64,
    /// The last sequence that was dropped off the front of the events.
    pub events_evicted_through: u64,
    /// Whether any queue entry has been dropped to make room.
    pub queue_evicted: bool,
    /// Whether every receipt written before issuance had an identity is gone.
    pub legacy_replay_closed: bool,
    /// The oldest model epoch a replay may still claim.
    pub model_replay_floor: u64,
    /// The oldest human epoch a replay may still claim.
    pub human_replay_floor: u64,
    /// The highest model epoch the manager has issued.
    pub model_epoch_high: u64,
    /// The highest human epoch the manager has issued.
    pub human_epoch_high: u64,
    /// When the child was started.
    pub created_at_ms: UnixMillis,
    /// When the record was last written.
    pub updated_at_ms: UnixMillis,
    /// The git worktree the child works in, when it asked to be isolated.
    pub worktree: Option<ChildWorktree>,
}

/// The record holds more than the runtime will write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the control record holds more than trogonai will keep")]
pub struct RecordTooLargeError;

/// The former name of [`RecordTooLargeError`].
pub type RecordTooLarge = RecordTooLargeError;

/// Something that stopped a control record from being read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    /// This child has never had a record written for it.
    #[error("this child has no control record")]
    NotFound,
    /// The bytes are not a record, or say something a record cannot mean.
    #[error("that is not a control record trogonai wrote")]
    Invalid,
    /// The record names a schema version this runtime does not read.
    #[error("control records written under schema version {0} are not readable here")]
    UnsupportedSchema(u64),
    /// The file holds more than the runtime will read.
    #[error("the control record holds more than trogonai will read")]
    TooLarge,
    /// The session's managed children refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl LoadError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::NotFound => "ControlNotFound",
            Self::Invalid => "InvalidControlRecord",
            Self::UnsupportedSchema(_) => "UnsupportedControlSchema",
            Self::TooLarge => "ControlRecordTooLarge",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

/// Something that stopped a control record from being written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SaveError {
    /// The record is some other child's.
    #[error("that control record does not belong to this child")]
    IdentityMismatch,
    /// What is left after retention still holds more than the runtime will write.
    #[error("the control record holds more than trogonai will keep")]
    TooLarge,
    /// The record says something a record cannot mean.
    ///
    /// Only a runtime bug reaches this: the record was built in this process, and nothing a caller
    /// may ask for produces one.
    #[error("that control record does not describe a child trogonai could have left behind")]
    Inconsistent,
    /// The session's managed children refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl SaveError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::IdentityMismatch => "ControlIdentityMismatch",
            Self::TooLarge => "ControlRecordTooLarge",
            Self::Inconsistent => "InvalidControlRecord",
            Self::Child(ChildStoreError::CommitIndeterminate) => "ControlCommitIndeterminate",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

/// Something that stopped the record's lock from being taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LockError {
    /// Somebody else is writing this child's record.
    #[error("another writer holds this child's control lock")]
    Busy,
    /// This machine cannot take the lock the record needs.
    #[error("this machine does not support locking the control record")]
    Unsupported,
    /// The session's managed children refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl LockError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Busy => "ControlLockBusy",
            Self::Unsupported => "ControlLockUnsupported",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

fn child_failure_name(error: &ChildStoreError) -> &'static str {
    match error {
        ChildStoreError::PathUnsafe => "ControlPathUnsafe",
        ChildStoreError::PermissionsUnsupported => "PrivateStatePermissionsUnsupported",
        _ => "ControlStoreFailed",
    }
}

/// The control record of one child.
///
/// A borrow of the session's managed children rather than a thing of its own:
/// the record is one file in that store, and what may be done to it is whatever
/// the hold allows. The child it is expected to describe travels with the hold
/// so that a record belonging to some other child is refused on the way in as
/// well as on the way out.
#[derive(Debug)]
pub struct Store<'a> {
    capability: &'a mut SessionChildCapability,
    expected_child_id: SessionId,
}

impl<'a> Store<'a> {
    /// The record of the child this hold reaches.
    #[must_use]
    pub const fn new(capability: &'a mut SessionChildCapability, expected_child_id: SessionId) -> Self {
        Self {
            capability,
            expected_child_id,
        }
    }

    /// Takes the lock a writer must hold to change the record.
    ///
    /// # Errors
    ///
    /// Returns [`LockError::Busy`] when another writer holds it within the
    /// deadline, [`LockError::Unsupported`] when the machine has no such lock,
    /// and [`LockError::Child`] when the hold refuses.
    pub async fn acquire_lock(
        &mut self,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<PrivateFileLock, LockError> {
        match self
            .capability
            .acquire_timed_advisory_lock(
                ManagedChildKind::SubagentControl,
                &lock_name(),
                LOCK_DEADLINE,
                clock,
                timer,
                cancel,
            )
            .await
        {
            Ok(lock) => Ok(lock),
            Err(ChildStoreError::LockBusy) => Err(LockError::Busy),
            Err(ChildStoreError::LockUnsupported) => Err(LockError::Unsupported),
            Err(error) => Err(LockError::Child(error)),
        }
    }

    /// The record, or nothing when this child has never had one written.
    ///
    /// # Errors
    ///
    /// Returns [`LoadError::Invalid`] when what is filed there is not a record
    /// or describes some other child, [`LoadError::UnsupportedSchema`] when it
    /// was written by a later runtime, [`LoadError::TooLarge`] when it holds more
    /// than the runtime will read, and [`LoadError::Child`] when the hold refuses.
    pub async fn load_optional(&mut self) -> Result<Option<Record>, LoadError> {
        let file = match self
            .capability
            .open_file_read_only(ManagedChildKind::SubagentControl, &record_name())
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(None),
            Err(error) => return Err(LoadError::Child(error)),
        };
        let bytes = match file.read_to_end(MAX_RECORD_BYTES).await {
            Ok(bytes) => bytes,
            Err(ChildStoreError::Host(HostFailureError::TooLarge)) => {
                return Err(LoadError::TooLarge);
            }
            Err(error) => return Err(LoadError::Child(error)),
        };
        let record = parse_record(&bytes)?;
        if record.child_id != self.expected_child_id {
            return Err(LoadError::Invalid);
        }
        Ok(Some(record))
    }

    /// The record.
    ///
    /// # Errors
    ///
    /// Returns [`LoadError::NotFound`] when this child has never had one
    /// written, and otherwise whatever [`Store::load_optional`] returns.
    pub async fn load(&mut self) -> Result<Record, LoadError> {
        self.load_optional().await?.ok_or(LoadError::NotFound)
    }

    /// Files the record, replacing whatever was there.
    ///
    /// What is written is the record after retention, which may hold fewer
    /// queue entries, receipts and events than what was handed in. The caller's
    /// record is left alone.
    ///
    /// # Errors
    ///
    /// Returns [`SaveError::IdentityMismatch`] when the record is some other
    /// child's, [`SaveError::TooLarge`] when retention cannot bring it inside
    /// the ceiling, [`SaveError::Inconsistent`] when the record says something
    /// a record cannot mean, and [`SaveError::Child`] when the write refuses.
    pub async fn save(&mut self, record: &Record) -> Result<(), SaveError> {
        if record.child_id != self.expected_child_id {
            return Err(SaveError::IdentityMismatch);
        }
        let mut retained = record.clone();
        prepare_for_save(&mut retained).map_err(|RecordTooLargeError| SaveError::TooLarge)?;
        if !retained.semantics_hold(OperationIdentityAuthority::Manager) {
            return Err(SaveError::Inconsistent);
        }
        let bytes = retained.render();
        debug_assert!(bytes.len() <= MAX_RECORD_BYTES);
        self.capability
            .atomic_replace(ManagedChildKind::SubagentControl, &record_name(), bytes.as_bytes())
            .await?;
        Ok(())
    }
}

fn record_name() -> ManagedName {
    ManagedName::new(RECORD_FILE).expect("the control record's own file name")
}

fn lock_name() -> ManagedName {
    ManagedName::new(LOCK_FILE).expect("the control lock's own file name")
}

/// Reduces a record until it fits, dropping only what nothing needs.
///
/// Active work is never a candidate: terminal queue entries whose last recorded
/// transition is current go first, then the oldest committed issuance receipt,
/// then the event prefix nothing points at any more.
///
/// # Errors
///
/// Returns [`RecordTooLargeError`] when there is nothing left to drop and the record
/// still does not fit.
pub fn prepare_for_save(record: &mut Record) -> Result<(), RecordTooLargeError> {
    prepare_for_save_limit(record, MAX_RECORD_BYTES)
}

fn prepare_for_save_limit(record: &mut Record, byte_limit: usize) -> Result<(), RecordTooLargeError> {
    let mut terminal_queue_compacted = false;
    loop {
        if record.render().len() <= byte_limit {
            return Ok(());
        }
        if !terminal_queue_compacted {
            terminal_queue_compacted = true;
            if compact_terminal_queue(record) {
                evict_unrequired_event_prefix(record);
                continue;
            }
        }
        if evict_oldest_receipt_horizon(record) {
            evict_unrequired_event_prefix(record);
            continue;
        }
        if evict_unrequired_event_prefix(record) {
            continue;
        }
        return Err(RecordTooLargeError);
    }
}

fn compact_terminal_queue(record: &mut Record) -> bool {
    if record.mode == Mode::OneOff {
        return false;
    }
    let generation = record.generation;
    let events = std::mem::take(&mut record.events);
    let before = record.queue.len();
    record.queue.retain(|message| {
        !is_terminal_queue_status(message.status) || terminal_needs_recovery(generation, &events, message)
    });
    record.events = events;
    if record.queue.len() == before {
        return false;
    }
    record.queue_evicted = true;
    true
}

fn terminal_needs_recovery(generation: u64, events: &[Event], message: &QueuedMessage) -> bool {
    for event in events.iter().rev() {
        if let EventKind::WorkTransition { work_item_id, .. } = &event.kind {
            if *work_item_id != message.id {
                continue;
            }
            return event.revision == generation;
        }
    }
    true
}

fn evict_oldest_receipt_horizon(record: &mut Record) -> bool {
    if record.operations.len() <= 1 {
        return false;
    }
    let Some(index) = oldest_committed_issuance_receipt_index(&record.operations) else {
        return false;
    };
    let evicted = record.operations.remove(index);
    let Some(identity) = BoundOperationIdentity::of(&evicted.id) else {
        record.legacy_replay_closed = true;
        return true;
    };
    if identity.authority != OperationIdentityAuthority::Manager {
        record.legacy_replay_closed = true;
        return true;
    }
    let next = identity.epoch.saturating_add(1);
    match identity.source {
        OperationIdentitySource::Model => {
            record.model_replay_floor = record.model_replay_floor.max(next);
        }
        OperationIdentitySource::Human => {
            record.human_replay_floor = record.human_replay_floor.max(next);
        }
    }
    true
}

fn oldest_committed_issuance_receipt_index(operations: &[OperationReceipt]) -> Option<usize> {
    let mut selected: Option<usize> = None;
    let mut selected_epoch = 0_u64;
    for (index, operation) in operations.iter().enumerate() {
        let Some(identity) = BoundOperationIdentity::of(&operation.id) else {
            return Some(index);
        };
        if identity.authority == OperationIdentityAuthority::ProcessLocal {
            return Some(index);
        }
        if selected.is_none() || identity.epoch < selected_epoch {
            selected = Some(index);
            selected_epoch = identity.epoch;
        }
    }
    selected
}

fn evict_unrequired_event_prefix(record: &mut Record) -> bool {
    let Some(first_retained) = record.events.first() else {
        return false;
    };
    let first_retained_sequence = first_retained.sequence;
    let mut first_required = record.next_event_sequence;
    for operation in &record.operations {
        first_required = first_required.min(operation.event_sequence);
    }
    for message in &record.queue {
        for event in &record.events {
            if let EventKind::WorkTransition { work_item_id, .. } = &event.kind {
                if *work_item_id != message.id {
                    continue;
                }
                first_required = first_required.min(event.sequence);
                break;
            }
        }
    }
    if first_required <= first_retained_sequence {
        return false;
    }
    let Ok(retained_count) = u64::try_from(record.events.len()) else {
        return false;
    };
    let Ok(remove_count) = usize::try_from((first_required - first_retained_sequence).min(retained_count)) else {
        return false;
    };
    if remove_count == 0 {
        return false;
    }
    let evicted_through = record.events[remove_count - 1].sequence;
    record.events.drain(..remove_count);
    record.events_evicted_through = evicted_through;
    record.notification_cursor = record.notification_cursor.max(record.events_evicted_through);
    true
}

const fn is_terminal_queue_status(status: QueueStatus) -> bool {
    matches!(
        status,
        QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled
    )
}

impl Record {
    /// The record as the runtime writes it down.
    #[must_use]
    pub fn render(&self) -> String {
        let mut object = Map::new();
        object.insert("schema_version".to_owned(), SCHEMA_VERSION.into());
        object.insert("child_id".to_owned(), self.child_id.as_str().into());
        object.insert("generation".to_owned(), self.generation.into());
        object.insert(
            "parent_id".to_owned(),
            optional_text(self.parent_id.as_ref().map(SessionId::as_str)),
        );
        object.insert("mode".to_owned(), self.mode.label().into());
        object.insert(
            "configuration".to_owned(),
            Value::Object(render_configuration(&self.configuration)),
        );
        object.insert("state".to_owned(), self.state.label().into());
        object.insert(
            "archived_from".to_owned(),
            optional_text(self.archived_from.map(State::label)),
        );
        object.insert(
            "queue".to_owned(),
            Value::Array(self.queue.iter().map(render_message).collect()),
        );
        object.insert(
            "events".to_owned(),
            Value::Array(self.events.iter().map(render_event).collect()),
        );
        object.insert(
            "operations".to_owned(),
            Value::Array(self.operations.iter().map(render_operation).collect()),
        );
        object.insert("next_event_sequence".to_owned(), self.next_event_sequence.into());
        object.insert("notification_cursor".to_owned(), self.notification_cursor.into());
        object.insert("events_evicted_through".to_owned(), self.events_evicted_through.into());
        object.insert("queue_evicted".to_owned(), self.queue_evicted.into());
        object.insert("legacy_replay_closed".to_owned(), self.legacy_replay_closed.into());
        object.insert("model_replay_floor".to_owned(), self.model_replay_floor.into());
        object.insert("human_replay_floor".to_owned(), self.human_replay_floor.into());
        object.insert("model_epoch_high".to_owned(), self.model_epoch_high.into());
        object.insert("human_epoch_high".to_owned(), self.human_epoch_high.into());
        object.insert("created_at_ms".to_owned(), self.created_at_ms.as_millis().into());
        object.insert("updated_at_ms".to_owned(), self.updated_at_ms.as_millis().into());
        // Written only for an isolated child, so every shared child's record
        // reads byte for byte as it did before isolation existed.
        if let Some(worktree) = &self.worktree {
            object.insert(WORKTREE_FIELD.to_owned(), worktree.render());
        }
        Value::Object(object).to_string()
    }

    /// Whether the record describes a child the runtime could have left behind.
    ///
    /// `expected_identity_authority` is what a receipt's own name is allowed to
    /// claim: a record written when epochs were local to one process may only
    /// carry process-local receipts, while the manager accepts both.
    #[must_use]
    pub fn semantics_hold(&self, expected_identity_authority: OperationIdentityAuthority) -> bool {
        let has_history = !self.events.is_empty() || self.events_evicted_through != 0;
        if (self.generation != 0) != has_history {
            return false;
        }
        if self.model_replay_floor > self.model_epoch_high.saturating_add(1)
            || self.human_replay_floor > self.human_epoch_high.saturating_add(1)
        {
            return false;
        }
        if !self.legacy_replay_closed
            && (self.model_replay_floor != 0
                || self.human_replay_floor != 0
                || self.model_epoch_high != 0
                || self.human_epoch_high != 0)
        {
            return false;
        }
        if (self.state == State::Archived) != self.archived_from.is_some()
            || self.archived_from == Some(State::Archived)
        {
            return false;
        }
        self.queue_holds() && self.events_hold() && self.operations_hold(expected_identity_authority)
    }

    fn queue_holds(&self) -> bool {
        let mut running = 0_usize;
        let mut awaiting = 0_usize;
        let mut pending = 0_usize;
        let mut interrupted = 0_usize;
        for (index, message) in self.queue.iter().enumerate() {
            let requires_reason = matches!(message.status, QueueStatus::Cancelled | QueueStatus::Interrupted);
            if requires_reason != message.cancellation_reason.is_some() {
                return false;
            }
            match message.status {
                QueueStatus::Running => running += 1,
                QueueStatus::AwaitingApproval => awaiting += 1,
                QueueStatus::Pending => pending += 1,
                QueueStatus::Interrupted => interrupted += 1,
                _ => {}
            }
            if self.queue[..index].iter().any(|prior| prior.id == message.id) {
                return false;
            }
        }
        if running + awaiting > 1 {
            return false;
        }
        if self.mode == Mode::OneOff && self.queue.len() != 1 {
            return false;
        }
        let first_status = self.queue.first().map(|message| message.status);
        let settled = |status: QueueStatus| self.mode == Mode::OneOff && first_status == Some(status);
        match self.state {
            State::Running => running == 1 && awaiting == 0,
            State::AwaitingApproval => awaiting == 1 && running == 0,
            State::Queued => pending + interrupted != 0 && running == 0 && awaiting == 0,
            State::Interrupted => interrupted != 0 && running == 0 && awaiting == 0,
            State::Idle => {
                self.mode == Mode::Persistent && pending == 0 && running == 0 && awaiting == 0 && interrupted == 0
            }
            State::Completed => settled(QueueStatus::Completed),
            State::Failed => settled(QueueStatus::Failed),
            State::Cancelled => settled(QueueStatus::Cancelled),
            State::Archived => running == 0 && awaiting == 0 && pending == 0,
        }
    }

    fn events_hold(&self) -> bool {
        let Ok(event_count) = u64::try_from(self.events.len()) else {
            return false;
        };
        let Some(retained_end) = self.events_evicted_through.checked_add(event_count) else {
            return false;
        };
        if retained_end == u64::MAX || self.next_event_sequence != retained_end + 1 {
            return false;
        }
        if self.notification_cursor >= self.next_event_sequence {
            return false;
        }
        let mut prior_revision = 0_u64;
        for (index, event) in self.events.iter().enumerate() {
            let Ok(offset) = u64::try_from(index + 1) else {
                return false;
            };
            let Some(expected) = self.events_evicted_through.checked_add(offset) else {
                return false;
            };
            if event.sequence != expected
                || event.revision == 0
                || event.revision > self.generation
                || event.revision < prior_revision
                || (index != 0 && event.revision > prior_revision + 1)
                || !self.event_payload_is_canonical(event)
            {
                return false;
            }
            prior_revision = event.revision;
        }
        if !self.events.is_empty() && prior_revision != self.generation {
            return false;
        }
        self.work_transitions_hold()
    }

    fn work_transitions_hold(&self) -> bool {
        for message in &self.queue {
            let mut status: Option<QueueStatus> = None;
            let mut final_reason: Option<&CancellationReason> = None;
            let mut saw_transition = false;
            for event in &self.events {
                let EventKind::WorkTransition {
                    work_item_id,
                    previous,
                    current,
                    reason,
                } = &event.kind
                else {
                    continue;
                };
                if *work_item_id != message.id {
                    continue;
                }
                let requires_reason = matches!(current, QueueStatus::Cancelled | QueueStatus::Interrupted);
                let permits_reason = requires_reason || *current == QueueStatus::Failed;
                if *previous != status
                    || !valid_work_transition(status, *current)
                    || (requires_reason && reason.is_none())
                    || (!permits_reason && reason.is_some())
                {
                    return false;
                }
                status = Some(*current);
                final_reason = reason.as_ref();
                saw_transition = true;
            }
            if !saw_transition || status != Some(message.status) {
                return false;
            }
            if message.status != QueueStatus::Failed && final_reason != message.cancellation_reason.as_ref() {
                return false;
            }
        }
        if self.queue_evicted {
            return true;
        }
        self.events.iter().all(|event| {
            let EventKind::WorkTransition { work_item_id, .. } = &event.kind else {
                return true;
            };
            self.queue.iter().any(|message| message.id == *work_item_id)
        })
    }

    fn operations_hold(&self, expected_identity_authority: OperationIdentityAuthority) -> bool {
        let mut prior_generation = 0_u64;
        for (index, operation) in self.operations.iter().enumerate() {
            if operation.target_id != self.child_id
                || operation.generation <= prior_generation
                || operation.generation > self.generation
                || operation.event_sequence == 0
                || operation.event_sequence <= self.events_evicted_through
                || operation.event_sequence >= self.next_event_sequence
            {
                return false;
            }
            if !self.receipt_identity_holds(operation, expected_identity_authority) {
                return false;
            }
            let Ok(event_index) = usize::try_from(operation.event_sequence - self.events_evicted_through - 1) else {
                return false;
            };
            let Some(event) = self.events.get(event_index) else {
                return false;
            };
            if event.revision != operation.generation
                || event.id != operation.id
                || !outcome_matches_event(operation.code, &event.kind)
            {
                return false;
            }
            prior_generation = operation.generation;
            if self.operations[..index]
                .iter()
                .any(|prior| prior.id == operation.id && prior.identity == operation.identity)
            {
                return false;
            }
        }
        true
    }

    fn receipt_identity_holds(
        &self,
        operation: &OperationReceipt,
        expected_identity_authority: OperationIdentityAuthority,
    ) -> bool {
        let bound = BoundOperationIdentity::of(&operation.id);
        let (Some(identity), Some(bound)) = (operation.identity, bound) else {
            return operation.identity.is_none() && bound.is_none();
        };
        if !self.legacy_replay_closed || bound.source != identity.source || bound.epoch != identity.epoch {
            return false;
        }
        if bound.authority != expected_identity_authority
            && !(expected_identity_authority == OperationIdentityAuthority::Manager
                && bound.authority == OperationIdentityAuthority::ProcessLocal)
        {
            return false;
        }
        let high = match identity.source {
            OperationIdentitySource::Model => self.model_epoch_high,
            OperationIdentitySource::Human => self.human_epoch_high,
        };
        bound.authority != expected_identity_authority || bound.epoch <= high
    }

    fn event_payload_is_canonical(&self, event: &Event) -> bool {
        match &event.kind {
            EventKind::MessageQueued { message_id } => *message_id == event.id,
            EventKind::MilestoneEmitted {
                operation_id,
                source_child_id,
                ..
            } => *operation_id == event.id && *source_child_id == self.child_id,
            EventKind::WorkTransition { work_item_id, .. } => *work_item_id == event.id,
            EventKind::Created
            | EventKind::RelationshipChanged { .. }
            | EventKind::Configured
            | EventKind::LifecycleChanged { .. } => true,
        }
    }
}

const fn valid_work_transition(previous: Option<QueueStatus>, current: QueueStatus) -> bool {
    let Some(prior) = previous else {
        return matches!(current, QueueStatus::Pending);
    };
    match prior {
        QueueStatus::Pending => matches!(
            current,
            QueueStatus::Running | QueueStatus::Failed | QueueStatus::Cancelled | QueueStatus::Interrupted
        ),
        QueueStatus::Running => matches!(
            current,
            QueueStatus::Completed
                | QueueStatus::Failed
                | QueueStatus::Cancelled
                | QueueStatus::Interrupted
                | QueueStatus::AwaitingApproval
        ),
        QueueStatus::AwaitingApproval => matches!(
            current,
            QueueStatus::Running | QueueStatus::Completed | QueueStatus::Cancelled | QueueStatus::Interrupted
        ),
        QueueStatus::Interrupted => matches!(
            current,
            QueueStatus::Running | QueueStatus::Cancelled | QueueStatus::Interrupted
        ),
        QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled => false,
    }
}

const fn outcome_matches_event(code: OutcomeCode, kind: &EventKind) -> bool {
    match code {
        OutcomeCode::Created => matches!(kind, EventKind::Created),
        OutcomeCode::MessageQueued => matches!(kind, EventKind::MessageQueued { .. }),
        OutcomeCode::RelationshipChanged => matches!(kind, EventKind::RelationshipChanged { .. }),
        OutcomeCode::Configured => matches!(kind, EventKind::Configured),
        OutcomeCode::LifecycleChanged => matches!(kind, EventKind::LifecycleChanged { .. }),
        OutcomeCode::MilestoneEmitted => matches!(kind, EventKind::MilestoneEmitted { .. }),
    }
}

pub(crate) fn render_configuration(configuration: &Configuration) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert("name".to_owned(), configuration.name.as_str().into());
    object.insert(
        "model".to_owned(),
        optional_text(configuration.model.as_ref().map(ModelId::as_str)),
    );
    object.insert(
        "effort".to_owned(),
        optional_text(configuration.effort.as_ref().map(|effort| effort.label())),
    );
    object.insert(
        "permission_mode".to_owned(),
        configuration.permission_mode.label().into(),
    );
    object.insert(
        "notifications".to_owned(),
        Value::Object(render_notifications(&configuration.notifications)),
    );
    // Written only when narrowed: a full child's record stays byte for byte
    // what it was before access could be chosen, and a build that predates
    // access refuses a read-only record rather than running it with every tool.
    if !configuration.access.is_full() {
        object.insert(ACCESS_FIELD.to_owned(), configuration.access.label().into());
    }
    // The same for isolation: a shared child's record is unchanged, and a
    // build that cannot isolate refuses a worktree record instead of running
    // that child in its parent's checkout.
    if !configuration.isolation.is_shared() {
        object.insert(ISOLATION_FIELD.to_owned(), configuration.isolation.label().into());
    }
    object
}

fn render_notifications(notifications: &NotificationPolicy) -> Map<String, Value> {
    let mut terminal = Map::new();
    terminal.insert("completed".to_owned(), notifications.terminal.completed.into());
    terminal.insert("failed".to_owned(), notifications.terminal.failed.into());
    terminal.insert("cancelled".to_owned(), notifications.terminal.cancelled.into());

    let mut object = Map::new();
    object.insert("terminal".to_owned(), Value::Object(terminal));
    object.insert(
        "milestones".to_owned(),
        Value::Array(
            notifications
                .milestones
                .iter()
                .map(|name| name.as_str().into())
                .collect(),
        ),
    );
    object.insert(
        "report_interval_ms".to_owned(),
        optional_number(notifications.report_interval_ms),
    );
    object.insert(
        "report_duration_ms".to_owned(),
        optional_number(notifications.report_duration_ms),
    );
    object.insert(
        "stop_conditions".to_owned(),
        Value::Array(
            notifications
                .stop_conditions
                .iter()
                .map(|condition| condition.label().into())
                .collect(),
        ),
    );
    object
}

pub(crate) fn render_message(message: &QueuedMessage) -> Value {
    let mut object = Map::new();
    object.insert("id".to_owned(), message.id.as_str().into());
    object.insert("source_id".to_owned(), message.source_id.as_str().into());
    object.insert("content".to_owned(), message.content.as_str().into());
    object.insert(
        "root_user_intent_context".to_owned(),
        message
            .root_user_intent_context
            .as_ref()
            .map_or("", RootUserContext::as_str)
            .into(),
    );
    object.insert(
        "root_user_messages".to_owned(),
        Value::Array(
            message
                .root_user_evidence
                .as_ref()
                .map(RootUserEvidence::messages)
                .unwrap_or_default()
                .iter()
                .map(|text| text.as_str().into())
                .collect(),
        ),
    );
    object.insert(
        "root_user_evidence_complete".to_owned(),
        message.root_user_evidence.is_some().into(),
    );
    object.insert("status".to_owned(), message.status.label().into());
    object.insert(
        "cancellation_reason".to_owned(),
        optional_text(message.cancellation_reason.as_ref().map(CancellationReason::as_str)),
    );
    object.insert("created_at_ms".to_owned(), message.created_at_ms.as_millis().into());
    Value::Object(object)
}

pub(crate) fn render_event(event: &Event) -> Value {
    let mut object = Map::new();
    object.insert("sequence".to_owned(), event.sequence.into());
    object.insert("revision".to_owned(), event.revision.into());
    object.insert("id".to_owned(), event.id.as_str().into());
    object.insert("timestamp_ms".to_owned(), event.timestamp_ms.as_millis().into());
    object.insert("kind".to_owned(), event.kind.label().into());
    match &event.kind {
        EventKind::Created | EventKind::Configured => {}
        EventKind::MessageQueued { message_id } => {
            object.insert("message_id".to_owned(), message_id.as_str().into());
        }
        EventKind::RelationshipChanged {
            previous_parent_id,
            parent_id,
        } => {
            object.insert(
                "previous_parent_id".to_owned(),
                optional_text(previous_parent_id.as_ref().map(SessionId::as_str)),
            );
            object.insert(
                "parent_id".to_owned(),
                optional_text(parent_id.as_ref().map(SessionId::as_str)),
            );
        }
        EventKind::LifecycleChanged { previous, current } => {
            object.insert("previous".to_owned(), previous.label().into());
            object.insert("current".to_owned(), current.label().into());
        }
        EventKind::WorkTransition {
            work_item_id,
            previous,
            current,
            reason,
        } => {
            object.insert("work_item_id".to_owned(), work_item_id.as_str().into());
            object.insert("previous".to_owned(), optional_text(previous.map(QueueStatus::label)));
            object.insert("current".to_owned(), current.label().into());
            object.insert(
                "reason".to_owned(),
                optional_text(reason.as_ref().map(CancellationReason::as_str)),
            );
        }
        EventKind::MilestoneEmitted {
            operation_id,
            source_child_id,
            target_parent_id,
            work_item_id,
            name,
        } => {
            object.insert("operation_id".to_owned(), operation_id.as_str().into());
            object.insert("source_child_id".to_owned(), source_child_id.as_str().into());
            object.insert("target_parent_id".to_owned(), target_parent_id.as_str().into());
            object.insert("work_item_id".to_owned(), work_item_id.as_str().into());
            object.insert("name".to_owned(), name.as_str().into());
        }
    }
    Value::Object(object)
}

fn render_operation(operation: &OperationReceipt) -> Value {
    let mut object = Map::new();
    object.insert("id".to_owned(), operation.id.as_str().into());
    object.insert(
        "request_fingerprint".to_owned(),
        operation.request_fingerprint.as_hash().to_string().into(),
    );
    object.insert(
        "fingerprint".to_owned(),
        operation.fingerprint.as_hash().to_string().into(),
    );
    object.insert("code".to_owned(), operation.code.label().into());
    object.insert("target_id".to_owned(), operation.target_id.as_str().into());
    object.insert(
        "identity_source".to_owned(),
        optional_text(operation.identity.map(|identity| identity.source.label())),
    );
    object.insert(
        "identity_epoch".to_owned(),
        optional_number(operation.identity.map(|identity| identity.epoch)),
    );
    object.insert("generation".to_owned(), operation.generation.into());
    object.insert("event_sequence".to_owned(), operation.event_sequence.into());
    Value::Object(object)
}

fn optional_text(text: Option<&str>) -> Value {
    text.map_or(Value::Null, Value::from)
}

fn optional_number(number: Option<u64>) -> Value {
    number.map_or(Value::Null, Value::from)
}

/// Encode transport bytes with the canonical save retention and validation.
///
/// # Errors
/// Preserves identity, consistency and size refusals before issuing a write.
pub fn encode_transport(record: &Record, expected: &SessionId) -> Result<Vec<u8>, SaveError> {
    if record.child_id != *expected {
        return Err(SaveError::IdentityMismatch);
    }
    let mut retained = record.clone();
    prepare_for_save(&mut retained).map_err(|RecordTooLargeError| SaveError::TooLarge)?;
    if !retained.semantics_hold(OperationIdentityAuthority::Manager) {
        return Err(SaveError::Inconsistent);
    }
    Ok(retained.render().into_bytes())
}

/// Decode a bounded transport record using the canonical durable schema.
///
/// The expected identity is host-issued authority, never caller authorization.
///
/// # Errors
/// Preserves schema, malformed-record, size, and identity failures.
pub fn decode_transport(bytes: &[u8], expected: &SessionId) -> Result<Record, LoadError> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(LoadError::TooLarge);
    }
    let record = parse_record(bytes)?;
    if record.child_id != *expected {
        return Err(LoadError::Invalid);
    }
    Ok(record)
}

fn parse_record(bytes: &[u8]) -> Result<Record, LoadError> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(LoadError::TooLarge);
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| LoadError::Invalid)?;
    let version = require_u64(require_object(&value)?, "schema_version")?;
    if !(LEGACY_SCHEMA_VERSION..=SCHEMA_VERSION).contains(&version) {
        return Err(LoadError::UnsupportedSchema(version));
    }
    let fields = if version >= PROCESS_EPOCH_SCHEMA_VERSION {
        CURRENT_FIELDS
    } else {
        COMMON_FIELDS
    };
    let worktree = match require_object(&value)?.get(WORKTREE_FIELD) {
        None => None,
        Some(_) if version < PERMISSION_MODE_SCHEMA_VERSION => return Err(LoadError::Invalid),
        Some(raw) => Some(ChildWorktree::parse(raw).map_err(|_| LoadError::Invalid)?),
    };
    let object = if worktree.is_some() {
        let mut with_worktree = fields.to_vec();
        with_worktree.push(WORKTREE_FIELD);
        exact_object(&value, &with_worktree)?
    } else {
        exact_object(&value, fields)?
    };

    let child_id = parse_session_id(require_string(object, "child_id")?)?;
    let parent_id = match optional_string(object, "parent_id")? {
        Some(raw) => {
            let id = parse_session_id(raw)?;
            if id == child_id {
                return Err(LoadError::Invalid);
            }
            Some(id)
        }
        None => None,
    };

    let has_replay_fields = version != LEGACY_SCHEMA_VERSION;
    let stored = |key: &str| -> Result<u64, LoadError> {
        if has_replay_fields {
            require_u64(object, key)
        } else {
            Ok(0)
        }
    };
    let legacy_replay_closed = if has_replay_fields {
        require_bool(object, "legacy_replay_closed")?
    } else {
        true
    };
    let stored_model_replay_floor = stored("model_replay_floor")?;
    let stored_human_replay_floor = stored("human_replay_floor")?;
    let stored_model_epoch_high = stored("model_epoch_high")?;
    let stored_human_epoch_high = stored("human_epoch_high")?;
    if stored_model_replay_floor > stored_model_epoch_high.saturating_add(1)
        || stored_human_replay_floor > stored_human_epoch_high.saturating_add(1)
        || (!legacy_replay_closed
            && (stored_model_replay_floor != 0
                || stored_human_replay_floor != 0
                || stored_model_epoch_high != 0
                || stored_human_epoch_high != 0))
    {
        return Err(LoadError::Invalid);
    }
    let has_manager_epochs = version >= MANAGER_EPOCH_SCHEMA_VERSION;
    let kept = |value: u64| if has_manager_epochs { value } else { 0 };

    let record = Record {
        child_id,
        generation: require_u64(object, "generation")?,
        parent_id,
        mode: parse_mode(require_string(object, "mode")?)?,
        configuration: parse_configuration(require_field(object, "configuration")?, version)?,
        state: parse_state(require_string(object, "state")?)?,
        archived_from: parse_optional_state(require_field(object, "archived_from")?)?,
        queue: parse_queue(require_field(object, "queue")?, version)?,
        events: parse_events(require_field(object, "events")?)?,
        operations: parse_operations(require_field(object, "operations")?, version)?,
        next_event_sequence: require_u64(object, "next_event_sequence")?,
        notification_cursor: require_u64(object, "notification_cursor")?,
        events_evicted_through: stored("events_evicted_through")?,
        queue_evicted: if has_replay_fields {
            require_bool(object, "queue_evicted")?
        } else {
            false
        },
        legacy_replay_closed,
        model_replay_floor: kept(stored_model_replay_floor),
        human_replay_floor: kept(stored_human_replay_floor),
        model_epoch_high: kept(stored_model_epoch_high),
        human_epoch_high: kept(stored_human_epoch_high),
        created_at_ms: UnixMillis::new(require_i64(object, "created_at_ms")?),
        updated_at_ms: UnixMillis::new(require_i64(object, "updated_at_ms")?),
        worktree,
    };

    let expected_identity_authority = if version == PROCESS_EPOCH_SCHEMA_VERSION {
        OperationIdentityAuthority::ProcessLocal
    } else {
        OperationIdentityAuthority::Manager
    };
    if !record.semantics_hold(expected_identity_authority) {
        return Err(LoadError::Invalid);
    }
    Ok(record)
}

fn parse_configuration(value: &Value, version: u64) -> Result<Configuration, LoadError> {
    let object = require_object(value)?;
    let access = match object.get(ACCESS_FIELD) {
        None => ChildAccess::Full,
        // Only a record that also carries a permission mode was written by a
        // build that knows about access, so an older shape naming one is not
        // a record anything wrote.
        Some(_) if version < PERMISSION_MODE_SCHEMA_VERSION => return Err(LoadError::Invalid),
        Some(Value::String(raw)) => match ChildAccess::parse(raw) {
            // Full access is written by leaving the field out, so spelling it
            // out is not a record anything wrote either.
            Some(ChildAccess::ReadOnly) => ChildAccess::ReadOnly,
            Some(ChildAccess::Full) | None => return Err(LoadError::Invalid),
        },
        Some(_) => return Err(LoadError::Invalid),
    };
    let isolation = match object.get(ISOLATION_FIELD) {
        None => ChildIsolation::Shared,
        Some(_) if version < PERMISSION_MODE_SCHEMA_VERSION => return Err(LoadError::Invalid),
        Some(Value::String(raw)) => match ChildIsolation::parse(raw) {
            // Shared is written by leaving the field out.
            Some(ChildIsolation::Worktree) => ChildIsolation::Worktree,
            Some(ChildIsolation::Shared) | None => return Err(LoadError::Invalid),
        },
        Some(_) => return Err(LoadError::Invalid),
    };
    let keys = if version >= PERMISSION_MODE_SCHEMA_VERSION {
        CONFIGURATION_FIELDS
    } else {
        LEGACY_CONFIGURATION_FIELDS
    };
    // The optional fields are present exactly when the matches above read a
    // value that is not the default, so they only have to be counted.
    let optional = usize::from(!access.is_full()) + usize::from(!isolation.is_shared());
    if object.len() != keys.len() + optional
        || object
            .keys()
            .any(|key| ![ACCESS_FIELD, ISOLATION_FIELD].contains(&key.as_str()) && !keys.contains(&key.as_str()))
    {
        return Err(LoadError::Invalid);
    }
    let name = SubagentName::new(require_string(object, "name")?).map_err(|_| LoadError::Invalid)?;
    let model = match optional_string(object, "model")? {
        Some(raw) => {
            if !within_bounded_text(raw, MAX_MODEL_BYTES) {
                return Err(LoadError::Invalid);
            }
            Some(ModelId::new(raw).map_err(|_| LoadError::Invalid)?)
        }
        None => None,
    };
    Ok(Configuration {
        name,
        model,
        effort: parse_optional_effort(require_field(object, "effort")?)?,
        permission_mode: if version >= PERMISSION_MODE_SCHEMA_VERSION {
            parse_permission_mode(require_string(object, "permission_mode")?)?
        } else {
            PermissionMode::Auto
        },
        notifications: parse_notifications(require_field(object, "notifications")?)?,
        access,
        isolation,
    })
}

fn parse_notifications(value: &Value) -> Result<NotificationPolicy, LoadError> {
    let object = exact_object(value, NOTIFICATION_FIELDS)?;
    let terminal = exact_object(require_field(object, "terminal")?, TERMINAL_FIELDS)?;
    let milestone_items = require_array(object, "milestones")?;
    if milestone_items.len() > MAX_MILESTONES {
        return Err(LoadError::Invalid);
    }
    let mut milestones = Vec::with_capacity(milestone_items.len());
    for item in milestone_items {
        milestones.push(item.as_str().ok_or(LoadError::Invalid)?.to_owned());
    }
    let stop_items = require_array(object, "stop_conditions")?;
    if stop_items.len() > MAX_STOP_CONDITIONS {
        return Err(LoadError::Invalid);
    }
    let mut stop_conditions = Vec::with_capacity(stop_items.len());
    for item in stop_items {
        stop_conditions.push(parse_stop_condition(item.as_str().ok_or(LoadError::Invalid)?)?);
    }
    NotificationPolicy::validated(NotificationPolicyInput {
        terminal: TerminalEvents {
            completed: require_bool(terminal, "completed")?,
            failed: require_bool(terminal, "failed")?,
            cancelled: require_bool(terminal, "cancelled")?,
        },
        milestones,
        report_interval_ms: optional_u64(object, "report_interval_ms")?,
        report_duration_ms: optional_u64(object, "report_duration_ms")?,
        stop_conditions,
    })
    .map_err(|_| LoadError::Invalid)
}

fn parse_queue(value: &Value, version: u64) -> Result<Vec<QueuedMessage>, LoadError> {
    let items = value.as_array().ok_or(LoadError::Invalid)?;
    let fields = if version == SCHEMA_VERSION {
        QUEUE_FIELDS
    } else if version == ROOT_CONTEXT_SCHEMA_VERSION {
        ROOT_CONTEXT_QUEUE_FIELDS
    } else {
        LEGACY_QUEUE_FIELDS
    };
    let mut messages = Vec::with_capacity(items.len());
    for item in items {
        let object = exact_object(item, fields)?;
        let content = require_string(object, "content")?;
        if !within_bounded_text(content, MAX_MESSAGE_BYTES) {
            return Err(LoadError::Invalid);
        }
        let root_user_intent_context = if version >= ROOT_CONTEXT_SCHEMA_VERSION {
            let raw = require_string(object, "root_user_intent_context")?;
            if raw.is_empty() {
                None
            } else {
                Some(RootUserContext::parse(raw).map_err(|_| LoadError::Invalid)?)
            }
        } else {
            None
        };
        let root_user_evidence = if version == SCHEMA_VERSION {
            parse_root_user_evidence(
                require_field(object, "root_user_messages")?,
                require_bool(object, "root_user_evidence_complete")?,
            )?
        } else {
            None
        };
        messages.push(QueuedMessage {
            id: parse_operation_id(require_string(object, "id")?)?,
            source_id: parse_session_id(require_string(object, "source_id")?)?,
            content: content.to_owned(),
            root_user_intent_context,
            root_user_evidence,
            status: parse_queue_status(require_string(object, "status")?)?,
            cancellation_reason: parse_optional_reason(object, "cancellation_reason")?,
            created_at_ms: UnixMillis::new(require_i64(object, "created_at_ms")?),
        });
    }
    Ok(messages)
}

fn parse_root_user_evidence(value: &Value, complete: bool) -> Result<Option<RootUserEvidence>, LoadError> {
    let items = value.as_array().ok_or(LoadError::Invalid)?;
    if complete == items.is_empty() {
        return Err(LoadError::Invalid);
    }
    if items.is_empty() {
        return Ok(None);
    }
    let mut messages = Vec::with_capacity(items.len());
    for item in items {
        messages.push(item.as_str().ok_or(LoadError::Invalid)?.to_owned());
    }
    RootUserEvidence::new(messages).map(Some).ok_or(LoadError::Invalid)
}

fn parse_events(value: &Value) -> Result<Vec<Event>, LoadError> {
    let items = value.as_array().ok_or(LoadError::Invalid)?;
    let mut events = Vec::with_capacity(items.len());
    let mut previous_sequence: Option<u64> = None;
    for item in items {
        let object = require_object(item)?;
        let sequence = require_u64(object, "sequence")?;
        let revision = require_u64(object, "revision")?;
        if previous_sequence.is_some_and(|previous| sequence <= previous) {
            return Err(LoadError::Invalid);
        }
        previous_sequence = Some(sequence);
        events.push(Event {
            sequence,
            revision,
            id: parse_operation_id(require_string(object, "id")?)?,
            timestamp_ms: UnixMillis::new(require_i64(object, "timestamp_ms")?),
            kind: parse_event_kind(item)?,
        });
    }
    Ok(events)
}

fn parse_event_kind(value: &Value) -> Result<EventKind, LoadError> {
    match require_string(require_object(value)?, "kind")? {
        "created" => {
            exact_object(value, EVENT_FIELDS)?;
            Ok(EventKind::Created)
        }
        "configured" => {
            exact_object(value, EVENT_FIELDS)?;
            Ok(EventKind::Configured)
        }
        "message_queued" => {
            let object = exact_object(value, MESSAGE_QUEUED_FIELDS)?;
            Ok(EventKind::MessageQueued {
                message_id: parse_operation_id(require_string(object, "message_id")?)?,
            })
        }
        "relationship_changed" => {
            let object = exact_object(value, RELATIONSHIP_CHANGED_FIELDS)?;
            Ok(EventKind::RelationshipChanged {
                previous_parent_id: parse_optional_session_id(object, "previous_parent_id")?,
                parent_id: parse_optional_session_id(object, "parent_id")?,
            })
        }
        "lifecycle_changed" => {
            let object = exact_object(value, LIFECYCLE_CHANGED_FIELDS)?;
            Ok(EventKind::LifecycleChanged {
                previous: parse_state(require_string(object, "previous")?)?,
                current: parse_state(require_string(object, "current")?)?,
            })
        }
        "work_transition" => {
            let object = exact_object(value, WORK_TRANSITION_FIELDS)?;
            Ok(EventKind::WorkTransition {
                work_item_id: parse_operation_id(require_string(object, "work_item_id")?)?,
                previous: parse_optional_queue_status(require_field(object, "previous")?)?,
                current: parse_queue_status(require_string(object, "current")?)?,
                reason: parse_optional_reason(object, "reason")?,
            })
        }
        "milestone_emitted" => {
            let object = exact_object(value, MILESTONE_EMITTED_FIELDS)?;
            Ok(EventKind::MilestoneEmitted {
                operation_id: parse_operation_id(require_string(object, "operation_id")?)?,
                source_child_id: parse_session_id(require_string(object, "source_child_id")?)?,
                target_parent_id: parse_session_id(require_string(object, "target_parent_id")?)?,
                work_item_id: parse_operation_id(require_string(object, "work_item_id")?)?,
                name: SubagentName::new(require_string(object, "name")?).map_err(|_| LoadError::Invalid)?,
            })
        }
        _ => Err(LoadError::Invalid),
    }
}

fn parse_operations(value: &Value, version: u64) -> Result<Vec<OperationReceipt>, LoadError> {
    let items = value.as_array().ok_or(LoadError::Invalid)?;
    let has_identity = version >= PROCESS_EPOCH_SCHEMA_VERSION;
    let fields = if has_identity {
        OPERATION_FIELDS
    } else {
        LEGACY_OPERATION_FIELDS
    };
    let mut operations: Vec<OperationReceipt> = Vec::with_capacity(items.len());
    for item in items {
        let object = exact_object(item, fields)?;
        let id = parse_operation_id(require_string(object, "id")?)?;
        let source = if has_identity {
            parse_optional_identity_source(require_field(object, "identity_source")?)?
        } else {
            None
        };
        let epoch = if has_identity {
            optional_u64(object, "identity_epoch")?
        } else {
            None
        };
        let identity = match (source, epoch) {
            (Some(source), Some(epoch)) => Some(ReceiptIdentity { source, epoch }),
            (None, None) => None,
            _ => return Err(LoadError::Invalid),
        };
        if operations
            .iter()
            .any(|prior| prior.id == id && prior.identity == identity)
        {
            return Err(LoadError::Invalid);
        }
        operations.push(OperationReceipt {
            id,
            request_fingerprint: RequestFingerprint::from_digest(parse_fingerprint(object, "request_fingerprint")?),
            fingerprint: OperationFingerprint::from_digest(parse_fingerprint(object, "fingerprint")?),
            code: parse_outcome_code(require_string(object, "code")?)?,
            target_id: parse_session_id(require_string(object, "target_id")?)?,
            generation: require_u64(object, "generation")?,
            event_sequence: require_u64(object, "event_sequence")?,
            identity,
        });
    }
    Ok(operations)
}

fn parse_fingerprint(object: &Map<String, Value>, key: &str) -> Result<ContentHash, LoadError> {
    ContentHash::parse(require_string(object, key)?).ok_or(LoadError::Invalid)
}

fn parse_session_id(raw: &str) -> Result<SessionId, LoadError> {
    SessionId::new(raw).map_err(|_| LoadError::Invalid)
}

fn parse_optional_session_id(object: &Map<String, Value>, key: &str) -> Result<Option<SessionId>, LoadError> {
    match optional_string(object, key)? {
        Some(raw) => parse_session_id(raw).map(Some),
        None => Ok(None),
    }
}

fn parse_operation_id(raw: &str) -> Result<OperationId, LoadError> {
    OperationId::new(raw).map_err(|_| LoadError::Invalid)
}

fn parse_optional_reason(object: &Map<String, Value>, key: &str) -> Result<Option<CancellationReason>, LoadError> {
    match optional_string(object, key)? {
        Some(raw) => CancellationReason::new(raw).map(Some).ok_or(LoadError::Invalid),
        None => Ok(None),
    }
}

fn parse_mode(raw: &str) -> Result<Mode, LoadError> {
    [Mode::OneOff, Mode::Persistent]
        .into_iter()
        .find(|mode| mode.label() == raw)
        .ok_or(LoadError::Invalid)
}

fn parse_state(raw: &str) -> Result<State, LoadError> {
    [
        State::Idle,
        State::Queued,
        State::Running,
        State::AwaitingApproval,
        State::Interrupted,
        State::Completed,
        State::Failed,
        State::Cancelled,
        State::Archived,
    ]
    .into_iter()
    .find(|state| state.label() == raw)
    .ok_or(LoadError::Invalid)
}

fn parse_optional_state(value: &Value) -> Result<Option<State>, LoadError> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => parse_state(raw).map(Some),
        _ => Err(LoadError::Invalid),
    }
}

fn parse_queue_status(raw: &str) -> Result<QueueStatus, LoadError> {
    [
        QueueStatus::Pending,
        QueueStatus::Running,
        QueueStatus::AwaitingApproval,
        QueueStatus::Completed,
        QueueStatus::Failed,
        QueueStatus::Cancelled,
        QueueStatus::Interrupted,
    ]
    .into_iter()
    .find(|status| status.label() == raw)
    .ok_or(LoadError::Invalid)
}

fn parse_optional_queue_status(value: &Value) -> Result<Option<QueueStatus>, LoadError> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => parse_queue_status(raw).map(Some),
        _ => Err(LoadError::Invalid),
    }
}

fn parse_outcome_code(raw: &str) -> Result<OutcomeCode, LoadError> {
    [
        OutcomeCode::Created,
        OutcomeCode::MessageQueued,
        OutcomeCode::RelationshipChanged,
        OutcomeCode::Configured,
        OutcomeCode::LifecycleChanged,
        OutcomeCode::MilestoneEmitted,
    ]
    .into_iter()
    .find(|code| code.label() == raw)
    .ok_or(LoadError::Invalid)
}

fn parse_identity_source(raw: &str) -> Result<OperationIdentitySource, LoadError> {
    [OperationIdentitySource::Model, OperationIdentitySource::Human]
        .into_iter()
        .find(|source| source.label() == raw)
        .ok_or(LoadError::Invalid)
}

fn parse_optional_identity_source(value: &Value) -> Result<Option<OperationIdentitySource>, LoadError> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => parse_identity_source(raw).map(Some),
        _ => Err(LoadError::Invalid),
    }
}

fn parse_stop_condition(raw: &str) -> Result<StopCondition, LoadError> {
    [StopCondition::Terminal, StopCondition::DurationElapsed]
        .into_iter()
        .find(|condition| condition.label() == raw)
        .ok_or(LoadError::Invalid)
}

fn parse_permission_mode(raw: &str) -> Result<PermissionMode, LoadError> {
    PermissionMode::ALL
        .into_iter()
        .find(|mode| mode.label() == raw)
        .ok_or(LoadError::Invalid)
}

fn parse_optional_effort(value: &Value) -> Result<Option<trogonai_harness_types::config::ReasoningEffort>, LoadError> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => raw.parse().map(Some).map_err(|_| LoadError::Invalid),
        _ => Err(LoadError::Invalid),
    }
}

pub(crate) fn exact_object<'value>(
    value: &'value Value,
    keys: &[&str],
) -> Result<&'value Map<String, Value>, LoadError> {
    let object = require_object(value)?;
    if object.len() != keys.len() {
        return Err(LoadError::Invalid);
    }
    if object.keys().any(|key| !keys.contains(&key.as_str())) {
        return Err(LoadError::Invalid);
    }
    Ok(object)
}

fn require_object(value: &Value) -> Result<&Map<String, Value>, LoadError> {
    value.as_object().ok_or(LoadError::Invalid)
}

fn require_field<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Value, LoadError> {
    object.get(key).ok_or(LoadError::Invalid)
}

pub(crate) fn require_array<'value>(
    object: &'value Map<String, Value>,
    key: &str,
) -> Result<&'value Vec<Value>, LoadError> {
    require_field(object, key)?.as_array().ok_or(LoadError::Invalid)
}

pub(crate) fn require_string<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value str, LoadError> {
    require_field(object, key)?.as_str().ok_or(LoadError::Invalid)
}

fn optional_string<'value>(object: &'value Map<String, Value>, key: &str) -> Result<Option<&'value str>, LoadError> {
    match require_field(object, key)? {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(LoadError::Invalid),
    }
}

pub(crate) fn require_bool(object: &Map<String, Value>, key: &str) -> Result<bool, LoadError> {
    require_field(object, key)?.as_bool().ok_or(LoadError::Invalid)
}

fn require_u64(object: &Map<String, Value>, key: &str) -> Result<u64, LoadError> {
    require_field(object, key)?.as_u64().ok_or(LoadError::Invalid)
}

fn optional_u64(object: &Map<String, Value>, key: &str) -> Result<Option<u64>, LoadError> {
    match require_field(object, key)? {
        Value::Null => Ok(None),
        Value::Number(_) => require_u64(object, key).map(Some),
        _ => Err(LoadError::Invalid),
    }
}

fn require_i64(object: &Map<String, Value>, key: &str) -> Result<i64, LoadError> {
    require_field(object, key)?.as_i64().ok_or(LoadError::Invalid)
}

#[cfg(test)]
mod tests;
