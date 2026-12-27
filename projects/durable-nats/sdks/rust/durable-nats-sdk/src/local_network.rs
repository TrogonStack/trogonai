//! LocalNetwork: in-process implementation of the `Network` trait.
//!
//! Embeds the server state machine (promises, tasks, callbacks) so that tests
//! can run without a real NATS server or Docker.
//!
//! Semantics mirror the server as described in `src/protocol.rs`, `src/promises.rs`,
//! and `src/tasks.rs` in the parent crate. Key invariants:
//!
//! - Promises: `pending → resolved | rejected | rejected_timedout`.
//! - Idempotent `promise.create`: existing promise is returned without error.
//! - `promise.settle` on an already-settled promise: returns the settled state (200).
//! - Tasks: `pending → acquired → fulfilled | suspended → pending → …`
//! - `task.acquire` requires `version` to match current task version.
//! - `task.acquire`, `task.release`, and `task.suspend` return 409 if the
//!   task's own backing promise is missing, settled, or past its timeout.
//! - `task.suspend` returns 300 if the task already has pending resumes or
//!   an awaited promise is already settled.
//! - `task.fulfill` transitions the task to `fulfilled` and settles the promise;
//!   it returns 409 if the action's target promise is missing or not pending.
//! - `task.release` transitions `acquired → pending` (retry).
//! - `task.heartbeat` renews a matching lease; expiry is applied lazily on the
//!   next request after the lease deadline.
//! - Settling a promise fulfills a same-id task unconditionally, regardless
//!   of whether the promise carries a `workflow:target` tag.

mod actors;

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::{Stream, StreamExt};
use tokio::sync::{mpsc, watch, Mutex};

use crate::__test_resource_counters as counters;
use crate::error::{payload_too_large_from_state_message, Result};
use crate::network::Network;
use crate::wire::{
    DurablePromise, RetryFailureClass, RetryPolicyId, Task, TaskRetryDecision, Value, VERSION,
};

/// Default maximum serialized local state. Matches the engine's 1 MiB broker
/// payload budget minus 256 bytes of KV write overhead.
pub const DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES: usize = 1024 * 1024 - 256;

/// A capability the in-process backend either implements or explicitly lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalCapability {
    /// Timer promises settle when the local clock reaches their deadline.
    DurableTimers,
    /// `task.heartbeat` renews the lease recorded for a matching task.
    TaskHeartbeat,
    /// Settled promises expose an origin-scoped settlement sequence.
    PromiseSettlementSequence,
    /// Task records and acquire responses expose the engine attempt count.
    TaskAttempt,
    /// Task records and acquire responses expose the run-wide retry envelope.
    TaskRetryAccounting,
    /// `task.search` inventory requests are answered.
    TaskSearch,
    /// Stored schedules are dispatched when due.
    ScheduleExecution,
    /// `engine.info` discovery requests are answered.
    EngineDiscovery,
    /// State writes are bounded by a configured payload limit.
    PayloadLimit,
}

impl LocalCapability {
    pub const ALL: [Self; 9] = [
        Self::DurableTimers,
        Self::TaskHeartbeat,
        Self::PromiseSettlementSequence,
        Self::TaskAttempt,
        Self::TaskRetryAccounting,
        Self::TaskSearch,
        Self::ScheduleExecution,
        Self::EngineDiscovery,
        Self::PayloadLimit,
    ];

    /// Stable name used by the conformance documentation and typed errors.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DurableTimers => "durableTimers",
            Self::TaskHeartbeat => "taskHeartbeat",
            Self::PromiseSettlementSequence => "promiseSettlementSequence",
            Self::TaskAttempt => "taskAttempt",
            Self::TaskRetryAccounting => "taskRetryAccounting",
            Self::TaskSearch => "taskSearch",
            Self::ScheduleExecution => "scheduleExecution",
            Self::EngineDiscovery => "engineDiscovery",
            Self::PayloadLimit => "payloadLimit",
        }
    }
}

impl fmt::Display for LocalCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What the in-process backend can prove. A false flag is a gap a live
/// engine covers; it is never a silent success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalNetworkCapabilities {
    pub durable_timers: bool,
    pub task_heartbeat: bool,
    pub promise_settlement_sequence: bool,
    pub task_attempt: bool,
    pub task_retry_accounting: bool,
    pub task_search: bool,
    pub schedule_execution: bool,
    pub engine_discovery: bool,
    pub payload_limit: bool,
}

impl LocalNetworkCapabilities {
    pub const fn supports(self, capability: LocalCapability) -> bool {
        match capability {
            LocalCapability::DurableTimers => self.durable_timers,
            LocalCapability::TaskHeartbeat => self.task_heartbeat,
            LocalCapability::PromiseSettlementSequence => self.promise_settlement_sequence,
            LocalCapability::TaskAttempt => self.task_attempt,
            LocalCapability::TaskRetryAccounting => self.task_retry_accounting,
            LocalCapability::TaskSearch => self.task_search,
            LocalCapability::ScheduleExecution => self.schedule_execution,
            LocalCapability::EngineDiscovery => self.engine_discovery,
            LocalCapability::PayloadLimit => self.payload_limit,
        }
    }
}

/// Typed rejection for an operation the local backend does not implement.
///
/// `capability` names the explicit gap; `None` means the operation is not
/// part of this backend's protocol surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalUnsupportedOperationError {
    pub operation: String,
    pub capability: Option<LocalCapability>,
    pub status: i32,
}

impl LocalUnsupportedOperationError {
    pub fn new(operation: impl Into<String>, capability: Option<LocalCapability>) -> Self {
        Self {
            operation: operation.into(),
            capability,
            status: 400,
        }
    }
}

impl fmt::Display for LocalUnsupportedOperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "local backend does not support {}", self.operation)?;
        match self.capability {
            Some(capability) => write!(f, " (capability {capability}=false)"),
            None => f.write_str(" (unknown operation)"),
        }
    }
}

impl std::error::Error for LocalUnsupportedOperationError {}

// ─── Clock abstraction ────────────────────────────────────────────────────────

/// Abstraction over wall-clock time, allowing tests to inject a controllable
/// clock in place of the system clock.
pub trait Clock: Send + Sync {
    /// Current Unix time in milliseconds.
    fn now_ms(&self) -> i64;

    /// Sleep until the given Unix timestamp (ms). Returns a future that resolves
    /// at or after `until_ms`. Returns immediately if `until_ms` is already past.
    fn sleep_until_ms(
        &self,
        until_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

    /// A change stream for clocks whose time can move on demand.
    ///
    /// The local backend uses this to settle durable timers as soon as the
    /// clock advances, instead of waiting for the next request.
    fn subscribe(&self) -> Option<watch::Receiver<i64>> {
        None
    }
}

/// Real system clock backed by `tokio::time`.
#[derive(Clone, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    }

    fn sleep_until_ms(
        &self,
        until_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let now_ms = self.now_ms();
        let delay = ((until_ms - now_ms).max(0)) as u64;
        Box::pin(async move {
            let _timer = counters::sleep();
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        })
    }
}

/// A clock whose current time is controlled by the caller.
///
/// Construct with [`MockClock::new`], then advance using
/// [`MockClockHandle::advance_to_ms`].
/// The cron task loop wakes immediately when the clock is advanced past its
/// next-fire timestamp.
#[derive(Clone)]
pub struct MockClock {
    inner: Arc<MockClockInner>,
}

struct MockClockInner {
    now_ms: std::sync::atomic::AtomicI64,
    waker: watch::Sender<i64>,
}

impl MockClock {
    /// Create a `MockClock` starting at `start_ms` Unix milliseconds.
    pub fn new(start_ms: i64) -> (Self, MockClockHandle) {
        let (tx, rx) = watch::channel(start_ms);
        let inner = Arc::new(MockClockInner {
            now_ms: std::sync::atomic::AtomicI64::new(start_ms),
            waker: tx,
        });
        let clock = MockClock {
            inner: inner.clone(),
        };
        let handle = MockClockHandle { inner, rx };
        (clock, handle)
    }
}

impl Clock for MockClock {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn sleep_until_ms(
        &self,
        until_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let mut rx = self.inner.waker.subscribe();
        Box::pin(async move {
            loop {
                let current = *rx.borrow();
                if current >= until_ms {
                    return;
                }
                if rx.changed().await.is_err() {
                    return; // sender dropped, treat as wakeup
                }
            }
        })
    }

    fn subscribe(&self) -> Option<watch::Receiver<i64>> {
        Some(self.inner.waker.subscribe())
    }
}

/// Handle for controlling a `MockClock`.
pub struct MockClockHandle {
    inner: Arc<MockClockInner>,
    #[allow(dead_code)]
    rx: watch::Receiver<i64>,
}

impl MockClockHandle {
    /// Advance the clock to `new_ms`. Wakes any cron tasks sleeping until then.
    pub fn advance_to_ms(&self, new_ms: i64) {
        self.inner
            .now_ms
            .store(new_ms, std::sync::atomic::Ordering::SeqCst);
        let _ = self.inner.waker.send(new_ms);
    }

    /// Current clock value.
    pub fn now_ms(&self) -> i64 {
        self.inner.now_ms.load(std::sync::atomic::Ordering::SeqCst)
    }
}

// ─── Internal stored types ────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize)]
struct StoredPromise {
    id: String,
    state: String,
    param: Value,
    value: Value,
    tags: HashMap<String, String>,
    timeout_at: i64,
    created_at: i64,
    settled_at: Option<i64>,
    settlement_seq: Option<u64>,
}

impl StoredPromise {
    fn to_wire(&self) -> DurablePromise {
        DurablePromise {
            id: self.id.clone(),
            state: self.state.clone(),
            param: self.param.clone(),
            value: self.value.clone(),
            tags: self.tags.clone(),
            timeout_at: self.timeout_at,
            created_at: self.created_at,
            settled_at: self.settled_at,
            settlement_seq: self.settlement_seq,
        }
    }

    fn is_pending(&self) -> bool {
        self.state == "pending"
    }

    fn is_settled(&self) -> bool {
        self.state != "pending"
    }

    fn is_timer(&self) -> bool {
        self.tags
            .get("workflow:timer")
            .map(|s| s == "true")
            .unwrap_or(false)
    }

    fn has_target(&self) -> bool {
        self.tags
            .get("workflow:target")
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    fn is_external(&self) -> bool {
        self.has_target()
            || self.is_timer()
            || self
                .tags
                .get("workflow:external")
                .map(|s| s == "true")
                .unwrap_or(false)
            || self
                .tags
                .get("workflow:scope")
                .map(|s| s == "global")
                .unwrap_or(false)
    }
}

/// True when `tags` carry both `workflow:timer == "true"` and a non-empty
/// `workflow:target`. A timer is never targeted: mirrors the server's
/// `tags_timer_targeted` (protocol.rs), rejected at `promise.create` and
/// `schedule.create`.
fn tags_timer_targeted(tags: &HashMap<String, String>) -> bool {
    let is_timer = tags
        .get("workflow:timer")
        .map(|s| s == "true")
        .unwrap_or(false);
    let has_target = tags
        .get("workflow:target")
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    is_timer && has_target
}

#[derive(Debug, Clone, serde::Serialize)]
struct StoredTask {
    id: String,
    state: String,
    version: i32,
    resumes: Vec<String>,
    ttl: Option<i64>,
    pid: Option<String>,
    timeout_at: Option<i64>,
    attempt: Option<u64>,
    attempt_count: Option<u64>,
    policy_id: Option<RetryPolicyId>,
    failure_class: Option<RetryFailureClass>,
    next_retry_at: Option<i64>,
    attempt_ended: bool,
    retry_execute_queued: bool,
}

impl StoredTask {
    fn to_wire(&self) -> Task {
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
            parked: None,
        }
    }
}

impl StoredTask {
    fn queue_retry_if_due(&mut self, now: i64) -> bool {
        if self.state == "pending"
            && !self.retry_execute_queued
            && self.next_retry_at.is_some_and(|retry_at| retry_at <= now)
        {
            self.retry_execute_queued = true;
            return true;
        }
        false
    }

    fn queue_release_if_due(&mut self, now: i64) -> bool {
        if self.next_retry_at.is_none_or(|retry_at| retry_at <= now) {
            self.retry_execute_queued = true;
            return true;
        }
        false
    }
}

fn begin_attempt(task: &mut StoredTask) {
    task.attempt = Some(match task.attempt {
        Some(attempt) if task.attempt_ended => attempt.saturating_add(1),
        Some(attempt) => attempt,
        None => 1,
    });
    task.attempt_ended = false;
}

// ─── LocalState ───────────────────────────────────────────────────────────────

#[derive(Default, Clone)]
struct LocalState {
    objects: HashMap<String, LocalObject>,
    actors: HashMap<String, actors::Inbox>,
    actor_messages: HashMap<String, serde_json::Value>,
    object_turns: HashMap<String, LocalTurn>,
    object_waiters: HashMap<String, Vec<LocalWaiter>>,
    last_turn_token: u64,
    promises: HashMap<String, StoredPromise>,
    tasks: HashMap<String, StoredTask>,
    /// Last settlement sequence assigned in this local origin.
    last_settlement_seq: u64,
    /// `callbacks[awaited_id] = vec![awaiter_task_id, ...]`
    callbacks: HashMap<String, Vec<String>>,
    /// `listeners[awaited_id] = vec![address, ...]`
    listeners: HashMap<String, Vec<String>>,
    /// Pending execute messages to be consumed: task_id → task_version.
    execute_queue: Vec<(String, i32)>,
    /// Stored schedules for `schedule.get`.
    schedules: HashMap<String, StoredSchedule>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct StoredSchedule {
    id: String,
    cron: String,
    promise_id: String,
    promise_timeout: i64,
    promise_param: Value,
    promise_tags: HashMap<String, String>,
    created_at: i64,
    next_run_at: i64,
}

impl LocalState {
    fn next_settlement_seq(&mut self) -> u64 {
        self.last_settlement_seq = self
            .last_settlement_seq
            .checked_add(1)
            .expect("settlement sequence exhausted");
        self.last_settlement_seq
    }

    /// Settle a promise and fire all side-effects (callbacks, listeners).
    fn settle_promise(
        &mut self,
        id: &str,
        new_state: &str,
        value: Value,
        now: i64,
    ) -> Vec<(String, Vec<u8>)> {
        let settlement_seq = match self.promises.get(id) {
            Some(sp) if sp.is_settled() => return Vec::new(),
            Some(sp) if sp.settlement_seq.is_none() => Some(self.next_settlement_seq()),
            Some(_) => None,
            None => return Vec::new(),
        };
        let sp = match self.promises.get_mut(id) {
            Some(sp) => sp,
            None => return Vec::new(),
        };
        if let Some(seq) = settlement_seq {
            sp.settlement_seq = Some(seq);
        }
        sp.state = new_state.to_owned();
        sp.value = value;
        sp.settled_at = Some(now);

        // A task with the same id as the settled promise is fulfilled
        // unconditionally, regardless of whether the promise carries a
        // `workflow:target` tag.
        if let Some(task) = self.tasks.get_mut(id) {
            if task.state != "fulfilled" {
                task.state = "fulfilled".to_owned();
                task.ttl = None;
                task.pid = None;
                task.timeout_at = None;
            }
        }

        // Wake awaiter tasks.
        let awaiter_ids: Vec<String> = self.callbacks.get(id).cloned().unwrap_or_default();
        for awaiter_id in &awaiter_ids {
            if let Some(task) = self.tasks.get_mut(awaiter_id) {
                task.resumes.push(id.to_owned());
                if task.state == "suspended" {
                    task.state = "pending".to_owned();
                    self.execute_queue.push((awaiter_id.clone(), task.version));
                }
            }
        }
        self.callbacks.remove(id);

        // Collect addresses registered via `promise.register_listener` and
        // build push messages for them. We return these out of this function so
        // the caller can send them without holding the state lock.
        let listener_addresses: Vec<String> = self.listeners.remove(id).unwrap_or_default();

        // Build a full `unblock` message with the settled promise included so
        // the listener can deserialize it as `UnblockMsg`.
        let settled_sp = self.promises.get(id).cloned();
        let settled_promise_json = if let Some(sp) = settled_sp {
            serde_json::to_string(&serde_json::json!({
                "kind": "unblock",
                "data": {
                    "promise": promise_json(&sp),
                }
            }))
            .unwrap_or_default()
        } else {
            serde_json::to_string(&serde_json::json!({
                "kind": "unblock",
                "data": { "promise": null }
            }))
            .unwrap_or_default()
        };
        let payload = settled_promise_json.into_bytes();

        listener_addresses
            .into_iter()
            .map(|addr| (addr, payload.clone()))
            .collect()
    }

    fn apply_timeouts(&mut self, now: i64) -> Vec<(String, Vec<u8>)> {
        for inbox in self.actors.values_mut() {
            inbox.expire(now);
        }
        let mut due: Vec<(i64, String)> = self
            .promises
            .iter()
            .filter(|(_, sp)| sp.is_pending() && sp.timeout_at <= now)
            .map(|(id, sp)| (sp.timeout_at, id.clone()))
            .collect();
        due.sort();
        let mut all_pushes = Vec::new();
        for (_, id) in due {
            let is_timer = self.promises[&id].is_timer();
            let new_state = if is_timer {
                "resolved"
            } else {
                "rejected_timedout"
            };
            let pushes = self.settle_promise(&id, new_state, Value::default(), now);
            all_pushes.extend(pushes);
        }

        let expired_tasks: Vec<String> = self
            .tasks
            .iter()
            .filter(|(_, task)| {
                task.state == "acquired"
                    && task
                        .timeout_at
                        .map(|deadline| deadline <= now)
                        .unwrap_or(false)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired_tasks {
            if let Some(task) = self.tasks.get_mut(&id) {
                task.state = "pending".to_owned();
                task.ttl = None;
                task.pid = None;
                task.timeout_at = None;
                task.attempt_ended = true;
                task.retry_execute_queued = true;
                self.execute_queue.push((id.clone(), task.version));
            }
        }

        let due_retries: Vec<(String, i32)> = self
            .tasks
            .values_mut()
            .filter_map(|task| {
                task.queue_retry_if_due(now)
                    .then(|| (task.id.clone(), task.version))
            })
            .collect();
        for (id, version) in due_retries {
            self.execute_queue.push((id, version));
        }

        all_pushes
    }
}

// ─── Request/response parsing ─────────────────────────────────────────────────

fn ok(kind: &str, corr_id: &str, data: serde_json::Value) -> String {
    serde_json::to_string(&serde_json::json!({
        "kind": kind,
        "head": { "corrId": corr_id, "status": 200, "version": VERSION },
        "data": data,
    }))
    .unwrap()
}

fn err(kind: &str, corr_id: &str, status: i32, message: &str) -> String {
    serde_json::to_string(&serde_json::json!({
        "kind": kind,
        "head": { "corrId": corr_id, "status": status, "version": VERSION },
        "data": { "message": message },
    }))
    .unwrap()
}

fn retry_policy_mismatch_response(
    kind: &str,
    corr_id: &str,
    retained: &RetryPolicyId,
    provided: &RetryPolicyId,
) -> String {
    serde_json::to_string(&serde_json::json!({
        "kind": kind,
        "head": { "corrId": corr_id, "status": 409, "version": VERSION },
        "data": {
            "code": crate::wire::RETRY_POLICY_MISMATCH_CODE,
            "message": "retry policy mismatch",
            "expectedPolicyId": retained.as_str(),
            "providedPolicyId": provided.as_str(),
        },
    }))
    .unwrap()
}

fn promise_json(p: &StoredPromise) -> serde_json::Value {
    serde_json::to_value(p.to_wire()).unwrap()
}

fn journal_tail(
    state: &LocalState,
    id: &str,
    limit: u32,
    ordinary_bytes: usize,
) -> Vec<serde_json::Value> {
    let mut tail = Vec::new();
    let Some((parent, _)) = id.rsplit_once('/').filter(|(parent, _)| !parent.is_empty()) else {
        return tail;
    };
    let Some(start) = crate::durable::journal_sequence(parent, id) else {
        return tail;
    };
    let mut bytes = ordinary_bytes + br#","journalTail":[]"#.len();
    for offset in 1..limit {
        let Some(seq) = start.checked_add(offset) else {
            break;
        };
        let Some(child) = state.promises.get(&format!("{parent}/{seq}")) else {
            break;
        };
        let entry = promise_json(child);
        bytes += entry.to_string().len() + usize::from(!tail.is_empty());
        if bytes > 128 * 1024 {
            break;
        }
        tail.push(entry);
    }
    tail
}

fn task_json(t: &StoredTask) -> serde_json::Value {
    serde_json::to_value(t.to_wire()).unwrap()
}

// ─── CronTask ────────────────────────────────────────────────────────────────

/// Parameters for a spawned schedule cron task.
#[derive(Clone)]
struct CronParams {
    schedule_id: String,
    cron_expr: String,
    promise_id_template: String,
    promise_timeout: i64,
    promise_param: Value,
    promise_tags: HashMap<String, String>,
}

// ─── LocalNetwork ─────────────────────────────────────────────────────────────

/// In-process `Network` implementation.
///
/// Parses each JSON request envelope, applies it to the local state machine,
/// and returns a JSON response, without any NATS connection.
type SubjectSenders = Arc<std::sync::Mutex<HashMap<String, Vec<mpsc::Sender<Vec<u8>>>>>>;

fn is_mutating_kind(kind: &str) -> bool {
    !matches!(
        kind,
        "engine.info"
            | "object.get"
            | "promise.get"
            | "promise.search"
            | "task.get"
            | "schedule.get"
    )
}

fn is_supported_operation(kind: &str) -> bool {
    matches!(
        kind,
        "engine.info"
            | "object.get"
            | "object.invoke"
            | "object.commit"
            | "object.turn"
            | "object.turn.commit"
            | "promise.get"
            | "promise.search"
            | "promise.create"
            | "promise.settle"
            | "promise.register_callback"
            | "promise.register_listener"
            | "task.get"
            | "task.create"
            | "task.acquire"
            | "task.release"
            | "task.suspend"
            | "task.fulfill"
            | "task.heartbeat"
            | "worker.announce"
            | "schedule.create"
            | "schedule.get"
            | "schedule.delete"
    )
}

fn capability_for_operation(operation: &str) -> Option<LocalCapability> {
    match operation {
        "task.search" => Some(LocalCapability::TaskSearch),
        _ => None,
    }
}

fn response_status(response: &str) -> i32 {
    serde_json::from_str::<serde_json::Value>(response)
        .ok()
        .and_then(|value| value["head"]["status"].as_i64())
        .unwrap_or(500) as i32
}

#[derive(Clone, Default, serde::Serialize)]
struct LocalObject {
    version: u64,
    state: Value,
    receipts: HashMap<String, serde_json::Value>,
}

#[derive(Clone, serde::Serialize)]
struct LocalTurn {
    token: String,
    expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiter_id: Option<String>,
}

const WAITER_TTL_MS: i64 = 5_000;

#[derive(Clone, serde::Serialize)]
struct LocalWaiter {
    after_sequence: u32,
    id: String,
    expires_at: i64,
}

impl LocalState {
    fn remove_waiter(&mut self, address: &str, id: &str) -> bool {
        let Some(queue) = self.object_waiters.get_mut(address) else {
            return false;
        };
        let len = queue.len();
        queue.retain(|w| w.id != id);
        let removed = queue.len() < len;
        if queue.is_empty() {
            self.object_waiters.remove(address);
        }
        removed
    }
}

fn turn_request(
    local: &mut LocalState,
    address: String,
    corr_id: &str,
    data: &serde_json::Value,
    now: i64,
) -> String {
    use serde_json::json;

    let kind = "object.turn";
    let invalid = || err(kind, corr_id, 400, "invalid object turn");
    let denied = || ok(kind, corr_id, json!({"granted":false}));
    let action = data["action"].as_str();
    let token = data["turnToken"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'));
    let lease = data["leaseMs"]
        .as_i64()
        .filter(|n| (1_000..=300_000).contains(n));
    let waiter = data["waiterId"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0') && s.chars().count() <= 128);
    if (!data["turnToken"].is_null() && token.is_none())
        || (!data["leaseMs"].is_null() && lease.is_none())
        || (!data["waiterId"].is_null() && waiter.is_none())
    {
        return invalid();
    }
    local.object_turns.retain(|_, turn| turn.expires_at > now);
    local.object_waiters.retain(|_, queue| {
        queue.retain(|w| w.expires_at > now);
        !queue.is_empty()
    });
    let (last_sequence, pending) = local
        .actors
        .get(&address)
        .map_or((0, None), actors::Inbox::barrier);
    let mut active = local.object_turns.get_mut(&address);
    let granted = |token: &str| ok(kind, corr_id, json!({"granted":true,"turnToken":token}));
    let duration = match (action, token, lease, waiter) {
        (Some("withdraw"), None, None, Some(id)) => {
            let removed = local.remove_waiter(&address, id);
            return ok(kind, corr_id, json!({"granted":removed}));
        }
        (Some("renew"), Some(token), Some(duration), None) => {
            let Some(turn) = active.filter(|turn| turn.token == token) else {
                return denied();
            };
            turn.expires_at = now.saturating_add(duration);
            return granted(token);
        }
        (Some("release"), Some(token), None, None) => {
            if active.is_none_or(|turn| turn.token != token) {
                return denied();
            }
            local.object_turns.remove(&address);
            return ok(kind, corr_id, json!({"granted":true}));
        }
        (Some("acquire"), None, Some(duration), None) => {
            if active.is_some() || local.object_waiters.contains_key(&address) || pending.is_some()
            {
                return denied();
            }
            duration
        }
        (Some("enqueue" | "poll"), None, Some(duration), Some(id)) => {
            if let Some(turn) = active
                .as_mut()
                .filter(|turn| turn.waiter_id.as_deref() == waiter)
            {
                turn.expires_at = now.saturating_add(duration);
                return granted(&turn.token);
            }
            let index = local
                .object_waiters
                .get(&address)
                .and_then(|queue| queue.iter().position(|w| w.id == id));
            if action == Some("poll") && index.is_none() {
                return denied();
            }
            if active.is_some()
                || (local.object_waiters.contains_key(&address) && index != Some(0))
                || pending.is_some_and(|seq| {
                    seq <= index.map_or(last_sequence, |i| {
                        local.object_waiters[&address][i].after_sequence
                    })
                })
            {
                let queue = local.object_waiters.entry(address).or_default();
                let expires_at = now.saturating_add(WAITER_TTL_MS);
                let position = match index {
                    Some(index) => {
                        if queue[index].expires_at.saturating_sub(now) <= WAITER_TTL_MS / 2 {
                            queue[index].expires_at = expires_at;
                        }
                        index + 1
                    }
                    None => {
                        queue.push(LocalWaiter {
                            after_sequence: last_sequence,
                            id: id.to_owned(),
                            expires_at,
                        });
                        queue.len()
                    }
                };
                return ok(kind, corr_id, json!({"granted":false,"position":position}));
            }
            duration
        }
        _ => return invalid(),
    };
    let Some(next) = local.last_turn_token.checked_add(1) else {
        return err(kind, corr_id, 409, "turn tokens exhausted");
    };
    if let Some(id) = waiter {
        local.remove_waiter(&address, id);
    }
    local.last_turn_token = next;
    let owner = next.to_string();
    local.object_turns.insert(
        address,
        LocalTurn {
            token: owner.clone(),
            expires_at: now.saturating_add(duration),
            waiter_id: waiter.map(str::to_owned),
        },
    );
    granted(&owner)
}

fn object_request(
    local: &mut LocalState,
    origin: &str,
    kind: &str,
    corr_id: &str,
    data: &serde_json::Value,
    now: i64,
) -> String {
    use crate::canonical::MAX_SAFE_INTEGER;
    use serde_json::json;

    let invalid = || err(kind, corr_id, 400, "invalid object request");
    let valid = |s: &str| !s.is_empty() && !s.contains('\0');
    let (Some(name), Some(key)) = (data["name"].as_str(), data["key"].as_str()) else {
        return invalid();
    };
    let id = data["commandId"].as_str();
    if !valid(name) || !valid(key) || (!data["commandId"].is_null() && !id.is_some_and(valid)) {
        return invalid();
    }
    let address = json!([origin, name, key]).to_string();
    if kind == "object.turn" {
        return turn_request(local, address, corr_id, data, now);
    }
    let object = local.objects.get(&address);
    let version = object.map_or(0, |o| o.version);
    let previous = object.and_then(|o| o.receipts.get(id?));
    if kind == "object.get" {
        let mut snapshot = json!({"version":version});
        if let Some(object) = object {
            snapshot["state"] = json!(object.state);
        }
        if let Some(receipt) = previous {
            snapshot["receipt"] = receipt.clone();
        }
        return ok(kind, corr_id, snapshot);
    }

    let turn_token = data["turnToken"].as_str();
    match kind {
        "object.commit" if data["turnToken"].is_null() => (),
        "object.turn.commit" if turn_token.is_some_and(valid) => (),
        _ => return invalid(),
    }
    let Some(expected) = data["expectedVersion"]
        .as_u64()
        .filter(|v| *v <= MAX_SAFE_INTEGER)
    else {
        return invalid();
    };
    let Ok(state) = serde_json::from_value::<Value>(data["state"].clone()) else {
        return invalid();
    };
    let hash = data["fingerprint"].as_str();
    if id.is_some() {
        if !hash.is_some_and(crate::objects::valid_fingerprint)
            || (!data["result"].is_null()
                && serde_json::from_value::<Value>(data["result"].clone()).is_err())
        {
            return invalid();
        }
    } else if !data["fingerprint"].is_null() || !data["result"].is_null() {
        return invalid();
    }
    if let Some(receipt) = previous {
        if receipt["fingerprint"] != data["fingerprint"] {
            return err(kind, corr_id, 409, "command_conflict");
        }
        return ok(
            kind,
            corr_id,
            json!({"version":receipt["version"],"committed":true,"duplicate":true,"receipt":receipt}),
        );
    }
    let active = local
        .object_turns
        .get(&address)
        .filter(|t| t.expires_at > now);
    let waiting = local
        .actors
        .get(&address)
        .is_some_and(|inbox| inbox.barrier().1.is_some())
        || local
            .object_waiters
            .get(&address)
            .is_some_and(|queue| queue.iter().any(|w| w.expires_at > now));
    match (turn_token, active) {
        (None, _) if waiting || active.is_some() => return err(kind, corr_id, 409, "turn_busy"),
        (Some(token), Some(turn)) if turn.token == token => (),
        (Some(_), _) => return err(kind, corr_id, 409, "turn_lost"),
        (None, _) => (),
    }
    if expected != version {
        return ok(
            kind,
            corr_id,
            json!({"version":version,"committed":false,"duplicate":false}),
        );
    }
    if version == MAX_SAFE_INTEGER {
        return err(kind, corr_id, 409, "version_exhausted");
    }
    local.object_turns.remove(&address);
    let object = local.objects.entry(address).or_default();
    object.version += 1;
    object.state = state;
    let mut outcome = json!({"version":object.version,"committed":true,"duplicate":false});
    if let Some(id) = id {
        let mut receipt = json!({"version":object.version,"fingerprint":hash});
        if !data["result"].is_null() {
            receipt["result"] = data["result"].clone();
        }
        object.receipts.insert(id.to_owned(), receipt.clone());
        outcome["receipt"] = receipt;
    }
    ok(kind, corr_id, outcome)
}

fn state_size_bytes(state: &LocalState) -> usize {
    let mut record = serde_json::json!({
        "promises": state.promises,
        "tasks": state.tasks,
        "schedules": state.schedules,
        "lastSettlementSeq": state.last_settlement_seq,
        "callbacks": state.callbacks,
        "listeners": state.listeners,
    });
    if !state.actors.is_empty() {
        record["actors"] = serde_json::json!(state.actors);
    }
    if !state.actor_messages.is_empty() {
        record["actorMessages"] = serde_json::json!(state.actor_messages);
    }
    if state.last_turn_token != 0 || !state.object_waiters.is_empty() {
        record["objectTurns"] =
            serde_json::json!({"lastToken":state.last_turn_token, "leases":state.object_turns});
        if !state.object_waiters.is_empty() {
            record["objectTurns"]["waiters"] = serde_json::json!(state.object_waiters);
        }
    }
    if !state.objects.is_empty() {
        record["objects"] = serde_json::json!(state.objects);
    }
    serde_json::to_vec(&record)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
}

fn execute_payload(task_id: &str, version: i32) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "kind": "execute",
        "head": { "serverUrl": "" },
        "data": { "task": { "id": task_id, "version": version } },
    }))
    .unwrap_or_default()
}

async fn publish_to(senders: &SubjectSenders, subject: &str, payload: Vec<u8>) {
    let targets: Vec<mpsc::Sender<Vec<u8>>> = {
        let map = senders
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.get(subject).cloned().unwrap_or_default()
    };
    for tx in targets {
        let _ = tx.send(payload.clone()).await;
    }
}

pub struct LocalNetwork {
    state: Arc<Mutex<LocalState>>,
    /// Monotonic counter for generating unique inbox names.
    inbox_counter: Arc<std::sync::atomic::AtomicU64>,
    /// Per-subject channel senders used by `subscribe`.
    /// `subject_senders[subject] = vec![Sender<Vec<u8>>, ...]`
    subject_senders: SubjectSenders,
    /// Join handles for active cron tasks (one per schedule).
    cron_handles: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
    /// Clock used by cron tasks (defaults to real system clock).
    clock: Arc<dyn Clock>,
    /// Maximum serialized state accepted from a mutating request.
    payload_limit: Option<usize>,
    /// Clock-driven durable timer settlement task.
    timer_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    /// Emulate the engine's run-wide retry envelope.
    retry_accounting: bool,
}

impl LocalNetwork {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    /// Create a `LocalNetwork` with a custom clock (useful for testing).
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Arc::new(Mutex::new(LocalState::default())),
            inbox_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            subject_senders: Arc::new(std::sync::Mutex::new(HashMap::new())),
            cron_handles: Arc::new(Mutex::new(HashMap::new())),
            clock,
            payload_limit: Some(DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES),
            timer_task: Arc::new(std::sync::Mutex::new(None)),
            retry_accounting: false,
        }
    }

    /// Emulate `task.retry_accounting.v1`. Disabled by default so local tests
    /// exercise the worker-local fallback unless they opt in.
    pub fn with_retry_accounting(mut self, enabled: bool) -> Self {
        self.retry_accounting = enabled;
        self
    }

    /// Set the maximum serialized state a mutating request may produce.
    ///
    /// `None` disables the check and reports `payloadLimit` as false.
    pub fn with_payload_limit(mut self, limit: Option<usize>) -> Self {
        self.payload_limit = limit;
        self
    }

    /// The capabilities this backend implements for the current settings.
    pub fn capabilities(&self) -> LocalNetworkCapabilities {
        LocalNetworkCapabilities {
            durable_timers: true,
            task_heartbeat: true,
            promise_settlement_sequence: true,
            task_attempt: true,
            task_retry_accounting: self.retry_accounting,
            task_search: false,
            schedule_execution: true,
            engine_discovery: true,
            payload_limit: self.payload_limit.is_some(),
        }
    }

    /// Whether `operation` has a local implementation.
    pub fn supports_operation(&self, operation: &str) -> bool {
        if let Some(capability) = capability_for_operation(operation) {
            return self.capabilities().supports(capability);
        }
        match operation {
            "engine.info" => self.capabilities().engine_discovery,
            _ => is_supported_operation(operation),
        }
    }

    fn ensure_timer_task(&self) {
        let mut slot = self
            .timer_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.is_some() {
            return;
        }
        let Some(mut changes) = self.clock.subscribe() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let state = self.state.clone();
        let senders = self.subject_senders.clone();
        *slot = Some(runtime.spawn(async move {
            while changes.changed().await.is_ok() {
                let now = *changes.borrow();
                let (pushes, executions) = {
                    let mut state = state.lock().await;
                    let queued_before = state.execute_queue.len();
                    let pushes = state.apply_timeouts(now);
                    let executions = if state.execute_queue.len() > queued_before {
                        state.execute_queue.split_off(queued_before)
                    } else {
                        Vec::new()
                    };
                    (pushes, executions)
                };
                for (subject, payload) in pushes {
                    publish_to(&senders, &subject, payload).await;
                }
                for (task_id, version) in executions {
                    let target = {
                        let state = state.lock().await;
                        state
                            .promises
                            .get(&task_id)
                            .and_then(|promise| promise.tags.get("workflow:target"))
                            .cloned()
                    };
                    if let Some(target) = target {
                        let subject = target.strip_prefix("nats://").unwrap_or(&target);
                        publish_to(&senders, subject, execute_payload(&task_id, version)).await;
                    }
                }
            }
        }));
    }

    /// Spawn a background cron task for a schedule.
    ///
    /// The task sleeps until the next fire time, then creates a promise in the
    /// local state machine (mirroring how the server's cron engine works).
    async fn spawn_cron_task(&self, params: CronParams) {
        let schedule_id = params.schedule_id.clone();
        let state = self.state.clone();
        let clock = self.clock.clone();
        let handle = tokio::spawn(async move {
            let _timer_loop = counters::timer_loop();
            loop {
                let now_ms = clock.now_ms();
                let next_ms = match compute_next_run_ms(&params.cron_expr, now_ms) {
                    Some(t) => t,
                    None => return,
                };

                clock.sleep_until_ms(next_ms).await;

                let fire_ms = clock.now_ms();
                // Interpolate {ts} in the promise ID template.
                let promise_id = params
                    .promise_id_template
                    .replace("{ts}", &fire_ms.to_string());

                let mut st = state.lock().await;
                // Idempotent: skip if already created.
                if st.promises.contains_key(&promise_id) {
                    continue;
                }

                let timeout_at = params.promise_timeout;
                let already_expired = fire_ms >= timeout_at;
                let initial_state = if already_expired {
                    "rejected_timedout"
                } else {
                    "pending"
                };
                let settled_at = if already_expired {
                    Some(timeout_at)
                } else {
                    None
                };
                let settlement_seq = if already_expired {
                    Some(st.next_settlement_seq())
                } else {
                    None
                };

                let has_target = params
                    .promise_tags
                    .get("workflow:target")
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);

                let sp = StoredPromise {
                    id: promise_id.clone(),
                    state: initial_state.to_owned(),
                    param: params.promise_param.clone(),
                    value: Value::default(),
                    tags: params.promise_tags.clone(),
                    timeout_at,
                    created_at: fire_ms,
                    settled_at,
                    settlement_seq,
                };
                st.promises.insert(promise_id.clone(), sp);

                if has_target {
                    let task = StoredTask {
                        id: promise_id.clone(),
                        state: if initial_state == "pending" {
                            "pending".to_owned()
                        } else {
                            "fulfilled".to_owned()
                        },
                        version: 0,
                        resumes: Vec::new(),
                        ttl: None,
                        pid: None,
                        timeout_at: None,
                        attempt: None,
                        attempt_count: None,
                        policy_id: None,
                        failure_class: None,
                        next_retry_at: None,
                        attempt_ended: false,
                        retry_execute_queued: false,
                    };
                    st.tasks.insert(promise_id.clone(), task);
                    if initial_state == "pending" {
                        st.execute_queue.push((promise_id.clone(), 0));
                    }
                }

                // Update the schedule's next_run_at.
                if let Some(sched) = st.schedules.get_mut(&params.schedule_id) {
                    if let Some(next) = compute_next_run_ms(&params.cron_expr, fire_ms) {
                        sched.next_run_at = next;
                    }
                }
            }
        });

        let mut handles = self.cron_handles.lock().await;
        // Cancel any existing task for this schedule ID.
        if let Some(old) = handles.insert(schedule_id, handle) {
            old.abort();
        }
    }

    /// Deliver `payload` to all mpsc senders registered for `subject`.
    async fn publish_to_subject(&self, subject: &str, payload: Vec<u8>) {
        publish_to(&self.subject_senders, subject, payload).await;
    }

    async fn handle(&self, request_json: &str) -> Result<String> {
        self.ensure_timer_task();
        let req: serde_json::Value = match serde_json::from_str(request_json) {
            Ok(v) => v,
            Err(e) => {
                return Ok(serde_json::to_string(&serde_json::json!({
                    "kind": "error",
                    "head": { "corrId": "", "status": 400, "version": VERSION },
                    "data": { "message": e.to_string() },
                }))
                .unwrap());
            }
        };

        let kind = req["kind"].as_str().unwrap_or("").to_owned();
        let corr_id = req["head"]["corrId"].as_str().unwrap_or("").to_owned();
        let data = req["data"].clone();
        let now = req["head"]["workflow:debug_time"]
            .as_i64()
            .unwrap_or_else(|| self.clock.now_ms());

        if !is_supported_operation(&kind) {
            return Err(LocalUnsupportedOperationError::new(
                kind.clone(),
                capability_for_operation(&kind),
            )
            .into());
        }

        let mutating = is_mutating_kind(&kind);
        let (response, pushes, extra_pushes, maybe_cron) = {
            let mut state = self.state.lock().await;
            let pushes = state.apply_timeouts(now);
            let mut probe = state.clone();
            let (resp, mut extra) = Self::dispatch_inner(
                &mut probe,
                req["head"]["workflow:origin"].as_str().unwrap_or(""),
                &kind,
                &corr_id,
                &data,
                now,
                self.retry_accounting,
            );

            let mut accepted = true;
            let mut response = resp.clone();
            if mutating && response_status(&resp) < 400 {
                if let Some(limit) = self.payload_limit {
                    let size = state_size_bytes(&probe);
                    if size > limit {
                        accepted = false;
                        response = err(
                            &kind,
                            &corr_id,
                            400,
                            &format!(
                                "resulting state of {size} bytes exceeds the {limit} byte payload limit"
                            ),
                        );
                    }
                }
            }

            let maybe_cron =
                if accepted && kind == "schedule.create" && resp.contains("\"schedule\"") {
                    probe
                        .schedules
                        .get(data["id"].as_str().unwrap_or(""))
                        .map(|sched| CronParams {
                            schedule_id: sched.id.clone(),
                            cron_expr: sched.cron.clone(),
                            promise_id_template: sched.promise_id.clone(),
                            promise_timeout: sched.promise_timeout,
                            promise_param: sched.promise_param.clone(),
                            promise_tags: sched.promise_tags.clone(),
                        })
                } else {
                    None
                };

            if accepted {
                *state = probe;
            } else {
                extra.clear();
            }

            (response, pushes, extra, maybe_cron)
        };

        // Handle schedule deletion: abort the task if any.
        if kind == "schedule.delete" {
            let sched_id = data["id"].as_str().unwrap_or("").to_owned();
            let mut handles = self.cron_handles.lock().await;
            if let Some(h) = handles.remove(&sched_id) {
                h.abort();
            }
        }

        // Spawn a cron task for a newly created schedule.
        if let Some(cron_params) = maybe_cron {
            self.spawn_cron_task(cron_params).await;
        }

        // Send push messages outside the lock.
        let all_pushes: Vec<(String, Vec<u8>)> = pushes.into_iter().chain(extra_pushes).collect();
        for (subject, payload) in all_pushes {
            self.publish_to_subject(&subject, payload).await;
        }

        if response_status(&response) == 400 {
            let parsed: serde_json::Value = serde_json::from_str(&response).unwrap_or_default();
            let message = parsed["data"]["message"].as_str().unwrap_or("");
            if let Some(error) = payload_too_large_from_state_message(&kind, 400, message) {
                return Err(error);
            }
        }

        Ok(response)
    }

    fn dispatch_inner(
        state: &mut LocalState,
        origin: &str,
        kind: &str,
        corr_id: &str,
        data: &serde_json::Value,
        now: i64,
        retry_accounting: bool,
    ) -> (String, Vec<(String, Vec<u8>)>) {
        // Helper: wrap an ok/err string in a no-pushes tuple.
        macro_rules! ok_p {
            ($kind:expr, $cid:expr, $body:expr) => {
                (ok($kind, $cid, $body), Vec::new())
            };
        }
        macro_rules! err_p {
            ($kind:expr, $cid:expr, $code:expr, $msg:expr) => {
                return (err($kind, $cid, $code, $msg), Vec::new())
            };
        }

        match kind {
            "engine.info" => {
                let mut capabilities = vec![
                    crate::engine::ENGINE_INFO_CAPABILITY,
                    crate::engine::SETTLEMENT_SEQUENCE_CAPABILITY,
                    "task.attempt.v1",
                    crate::objects::OBJECT_STATE_CAPABILITY,
                    crate::objects::OBJECT_TURN_CAPABILITY,
                    crate::objects::OBJECT_TURN_FIFO_CAPABILITY,
                    crate::objects::OBJECT_INVOKE_CAPABILITY,
                    crate::objects::OBJECT_COORDINATION_CAPABILITY,
                ];
                if retry_accounting {
                    capabilities.push(crate::engine::TASK_RETRY_ACCOUNTING_CAPABILITY);
                }
                let info = serde_json::json!({
                    "protocolVersion": VERSION,
                    "engineVersion": env!("CARGO_PKG_VERSION"),
                    "instanceId": "local",
                    "capabilities": capabilities,
                    "scope": crate::engine::ENGINE_INFO_SCOPE,
                });
                ok_p!(kind, corr_id, info)
            }

            "object.invoke" => (
                actors::invoke(state, origin, corr_id, data, now),
                Vec::new(),
            ),
            "object.get" | "object.commit" | "object.turn" | "object.turn.commit" => (
                object_request(state, origin, kind, corr_id, data, now),
                Vec::new(),
            ),

            "worker.announce" => {
                let group = data["group"].as_str().unwrap_or("");
                if group.is_empty() {
                    err_p!(
                        kind,
                        corr_id,
                        400,
                        "worker announce group must not be empty"
                    );
                }
                ok_p!(kind, corr_id, serde_json::json!({}))
            }

            "promise.get" => {
                let id = data["id"].as_str().unwrap_or("");
                let limit = match data.get("journalLimit").map(|v| v.as_u64()) {
                    None => 0,
                    Some(Some(n)) if n <= crate::promises::JOURNAL_LIMIT as u64 => n as u32,
                    _ => {
                        err_p!(kind, corr_id, 400, "invalid journal limit");
                    }
                };
                let Some(first) = state.promises.get(id) else {
                    err_p!(kind, corr_id, 404, "not found");
                };
                let mut body = serde_json::json!({"promise": promise_json(first)});
                if limit > 1 {
                    let tail =
                        journal_tail(state, id, limit, ok(kind, corr_id, body.clone()).len());
                    if !tail.is_empty() {
                        body["journalTail"] = serde_json::Value::Array(tail);
                    }
                }
                ok_p!(kind, corr_id, body)
            }

            "promise.search" => {
                let wanted_state = data["state"].as_str();
                let filter: HashMap<String, String> = data["tags"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                            .collect()
                    })
                    .unwrap_or_default();
                let limit = data["limit"].as_u64().unwrap_or(100).clamp(1, 1000) as usize;
                let cursor = data["cursor"].as_str();
                let mut ids: Vec<&String> = state
                    .promises
                    .iter()
                    .filter(|(_, p)| wanted_state.is_none_or(|s| p.state == s))
                    .filter(|(_, p)| filter.iter().all(|(k, v)| p.tags.get(k) == Some(v)))
                    .map(|(id, _)| id)
                    .collect();
                ids.sort();
                let start = cursor.map_or(0, |c| ids.partition_point(|id| id.as_str() <= c));
                let remaining = &ids[start..];
                let page: Vec<&String> = remaining.iter().take(limit).copied().collect();
                let next = (page.len() < remaining.len())
                    .then(|| page.last().map(|id| (*id).clone()))
                    .flatten();
                let promises: Vec<serde_json::Value> = page
                    .iter()
                    .map(|id| promise_json(&state.promises[*id]))
                    .collect();
                let mut body = serde_json::json!({ "promises": promises });
                if let Some(next) = next {
                    body["cursor"] = serde_json::Value::String(next);
                }
                body["inventoryToken"] = serde_json::Value::String("local-v1".to_owned());
                body["inventoryRevision"] = serde_json::Value::from(0_u64);
                body["inventoryCount"] = serde_json::Value::from(ids.len());
                body["inventoryComplete"] = serde_json::Value::Bool(body.get("cursor").is_none());
                ok_p!(kind, corr_id, body)
            }

            "promise.create" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                if id.is_empty() {
                    err_p!(kind, corr_id, 400, "missing id");
                }

                let tags: HashMap<String, String> = data["tags"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
                            .collect()
                    })
                    .unwrap_or_default();

                // Checked before the idempotent existing-promise lookup, matching
                // the server's handle_promise_create ordering (promises.rs).
                if tags_timer_targeted(&tags) {
                    err_p!(kind, corr_id, 400, "bad request");
                }

                if let Some(p) = state.promises.get(&id) {
                    let pj = promise_json(p);
                    return ok_p!(kind, corr_id, serde_json::json!({ "promise": pj }));
                }

                let timeout_at = data["timeoutAt"].as_i64().unwrap_or(i64::MAX);
                let param: Value =
                    serde_json::from_value(data["param"].clone()).unwrap_or_default();

                let has_target = tags
                    .get("workflow:target")
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
                let is_timer = tags
                    .get("workflow:timer")
                    .map(|s| s == "true")
                    .unwrap_or(false);

                let already_expired = now >= timeout_at;
                let (initial_state, settled_at) = if already_expired {
                    let s = if is_timer {
                        "resolved"
                    } else {
                        "rejected_timedout"
                    };
                    (s.to_owned(), Some(timeout_at))
                } else {
                    ("pending".to_owned(), None)
                };
                let settlement_seq = if already_expired {
                    Some(state.next_settlement_seq())
                } else {
                    None
                };

                let sp = StoredPromise {
                    id: id.clone(),
                    state: initial_state.clone(),
                    param,
                    value: Value::default(),
                    tags: tags.clone(),
                    timeout_at,
                    created_at: now,
                    settled_at,
                    settlement_seq,
                };
                state.promises.insert(id.clone(), sp);

                if has_target {
                    let st = StoredTask {
                        id: id.clone(),
                        state: if initial_state == "pending" {
                            "pending".to_owned()
                        } else {
                            "fulfilled".to_owned()
                        },
                        version: 0,
                        resumes: Vec::new(),
                        ttl: None,
                        pid: None,
                        timeout_at: None,
                        attempt: None,
                        attempt_count: None,
                        policy_id: None,
                        failure_class: None,
                        next_retry_at: None,
                        attempt_ended: false,
                        retry_execute_queued: false,
                    };
                    state.tasks.insert(id.clone(), st);
                    if initial_state == "pending" {
                        state.execute_queue.push((id.clone(), 0));
                    }
                }

                let p = state.promises[&id].clone();
                ok_p!(
                    kind,
                    corr_id,
                    serde_json::json!({ "promise": promise_json(&p) })
                )
            }

            "promise.settle" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                if !state.promises.contains_key(&id) {
                    err_p!(kind, corr_id, 404, "not found");
                }
                let new_state_str = data["state"].as_str().unwrap_or("resolved").to_owned();
                let value: Value =
                    serde_json::from_value(data["value"].clone()).unwrap_or_default();
                let pushes = state.settle_promise(&id, &new_state_str, value, now);
                let p = state.promises[&id].clone();
                (
                    ok(
                        kind,
                        corr_id,
                        serde_json::json!({ "promise": promise_json(&p) }),
                    ),
                    pushes,
                )
            }

            "promise.register_callback" => {
                let awaiter = data["awaiter"].as_str().unwrap_or("").to_owned();
                let awaited = data["awaited"].as_str().unwrap_or("").to_owned();
                if !state.promises.contains_key(&awaited) {
                    err_p!(kind, corr_id, 404, "awaited not found");
                }
                if !state.promises.contains_key(&awaiter) {
                    err_p!(kind, corr_id, 422, "awaiter not found");
                }
                if !state.promises[&awaiter].has_target() {
                    err_p!(kind, corr_id, 422, "awaiter has no target");
                }
                if !state.promises[&awaited].is_external() {
                    err_p!(kind, corr_id, 422, "awaited promise is not external");
                }

                let awaited_p = state.promises[&awaited].clone();
                if awaited_p.is_pending() {
                    let awaiters = state.callbacks.entry(awaited.clone()).or_default();
                    if !awaiters.contains(&awaiter) {
                        awaiters.push(awaiter);
                    }
                } else {
                    if let Some(task) = state.tasks.get_mut(&awaiter) {
                        task.resumes.push(awaited.clone());
                        if task.state == "suspended" {
                            task.state = "pending".to_owned();
                            let ver = task.version;
                            task.retry_execute_queued = true;
                            state.execute_queue.push((awaiter.clone(), ver));
                        }
                    }
                }
                let p = state.promises[&awaited].clone();
                ok_p!(
                    kind,
                    corr_id,
                    serde_json::json!({ "promise": promise_json(&p) })
                )
            }

            "promise.register_listener" => {
                let awaited = data["awaited"].as_str().unwrap_or("").to_owned();
                let address = data["address"].as_str().unwrap_or("").to_owned();
                if !state.promises.contains_key(&awaited) {
                    err_p!(kind, corr_id, 404, "not found");
                }
                if !state.promises[&awaited].is_external() {
                    err_p!(kind, corr_id, 422, "awaited promise is not external");
                }
                if state.promises[&awaited].is_pending() {
                    let listeners = state.listeners.entry(awaited.clone()).or_default();
                    if !listeners.contains(&address) {
                        listeners.push(address);
                    }
                }
                let p = state.promises[&awaited].clone();
                ok_p!(
                    kind,
                    corr_id,
                    serde_json::json!({ "promise": promise_json(&p) })
                )
            }

            "task.get" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                match state.tasks.get(&id) {
                    None => (err(kind, corr_id, 404, "not found"), Vec::new()),
                    Some(t) => ok_p!(kind, corr_id, serde_json::json!({ "task": task_json(t) })),
                }
            }

            "task.create" => {
                let action = &data["action"];
                if action["kind"].as_str() != Some("promise.create") {
                    err_p!(kind, corr_id, 400, "bad request");
                }
                let action_data = &action["data"];
                let id = action_data["id"].as_str().unwrap_or("").to_owned();
                if id.is_empty() {
                    err_p!(kind, corr_id, 400, "bad request");
                }
                let tags: HashMap<String, String> = action_data["tags"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
                            .collect()
                    })
                    .unwrap_or_default();
                let has_target = tags
                    .get("workflow:target")
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
                if !has_target || tags_timer_targeted(&tags) {
                    err_p!(kind, corr_id, 400, "bad request");
                }

                let pid = data["pid"].as_str().unwrap_or("").to_owned();
                let ttl = data["ttl"].as_i64().unwrap_or(30_000);
                if let Some(promise) = state.promises.get(&id).cloned() {
                    if !promise.has_target() {
                        err_p!(kind, corr_id, 422, "promise has no target");
                    }
                    let task = match state.tasks.get(&id).cloned() {
                        Some(task) => task,
                        None => err_p!(kind, corr_id, 409, "task missing for targeted promise"),
                    };
                    match task.state.as_str() {
                        "pending" => {
                            if task.next_retry_at.is_some_and(|retry_at| retry_at > now) {
                                err_p!(kind, corr_id, 409, "retry not due");
                            }
                            let t = state.tasks.get_mut(&id).unwrap();
                            t.state = "acquired".to_owned();
                            t.retry_execute_queued = false;
                            t.version += 1;
                            t.resumes = Vec::new();
                            t.ttl = Some(ttl);
                            t.pid = Some(pid);
                            t.timeout_at = Some(now.saturating_add(ttl));
                            begin_attempt(t);
                        }
                        "fulfilled" => {
                            return ok_p!(
                                kind,
                                corr_id,
                                serde_json::json!({
                                    "task": task_json(&task),
                                    "promise": promise_json(&promise),
                                    "preload": [],
                                })
                            );
                        }
                        _ => err_p!(
                            kind,
                            corr_id,
                            409,
                            "task already exists in conflicting state"
                        ),
                    }
                    let body = serde_json::json!({
                        "task": task_json(&state.tasks[&id]),
                        "promise": promise_json(&state.promises[&id]),
                        "preload": [],
                    });
                    return ok_p!(kind, corr_id, body);
                }

                let timeout_at = action_data["timeoutAt"].as_i64().unwrap_or(i64::MAX);
                let param: Value =
                    serde_json::from_value(action_data["param"].clone()).unwrap_or_default();
                let is_timer = tags
                    .get("workflow:timer")
                    .map(|s| s == "true")
                    .unwrap_or(false);
                let already_expired = now >= timeout_at;
                let (initial_state, settled_at) = if already_expired {
                    let state = if is_timer {
                        "resolved"
                    } else {
                        "rejected_timedout"
                    };
                    (state.to_owned(), Some(timeout_at))
                } else {
                    ("pending".to_owned(), None)
                };
                let settlement_seq = if already_expired {
                    Some(state.next_settlement_seq())
                } else {
                    None
                };
                let sp = StoredPromise {
                    id: id.clone(),
                    state: initial_state.clone(),
                    param,
                    value: Value::default(),
                    tags: tags.clone(),
                    timeout_at,
                    created_at: now,
                    settled_at,
                    settlement_seq,
                };
                state.promises.insert(id.clone(), sp);

                let task = if initial_state == "pending" {
                    StoredTask {
                        id: id.clone(),
                        state: "acquired".to_owned(),
                        version: 1,
                        resumes: Vec::new(),
                        ttl: Some(ttl),
                        pid: Some(pid),
                        timeout_at: Some(now.saturating_add(ttl)),
                        attempt: Some(1),
                        attempt_count: None,
                        policy_id: None,
                        failure_class: None,
                        next_retry_at: None,
                        attempt_ended: false,
                        retry_execute_queued: false,
                    }
                } else {
                    StoredTask {
                        id: id.clone(),
                        state: "fulfilled".to_owned(),
                        version: 0,
                        resumes: Vec::new(),
                        ttl: None,
                        pid: None,
                        timeout_at: None,
                        attempt: None,
                        attempt_count: None,
                        policy_id: None,
                        failure_class: None,
                        next_retry_at: None,
                        attempt_ended: false,
                        retry_execute_queued: false,
                    }
                };
                state.tasks.insert(id.clone(), task);

                let body = serde_json::json!({
                    "task": task_json(&state.tasks[&id]),
                    "promise": promise_json(&state.promises[&id]),
                    "preload": [],
                });
                ok_p!(kind, corr_id, body)
            }

            "task.acquire" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                let version = data["version"].as_i64().unwrap_or(-1) as i32;
                let pid = data["pid"].as_str().unwrap_or("").to_owned();
                let ttl = data["ttl"].as_i64().unwrap_or(30_000);

                let task = match state.tasks.get(&id) {
                    None => err_p!(kind, corr_id, 404, "not found"),
                    Some(t) => t.clone(),
                };
                match state.promises.get(&id) {
                    None => err_p!(kind, corr_id, 409, "conflict"),
                    Some(p) if !p.is_pending() => err_p!(kind, corr_id, 409, "conflict"),
                    Some(_) => {}
                }
                if task.state != "pending" || task.version != version {
                    err_p!(kind, corr_id, 409, "conflict");
                }
                if task.next_retry_at.is_some_and(|retry_at| retry_at > now) {
                    err_p!(kind, corr_id, 409, "retry not due");
                }

                let t = state.tasks.get_mut(&id).unwrap();
                t.state = "acquired".to_owned();
                t.retry_execute_queued = false;
                t.version += 1;
                t.resumes = Vec::new();
                t.ttl = Some(ttl);
                t.pid = Some(pid);
                t.timeout_at = Some(now.saturating_add(ttl));
                begin_attempt(t);

                let t_wire = task_json(state.tasks.get(&id).unwrap());
                let p_wire = promise_json(state.promises.get(&id).unwrap_or(&StoredPromise {
                    id: id.clone(),
                    state: "pending".to_owned(),
                    param: Value::default(),
                    value: Value::default(),
                    tags: HashMap::new(),
                    timeout_at: i64::MAX,
                    created_at: 0,
                    settled_at: None,
                    settlement_seq: None,
                }));

                ok_p!(
                    kind,
                    corr_id,
                    serde_json::json!({ "task": t_wire, "promise": p_wire })
                )
            }

            "task.release" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                let version = data["version"].as_i64().unwrap_or(-1) as i32;

                let task = match state.tasks.get(&id) {
                    None => err_p!(kind, corr_id, 404, "not found"),
                    Some(t) => t.clone(),
                };
                match state.promises.get(&id) {
                    None => err_p!(kind, corr_id, 409, "conflict"),
                    Some(p) if !p.is_pending() => err_p!(kind, corr_id, 409, "conflict"),
                    Some(_) => {}
                }
                if task.state != "acquired" || task.version != version {
                    err_p!(kind, corr_id, 409, "conflict");
                }

                let decision = if retry_accounting {
                    match data.get("retry") {
                        None | Some(serde_json::Value::Null) => None,
                        Some(value) => {
                            match serde_json::from_value::<TaskRetryDecision>(value.clone()) {
                                Ok(decision) => Some(decision),
                                Err(_) => err_p!(kind, corr_id, 400, "invalid retry decision"),
                            }
                        }
                    }
                } else {
                    None
                };

                if let Some(decision) = &decision {
                    if let Some(retained) = &task.policy_id {
                        if retained != &decision.policy_id {
                            return (
                                retry_policy_mismatch_response(
                                    kind,
                                    corr_id,
                                    retained,
                                    &decision.policy_id,
                                ),
                                Vec::new(),
                            );
                        }
                    }
                }

                let mut queued = None;
                {
                    let t = state.tasks.get_mut(&id).unwrap();
                    if let Some(decision) = decision {
                        t.attempt_count = Some(t.attempt_count.unwrap_or(0).saturating_add(1));
                        t.policy_id = Some(decision.policy_id);
                        t.failure_class = Some(decision.failure_class);
                        t.next_retry_at = Some(now.saturating_add(decision.retry_after));
                        t.retry_execute_queued = false;
                    }
                    t.state = "pending".to_owned();
                    t.ttl = None;
                    t.pid = None;
                    t.timeout_at = None;
                    t.attempt_ended = true;
                    if t.queue_release_if_due(now) {
                        queued = Some(t.version);
                    }
                }
                if let Some(version) = queued {
                    state.execute_queue.push((id.clone(), version));
                }

                ok_p!(kind, corr_id, serde_json::json!({}))
            }

            "task.suspend" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                let version = data["version"].as_i64().unwrap_or(-1) as i32;

                let task = match state.tasks.get(&id) {
                    None => err_p!(kind, corr_id, 404, "not found"),
                    Some(t) => t.clone(),
                };
                match state.promises.get(&id) {
                    None => err_p!(kind, corr_id, 409, "conflict"),
                    Some(p) if !p.is_pending() => err_p!(kind, corr_id, 409, "conflict"),
                    Some(_) => {}
                }
                if task.state != "acquired" || task.version != version {
                    err_p!(kind, corr_id, 409, "conflict");
                }

                let actions = data["actions"].as_array().cloned().unwrap_or_default();
                let awaited_ids: Vec<String> = actions
                    .iter()
                    .filter_map(|a| a["data"]["awaited"].as_str().map(|s| s.to_owned()))
                    .collect();

                for (i, awaited) in awaited_ids.iter().enumerate() {
                    if awaited_ids[..i].contains(awaited) {
                        err_p!(kind, corr_id, 400, "awaited promise ids must be distinct");
                    }
                }

                for awaited in &awaited_ids {
                    match state.promises.get(awaited) {
                        None => err_p!(kind, corr_id, 422, "awaited promise not found"),
                        Some(p) if !p.is_external() => {
                            err_p!(kind, corr_id, 422, "awaited promise is not external")
                        }
                        Some(_) => {}
                    }
                }

                // Per spec, only the awaited promises named in THIS call decide
                // an immediate resume; stale buffered resumes are dropped by
                // suspension below.
                let any_settled = awaited_ids.iter().any(|aid| {
                    state
                        .promises
                        .get(aid)
                        .map(|p| p.is_settled())
                        .unwrap_or(false)
                });

                if any_settled {
                    if let Some(t) = state.tasks.get_mut(&id) {
                        t.resumes = Vec::new();
                    }
                    return (
                        serde_json::to_string(&serde_json::json!({
                            "kind": kind,
                            "head": { "corrId": corr_id, "status": 300, "version": VERSION },
                            "data": {},
                        }))
                        .unwrap(),
                        Vec::new(),
                    );
                }

                for awaited in &awaited_ids {
                    let awaiters = state.callbacks.entry(awaited.clone()).or_default();
                    if !awaiters.contains(&id) {
                        awaiters.push(id.clone());
                    }
                }

                let t = state.tasks.get_mut(&id).unwrap();
                t.state = "suspended".to_owned();
                t.ttl = None;
                t.pid = None;
                t.resumes = Vec::new();
                t.timeout_at = None;

                ok_p!(kind, corr_id, serde_json::json!({}))
            }

            "task.fulfill" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                let version = data["version"].as_i64().unwrap_or(-1) as i32;

                let task = match state.tasks.get(&id) {
                    None => err_p!(kind, corr_id, 404, "not found"),
                    Some(t) => t.clone(),
                };
                if task.state != "acquired" || task.version != version {
                    err_p!(kind, corr_id, 409, "conflict");
                }

                let action_state = data["action"]["data"]["state"]
                    .as_str()
                    .unwrap_or("resolved")
                    .to_owned();
                let action_value: Value =
                    serde_json::from_value(data["action"]["data"]["value"].clone())
                        .unwrap_or_default();
                let action_promise_id = data["action"]["data"]["id"]
                    .as_str()
                    .unwrap_or(&id)
                    .to_owned();

                match state.promises.get(&action_promise_id) {
                    None => err_p!(kind, corr_id, 409, "conflict"),
                    Some(p) if !p.is_pending() => err_p!(kind, corr_id, 409, "conflict"),
                    Some(_) => {}
                }

                {
                    let t = state.tasks.get_mut(&id).unwrap();
                    t.state = "fulfilled".to_owned();
                    t.ttl = None;
                    t.pid = None;
                    t.resumes = Vec::new();
                    t.timeout_at = None;
                }

                let pushes =
                    state.settle_promise(&action_promise_id, &action_state, action_value, now);

                let p = state.promises[&action_promise_id].clone();
                (
                    ok(
                        kind,
                        corr_id,
                        serde_json::json!({ "promise": promise_json(&p) }),
                    ),
                    pushes,
                )
            }

            "task.heartbeat" => {
                let pid = data["pid"].as_str().unwrap_or("");
                if let Some(items) = data["tasks"].as_array() {
                    for item in items {
                        let id = item["id"].as_str().unwrap_or("");
                        let version = item["version"].as_i64().unwrap_or(-1) as i32;
                        let promise_ok = state
                            .promises
                            .get(id)
                            .map(|p| p.is_pending() && p.timeout_at > now)
                            .unwrap_or(false);
                        if !promise_ok {
                            continue;
                        }
                        if let Some(task) = state.tasks.get_mut(id) {
                            if task.state == "acquired"
                                && task.version == version
                                && task.pid.as_deref() == Some(pid)
                            {
                                if let Some(ttl) = task.ttl {
                                    task.timeout_at = Some(now.saturating_add(ttl));
                                }
                            }
                        }
                    }
                }
                ok_p!(kind, corr_id, serde_json::json!({}))
            }

            "schedule.create" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                let cron_str = data["cron"].as_str().unwrap_or("* * * * *").to_owned();
                let promise_id_tmpl = data["promiseId"].as_str().unwrap_or("").to_owned();
                let promise_timeout = data["promiseTimeout"].as_i64().unwrap_or(i64::MAX);
                let promise_param: Value =
                    serde_json::from_value(data["promiseParam"].clone()).unwrap_or_default();
                let promise_tags: HashMap<String, String> = data["promiseTags"]
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
                            .collect()
                    })
                    .unwrap_or_default();

                if tags_timer_targeted(&promise_tags) {
                    err_p!(kind, corr_id, 400, "bad request");
                }

                let next_run_at = match compute_next_run_ms(&cron_str, now) {
                    Some(t) => t,
                    None => err_p!(
                        kind,
                        corr_id,
                        400,
                        "cron expression has no future occurrence"
                    ),
                };

                let stored = StoredSchedule {
                    id: id.clone(),
                    cron: cron_str.clone(),
                    promise_id: promise_id_tmpl.clone(),
                    promise_timeout,
                    promise_param: promise_param.clone(),
                    promise_tags: promise_tags.clone(),
                    created_at: now,
                    next_run_at,
                };
                state.schedules.insert(id.clone(), stored);

                ok_p!(
                    kind,
                    corr_id,
                    serde_json::json!({
                        "schedule": {
                            "id": id,
                            "cron": cron_str,
                            "promiseId": promise_id_tmpl,
                            "promiseTimeout": promise_timeout,
                            "promiseParam": promise_param,
                            "promiseTags": promise_tags,
                            "createdAt": now,
                            "nextRunAt": next_run_at,
                        }
                    })
                )
            }

            "schedule.get" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                match state.schedules.get(&id) {
                    None => (err(kind, corr_id, 404, "schedule not found"), Vec::new()),
                    Some(s) => {
                        let s = s.clone();
                        ok_p!(
                            kind,
                            corr_id,
                            serde_json::json!({
                                "schedule": {
                                    "id": s.id,
                                    "cron": s.cron,
                                    "promiseId": s.promise_id,
                                    "promiseTimeout": s.promise_timeout,
                                    "promiseParam": s.promise_param,
                                    "promiseTags": s.promise_tags,
                                    "createdAt": s.created_at,
                                    "nextRunAt": s.next_run_at,
                                }
                            })
                        )
                    }
                }
            }

            "schedule.delete" => {
                let id = data["id"].as_str().unwrap_or("").to_owned();
                state.schedules.remove(&id);
                ok_p!(kind, corr_id, serde_json::json!({}))
            }

            other => (
                err(other, corr_id, 400, &format!("unknown kind: {other}")),
                Vec::new(),
            ),
        }
    }
}

// ─── Cron helper ─────────────────────────────────────────────────────────────

/// Compute the next fire time in Unix milliseconds for a cron expression,
/// starting from `from_ms`. Returns `None` if the expression is invalid or has
/// no future occurrence (matching the engine's error behavior).
fn compute_next_run_ms(cron_expr: &str, from_ms: i64) -> Option<i64> {
    use chrono::{TimeZone, Utc};

    let from_secs = from_ms / 1000;
    let dt = match Utc.timestamp_opt(from_secs, 0) {
        chrono::LocalResult::Single(d) => d,
        _ => return None,
    };

    let cron = match croner::Cron::new(cron_expr).parse() {
        Ok(c) => c,
        Err(_) => return None,
    };

    match cron.find_next_occurrence(&dt, false) {
        Ok(next) => Some(next.timestamp_millis()),
        Err(_) => None,
    }
}

/// Test-only snapshot of the in-process network's retained state.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalNetworkResourceCounts {
    pub subscription_subjects: usize,
    pub subscription_senders: usize,
    pub live_subscriptions: usize,
    pub queued_subscription_messages: usize,
    pub listener_addresses: usize,
    pub listener_keys: usize,
    pub callbacks: usize,
    pub promises: usize,
    pub tasks: usize,
    pub execute_queue: usize,
    pub schedules: usize,
    pub cron_handles: usize,
}

impl LocalNetwork {
    #[doc(hidden)]
    pub fn __resource_counts_for_test(&self) -> LocalNetworkResourceCounts {
        let state_guard = self.state.try_lock();
        let mut counts = LocalNetworkResourceCounts::default();
        if let Ok(state) = &state_guard {
            counts.listener_addresses = state.listeners.values().map(Vec::len).sum();
            counts.listener_keys = state.listeners.len();
            counts.callbacks = state.callbacks.values().map(Vec::len).sum();
            counts.promises = state.promises.len();
            counts.tasks = state.tasks.len();
            counts.execute_queue = state.execute_queue.len();
            counts.schedules = state.schedules.len();
        }
        drop(state_guard);
        self.fill_subscription_counts(&mut counts);
        if let Ok(handles) = self.cron_handles.try_lock() {
            counts.cron_handles = handles.len();
        }
        counts
    }

    #[doc(hidden)]
    pub async fn __resource_counts_for_test_async(&self) -> LocalNetworkResourceCounts {
        let state = self.state.lock().await;
        let mut counts = LocalNetworkResourceCounts {
            listener_addresses: state.listeners.values().map(Vec::len).sum(),
            listener_keys: state.listeners.len(),
            callbacks: state.callbacks.values().map(Vec::len).sum(),
            promises: state.promises.len(),
            tasks: state.tasks.len(),
            execute_queue: state.execute_queue.len(),
            schedules: state.schedules.len(),
            ..LocalNetworkResourceCounts::default()
        };
        drop(state);
        self.fill_subscription_counts(&mut counts);
        counts.cron_handles = self.cron_handles.lock().await.len();
        counts
    }

    fn fill_subscription_counts(&self, counts: &mut LocalNetworkResourceCounts) {
        let map = self
            .subject_senders
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counts.subscription_subjects = map.len();
        counts.subscription_senders = map.values().map(Vec::len).sum();
        counts.live_subscriptions = map
            .values()
            .flat_map(|senders| senders.iter())
            .filter(|sender| !sender.is_closed())
            .count();
        counts.queued_subscription_messages = map
            .values()
            .flat_map(|senders| senders.iter())
            .filter(|sender| !sender.is_closed())
            .map(|sender| sender.max_capacity() - sender.capacity())
            .sum();
        drop(map);
    }

    /// Publish a raw delivery to one subject through the in-process network.
    #[doc(hidden)]
    pub async fn __publish_for_test(&self, subject: &str, payload: Vec<u8>) {
        self.publish_to_subject(subject, payload).await;
    }

    /// Drain the fake engine's queued execute messages, returning the count.
    #[doc(hidden)]
    pub async fn __drain_execute_queue_for_test(&self) -> usize {
        let mut state = self.state.lock().await;
        let drained = state.execute_queue.len();
        state.execute_queue.clear();
        drained
    }

    /// Lease deadline recorded for a task, for parity tests.
    #[doc(hidden)]
    pub async fn __task_lease_expires_at_for_test(&self, id: &str) -> Option<i64> {
        let state = self.state.lock().await;
        state.tasks.get(id).and_then(|task| task.timeout_at)
    }

    /// Read retained promise state without applying timeouts.
    #[doc(hidden)]
    pub async fn __promise_for_test(&self, id: &str) -> Option<DurablePromise> {
        let state = self.state.lock().await;
        state.promises.get(id).map(StoredPromise::to_wire)
    }

    /// Configured payload limit, or zero when the check is disabled.
    #[doc(hidden)]
    pub fn payload_limit_bytes_for_test(&self) -> usize {
        self.payload_limit.unwrap_or(0)
    }
}

struct LocalSubscriptionGuard {
    senders: SubjectSenders,
    subject: String,
    sender: mpsc::Sender<Vec<u8>>,
}

impl Drop for LocalSubscriptionGuard {
    fn drop(&mut self) {
        let mut map = self
            .senders
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let empty = match map.get_mut(&self.subject) {
            Some(senders) => {
                senders.retain(|sender| !sender.is_closed() && !sender.same_channel(&self.sender));
                senders.is_empty()
            }
            None => false,
        };
        if empty {
            map.remove(&self.subject);
        }
    }
}

#[async_trait::async_trait]
impl Network for LocalNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        self.handle(&request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.ensure_timer_task();
        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
        {
            let mut map = self
                .subject_senders
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let senders = map.entry(subject.to_owned()).or_default();
            senders.retain(|sender| !sender.is_closed());
            senders.push(tx.clone());
        }
        let guard = LocalSubscriptionGuard {
            senders: self.subject_senders.clone(),
            subject: subject.to_owned(),
            sender: tx,
        };
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx).map(move |item| {
            let _ = &guard;
            item
        });
        Ok(Box::pin(stream))
    }

    fn new_inbox(&self) -> String {
        let n = self
            .inbox_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!("_LOCAL_INBOX.{n}")
    }

    fn retry_accounting_capability(&self) -> Option<bool> {
        Some(self.retry_accounting)
    }
}

impl Default for LocalNetwork {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropped_subscription_senders_do_not_accumulate() {
        let network = LocalNetwork::new();
        for _ in 0..1_000 {
            let stream = network.subscribe("_INBOX.test").await.unwrap();
            drop(stream);
        }

        let map = network.subject_senders.lock().unwrap();
        assert!(
            map.is_empty(),
            "dropped subscriptions must remove their subject"
        );
        drop(map);
        assert_eq!(network.__resource_counts_for_test().live_subscriptions, 0);
    }
}
