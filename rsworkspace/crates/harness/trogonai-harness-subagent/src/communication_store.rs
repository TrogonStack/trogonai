//! What one child's traffic looks like on disk, and how it reads back.
//!
//! Three things here are worth naming.
//!
//! Reading is *unforgiving*: an object with a key the schema does not define, an
//! id that is not an id, a status that disagrees with the evidence beside it,
//! all read as "not a record the runtime wrote" rather than being repaired. A record two
//! readers could disagree about is worse than no record.
//!
//! Writing is a *loop*, not a check. A ledger that is too big is reduced, in a
//! fixed order, until it fits: stopped work notifications go first, then a
//! migration to the capacity contract if the ledger now earns one, then resolved
//! approvals, then the oldest delivery, one at a time. What that loop cannot
//! reduce below the ceiling is refused, and which refusal it is depends on
//! whether the ledger is held to the capacity contract or only to the record
//! ceiling.
//!
//! Six schema versions read and one is written. The older ones differ in whether
//! a message is inlined or wrapped in a base64 envelope, whether a permission
//! grant's target is, whether the epochs written down are one process's or the
//! manager's, and whether an answered approval recorded the generation it was
//! answered at. Every one of them migrates on the way in, and a record that
//! earns the current capacity contract by fitting inside it is written back out
//! under the current version.

use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;

use serde_json::{Map, Value};
use trogonai_harness_contracts::{FileApprovalIntent, FileApprovalScope, MutationOperation, SessionGrant};
use trogonai_harness_host::private_state::PrivateFileLock;
use trogonai_harness_host::{CancelToken, Clock, HostFailureError, Timer};
use trogonai_harness_permissions::{FileApprovalRequest, SessionGrants};
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_text::diff::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::time::UnixMillis;

use crate::command::RelationshipAction;
use crate::communication::{
    ActivityToolName, AdmissionGrants, Approval, ApprovalProjection, ApprovalResolution, ApprovalStatus,
    ApprovalSubject, CAPACITY_CONTRACT_VERSION, ConsumerCursor, ConsumerId, Delivery, DeliveryContent, DeliveryPayload,
    IdentityFingerprint, Ledger, LedgerParts, MAX_IRREDUCIBLE_CANONICAL_BYTES, MAX_RETAINED_DELIVERY_CANONICAL_BYTES,
    MutationError, OperationReplay, PartialMessage, PreparedFingerprint, Projection, RelationshipApproval,
    ReplayWindow, ResolvedStatus, RetentionTarget, TerminalState, ToolActivity, ToolActivityPhase, WorkNotification,
    wire_record_json,
};
use crate::lifecycle::State;
use crate::name::{OperationId, SubagentName};
use crate::notification::{NotificationPolicy, StopCondition, TerminalEvents};

mod constants;

use constants::{
    APPROVAL_FIELDS, BASE64_DELIVERY_SCHEMA_VERSION, CURSOR_FIELDS, DELIVERY_FIELDS, ENVELOPE_FIELDS, FILE_FIELDS,
    GRANT_FIELDS, INTERVAL_FIELDS, LEDGER_FIELDS, LEGACY_SCHEMA_VERSION, LOCK_DEADLINE, LOCK_FILE, POLICY_FIELDS,
    PRE_CAPACITY_SCHEMA_VERSION, PREVIEW_FIELDS, PREVIEW_LINE_FIELDS, PREVIOUS_CAPACITY_SCHEMA_VERSION,
    PROCESS_EPOCH_SCHEMA_VERSION, RECORD_FIELDS, RECORD_FILE, RELATIONSHIP_FIELDS, RETENTION_TARGET_FIELDS,
    SCHEMA_VERSION, TERMINAL_EVENT_FIELDS, TOOL_ACTIVITY_FIELDS, WORK_NOTIFICATION_FIELDS,
};
pub use constants::{
    MAX_CANONICAL_RECORD_BYTES, MAX_RECORD_BYTES, METADATA_BUDGET_BYTES, MUTATION_RESERVE_BYTES,
    RETAINED_DELIVERY_BUDGET_BYTES, SUBSEQUENT_MUTATION_BUDGET_BYTES,
};

/// Something that stopped a communication record from being read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    /// This child has never had a communication record written for it.
    #[error("this child has no communication record")]
    NotFound,
    /// The bytes are not a record, or say something a record cannot mean.
    #[error("that is not a communication record trogonai wrote")]
    Invalid,
    /// The record names a schema version this runtime does not read.
    #[error("communication records written under schema version {0} are not readable here")]
    UnsupportedSchema(u64),
    /// The file holds more than the runtime will read.
    #[error("the communication record holds more than trogonai will read")]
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
            Self::NotFound => "CommunicationNotFound",
            Self::Invalid => "InvalidCommunicationRecord",
            Self::UnsupportedSchema(_) => "UnsupportedCommunicationSchema",
            Self::TooLarge => "CommunicationRecordTooLarge",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

/// Something that stopped a communication record from being written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SaveError {
    /// The ledger is some other child's.
    #[error("that ledger does not belong to this child")]
    IdentityMismatch,
    /// The ledger says something a record cannot mean.
    #[error("that ledger does not describe traffic trogonai could have left behind")]
    Invalid,
    /// What is left after reduction still exceeds the capacity contract.
    #[error("the ledger holds more than its capacity contract allows")]
    CapacityExceeded,
    /// What is left after reduction still exceeds the record ceiling.
    #[error("the communication record holds more than trogonai will keep")]
    TooLarge,
    /// The session's managed children refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl SaveError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::IdentityMismatch => "CommunicationIdentityMismatch",
            Self::Invalid => "InvalidCommunicationRecord",
            Self::CapacityExceeded => "CommunicationCapacityExceeded",
            Self::TooLarge => "CommunicationRecordTooLarge",
            Self::Child(ChildStoreError::CommitIndeterminate) => "CommunicationCommitIndeterminate",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

/// Something that stopped the record's lock from being taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LockError {
    /// Somebody else is writing this child's record.
    #[error("another writer holds this child's communication lock")]
    Busy,
    /// This machine cannot take the lock the record needs.
    #[error("this machine does not support locking the communication record")]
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
            Self::Busy => "CommunicationLockBusy",
            Self::Unsupported => "CommunicationLockUnsupported",
            Self::Child(error) => child_failure_name(error),
        }
    }
}

fn child_failure_name(error: &ChildStoreError) -> &'static str {
    match error {
        ChildStoreError::PathUnsafe => "CommunicationPathUnsafe",
        ChildStoreError::PermissionsUnsupported => "PrivateStatePermissionsUnsupported",
        _ => "CommunicationStoreFailed",
    }
}

/// Why a ledger could not be turned into a record that fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum EncodeError {
    /// The ledger is held to the capacity contract and exceeds it.
    #[error("the ledger holds more than its capacity contract allows")]
    CapacityExceeded,
    /// The ledger exceeds the record ceiling.
    #[error("the communication record holds more than trogonai will keep")]
    TooLarge,
}

/// The communication record of one child.
///
/// A borrow of the session's managed children rather than a thing of its own,
/// for the same reason the control record's hold is: the record is one file in
/// that store, and what may be done to it is whatever the hold allows.
#[derive(Debug)]
pub struct Store<'a> {
    capability: &'a mut SessionChildCapability,
    expected_session_id: SessionId,
}

impl<'a> Store<'a> {
    /// The communication record of the child this hold reaches.
    #[must_use]
    pub const fn new(capability: &'a mut SessionChildCapability, expected_session_id: SessionId) -> Self {
        Self {
            capability,
            expected_session_id,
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

    /// The ledger, or nothing when this child has never had one written.
    ///
    /// # Errors
    ///
    /// Returns [`LoadError::Invalid`] when what is filed there is not a record
    /// or describes some other child, [`LoadError::UnsupportedSchema`] when it
    /// was written by a later runtime, [`LoadError::TooLarge`] when it holds more
    /// than the runtime will read, and [`LoadError::Child`] when the hold refuses.
    pub async fn load_optional(&mut self) -> Result<Option<Ledger>, LoadError> {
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
        let ledger = decode(&bytes)?;
        if ledger.session_id() != &self.expected_session_id {
            return Err(LoadError::Invalid);
        }
        Ok(Some(ledger))
    }

    /// The ledger.
    ///
    /// # Errors
    ///
    /// Returns [`LoadError::NotFound`] when this child has never had one
    /// written, and otherwise whatever [`Store::load_optional`] returns.
    pub async fn load(&mut self) -> Result<Ledger, LoadError> {
        self.load_optional().await?.ok_or(LoadError::NotFound)
    }

    /// Files the ledger, replacing whatever was there.
    ///
    /// What is written is the ledger after reduction, which may retain fewer
    /// deliveries, approvals and work notifications than what was handed in. The
    /// caller's ledger is left alone.
    ///
    /// # Errors
    ///
    /// Returns [`SaveError::IdentityMismatch`] when the ledger is some other
    /// child's, [`SaveError::Invalid`] when it says something a record cannot
    /// mean, [`SaveError::CapacityExceeded`] or [`SaveError::TooLarge`] when
    /// reduction cannot bring it inside its ceiling, and [`SaveError::Child`]
    /// when the write refuses.
    pub async fn save(&mut self, ledger: &Ledger) -> Result<(), SaveError> {
        if ledger.session_id() != &self.expected_session_id {
            return Err(SaveError::IdentityMismatch);
        }
        if ledger.validate().is_err() {
            return Err(SaveError::Invalid);
        }
        let bytes = encode(ledger).map_err(|error| match error {
            EncodeError::CapacityExceeded => SaveError::CapacityExceeded,
            EncodeError::TooLarge => SaveError::TooLarge,
        })?;
        self.capability
            .atomic_replace(ManagedChildKind::SubagentControl, &record_name(), bytes.as_bytes())
            .await?;
        Ok(())
    }
}

fn record_name() -> ManagedName {
    const { ManagedName::from_static(RECORD_FILE) }
}

fn lock_name() -> ManagedName {
    const { ManagedName::from_static(LOCK_FILE) }
}

fn encode(ledger: &Ledger) -> Result<String, EncodeError> {
    encode_limit(ledger, MAX_RECORD_BYTES)
}

/// The record this ledger writes to, reduced until it fits under `byte_limit`.
fn encode_limit(ledger: &Ledger, byte_limit: usize) -> Result<String, EncodeError> {
    let mut retained = ledger.clone();
    retained.compact_stopped_work_notifications();
    let mut approvals_compacted = false;
    loop {
        if retained.capacity_version() == 0 && retained.capacity_contract_satisfied() {
            retained.set_capacity_version(CAPACITY_CONTRACT_VERSION);
            let migrated = encode_canonical(&retained);
            if migrated.len() <= byte_limit.min(MAX_CANONICAL_RECORD_BYTES) {
                return Ok(migrated);
            }
            retained.set_capacity_version(0);
        }
        let capacity_bound = retained.capacity_version() == CAPACITY_CONTRACT_VERSION;
        let canonical_limit = if capacity_bound {
            byte_limit.min(MAX_CANONICAL_RECORD_BYTES)
        } else {
            byte_limit
        };
        let bytes = encode_canonical(&retained);
        if bytes.len() <= canonical_limit {
            return Ok(bytes);
        }
        if !approvals_compacted {
            approvals_compacted = true;
            if retained.compact_resolved_approvals() {
                continue;
            }
        }
        if retained.deliveries().len() <= 1 {
            return Err(if capacity_bound {
                EncodeError::CapacityExceeded
            } else {
                EncodeError::TooLarge
            });
        }
        if let Err(error) = retained.evict_oldest_delivery() {
            return Err(match error {
                MutationError::CapacityExceeded => EncodeError::CapacityExceeded,
                _ => EncodeError::TooLarge,
            });
        }
    }
}

fn encode_canonical(ledger: &Ledger) -> String {
    let version = if ledger.capacity_version() == CAPACITY_CONTRACT_VERSION {
        SCHEMA_VERSION
    } else {
        PRE_CAPACITY_SCHEMA_VERSION
    };
    wire_record_json(version, ledger)
}

fn canonical_wire_byte_count(version: u64, ledger: &Ledger) -> usize {
    wire_record_json(version, ledger).len()
}

/// How the schema being read stores one piece of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextForm {
    /// As the JSON string it is.
    Inline,
    /// Inside `{"encoding":"base64","data":...}`.
    Base64,
}

/// What one schema version does differently from the one that supersedes it.
#[derive(Debug, Clone, Copy)]
struct WireForm {
    delivery_text: TextForm,
    grant_text: TextForm,
    identity_fingerprint_required: bool,
    backfill_resolved_revision: bool,
    force_replay_closed: bool,
}

/// Decode a bounded transport record using the canonical durable schema.
///
/// The expected identity is host-issued authority, never caller authorization.
///
/// # Errors
/// Preserves schema, malformed-record, size, and identity failures.
pub fn decode_transport(bytes: &[u8], expected: &SessionId) -> Result<Ledger, LoadError> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(LoadError::TooLarge);
    }
    let record = decode(bytes)?;
    if record.session_id() != expected {
        return Err(LoadError::Invalid);
    }
    Ok(record)
}

fn decode(bytes: &[u8]) -> Result<Ledger, LoadError> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(LoadError::TooLarge);
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| LoadError::Invalid)?;
    let header = value.as_object().ok_or(LoadError::Invalid)?;
    let version = header
        .get("schema_version")
        .ok_or(LoadError::Invalid)?
        .as_u64()
        .ok_or(LoadError::Invalid)?;
    match version {
        SCHEMA_VERSION => decode_v6(&value),
        BASE64_DELIVERY_SCHEMA_VERSION => decode_v5(&value),
        PREVIOUS_CAPACITY_SCHEMA_VERSION
        | PRE_CAPACITY_SCHEMA_VERSION
        | PROCESS_EPOCH_SCHEMA_VERSION
        | LEGACY_SCHEMA_VERSION => decode_legacy(&value, version),
        _ => Err(LoadError::UnsupportedSchema(version)),
    }
}

fn decode_v6(value: &Value) -> Result<Ledger, LoadError> {
    let mut parts = decode_ledger(
        value,
        SCHEMA_VERSION,
        WireForm {
            delivery_text: TextForm::Base64,
            grant_text: TextForm::Base64,
            identity_fingerprint_required: true,
            backfill_resolved_revision: false,
            force_replay_closed: false,
        },
    )?;
    if parts.capacity_version != CAPACITY_CONTRACT_VERSION {
        return Err(LoadError::Invalid);
    }
    parts.capacity_version = CAPACITY_CONTRACT_VERSION;
    let ledger = Ledger::from_parts(parts);
    ledger.validate().map_err(|_| LoadError::Invalid)?;
    if canonical_wire_byte_count(SCHEMA_VERSION, &ledger) > MAX_CANONICAL_RECORD_BYTES {
        return Err(LoadError::Invalid);
    }
    Ok(ledger)
}

fn decode_v5(value: &Value) -> Result<Ledger, LoadError> {
    let mut parts = decode_ledger(
        value,
        BASE64_DELIVERY_SCHEMA_VERSION,
        WireForm {
            delivery_text: TextForm::Base64,
            grant_text: TextForm::Inline,
            identity_fingerprint_required: false,
            backfill_resolved_revision: false,
            force_replay_closed: false,
        },
    )?;
    if parts.capacity_version != CAPACITY_CONTRACT_VERSION {
        return Err(LoadError::Invalid);
    }
    parts.capacity_version = 0;
    let mut ledger = Ledger::from_parts(parts);
    ledger.validate().map_err(|_| LoadError::Invalid)?;
    offer_capacity_contract(&mut ledger);
    Ok(ledger)
}

fn decode_legacy(value: &Value, version: u64) -> Result<Ledger, LoadError> {
    let process_epochs = version == PROCESS_EPOCH_SCHEMA_VERSION || version == LEGACY_SCHEMA_VERSION;
    let mut parts = decode_ledger(
        value,
        version,
        WireForm {
            delivery_text: TextForm::Inline,
            grant_text: TextForm::Inline,
            identity_fingerprint_required: false,
            backfill_resolved_revision: version == LEGACY_SCHEMA_VERSION,
            force_replay_closed: process_epochs,
        },
    )?;
    parts.capacity_version = 0;
    let mut ledger = Ledger::from_parts(parts);
    ledger.validate().map_err(|_| LoadError::Invalid)?;
    offer_capacity_contract(&mut ledger);
    Ok(ledger)
}

/// Puts the ledger on the current capacity contract, if it earns one.
///
/// Earning it means both satisfying the contract's collection budgets and
/// canonically encoding, under the version the runtime writes, to something that fits
/// inside the contract's ceiling. A record that only manages the first keeps the
/// looser ceiling it was read under.
fn offer_capacity_contract(ledger: &mut Ledger) {
    if !ledger.capacity_contract_satisfied() {
        return;
    }
    ledger.set_capacity_version(CAPACITY_CONTRACT_VERSION);
    if canonical_wire_byte_count(SCHEMA_VERSION, ledger) > MAX_CANONICAL_RECORD_BYTES {
        ledger.set_capacity_version(0);
    }
}

fn decode_ledger(value: &Value, version: u64, form: WireForm) -> Result<LedgerParts, LoadError> {
    let record = known_object(value, RECORD_FIELDS)?;
    if u64_field(record, "schema_version")? != version {
        return Err(LoadError::Invalid);
    }
    let wire = known_object(field(record, "ledger")?, LEDGER_FIELDS)?;

    let session_id = parse_session_id(text(wire, "session_id")?)?;
    let capacity_version = u64_or(wire, "capacity_version", 0)?;
    let generation = u64_or(wire, "generation", 0)?;
    let next_sequence = NonZeroU64::new(u64_or(wire, "next_sequence", 1)?).ok_or(LoadError::Invalid)?;

    let deliveries = array(wire, "deliveries")?
        .iter()
        .map(|entry| decode_delivery(entry, form.delivery_text))
        .collect::<Result<Vec<_>, _>>()?;
    let cursors = array(wire, "cursors")?
        .iter()
        .map(decode_cursor)
        .collect::<Result<Vec<_>, _>>()?;
    let retention_targets = match wire.get("retention_targets") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(entries)) => entries
            .iter()
            .map(decode_retention_target)
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(LoadError::Invalid),
    };
    let work_notifications = array(wire, "work_notifications")?
        .iter()
        .map(decode_work_notification)
        .collect::<Result<Vec<_>, _>>()?;
    let backfill = form.backfill_resolved_revision.then_some(generation);
    let approvals = array(wire, "approvals")?
        .iter()
        .map(|entry| decode_approval(entry, form, backfill))
        .collect::<Result<Vec<_>, _>>()?;
    let authority_grants = decode_authority_grants(array(wire, "authority_grants")?, form.grant_text)?;

    let mut closed = bool_or(wire, "legacy_operation_replay_closed", false)?;
    let mut model_floor = u64_or(wire, "model_replay_floor", 0)?;
    let mut human_floor = u64_or(wire, "human_replay_floor", 0)?;
    let mut model_high = u64_or(wire, "model_epoch_high", 0)?;
    let mut human_high = u64_or(wire, "human_epoch_high", 0)?;
    if form.force_replay_closed {
        closed = true;
        model_floor = 0;
        human_floor = 0;
        model_high = 0;
        human_high = 0;
    }
    let model = ReplayWindow::new(model_floor, model_high).ok_or(LoadError::Invalid)?;
    let human = ReplayWindow::new(human_floor, human_high).ok_or(LoadError::Invalid)?;
    let replay = OperationReplay::new(closed, model, human).ok_or(LoadError::Invalid)?;

    Ok(LedgerParts {
        session_id,
        capacity_version,
        generation,
        next_sequence,
        deliveries,
        cursors,
        retention_targets,
        work_notifications,
        approvals,
        parent_turn_evicted_through: u64_or(wire, "parent_turn_evicted_through", 0)?,
        authority_generation: u64_or(wire, "authority_generation", 0)?,
        authority_grants,
        replay,
    })
}

fn decode_delivery(value: &Value, form: TextForm) -> Result<Delivery, LoadError> {
    let object = known_object(value, DELIVERY_FIELDS)?;
    Ok(Delivery {
        sequence: u64_field(object, "sequence")?,
        revision: u64_field(object, "revision")?,
        id: parse_operation_id(text(object, "id")?)?,
        source_id: parse_session_id(text(object, "source_id")?)?,
        target_id: parse_session_id(text(object, "target_id")?)?,
        work_id: defaulted_text(object, "work_id")?.map(parse_operation_id).transpose()?,
        operation_id: defaulted_text(object, "operation_id")?
            .map(parse_operation_id)
            .transpose()?,
        timestamp_ms: UnixMillis::new(i64_field(object, "timestamp_ms")?),
        payload: decode_payload(field(object, "payload")?, form)?,
    })
}

fn decode_payload(value: &Value, form: TextForm) -> Result<DeliveryPayload, LoadError> {
    let object = value.as_object().ok_or(LoadError::Invalid)?;
    if object.len() != 1 {
        return Err(LoadError::Invalid);
    }
    let (tag, inner) = object.iter().next().ok_or(LoadError::Invalid)?;
    match tag.as_str() {
        "message" => Ok(DeliveryPayload::Message(parse_delivery_content(&decode_text(
            inner, form,
        )?)?)),
        "milestone" => Ok(DeliveryPayload::Milestone(parse_subagent_name(
            inner.as_str().ok_or(LoadError::Invalid)?,
        )?)),
        "terminal" => {
            let state = parse_state(inner.as_str().ok_or(LoadError::Invalid)?)?;
            TerminalState::of(state)
                .map(DeliveryPayload::Terminal)
                .ok_or(LoadError::Invalid)
        }
        "interval" => {
            let interval = known_object(inner, INTERVAL_FIELDS)?;
            let ticks = u32_field(interval, "coalesced_ticks")?;
            Ok(DeliveryPayload::Interval {
                state: parse_state(text(interval, "state")?)?,
                coalesced_ticks: NonZeroU32::new(ticks).ok_or(LoadError::Invalid)?,
            })
        }
        "approval" => Ok(DeliveryPayload::Approval(parse_delivery_content(
            inner.as_str().ok_or(LoadError::Invalid)?,
        )?)),
        "tool_activity" => {
            let activity = known_object(inner, TOOL_ACTIVITY_FIELDS)?;
            Ok(DeliveryPayload::ToolActivity(ToolActivity {
                tool_name: ActivityToolName::new(text(activity, "tool_name")?).map_err(|_| LoadError::Invalid)?,
                phase: parse_phase(text(activity, "phase")?)?,
            }))
        }
        _ => Err(LoadError::Invalid),
    }
}

fn decode_cursor(value: &Value) -> Result<ConsumerCursor, LoadError> {
    let object = known_object(value, CURSOR_FIELDS)?;
    let sequence = u64_or(object, "partial_message_sequence", 0)?;
    let offset = u64_or(object, "partial_message_offset", 0)?;
    let partial = match (NonZeroU64::new(sequence), NonZeroU64::new(offset)) {
        (None, None) => None,
        (Some(sequence), Some(offset)) => Some(PartialMessage { sequence, offset }),
        _ => return Err(LoadError::Invalid),
    };
    Ok(ConsumerCursor {
        consumer_id: ConsumerId::new(text(object, "consumer_id")?).map_err(|_| LoadError::Invalid)?,
        target_id: parse_session_id(text(object, "target_id")?)?,
        projection: match object.get("projection") {
            None => Projection::Human,
            Some(raw) => parse_projection(raw.as_str().ok_or(LoadError::Invalid)?)?,
        },
        acknowledged_sequence: u64_or(object, "acknowledged_sequence", 0)?,
        partial,
        stale: bool_or(object, "stale", false)?,
    })
}

fn decode_retention_target(value: &Value) -> Result<RetentionTarget, LoadError> {
    let object = known_object(value, RETENTION_TARGET_FIELDS)?;
    Ok(RetentionTarget {
        target_id: parse_session_id(text(object, "target_id")?)?,
        human_evicted_through: u64_or(object, "human_evicted_through", 0)?,
        parent_turn_evicted_through: u64_or(object, "parent_turn_evicted_through", 0)?,
    })
}

fn decode_work_notification(value: &Value) -> Result<WorkNotification, LoadError> {
    let object = known_object(value, WORK_NOTIFICATION_FIELDS)?;
    Ok(WorkNotification {
        work_id: parse_operation_id(text(object, "work_id")?)?,
        policy: decode_policy(field(object, "policy")?)?,
        started_at_ms: UnixMillis::new(i64_field(object, "started_at_ms")?),
        next_due_ms: nullable_i64(object, "next_due_ms")?.map(UnixMillis::new),
        stopped: bool_or(object, "stopped", false)?,
    })
}

fn decode_policy(value: &Value) -> Result<NotificationPolicy, LoadError> {
    let object = known_object(value, POLICY_FIELDS)?;
    let terminal = match object.get("terminal") {
        None => TerminalEvents {
            completed: true,
            failed: true,
            cancelled: true,
        },
        Some(raw) => {
            let events = known_object(raw, TERMINAL_EVENT_FIELDS)?;
            TerminalEvents {
                completed: bool_or(events, "completed", true)?,
                failed: bool_or(events, "failed", true)?,
                cancelled: bool_or(events, "cancelled", true)?,
            }
        }
    };
    Ok(NotificationPolicy {
        terminal,
        milestones: array(object, "milestones")?
            .iter()
            .map(|entry| parse_subagent_name(entry.as_str().ok_or(LoadError::Invalid)?))
            .collect::<Result<Vec<_>, _>>()?,
        report_interval_ms: defaulted_u64(object, "report_interval_ms")?,
        report_duration_ms: defaulted_u64(object, "report_duration_ms")?,
        stop_conditions: array(object, "stop_conditions")?
            .iter()
            .map(|entry| parse_stop_condition(entry.as_str().ok_or(LoadError::Invalid)?))
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn decode_approval(value: &Value, form: WireForm, backfill_revision: Option<u64>) -> Result<Approval, LoadError> {
    let object = known_object(value, APPROVAL_FIELDS)?;
    let work_id = nullable_text(object, "work_id")?.map(parse_operation_id).transpose()?;
    let relationship = match object.get("relationship") {
        None | Some(Value::Null) => None,
        Some(raw) => Some(decode_relationship(raw)?),
    };
    let command = match defaulted_value(object, "command") {
        None => None,
        Some(raw) => Some(ApprovalProjection::new(decode_text(raw, form.grant_text)?).map_err(|_| LoadError::Invalid)?),
    };
    let repository_git_programs = match defaulted_value(object, "repository_git_programs") {
        None => None,
        Some(raw) => Some(ApprovalProjection::new(decode_text(raw, form.grant_text)?).map_err(|_| LoadError::Invalid)?),
    };
    let file = match defaulted_value(object, "file") {
        None => None,
        Some(raw) => Some(decode_file(raw)?),
    };
    let grants = array(object, "grants")?
        .iter()
        .map(|entry| decode_grant(entry, form.grant_text))
        .collect::<Result<Vec<_>, _>>()?;

    let requires_review = match object.get("requires_grant_review") {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return Err(LoadError::Invalid),
    };
    let subject = match text(object, "kind")? {
        "tool" => {
            if relationship.is_some() {
                return Err(LoadError::Invalid);
            }
            ApprovalSubject::Tool {
                work_id: work_id.ok_or(LoadError::Invalid)?,
                command,
                repository_git_programs,
                file,
                grants: AdmissionGrants::new(grants)
                    .map_err(|_| LoadError::Invalid)?
                    .with_review(requires_review),
            }
        }
        "relationship" => {
            if work_id.is_some()
                || command.is_some()
                || repository_git_programs.is_some()
                || file.is_some()
                || requires_review
                || !grants.is_empty()
            {
                return Err(LoadError::Invalid);
            }
            ApprovalSubject::Relationship(relationship.ok_or(LoadError::Invalid)?)
        }
        _ => return Err(LoadError::Invalid),
    };

    let status = parse_approval_status(text(object, "status")?)?;
    let resolved_at = defaulted_i64(object, "resolved_at_ms")?;
    let resolved_revision = defaulted_u64(object, "resolved_revision")?.or_else(|| {
        (status != ApprovalStatus::Pending)
            .then_some(backfill_revision)
            .flatten()
    });
    let resolution = match status {
        ApprovalStatus::Pending => {
            if resolved_at.is_some() || resolved_revision.is_some() {
                return Err(LoadError::Invalid);
            }
            ApprovalResolution::Pending
        }
        _ => ApprovalResolution::Resolved {
            status: resolved_status(status).ok_or(LoadError::Invalid)?,
            at: UnixMillis::new(resolved_at.ok_or(LoadError::Invalid)?),
            revision: NonZeroU64::new(resolved_revision.ok_or(LoadError::Invalid)?).ok_or(LoadError::Invalid)?,
        },
    };

    let identity_fingerprint = match object.get("identity_fingerprint") {
        Some(raw) => IdentityFingerprint::from_hash(decode_digest(raw)?),
        None if form.identity_fingerprint_required => return Err(LoadError::Invalid),
        None => IdentityFingerprint::from_hash(ContentHash::from_bytes([0; 32])),
    };

    Ok(Approval {
        id: parse_operation_id(text(object, "id")?)?,
        child_id: parse_session_id(text(object, "child_id")?)?,
        root_id: parse_session_id(text(object, "root_id")?)?,
        subject,
        prepared_fingerprint: PreparedFingerprint::from_hash(decode_digest(field(object, "prepared_fingerprint")?)?),
        identity_fingerprint,
        label: parse_delivery_content(text(object, "label")?)?,
        explanation: nullable_text(object, "explanation")?
            .map(parse_delivery_content)
            .transpose()?,
        resolution,
        created_at_ms: UnixMillis::new(i64_field(object, "created_at_ms")?),
    })
}

fn decode_relationship(value: &Value) -> Result<RelationshipApproval, LoadError> {
    let object = known_object(value, RELATIONSHIP_FIELDS)?;
    RelationshipApproval::new(
        parse_relationship_action(text(object, "action")?)?,
        parse_session_id(text(object, "prospective_parent_id")?)?,
        parse_operation_id(text(object, "operation_id")?)?,
    )
    .ok_or(LoadError::Invalid)
}

fn decode_grant(value: &Value, form: TextForm) -> Result<SessionGrant, LoadError> {
    let object = known_object(value, GRANT_FIELDS)?;
    let mut grant = SessionGrant::new(
        text(object, "tool_name")?.to_owned(),
        decode_text(field(object, "target_path")?, form)?,
    );
    if let Some(matching) = object.get("target_matching") {
        grant.target_matching = serde_json::from_value(matching.clone()).map_err(|_| LoadError::Invalid)?;
    }
    Ok(grant)
}

/// The authority a record grants, refusing a pair it names twice.
///
/// Here they live in a set that quietly folds a duplicate away, so the refusal has to happen
/// while the list is still a list.
fn decode_authority_grants(entries: &[Value], form: TextForm) -> Result<SessionGrants, LoadError> {
    let mut decoded: Vec<SessionGrant> = Vec::with_capacity(entries.len());
    for entry in entries {
        let grant = decode_grant(entry, form)?;
        if decoded.contains(&grant) {
            return Err(LoadError::Invalid);
        }
        decoded.push(grant);
    }
    let mut grants = SessionGrants::new();
    for grant in decoded {
        grants.allow(grant);
    }
    Ok(grants)
}

fn decode_file(value: &Value) -> Result<FileApprovalRequest, LoadError> {
    let object = known_object(value, FILE_FIELDS)?;
    let preview = known_object(field(object, "preview")?, PREVIEW_FIELDS)?;
    let path = PreviewPath::new(
        text(preview, "path")?.to_owned(),
        usize_or(preview, "path_basename_start", 0)?,
        bool_or(preview, "path_source_truncated", false)?,
    )
    .map_err(|_| LoadError::Invalid)?;
    let lines = array(preview, "lines")?
        .iter()
        .map(decode_preview_line)
        .collect::<Result<Vec<_>, _>>()?;
    let summary = PreviewSummary {
        additions: usize_field(preview, "additions")?,
        deletions: usize_field(preview, "deletions")?,
        truncated: bool_field(preview, "truncated")?,
    };
    Ok(FileApprovalRequest::new(
        parse_mutation_operation(text(object, "kind")?)?,
        parse_file_intent(text(object, "intent")?)?,
        FileChangePreview::new(path, lines, summary).map_err(|_| LoadError::Invalid)?,
        decode_file_scope(field(object, "scope")?)?,
    ))
}

fn decode_file_scope(value: &Value) -> Result<FileApprovalScope, LoadError> {
    let object = value.as_object().ok_or(LoadError::Invalid)?;
    if object.len() != 1 {
        return Err(LoadError::Invalid);
    }
    let (tag, inner) = object.iter().next().ok_or(LoadError::Invalid)?;
    match tag.as_str() {
        "workspace_files" => {
            if inner.as_object().is_none_or(|empty| !empty.is_empty()) {
                return Err(LoadError::Invalid);
            }
            Ok(FileApprovalScope::WorkspaceFiles)
        }
        "external_tree" => Ok(FileApprovalScope::ExternalTree(
            inner.as_str().ok_or(LoadError::Invalid)?.to_owned(),
        )),
        _ => Err(LoadError::Invalid),
    }
}

fn decode_preview_line(value: &Value) -> Result<PreviewRow<String>, LoadError> {
    let object = known_object(value, PREVIEW_LINE_FIELDS)?;
    let old_line = defaulted_u32(object, "old_line")?;
    let new_line = defaulted_u32(object, "new_line")?;
    let content = text(object, "text")?.to_owned();
    match text(object, "op")? {
        "context" => Ok(PreviewRow::Context {
            old_line,
            new_line,
            text: content,
        }),
        "addition" => Ok(PreviewRow::Addition {
            new_line,
            text: content,
        }),
        "deletion" => Ok(PreviewRow::Deletion {
            old_line,
            text: content,
        }),
        "elision" => Ok(PreviewRow::Elision { text: content }),
        "notice" => Ok(PreviewRow::Notice { text: content }),
        _ => Err(LoadError::Invalid),
    }
}

/// One piece of stored text, read the way this schema stores it.
fn decode_text(value: &Value, form: TextForm) -> Result<String, LoadError> {
    match form {
        TextForm::Inline => Ok(value.as_str().ok_or(LoadError::Invalid)?.to_owned()),
        TextForm::Base64 => {
            let envelope = known_object(value, ENVELOPE_FIELDS)?;
            if text(envelope, "encoding")? != "base64" {
                return Err(LoadError::Invalid);
            }
            let bytes =
                trogonai_harness_text::base64::decode(text(envelope, "data")?).map_err(|_| LoadError::Invalid)?;
            String::from_utf8(bytes).map_err(|_| LoadError::Invalid)
        }
    }
}

/// It writes a byte array as JSON text when the bytes happen to be valid UTF-8
/// and as an array of numbers when they do not, and reads both back.
fn decode_digest(value: &Value) -> Result<ContentHash, LoadError> {
    let mut bytes = [0u8; 32];
    match value {
        Value::String(text) => {
            let raw = text.as_bytes();
            if raw.len() != bytes.len() {
                return Err(LoadError::Invalid);
            }
            bytes.copy_from_slice(raw);
        }
        Value::Array(entries) => {
            if entries.len() != bytes.len() {
                return Err(LoadError::Invalid);
            }
            for (slot, entry) in bytes.iter_mut().zip(entries) {
                *slot = entry
                    .as_u64()
                    .and_then(|number| u8::try_from(number).ok())
                    .ok_or(LoadError::Invalid)?;
            }
        }
        _ => return Err(LoadError::Invalid),
    }
    Ok(ContentHash::from_bytes(bytes))
}

fn parse_session_id(raw: &str) -> Result<SessionId, LoadError> {
    SessionId::new(raw).map_err(|_| LoadError::Invalid)
}

fn parse_operation_id(raw: &str) -> Result<OperationId, LoadError> {
    OperationId::new(raw).map_err(|_| LoadError::Invalid)
}

fn parse_subagent_name(raw: &str) -> Result<SubagentName, LoadError> {
    SubagentName::new(raw).map_err(|_| LoadError::Invalid)
}

fn parse_delivery_content(raw: &str) -> Result<DeliveryContent, LoadError> {
    DeliveryContent::new(raw).map_err(|_| LoadError::Invalid)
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

fn parse_projection(raw: &str) -> Result<Projection, LoadError> {
    [Projection::Human, Projection::ParentTurn]
        .into_iter()
        .find(|projection| projection.label() == raw)
        .ok_or(LoadError::Invalid)
}

fn parse_phase(raw: &str) -> Result<ToolActivityPhase, LoadError> {
    [
        ToolActivityPhase::Started,
        ToolActivityPhase::Succeeded,
        ToolActivityPhase::Failed,
        ToolActivityPhase::Denied,
    ]
    .into_iter()
    .find(|phase| phase.label() == raw)
    .ok_or(LoadError::Invalid)
}

fn parse_stop_condition(raw: &str) -> Result<StopCondition, LoadError> {
    [StopCondition::Terminal, StopCondition::DurationElapsed]
        .into_iter()
        .find(|condition| condition.label() == raw)
        .ok_or(LoadError::Invalid)
}

fn parse_relationship_action(raw: &str) -> Result<RelationshipAction, LoadError> {
    [
        RelationshipAction::Attach,
        RelationshipAction::Detach,
        RelationshipAction::Reparent,
    ]
    .into_iter()
    .find(|action| action.label() == raw)
    .ok_or(LoadError::Invalid)
}

fn parse_approval_status(raw: &str) -> Result<ApprovalStatus, LoadError> {
    [
        ApprovalStatus::Pending,
        ApprovalStatus::AllowedOnce,
        ApprovalStatus::AllowedAlways,
        ApprovalStatus::Denied,
        ApprovalStatus::Cancelled,
        ApprovalStatus::Stale,
        ApprovalStatus::Consumed,
    ]
    .into_iter()
    .find(|status| status.label() == raw)
    .ok_or(LoadError::Invalid)
}

fn resolved_status(status: ApprovalStatus) -> Option<ResolvedStatus> {
    [
        ResolvedStatus::AllowedOnce,
        ResolvedStatus::AllowedAlways,
        ResolvedStatus::Denied,
        ResolvedStatus::Cancelled,
        ResolvedStatus::Stale,
        ResolvedStatus::Consumed,
    ]
    .into_iter()
    .find(|resolved| resolved.status() == status)
}

fn parse_mutation_operation(raw: &str) -> Result<MutationOperation, LoadError> {
    [MutationOperation::Write, MutationOperation::Edit]
        .into_iter()
        .find(|operation| operation.tag_name() == raw)
        .ok_or(LoadError::Invalid)
}

fn parse_file_intent(raw: &str) -> Result<FileApprovalIntent, LoadError> {
    [FileApprovalIntent::Mutation, FileApprovalIntent::EqualityDisclosure]
        .into_iter()
        .find(|intent| intent.tag_name() == raw)
        .ok_or(LoadError::Invalid)
}

/// An object whose keys the schema all defines.
fn known_object<'value>(value: &'value Value, keys: &[&str]) -> Result<&'value Map<String, Value>, LoadError> {
    let object = value.as_object().ok_or(LoadError::Invalid)?;
    if object.keys().any(|key| !keys.contains(&key.as_str())) {
        return Err(LoadError::Invalid);
    }
    Ok(object)
}

fn field<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Value, LoadError> {
    object.get(key).ok_or(LoadError::Invalid)
}

fn defaulted_value<'value>(object: &'value Map<String, Value>, key: &str) -> Option<&'value Value> {
    match object.get(key) {
        None | Some(Value::Null) => None,
        Some(value) => Some(value),
    }
}

fn text<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value str, LoadError> {
    field(object, key)?.as_str().ok_or(LoadError::Invalid)
}

fn nullable_text<'value>(object: &'value Map<String, Value>, key: &str) -> Result<Option<&'value str>, LoadError> {
    match field(object, key)? {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(LoadError::Invalid),
    }
}

fn defaulted_text<'value>(object: &'value Map<String, Value>, key: &str) -> Result<Option<&'value str>, LoadError> {
    match defaulted_value(object, key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(LoadError::Invalid),
    }
}

fn array<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Vec<Value>, LoadError> {
    field(object, key)?.as_array().ok_or(LoadError::Invalid)
}

fn u64_field(object: &Map<String, Value>, key: &str) -> Result<u64, LoadError> {
    field(object, key)?.as_u64().ok_or(LoadError::Invalid)
}

fn u64_or(object: &Map<String, Value>, key: &str, default: u64) -> Result<u64, LoadError> {
    match object.get(key) {
        None => Ok(default),
        Some(value) => value.as_u64().ok_or(LoadError::Invalid),
    }
}

fn defaulted_u64(object: &Map<String, Value>, key: &str) -> Result<Option<u64>, LoadError> {
    match defaulted_value(object, key) {
        None => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or(LoadError::Invalid),
    }
}

fn defaulted_u32(object: &Map<String, Value>, key: &str) -> Result<Option<u32>, LoadError> {
    match defaulted_u64(object, key)? {
        None => Ok(None),
        Some(number) => u32::try_from(number).map(Some).map_err(|_| LoadError::Invalid),
    }
}

fn u32_field(object: &Map<String, Value>, key: &str) -> Result<u32, LoadError> {
    u32::try_from(u64_field(object, key)?).map_err(|_| LoadError::Invalid)
}

fn usize_field(object: &Map<String, Value>, key: &str) -> Result<usize, LoadError> {
    usize::try_from(u64_field(object, key)?).map_err(|_| LoadError::Invalid)
}

fn usize_or(object: &Map<String, Value>, key: &str, default: usize) -> Result<usize, LoadError> {
    match object.get(key) {
        None => Ok(default),
        Some(_) => usize_field(object, key),
    }
}

fn i64_field(object: &Map<String, Value>, key: &str) -> Result<i64, LoadError> {
    field(object, key)?.as_i64().ok_or(LoadError::Invalid)
}

fn nullable_i64(object: &Map<String, Value>, key: &str) -> Result<Option<i64>, LoadError> {
    match field(object, key)? {
        Value::Null => Ok(None),
        value => value.as_i64().map(Some).ok_or(LoadError::Invalid),
    }
}

fn defaulted_i64(object: &Map<String, Value>, key: &str) -> Result<Option<i64>, LoadError> {
    match defaulted_value(object, key) {
        None => Ok(None),
        Some(value) => value.as_i64().map(Some).ok_or(LoadError::Invalid),
    }
}

fn bool_field(object: &Map<String, Value>, key: &str) -> Result<bool, LoadError> {
    field(object, key)?.as_bool().ok_or(LoadError::Invalid)
}

fn bool_or(object: &Map<String, Value>, key: &str, default: bool) -> Result<bool, LoadError> {
    match object.get(key) {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or(LoadError::Invalid),
    }
}

/// Encode the canonical bounded ledger for transport.
///
/// # Errors
/// Preserves invalid, capacity and size refusals.
pub fn encode_transport(ledger: &Ledger) -> Result<Vec<u8>, SaveError> {
    if ledger.validate().is_err() {
        return Err(SaveError::Invalid);
    }
    encode(ledger).map(String::into_bytes).map_err(|error| match error {
        EncodeError::CapacityExceeded => SaveError::CapacityExceeded,
        EncodeError::TooLarge => SaveError::TooLarge,
    })
}

#[cfg(test)]
mod tests;
