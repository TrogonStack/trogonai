use std::collections::HashMap;

use crate::state_blob::BlobKv;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::protocol::{
    CleanupOutcome, EffectCertainty, OutgoingMessage, OutgoingTimeout, Promise, ReconcileOutcome,
    RetryFailureClass, RetryPolicyId, Schedule, Task, TaskParking, Value, TAG_EXTERNAL, TAG_SCOPE,
    TAG_TARGET, TAG_TIMER,
};

// ---- kvKey ----

pub fn kv_key(origin: &str) -> String {
    if origin.len() > 1024 {
        return format!("origin.{:x}", Sha256::digest(origin.as_bytes()));
    }
    legacy_kv_key(origin)
}

fn legacy_kv_key(origin: &str) -> String {
    URL_SAFE_NO_PAD.encode(origin.as_bytes())
}

pub fn valid_origin_key(origin: &str, key: &str) -> bool {
    key == kv_key(origin) || key == legacy_kv_key(origin)
}

pub async fn resolve_origin_key<IO: BlobKv + Sync>(
    io: &IO,
    origin: &str,
) -> Result<String, StoreError> {
    resolve_origin_key_bounded(io, origin, PayloadLimit::unbounded()).await
}

pub async fn resolve_origin_key_bounded<IO: BlobKv + Sync>(
    io: &IO,
    origin: &str,
    limit: PayloadLimit,
) -> Result<String, StoreError> {
    let canonical = kv_key(origin);
    if origin.len() <= 1024 {
        return Ok(canonical);
    }
    let legacy = legacy_kv_key(origin);
    if io
        .authoritative_entry_bounded(&legacy, limit)
        .await?
        .is_some()
    {
        if io
            .authoritative_entry_bounded(&canonical, limit)
            .await?
            .is_some()
        {
            return Err(StoreError::Kv(
                "ambiguous legacy and bounded origin heads".into(),
            ));
        }
        return Ok(legacy);
    }
    Ok(canonical)
}

// ---- Stored types ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPromise {
    pub id: String,
    pub state: String,
    pub param: Value,
    pub value: Value,
    pub tags: HashMap<String, String>,
    #[serde(rename = "timeoutAt")]
    pub timeout_at: i64,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "settledAt", skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    #[serde(rename = "settlementSeq", skip_serializing_if = "Option::is_none")]
    pub settlement_seq: Option<u64>,
}

impl StoredPromise {
    pub fn is_pending(&self) -> bool {
        self.state == "pending"
    }

    pub fn is_settled(&self) -> bool {
        self.state != "pending"
    }

    pub fn has_target(&self) -> bool {
        self.tags
            .get(TAG_TARGET)
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    pub fn is_timer(&self) -> bool {
        self.tags
            .get(TAG_TIMER)
            .map(|s| s == "true")
            .unwrap_or(false)
    }

    pub fn is_external(&self) -> bool {
        self.has_target()
            || self.is_timer()
            || self
                .tags
                .get(TAG_EXTERNAL)
                .map(|s| s == "true")
                .unwrap_or(false)
            || self
                .tags
                .get(TAG_SCOPE)
                .map(|s| s == "global")
                .unwrap_or(false)
    }

    pub fn to_promise(&self) -> Promise {
        let mut tags = self.tags.clone();
        tags.remove(crate::constants::TAG_ARCHIVE);
        Promise {
            id: self.id.clone(),
            state: self.state.clone(),
            param: self.param.clone(),
            value: self.value.clone(),
            tags,
            timeout_at: self.timeout_at,
            created_at: self.created_at,
            settled_at: self.settled_at,
            settlement_seq: self.settlement_seq,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredTask {
    pub id: String,
    pub state: String,
    pub version: i32,
    pub resumes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<String>,
    #[serde(rename = "timeoutAt", skip_serializing_if = "Option::is_none")]
    pub timeout_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    #[serde(rename = "attemptCount", skip_serializing_if = "Option::is_none")]
    pub attempt_count: Option<u64>,
    #[serde(rename = "policyId", skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<RetryPolicyId>,
    #[serde(rename = "failureClass", skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<RetryFailureClass>,
    #[serde(rename = "nextRetryAt", skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parked: Option<TaskParking>,
    /// True when the previous acquisition ended without fulfillment, so the
    /// next acquisition starts a new attempt. Kept out of the wire record.
    #[serde(default, rename = "attemptEnded", skip_serializing_if = "is_false")]
    pub attempt_ended: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

impl StoredTask {
    pub(crate) fn pending(id: String, timeout_at: Option<i64>) -> Self {
        Self {
            id,
            state: "pending".to_owned(),
            version: 0,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            timeout_at,
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        }
    }

    pub fn to_task(&self) -> Task {
        Task {
            id: self.id.clone(),
            state: self.state.clone(),
            version: self.version,
            resumes: self.resumes.clone(),
            ttl: self.ttl,
            pid: self.pid.clone(),
            attempt: self.attempt,
            attempt_count: self.attempt_count,
            policy_id: self.policy_id.clone(),
            failure_class: self.failure_class,
            next_retry_at: self.next_retry_at,
            parked: self.parked.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSchedule {
    pub id: String,
    pub cron: String,
    #[serde(rename = "promiseId")]
    pub promise_id: String,
    #[serde(rename = "promiseTimeout")]
    pub promise_timeout: i64,
    #[serde(rename = "promiseParam")]
    pub promise_param: Value,
    #[serde(rename = "promiseTags")]
    pub promise_tags: HashMap<String, String>,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "nextRunAt")]
    pub next_run_at: i64,
    #[serde(rename = "lastRunAt", skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    #[serde(
        default,
        rename = "catchUpUntil",
        skip_serializing_if = "Option::is_none"
    )]
    pub catch_up_until: Option<i64>,
    /// Defaults on deserialize because the response-envelope `Schedule` shape
    /// (which the Connect bridge re-parses) does not carry the token.
    #[serde(default)]
    pub token: String,
}

impl StoredSchedule {
    pub fn to_schedule(&self) -> Schedule {
        Schedule {
            id: self.id.clone(),
            cron: self.cron.clone(),
            promise_id: self.promise_id.clone(),
            promise_timeout: self.promise_timeout,
            promise_param: self.promise_param.clone(),
            promise_tags: self.promise_tags.clone(),
            created_at: self.created_at,
            next_run_at: self.next_run_at,
            last_run_at: self.last_run_at,
        }
    }
}

// ---- Signal inbox ----

pub const DEFAULT_SIGNAL_INBOX_CAPACITY: usize = 1024;
pub const DEFAULT_SIGNAL_CAPACITY: usize = 256;
pub const MAX_SIGNAL_INBOX_CAPACITY: usize = 1_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSignalMessage {
    pub sequence: u64,
    pub signal: String,
    #[serde(rename = "messageId")]
    pub message_id: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(rename = "payloadHash")]
    pub payload_hash: String,
    pub state: String,
    #[serde(rename = "timeoutAt", skip_serializing_if = "Option::is_none")]
    pub timeout_at: Option<i64>,
    #[serde(rename = "acceptedAt")]
    pub accepted_at: i64,
    #[serde(rename = "deliveredAt", skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    #[serde(rename = "deliveryCount", default)]
    pub delivery_count: u64,
    #[serde(default)]
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSignalDedupe {
    pub signal: String,
    #[serde(rename = "messageId")]
    pub message_id: String,
    #[serde(rename = "payloadHash")]
    pub payload_hash: String,
    pub sequence: u64,
    pub state: String,
    #[serde(rename = "timeoutAt", skip_serializing_if = "Option::is_none")]
    pub timeout_at: Option<i64>,
    #[serde(rename = "acceptedAt")]
    pub accepted_at: i64,
    #[serde(rename = "deliveredAt", skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<i64>,
    #[serde(rename = "deliveryCount", default)]
    pub delivery_count: u64,
    #[serde(default)]
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalWaiter {
    #[serde(rename = "taskId")]
    pub task_id: String,
    pub signal: String,
    pub generation: u64,
    pub cursor: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalInbox {
    pub id: String,
    pub state: String,
    #[serde(rename = "activeGeneration", default)]
    pub active_generation: u64,
    #[serde(rename = "generationTask", skip_serializing_if = "Option::is_none")]
    pub generation_task: Option<String>,
    #[serde(default = "default_signal_inbox_capacity")]
    pub capacity: usize,
    #[serde(
        rename = "signalCapacity",
        default = "default_signal_capacity_per_signal"
    )]
    pub signal_capacity: usize,
    #[serde(rename = "nextSequence", default)]
    pub next_sequence: HashMap<String, u64>,
    #[serde(rename = "receiveCursor", default)]
    pub receive_cursor: HashMap<String, u64>,
    #[serde(default)]
    pub queued: usize,
    #[serde(rename = "queuedBySignal", default)]
    pub queued_by_signal: HashMap<String, usize>,
    #[serde(default)]
    pub messages: HashMap<String, StoredSignalMessage>,
    #[serde(default)]
    pub dedupe: HashMap<String, StoredSignalDedupe>,
    #[serde(rename = "messageIndex", default)]
    pub message_index: HashMap<String, std::collections::BTreeMap<u64, String>>,
    #[serde(default)]
    pub assignments: HashMap<String, String>,
    #[serde(default)]
    pub waiters: Vec<SignalWaiter>,
}

fn default_signal_inbox_capacity() -> usize {
    DEFAULT_SIGNAL_INBOX_CAPACITY
}

fn default_signal_capacity_per_signal() -> usize {
    DEFAULT_SIGNAL_CAPACITY
}

impl SignalInbox {
    pub fn new(id: &str) -> Self {
        SignalInbox {
            id: id.to_owned(),
            state: "open".to_owned(),
            active_generation: 0,
            generation_task: None,
            capacity: DEFAULT_SIGNAL_INBOX_CAPACITY,
            signal_capacity: DEFAULT_SIGNAL_CAPACITY,
            next_sequence: HashMap::new(),
            receive_cursor: HashMap::new(),
            queued: 0,
            queued_by_signal: HashMap::new(),
            messages: HashMap::new(),
            dedupe: HashMap::new(),
            message_index: HashMap::new(),
            assignments: HashMap::new(),
            waiters: Vec::new(),
        }
    }
}

// ---- Cancellation ----

/// Bounds on the child and detached summaries retained on one record. The
/// propagation walk itself is not truncated, only the observable summary.
pub const MAX_CANCEL_CHILD_SUMMARIES: usize = 256;
pub const MAX_CANCEL_DETACHED_SUMMARIES: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelReason {
    pub version: u32,
    pub code: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
    /// The engine has no authenticated principal, so caller-supplied
    /// requester values are always marked unauthenticated.
    pub requester_authenticated: bool,
    pub requested_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelLease {
    pub pid: String,
    pub version: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelEffect {
    pub certainty: EffectCertainty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelCleanup {
    pub outcome: CleanupOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelWorkerAck {
    pub pid: String,
    pub version: i32,
    pub effect: CancelEffect,
    pub cleanup: CancelCleanup,
    pub acknowledged_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelChildSummary {
    pub id: String,
    pub state: String,
    pub canceled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelDetachedSummary {
    pub id: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelReconciliation {
    pub outcome: ReconcileOutcome,
    pub evidence: String,
    pub reconciled_at: i64,
}

/// Retained outcome of one cancel operation. One record exists per run id;
/// child records reference the root cancel that created them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancellationRecord {
    pub id: String,
    pub cancel_id: String,
    pub root_id: String,
    pub root_cancel_id: String,
    /// accepted, worker_observed, acknowledged, or reconciled.
    pub stage: String,
    /// canceled or completed_before_cancel.
    pub winner: String,
    pub reason: CancelReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<CancelLease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<CancelWorkerAck>,
    pub effect: CancelEffect,
    #[serde(default)]
    pub children: Vec<CancelChildSummary>,
    #[serde(default)]
    pub detached: Vec<CancelDetachedSummary>,
    #[serde(default)]
    pub children_truncated: bool,
    #[serde(default)]
    pub detached_truncated: bool,
    pub accepted_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_observed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciled_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation: Option<CancelReconciliation>,
    pub root_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
    pub intent_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconcile_digest: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancellationNotice {
    pub id: String,
    pub cancel_id: String,
    pub stage: String,
    pub reason: CancelReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<CancelLease>,
    pub effect: CancelEffect,
    pub accepted_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_observed_at: Option<i64>,
}

// ---- Compensation ----

pub const MAX_COMPENSATION_ACTION_SUMMARIES: usize = 256;

fn compensation_record_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompensationFailure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_id: Option<String>,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompensationActionReport {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<CompensationFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    pub pid: String,
    pub version: i32,
    pub reported_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompensationActionRecord {
    pub action_id: String,
    pub target_child_id: String,
    pub compensation_child_id: String,
    pub declaration_index: u32,
    pub order: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// not_started, in_progress, completed, failed, or unknown.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<CompensationFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub reports: Vec<CompensationActionReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_wait_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_resolutions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeedsIntervention {
    pub action_id: String,
    pub failure: CompensationFailure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default)]
    pub allowed_resolutions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_wait_id: Option<String>,
    /// open or resolved.
    pub status: String,
    pub opened_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
    pub intent_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_digest: Option<String>,
}

/// Durable compensation intent and outcome for one root run. The engine never
/// executes an action; SDK workers execute ordinary recorded children.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompensationRecord {
    #[serde(default = "compensation_record_version")]
    pub version: u32,
    pub id: String,
    /// declared, running, waiting, needs_intervention, completed,
    /// compensation_failed, or interrupted.
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    pub original_failure: CompensationFailure,
    #[serde(default)]
    pub actions: Vec<CompensationActionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intervention: Option<NeedsIntervention>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interventions: Vec<NeedsIntervention>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_wait_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    pub intent_digest: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_at: Option<i64>,
    pub root_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoredObject {
    pub version: u64,
    pub state: Value,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub receipts: HashMap<String, crate::protocol::ObjectReceipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectTurn {
    pub token: String,
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiter_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectWaiter {
    // Last durable submission at registration, so neither queue can jump the other.
    #[serde(default)]
    pub after_sequence: u32,
    pub waiter_id: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletedObjectWaiter {
    pub token: String,
    pub expires_at: i64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ObjectTurns {
    pub last_token: u64,
    pub leases: HashMap<String, HashMap<String, ObjectTurn>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub queues: HashMap<String, HashMap<String, Vec<ObjectWaiter>>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub completed: HashMap<String, HashMap<String, HashMap<String, CompletedObjectWaiter>>>,
}

/// An actor message intent committed with an actor state revision. Delivery is
/// handled by a later recovery pass and the message ID makes retries safe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActorMessageIntent {
    pub message_id: String,
    pub source_name: String,
    pub source_key: String,
    pub target_name: String,
    pub target_key: String,
    pub payload: crate::protocol::Value,
    #[serde(default)]
    pub delivered: bool,
}

impl ObjectTurns {
    fn unused(&self) -> bool {
        self.last_token == 0
            && self.leases.is_empty()
            && self.queues.is_empty()
            && self.completed.is_empty()
    }
}

// ---- OriginState ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OriginState {
    pub origin: String,
    /// Current KV revision for read-only inventory contracts.
    #[serde(skip)]
    pub revision: u64,
    #[serde(default)]
    pub timeout_namespace: crate::timer_migration::TimeoutNamespace,
    #[serde(default)]
    pub promises: HashMap<String, StoredPromise>,
    #[serde(default)]
    pub tasks: HashMap<String, StoredTask>,
    /// First offer version for new tasks. It exceeds every version removed
    /// by retention, even after the corresponding receipts expire.
    #[serde(
        default,
        rename = "taskVersionFloor",
        skip_serializing_if = "is_zero_i32"
    )]
    pub task_version_floor: i32,
    /// Compact outcomes of settled root runs evicted by retention.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub receipts: HashMap<String, crate::retention::SettledReceipt>,
    /// Last settlement sequence assigned in this origin. Zero means no
    /// settlement has been numbered yet, and is not stored, so a record
    /// written before this field existed does not grow when it is saved again.
    #[serde(default, rename = "lastSettlementSeq", skip_serializing_if = "is_zero")]
    pub last_settlement_seq: u64,
    /// Acquisition start per task, in milliseconds, for tasks acquired while
    /// an execution limit is configured. Absent for unbounded acquisitions so
    /// the recorded state is unchanged when the limit is disabled.
    #[serde(
        default,
        rename = "taskAcquiredAt",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub task_acquired_at: HashMap<String, i64>,
    #[serde(default)]
    pub schedules: HashMap<String, StoredSchedule>,
    /// promise ID -> awaiter promise IDs
    #[serde(default)]
    pub callbacks: HashMap<String, Vec<String>>,
    /// promise ID -> listener addresses
    #[serde(default)]
    pub listeners: HashMap<String, Vec<String>>,
    #[serde(default)]
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub inboxes: HashMap<String, SignalInbox>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub objects: HashMap<String, HashMap<String, StoredObject>>,
    #[serde(
        default,
        rename = "objectTurns",
        skip_serializing_if = "ObjectTurns::unused"
    )]
    pub object_turns: ObjectTurns,
    #[serde(
        default,
        rename = "actorInboxes",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub actor_inboxes: HashMap<String, HashMap<String, crate::invocations::Inbox>>,
    #[serde(
        default,
        rename = "actorMessages",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub actor_messages: HashMap<String, ActorMessageIntent>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub cancellations: HashMap<String, CancellationRecord>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub compensations: HashMap<String, CompensationRecord>,
    #[serde(default)]
    pub messages: Vec<OutgoingMessage>,
    #[serde(default)]
    pub timeouts: Vec<OutgoingTimeout>,
    /// Server URL injected at runtime, not persisted.
    #[serde(skip)]
    pub server_url: String,
    /// Task retry interval in milliseconds, injected at runtime, not persisted.
    #[serde(skip)]
    pub retry_ttl: i64,
    /// Maximum time one acquisition may keep ownership through heartbeats,
    /// injected at runtime, not persisted.
    #[serde(skip)]
    pub task_execution_limit: Option<i64>,
    /// Archive storage and archives loaded for the current request, injected
    /// at runtime, not persisted.
    #[serde(skip)]
    pub archives: crate::archive::ArchiveContext,
}

impl OriginState {
    pub fn new(origin: &str) -> Self {
        OriginState {
            origin: origin.to_owned(),
            revision: 0,
            timeout_namespace: crate::timer_migration::TimeoutNamespace::Scoped,
            promises: HashMap::new(),
            tasks: HashMap::new(),
            task_version_floor: 0,
            receipts: HashMap::new(),
            last_settlement_seq: 0,
            task_acquired_at: HashMap::new(),
            schedules: HashMap::new(),
            callbacks: HashMap::new(),
            listeners: HashMap::new(),
            inboxes: HashMap::new(),
            objects: HashMap::new(),
            object_turns: ObjectTurns::default(),
            actor_inboxes: HashMap::new(),
            actor_messages: HashMap::new(),
            cancellations: HashMap::new(),
            compensations: HashMap::new(),
            messages: Vec::new(),
            timeouts: Vec::new(),
            server_url: String::new(),
            retry_ttl: crate::protocol::TASK_RETRY_TTL,
            task_execution_limit: None,
            archives: crate::archive::ArchiveContext::default(),
        }
    }

    /// A live promise, or an archived one loaded for the current request.
    pub fn promise(&self, id: &str) -> Option<&StoredPromise> {
        self.promises.get(id).or_else(|| self.archives.promise(id))
    }

    /// Assigns the next strictly increasing settlement sequence for this
    /// origin. The value is persisted in the same state write as the
    /// settlement that consumes it.
    pub fn next_settlement_seq(&mut self) -> u64 {
        self.last_settlement_seq = self
            .last_settlement_seq
            .checked_add(1)
            .expect("settlement sequence exhausted");
        self.last_settlement_seq
    }
}

// ---- Cache ----

pub struct CacheEntry {
    pub state: OriginState,
    pub revision: u64,
}

pub type Cache = HashMap<String, CacheEntry>;

// ---- Error ----

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("CAS conflict")]
    CasConflict,
    #[error("kv error: {0}")]
    Kv(String),
    #[error("marshal: {0}")]
    Marshal(#[from] serde_json::Error),
    #[error("state of {size} bytes exceeds the {limit} byte payload limit")]
    PayloadTooLarge { size: usize, limit: usize },
}

/// Largest state, in bytes, the server may write in one KV entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadLimit {
    bytes: usize,
    max_payload: Option<usize>,
}

impl PayloadLimit {
    /// Room kept for the headers JetStream adds to a KV write, which count
    /// against the connection's `max_payload` along with the value.
    const KV_WRITE_OVERHEAD: usize = 256;

    pub const fn unbounded() -> Self {
        PayloadLimit {
            bytes: usize::MAX,
            max_payload: None,
        }
    }

    pub fn from_max_payload(max_payload: usize) -> Self {
        PayloadLimit {
            bytes: max_payload.saturating_sub(Self::KV_WRITE_OVERHEAD),
            max_payload: Some(max_payload),
        }
    }

    pub fn bytes(self) -> usize {
        self.bytes
    }

    pub fn max_payload(self) -> Option<usize> {
        self.max_payload
    }

    pub fn check(self, encoded: &[u8]) -> Result<(), StoreError> {
        if encoded.len() > self.bytes {
            return Err(StoreError::PayloadTooLarge {
                size: encoded.len(),
                limit: self.bytes,
            });
        }
        Ok(())
    }
}

// ---- LoadState / SaveState ----

pub async fn load_state(
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
) -> Result<(), StoreError> {
    load_state_bounded(kv, cache, origin, PayloadLimit::unbounded()).await
}

pub async fn load_state_bounded(
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
    limit: PayloadLimit,
) -> Result<(), StoreError> {
    if cache.contains_key(origin) {
        return Ok(());
    }
    let io = crate::state_blob::NatsBlobKv { kv };
    let (state, revision) = crate::state_blob::load_origin(&io, origin, limit)
        .await?
        .unwrap_or_else(|| (OriginState::new(origin), 0));
    cache.insert(origin.to_owned(), CacheEntry { state, revision });
    Ok(())
}

pub async fn save_state(
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
    state: &OriginState,
    revision: u64,
) -> Result<u64, StoreError> {
    let mut limit = PayloadLimit::unbounded();
    let io = crate::state_blob::NatsBlobKv { kv };
    let key = resolve_origin_key(&io, origin).await?;
    if let Some(root) = io
        .authoritative_entry_bounded(&key, PayloadLimit::unbounded())
        .await?
    {
        if let Some(manifest) = crate::state_blob::parse_manifest(&root.value)? {
            if let Some(chunk) = io
                .authoritative_entry_bounded(
                    &crate::state_blob::chunk_key(&manifest.generation, 0),
                    PayloadLimit::unbounded(),
                )
                .await?
            {
                limit = PayloadLimit {
                    bytes: chunk.value.len(),
                    max_payload: None,
                };
            }
        }
    }
    save_state_bounded(kv, cache, origin, state, revision, limit).await
}

pub async fn save_state_bounded(
    kv: &async_nats::jetstream::kv::Store,
    cache: &mut Cache,
    origin: &str,
    state: &OriginState,
    revision: u64,
    limit: PayloadLimit,
) -> Result<u64, StoreError> {
    let io = crate::state_blob::NatsBlobKv { kv };
    let new_rev = crate::state_blob::save_origin(&io, origin, state, revision, limit).await?;
    cache.insert(
        origin.to_owned(),
        CacheEntry {
            state: state.clone(),
            revision: new_rev,
        },
    );
    Ok(new_rev)
}

/// Used in debug.tick: load without a persistent cache.
pub async fn load_state_direct(
    kv: &async_nats::jetstream::kv::Store,
    origin: &str,
) -> Result<Option<(OriginState, u64)>, StoreError> {
    crate::state_blob::load_origin(
        &crate::state_blob::NatsBlobKv { kv },
        origin,
        PayloadLimit::unbounded(),
    )
    .await
}

pub fn origin_from_key(key: &str) -> Option<String> {
    String::from_utf8(URL_SAFE_NO_PAD.decode(key).ok()?).ok()
}

pub async fn load_state_at_key(
    kv: &async_nats::jetstream::kv::Store,
    key: &str,
) -> Result<Option<(OriginState, u64)>, StoreError> {
    let loaded = crate::state_blob::load_at_key(
        &crate::state_blob::NatsBlobKv { kv },
        key,
        origin_from_key(key).as_deref(),
        PayloadLimit::unbounded(),
    )
    .await?;
    if let Some((state, _)) = &loaded {
        if !valid_origin_key(&state.origin, key) {
            return Err(StoreError::Kv(
                "origin state does not match physical key".into(),
            ));
        }
        let authoritative =
            resolve_origin_key(&crate::state_blob::NatsBlobKv { kv }, &state.origin).await?;
        if authoritative != key {
            return Err(StoreError::Kv(
                "physical origin head is not authoritative".into(),
            ));
        }
    }
    Ok(loaded)
}
