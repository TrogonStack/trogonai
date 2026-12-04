//! What the runtime wrote down about the children it was asked to create.
//!
//! One root keeps one record of every create operation it carried out, so that
//! a create asked for twice produces one child and not two. Each entry names the
//! operation, what was asked for, and the child that answered it; the record
//! also carries the reservations still in flight, which is how a create that
//! crashed between asking and answering is told apart from one that never
//! happened at all.
//!
//! Reading is unforgiving. A record that does not say exactly what a record says
//! is refused rather than repaired, because a create replayed against a
//! half-understood record is a second child nobody asked for. The ceiling on
//! what the runtime will keep is enforced by dropping the oldest committed issuance, and
//! by remembering the window it left behind so that everything below it reads
//! back as expired rather than as absent.

use std::time::Duration;

/// Scoped reservation transactions over the authoritative session backend.
pub mod persistence;

use serde_json::{Map, Value};
use trogonai_harness_host::private_state::PrivateFileLock;
use trogonai_harness_host::{CancelToken, Clock, HostFailureError, Timer};
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::operation::BoundOperationId;

use crate::fingerprint::RequestFingerprint;
use crate::name::OperationId;
use crate::operation::{BoundOperationIdentity, OperationIdentityAuthority, OperationIdentitySource};

mod constants;

use constants::{
    CURRENT_FIELDS, ENTRY_FIELDS, LEGACY_FIELDS, LEGACY_SCHEMA_VERSION, LOCK_DEADLINE, LOCK_FILE,
    MAX_OUTSTANDING_OPERATIONS, MAX_RECORD_BYTES, PROCESS_EPOCH_FIELDS, PROCESS_EPOCH_SCHEMA_VERSION, RECORD_FILE,
    SCHEMA_VERSION,
};

/// One create the runtime carried out, and the child it produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The operation this entry replays.
    pub operation_id: OperationId,
    /// What was asked for, so that the same ask reads back the same child.
    pub request_fingerprint: RequestFingerprint,
    /// The child the ask produced.
    pub child_id: SessionId,
}

/// How a create operation came out.
///
/// The record cares about exactly one thing here: whether the reservation may
/// be let go, or whether whoever asked still owns the right to retry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityResolution {
    /// It produced a child, and the receipt says so.
    Receipt,
    /// It failed in a way retrying will not change.
    StableFailure,
    /// It stopped before anything was written.
    AbortedBeforeEffect,
    /// It is waiting on somebody to approve it.
    PendingApproval,
    /// It failed in a way retrying may change.
    RetryableFailure,
    /// The write landed or did not, and which cannot be told from here.
    CommitIndeterminate,
}

impl IdentityResolution {
    /// What the record does with the reservation this outcome settles.
    #[must_use]
    pub const fn finalization(self) -> IdentityFinalization {
        match self {
            Self::Receipt | Self::StableFailure | Self::AbortedBeforeEffect => IdentityFinalization::Retire,
            Self::PendingApproval | Self::RetryableFailure | Self::CommitIndeterminate => IdentityFinalization::Retain,
        }
    }
}

/// What becomes of a reservation once its operation has come out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityFinalization {
    /// Let it go: nothing will ask under this identity again.
    Retire,
    /// Keep it: whoever holds it may still retry under it.
    Retain,
}

/// What the record has to say about an operation identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityStatus {
    /// Nothing has been done under it, and it may still be used.
    Absent,
    /// It was done, and the record still holds what it produced.
    Retained,
    /// It fell below a window, so what it produced can no longer be replayed.
    Expired,
}

/// What a record has run out of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    /// As many creates are in flight as the runtime will keep track of.
    #[error("this root already holds as many create operations in flight as trogonai will track")]
    TooManyOutstanding,
    /// There is no next revision or issuance left to give.
    #[error("this root has run out of revisions to give")]
    Exhausted,
}

/// The record holds more than the runtime will keep, and nothing left in it may be
/// dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the create-operation record holds more than trogonai will keep")]
pub struct RecordTooLargeError;

/// The former name of [`RecordTooLargeError`].
pub type RecordTooLarge = RecordTooLargeError;

/// Why the record did not read back.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// What is filed there is not a record, or is some other root's.
    #[error("what this root has filed is not a create-operation record")]
    Invalid,
    /// It was written by a runtime that knows a shape this one does not.
    #[error("this create-operation record was written under schema version {0}")]
    UnsupportedSchema(u64),
    /// It holds more than the runtime will read.
    #[error("the create-operation record holds more than trogonai will read")]
    TooLarge,
    /// The session's managed children refused the read.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl LoadError {
    /// The word this refusal is reported under.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Invalid => "InvalidRecord",
            Self::UnsupportedSchema(_) => "UnsupportedSchema",
            Self::TooLarge => "RecordTooLarge",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

/// Why the record was not filed.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// The record is some other root's.
    #[error("this create-operation record belongs to another root")]
    IdentityMismatch,
    /// Retention could not bring it inside the ceiling.
    #[error(transparent)]
    TooLarge(#[from] RecordTooLargeError),
    /// The session's managed children refused the write.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl SaveError {
    /// The word this refusal is reported under.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::IdentityMismatch => "IdentityMismatch",
            Self::TooLarge(RecordTooLargeError) => "RecordTooLarge",
            Self::Child(ChildStoreError::CommitIndeterminate) => "CommitIndeterminate",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

/// Why the writer's lock was not taken.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another writer held it, and still held it when the wait ran out.
    #[error("another writer holds this root's create-operation record")]
    Busy,
    /// This host cannot promise a writer is alone with the record.
    #[error("this host cannot lock a root's create-operation record")]
    Unsupported,
    /// The session's managed children refused the lock.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl LockError {
    /// The word this refusal is reported under.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Busy => "LockBusy",
            Self::Unsupported => "LockUnsupported",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

fn child_failure_name(error: &ChildStoreError) -> &'static str {
    match error {
        ChildStoreError::PathUnsafe => "PathUnsafe",
        ChildStoreError::PermissionsUnsupported => "PrivateStatePermissionsUnsupported",
        _ => "StoreFailed",
    }
}

/// Every create one root carried out, and every one still in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The root this record belongs to.
    pub root_id: SessionId,
    /// How many times the record has changed.
    pub generation: u64,
    /// The creates that produced a child.
    pub entries: Vec<Entry>,
    /// The reservations nobody has settled yet.
    pub outstanding_operations: Vec<OperationId>,
    /// The highest issuance this root has handed out.
    pub identity_epoch_high: u64,
    /// Whether identities that carry no issuance may still be replayed.
    pub legacy_replay_closed: bool,
    /// The lowest model issuance still replayable.
    pub model_replay_floor: u64,
    /// The lowest human issuance still replayable.
    pub human_replay_floor: u64,
    /// The highest model issuance the record has an entry for.
    pub model_epoch_high: u64,
    /// The highest human issuance the record has an entry for.
    pub human_epoch_high: u64,
}

impl Record {
    /// A root that has created nothing yet.
    #[must_use]
    pub const fn new(root_id: SessionId) -> Self {
        Self {
            root_id,
            generation: 0,
            entries: Vec::new(),
            outstanding_operations: Vec::new(),
            identity_epoch_high: 0,
            legacy_replay_closed: false,
            model_replay_floor: 0,
            human_replay_floor: 0,
            model_epoch_high: 0,
            human_epoch_high: 0,
        }
    }

    /// What this operation produced, if the record still holds it.
    #[must_use]
    pub fn find(&self, operation_id: &OperationId) -> Option<&Entry> {
        self.entries.iter().find(|entry| &entry.operation_id == operation_id)
    }

    /// What the record has to say about an operation identity.
    ///
    /// [`IdentityStatus::Absent`] is the only answer that lets a caller go ahead
    /// and create: it means the record has never settled this identity and is
    /// still willing to.
    #[must_use]
    pub fn classify(&self, operation_id: &OperationId) -> IdentityStatus {
        if self.find(operation_id).is_some() {
            return IdentityStatus::Retained;
        }
        let Some(identity) = BoundOperationIdentity::of(operation_id) else {
            return if self.legacy_replay_closed {
                IdentityStatus::Expired
            } else {
                IdentityStatus::Absent
            };
        };
        if identity.authority == OperationIdentityAuthority::ProcessLocal {
            return IdentityStatus::Expired;
        }
        if self.has_outstanding(operation_id) {
            return IdentityStatus::Absent;
        }
        IdentityStatus::Expired
    }

    /// The issuance this invocation already holds, if it holds one.
    #[must_use]
    pub fn outstanding_epoch_for_invocation(
        &self,
        invocation_id: &str,
        source: OperationIdentitySource,
    ) -> Option<u64> {
        self.outstanding_operations.iter().find_map(|held| {
            let bound = BoundOperationId::parse(held.as_str())?;
            let matches =
                bound.matches_invocation(invocation_id) && OperationIdentitySource::from(bound.source()) == source;
            matches.then(|| bound.epoch())
        })
    }

    /// Whether this identity is one of the reservations still in flight.
    #[must_use]
    pub fn has_outstanding(&self, operation_id: &OperationId) -> bool {
        self.outstanding_operations.iter().any(|held| held == operation_id)
    }

    /// Takes the issuance this invocation will create under.
    ///
    /// Asking twice for the same invocation returns the same issuance, which is
    /// what makes a retry a retry rather than a second create.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::TooManyOutstanding`] when the root already holds
    /// as many reservations as the runtime will track, and [`RecordError::Exhausted`]
    /// when there is no next issuance or revision left.
    pub fn reserve_identity(
        &mut self,
        invocation_id: &str,
        source: OperationIdentitySource,
    ) -> Result<u64, RecordError> {
        if let Some(epoch) = self.outstanding_epoch_for_invocation(invocation_id, source) {
            return Ok(epoch);
        }
        if self.outstanding_operations.len() == MAX_OUTSTANDING_OPERATIONS {
            return Err(RecordError::TooManyOutstanding);
        }
        let epoch = self.identity_epoch_high.checked_add(1).ok_or(RecordError::Exhausted)?;
        let generation = self.generation.checked_add(1).ok_or(RecordError::Exhausted)?;
        let issued = BoundOperationId::issued(invocation_id, source.into(), epoch).to_string();
        let operation_id = OperationId::new(issued).expect("an operation id trogonai issued itself");
        self.outstanding_operations.push(operation_id);
        self.identity_epoch_high = epoch;
        self.generation = generation;
        Ok(epoch)
    }

    /// Lets go of a reservation, and says whether it was held.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::Exhausted`] when there is no next revision left.
    pub fn complete_identity(&mut self, operation_id: &OperationId) -> Result<bool, RecordError> {
        let Some(index) = self.outstanding_operations.iter().position(|held| held == operation_id) else {
            return Ok(false);
        };
        let generation = self.generation.checked_add(1).ok_or(RecordError::Exhausted)?;
        self.outstanding_operations.remove(index);
        self.generation = generation;
        Ok(true)
    }

    /// Settles a reservation the way its outcome asks for.
    ///
    /// # Errors
    ///
    /// Returns whatever [`Record::complete_identity`] returns.
    pub fn finalize_identity(
        &mut self,
        operation_id: &OperationId,
        finalization: IdentityFinalization,
    ) -> Result<bool, RecordError> {
        match finalization {
            IdentityFinalization::Retain => Ok(false),
            IdentityFinalization::Retire => self.complete_identity(operation_id),
        }
    }

    /// Writes down a create that produced a child.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError::Exhausted`] when there is no next revision left.
    pub fn append(&mut self, entry: Entry) -> Result<(), RecordError> {
        let next_generation = self.generation.checked_add(1).ok_or(RecordError::Exhausted)?;
        let identity = BoundOperationIdentity::of(&entry.operation_id);
        self.entries.push(entry);
        self.generation = next_generation;
        let Some(identity) = identity else {
            return Ok(());
        };
        self.legacy_replay_closed = true;
        if identity.authority != OperationIdentityAuthority::Manager {
            return Ok(());
        }
        match identity.source {
            OperationIdentitySource::Model => {
                self.model_epoch_high = self.model_epoch_high.max(identity.epoch);
            }
            OperationIdentitySource::Human => {
                self.human_epoch_high = self.human_epoch_high.max(identity.epoch);
            }
        }
        Ok(())
    }

    /// The bytes this record is filed as.
    #[must_use]
    pub fn render(&self) -> String {
        let mut object = Map::new();
        object.insert("schema_version".to_owned(), SCHEMA_VERSION.into());
        object.insert("root_id".to_owned(), self.root_id.as_str().into());
        object.insert("generation".to_owned(), self.generation.into());
        object.insert(
            "entries".to_owned(),
            Value::Array(self.entries.iter().map(render_entry).collect()),
        );
        object.insert(
            "outstanding_operations".to_owned(),
            Value::Array(
                self.outstanding_operations
                    .iter()
                    .map(|held| held.as_str().into())
                    .collect(),
            ),
        );
        object.insert("identity_epoch_high".to_owned(), self.identity_epoch_high.into());
        object.insert("legacy_replay_closed".to_owned(), self.legacy_replay_closed.into());
        object.insert("model_replay_floor".to_owned(), self.model_replay_floor.into());
        object.insert("human_replay_floor".to_owned(), self.human_replay_floor.into());
        object.insert("model_epoch_high".to_owned(), self.model_epoch_high.into());
        object.insert("human_epoch_high".to_owned(), self.human_epoch_high.into());
        Value::Object(object).to_string()
    }
}

fn render_entry(entry: &Entry) -> Value {
    let mut object = Map::new();
    object.insert("operation_id".to_owned(), entry.operation_id.as_str().into());
    object.insert(
        "request_fingerprint".to_owned(),
        entry.request_fingerprint.as_hash().to_string().into(),
    );
    object.insert("child_id".to_owned(), entry.child_id.as_str().into());
    Value::Object(object)
}

/// Reduces a record until it fits, dropping only what nothing needs.
///
/// The oldest committed issuance goes first, and the window it leaves behind
/// moves up with it so that what was dropped reads back as expired rather than
/// as never having happened.
///
/// # Errors
///
/// Returns [`RecordTooLargeError`] when a single entry is left and the record still
/// does not fit.
pub fn prepare_for_save(record: &mut Record) -> Result<(), RecordTooLargeError> {
    prepare_for_save_limit(record, MAX_RECORD_BYTES)
}

fn prepare_for_save_limit(record: &mut Record, byte_limit: usize) -> Result<(), RecordTooLargeError> {
    loop {
        if record.render().len() <= byte_limit {
            return Ok(());
        }
        if !evict_oldest_window(record) {
            return Err(RecordTooLargeError);
        }
    }
}

fn evict_oldest_window(record: &mut Record) -> bool {
    if record.entries.len() <= 1 {
        return false;
    }
    let Some(index) = oldest_committed_issuance_index(&record.entries) else {
        return false;
    };
    let identity = BoundOperationIdentity::of(&record.entries[index].operation_id);
    record.entries.remove(index);
    match identity {
        Some(identity) if identity.authority == OperationIdentityAuthority::Manager => {
            let next = identity.epoch.saturating_add(1);
            match identity.source {
                OperationIdentitySource::Model => {
                    record.model_replay_floor = record.model_replay_floor.max(next);
                }
                OperationIdentitySource::Human => {
                    record.human_replay_floor = record.human_replay_floor.max(next);
                }
            }
        }
        _ => record.legacy_replay_closed = true,
    }
    true
}

fn oldest_committed_issuance_index(entries: &[Entry]) -> Option<usize> {
    let mut selected: Option<(usize, u64)> = None;
    for (index, entry) in entries.iter().enumerate() {
        let Some(identity) = BoundOperationIdentity::of(&entry.operation_id) else {
            return Some(index);
        };
        if identity.authority == OperationIdentityAuthority::ProcessLocal {
            return Some(index);
        }
        if selected.is_none_or(|(_, epoch)| identity.epoch < epoch) {
            selected = Some((index, identity.epoch));
        }
    }
    selected.map(|(index, _)| index)
}

/// The create-operation record of one root.
///
/// A borrow of the session's managed children rather than a thing of its own.
/// The root it is expected to describe travels with the hold so that another
/// root's record is refused on the way in as well as on the way out.
#[derive(Debug)]
pub struct Store<'a> {
    capability: &'a mut SessionChildCapability,
    expected_root_id: SessionId,
}

impl<'a> Store<'a> {
    /// The create-operation record of the root this hold reaches.
    #[must_use]
    pub const fn new(capability: &'a mut SessionChildCapability, expected_root_id: SessionId) -> Self {
        Self {
            capability,
            expected_root_id,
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

    /// The record, or nothing when this root has never created anything.
    ///
    /// # Errors
    ///
    /// Returns [`LoadError::Invalid`] when what is filed there is not a record
    /// or belongs to another root, [`LoadError::UnsupportedSchema`] when it was
    /// written by a later runtime, [`LoadError::TooLarge`] when it holds more than
    /// The runtime will read, and [`LoadError::Child`] when the hold refuses.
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
        if record.root_id != self.expected_root_id {
            return Err(LoadError::Invalid);
        }
        Ok(Some(record))
    }

    /// Files the record, replacing whatever was there.
    ///
    /// What is written is the record after retention, which may hold fewer
    /// entries than what was handed in. The caller's record is left alone.
    ///
    /// # Errors
    ///
    /// Returns [`SaveError::IdentityMismatch`] when the record is another
    /// root's, [`SaveError::TooLarge`] when retention cannot bring it inside the
    /// ceiling, and [`SaveError::Child`] when the write refuses.
    pub async fn save(&mut self, record: &Record) -> Result<(), SaveError> {
        if record.root_id != self.expected_root_id {
            return Err(SaveError::IdentityMismatch);
        }
        let mut retained = record.clone();
        prepare_for_save(&mut retained)?;
        let bytes = retained.render();
        debug_assert!(bytes.len() <= MAX_RECORD_BYTES);
        self.capability
            .atomic_replace(ManagedChildKind::SubagentControl, &record_name(), bytes.as_bytes())
            .await?;
        Ok(())
    }
}

fn record_name() -> ManagedName {
    ManagedName::new(RECORD_FILE).expect("the create-operation record's own file name")
}

fn lock_name() -> ManagedName {
    ManagedName::new(LOCK_FILE).expect("the create-operation lock's own file name")
}

/// Encode transport bytes with the canonical save retention and validation.
///
/// # Errors
/// Preserves identity, consistency and size refusals before issuing a write.
pub fn encode_transport(record: &Record, expected: &SessionId) -> Result<Vec<u8>, SaveError> {
    if record.root_id != *expected {
        return Err(SaveError::IdentityMismatch);
    }
    let mut retained = record.clone();
    prepare_for_save(&mut retained)?;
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
    if record.root_id != *expected {
        return Err(LoadError::Invalid);
    }
    Ok(record)
}

fn parse_record(bytes: &[u8]) -> Result<Record, LoadError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| LoadError::Invalid)?;
    let version = require_u64(require_object(&value)?, "schema_version")?;
    if version != SCHEMA_VERSION && version != PROCESS_EPOCH_SCHEMA_VERSION && version != LEGACY_SCHEMA_VERSION {
        return Err(LoadError::UnsupportedSchema(version));
    }
    let current = version == SCHEMA_VERSION;
    let legacy = version == LEGACY_SCHEMA_VERSION;
    let object = exact_object(
        &value,
        if current {
            CURRENT_FIELDS
        } else if legacy {
            LEGACY_FIELDS
        } else {
            PROCESS_EPOCH_FIELDS
        },
    )?;
    let root_id = parse_session_id(require_string(object, "root_id")?)?;
    let entry_values = require_array(object, "entries")?;
    let generation = require_u64(object, "generation")?;
    if generation < u64::try_from(entry_values.len()).map_err(|_| LoadError::Invalid)? {
        return Err(LoadError::Invalid);
    }
    let legacy_replay_closed = if legacy {
        true
    } else {
        require_bool(object, "legacy_replay_closed")?
    };
    let stored_model_replay_floor = optional_window(object, "model_replay_floor", legacy)?;
    let stored_human_replay_floor = optional_window(object, "human_replay_floor", legacy)?;
    let stored_model_epoch_high = optional_window(object, "model_epoch_high", legacy)?;
    let stored_human_epoch_high = optional_window(object, "human_epoch_high", legacy)?;
    if stored_model_replay_floor > stored_model_epoch_high.saturating_add(1)
        || stored_human_replay_floor > stored_human_epoch_high.saturating_add(1)
    {
        return Err(LoadError::Invalid);
    }
    if !legacy_replay_closed
        && (stored_model_replay_floor != 0
            || stored_human_replay_floor != 0
            || stored_model_epoch_high != 0
            || stored_human_epoch_high != 0)
    {
        return Err(LoadError::Invalid);
    }
    let identity_epoch_high = if current {
        require_u64(object, "identity_epoch_high")?
    } else {
        0
    };

    let mut entries: Vec<Entry> = Vec::with_capacity(entry_values.len());
    for entry_value in entry_values {
        let entry_object = exact_object(entry_value, ENTRY_FIELDS)?;
        let operation_id = parse_operation_id(require_string(entry_object, "operation_id")?)?;
        if let Some(identity) = BoundOperationIdentity::of(&operation_id) {
            if !legacy_replay_closed {
                return Err(LoadError::Invalid);
            }
            if identity.authority == OperationIdentityAuthority::Manager && !current {
                return Err(LoadError::Invalid);
            }
            // A pre-migration identity kept across the move to manager issuance
            // replays exactly, but never counts towards the manager window.
            let pre_migration = identity.authority == OperationIdentityAuthority::ProcessLocal && current;
            let high = match identity.source {
                OperationIdentitySource::Model => stored_model_epoch_high,
                OperationIdentitySource::Human => stored_human_epoch_high,
            };
            if !pre_migration && identity.epoch > high {
                return Err(LoadError::Invalid);
            }
        }
        let child_id = parse_session_id(require_string(entry_object, "child_id")?)?;
        if entries
            .iter()
            .any(|prior| prior.operation_id == operation_id || prior.child_id == child_id)
        {
            return Err(LoadError::Invalid);
        }
        entries.push(Entry {
            operation_id,
            request_fingerprint: RequestFingerprint::from_digest(parse_fingerprint(
                entry_object,
                "request_fingerprint",
            )?),
            child_id,
        });
    }

    let mut outstanding_operations: Vec<OperationId> = Vec::new();
    if current {
        let held = require_array(object, "outstanding_operations")?;
        if held.len() > MAX_OUTSTANDING_OPERATIONS {
            return Err(LoadError::Invalid);
        }
        for item in held {
            let operation_id = parse_operation_id(item.as_str().ok_or(LoadError::Invalid)?)?;
            let identity = BoundOperationIdentity::of(&operation_id).ok_or(LoadError::Invalid)?;
            if identity.authority != OperationIdentityAuthority::Manager || identity.epoch > identity_epoch_high {
                return Err(LoadError::Invalid);
            }
            if outstanding_operations.contains(&operation_id) {
                return Err(LoadError::Invalid);
            }
            outstanding_operations.push(operation_id);
        }
    }

    let model_epoch_high = if current { stored_model_epoch_high } else { 0 };
    let human_epoch_high = if current { stored_human_epoch_high } else { 0 };
    if identity_epoch_high < model_epoch_high || identity_epoch_high < human_epoch_high {
        return Err(LoadError::Invalid);
    }
    Ok(Record {
        root_id,
        generation,
        entries,
        outstanding_operations,
        identity_epoch_high,
        legacy_replay_closed,
        model_replay_floor: if current { stored_model_replay_floor } else { 0 },
        human_replay_floor: if current { stored_human_replay_floor } else { 0 },
        model_epoch_high,
        human_epoch_high,
    })
}

fn optional_window(object: &Map<String, Value>, key: &str, legacy: bool) -> Result<u64, LoadError> {
    if legacy { Ok(0) } else { require_u64(object, key) }
}

fn parse_fingerprint(object: &Map<String, Value>, key: &str) -> Result<ContentHash, LoadError> {
    ContentHash::parse(require_string(object, key)?).ok_or(LoadError::Invalid)
}

fn parse_session_id(raw: &str) -> Result<SessionId, LoadError> {
    SessionId::new(raw).map_err(|_| LoadError::Invalid)
}

fn parse_operation_id(raw: &str) -> Result<OperationId, LoadError> {
    OperationId::new(raw).map_err(|_| LoadError::Invalid)
}

fn exact_object<'value>(value: &'value Value, keys: &[&str]) -> Result<&'value Map<String, Value>, LoadError> {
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

fn require_array<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Vec<Value>, LoadError> {
    require_field(object, key)?.as_array().ok_or(LoadError::Invalid)
}

fn require_string<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value str, LoadError> {
    require_field(object, key)?.as_str().ok_or(LoadError::Invalid)
}

fn require_bool(object: &Map<String, Value>, key: &str) -> Result<bool, LoadError> {
    require_field(object, key)?.as_bool().ok_or(LoadError::Invalid)
}

fn require_u64(object: &Map<String, Value>, key: &str) -> Result<u64, LoadError> {
    require_field(object, key)?.as_u64().ok_or(LoadError::Invalid)
}

#[cfg(test)]
mod tests;
