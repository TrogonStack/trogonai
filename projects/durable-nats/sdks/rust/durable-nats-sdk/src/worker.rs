//! Worker: subscribe to execute messages, dispatch to registered functions,
//! acquire + fulfill/release/suspend tasks, heartbeat in-flight leases.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex, Notify, OwnedRwLockReadGuard, RwLock, Semaphore};
use tokio::task::JoinSet;

use crate::__test_resource_counters as counters;
use crate::cancellation::{CancellationNotice, RunCancellation, DEFAULT_CLEANUP_TIMEOUT};
use crate::context::{Context, DependencyMap, EffectTracker};
use crate::durable::{
    attempt_aborted, ensure_journal_consumed, interrupted_value, ChildIdSequencer, DurableEngine,
    EffectsCache, RUN_TAG,
};
use crate::engine::{EngineInfo, EngineRequirements};
use crate::error::{ClientError, Result};
use crate::events::{
    AttemptEvents, EventRuntime, EventStatsShared, EventStatsSlot, HandlerOutcome,
    OwnershipLossReason, WorkerEventObserver, WorkerEventStats, DEFAULT_OBSERVER_QUEUE_CAPACITY,
};
use crate::network::{
    failure_reason_from_error, reply_reached_engine, Network, NetworkConnectionState,
    RequestFailureReason, RequestObserver, RequestOperation, Transport,
};
use crate::promises::{
    task_acquire_with_declaration, task_fulfill, task_heartbeat_with_cancellations, task_release,
    task_release_with_retry, CreateOptions, PromiseClient,
};
#[cfg(feature = "payload-protection")]
use crate::protection::{PayloadCodec, PayloadProtection};
use crate::retry::{
    classify_retry_failure, jitter_full_to_double, jitter_half_to_full, retry_after_ms, seeded_rng,
    FailedAttempts, RetryAccounting, RetryAttemptScope, RetryPolicy,
};
use crate::wire::{
    validate_function_version, validate_worker_declaration, DurablePromise, ExecuteMsg,
    HeartbeatItem, RetryPolicyId, Task, TaskRetryDecision, Value, WorkerFunction,
    FUNCTION_VERSION_TAG,
};

// ─── DurableFn ───────────────────────────────────────────────────────────────

/// The signature of a registered durable function.
pub type DurableFn = Box<
    dyn Fn(Context, Vec<Value>) -> Pin<Box<dyn Future<Output = Result<Value>> + Send>>
        + Send
        + Sync,
>;

// ─── Registry ────────────────────────────────────────────────────────────────

/// Per-function registration settings.
///
/// Functions are idempotent by default: an interrupted attempt is simply run
/// again. Declare a function not idempotent when running it twice is unsafe;
/// an attempt that started without a recorded outcome is then reported as
/// [`ClientError::Interrupted`] instead of being run again.
#[derive(Debug, Clone)]
pub struct RegistrationOptions {
    application_checkpoints: bool,
    retry_policy: RetryPolicy,
    idempotent: bool,
    version: Option<String>,
}

impl RegistrationOptions {
    pub fn new() -> Self {
        Self {
            application_checkpoints: false,
            retry_policy: RetryPolicy::default_policy(),
            idempotent: true,
            version: None,
        }
    }

    /// Load only the latest application checkpoint and subsequent children.
    /// The task must call Context::restore_checkpoint before journaled work.
    pub fn application_checkpoints(mut self) -> Self {
        self.application_checkpoints = true;
        self
    }

    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    pub fn idempotent(mut self, idempotent: bool) -> Self {
        self.idempotent = idempotent;
        self
    }

    /// Shorthand for `.idempotent(false)`.
    pub fn not_idempotent(self) -> Self {
        self.idempotent(false)
    }

    /// Serve this function as one deployment version. Omitting the version
    /// registers the legacy function name.
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }
}

impl Default for RegistrationOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// Registry of named durable functions, each with an optional retry policy.
#[derive(Clone)]
pub struct Registry {
    fns: HashMap<RegistrationKey, Registration>,
    failures: FailureLedger,
    version_mismatches: Arc<StdMutex<HashSet<(String, i32)>>>,
    started: Arc<AtomicBool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RegistrationKey {
    function: String,
    version: Option<String>,
}

#[derive(Clone)]
struct Registration {
    f: Arc<DurableFn>,
    options: RegistrationOptions,
}

/// Test-only snapshot of worker-local resource state.
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerResourceCounts {
    pub registry_failure_entries: usize,
    pub active_attempts: usize,
    pub probe_in_flight: bool,
    pub probe_stop_registered: bool,
    pub delivery_probe_registered: bool,
    pub request_outage_active: bool,
    pub request_outage_failure_entries: usize,
    pub delivery_outage_active: bool,
    pub delivery_outage_failure_entries: usize,
}

impl Registry {
    pub fn new() -> Self {
        Self {
            fns: HashMap::new(),
            failures: FailureLedger::default(),
            version_mismatches: Arc::new(StdMutex::new(HashSet::new())),
            started: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Register a named function with the default retry policy.
    pub fn register<F, Fut>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(Context, Vec<Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.register_with_options(name, f, RegistrationOptions::new());
    }

    /// Register a named function with an explicit retry policy.
    pub fn register_with_policy<F, Fut>(
        &mut self,
        name: impl Into<String>,
        f: F,
        policy: RetryPolicy,
    ) where
        F: Fn(Context, Vec<Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.register_with_options(name, f, RegistrationOptions::new().retry_policy(policy));
    }

    /// Register a named function with explicit [`RegistrationOptions`].
    ///
    /// # Panics
    ///
    /// Panics when `name` starts with `durable-nats:`, a prefix reserved for
    /// the SDK's recorded helpers. Every `register*` method goes through here.
    pub fn register_with_options<F, Fut>(
        &mut self,
        name: impl Into<String>,
        f: F,
        options: RegistrationOptions,
    ) where
        F: Fn(Context, Vec<Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        let name = name.into();
        assert!(
            !self.started.load(Ordering::SeqCst),
            "cannot register function {name:?} after the worker starts"
        );
        assert!(
            !crate::recorded::is_reserved(&name),
            "function name {name:?} uses the reserved prefix {:?}",
            crate::recorded::RESERVED_PREFIX
        );
        if let Some(policy_id) = &options.retry_policy.policy_id {
            if let Err(reason) = RetryPolicyId::new(policy_id.clone()) {
                panic!("invalid retry policy id for {name:?}: {reason}");
            }
        }
        if let Some(version) = options.version.as_deref() {
            if let Err(reason) = validate_function_version(version) {
                panic!("invalid function version for {name:?}: {reason}");
            }
        }
        self.fns.insert(
            RegistrationKey {
                function: name,
                version: options.version.clone(),
            },
            Registration {
                f: Arc::new(Box::new(move |ctx, args| Box::pin(f(ctx, args)))),
                options,
            },
        );
    }

    pub fn get(&self, name: &str) -> Option<&DurableFn> {
        self.get_versioned(name, None)
    }

    pub(crate) fn get_versioned(&self, name: &str, version: Option<&str>) -> Option<&DurableFn> {
        self.fns
            .get(&RegistrationKey {
                function: name.to_owned(),
                version: version.map(str::to_owned),
            })
            .map(|r| r.f.as_ref())
    }

    pub fn get_with_policy(&self, name: &str) -> Option<(&DurableFn, &RetryPolicy)> {
        self.registration(name, None)
            .map(|r| (r.f.as_ref(), &r.options.retry_policy))
    }

    fn registration(&self, name: &str, version: Option<&str>) -> Option<&Registration> {
        self.fns.get(&RegistrationKey {
            function: name.to_owned(),
            version: version.map(str::to_owned),
        })
    }

    /// Whether `name` is idempotent. Unknown names are treated as idempotent.
    pub fn is_idempotent(&self, name: &str) -> bool {
        self.is_idempotent_versioned(name, None)
    }

    pub(crate) fn is_idempotent_versioned(&self, name: &str, version: Option<&str>) -> bool {
        self.fns
            .get(&RegistrationKey {
                function: name.to_owned(),
                version: version.map(str::to_owned),
            })
            .map(|r| r.options.idempotent)
            .unwrap_or(true)
    }

    pub(crate) fn declaration(&self) -> std::result::Result<Vec<WorkerFunction>, String> {
        let mut registrations: Vec<(String, Option<String>)> = self
            .fns
            .keys()
            .map(|key| (key.function.clone(), key.version.clone()))
            .collect();
        registrations
            .sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        let declaration: Vec<WorkerFunction> = registrations
            .into_iter()
            .map(|(function, version)| WorkerFunction { function, version })
            .collect();
        validate_worker_declaration(&declaration)?;
        Ok(declaration)
    }

    pub(crate) fn subscription_bindings(&self, group: &str) -> Vec<(String, Option<String>)> {
        if self.fns.is_empty() {
            return vec![(crate::network::worker_subject(group), None)];
        }
        let mut bindings = Vec::new();
        let mut has_legacy = false;
        let mut versioned: Vec<(String, String)> = Vec::new();
        for key in self.fns.keys() {
            match &key.version {
                Some(version) => versioned.push((key.function.clone(), version.clone())),
                None => has_legacy = true,
            }
        }
        if has_legacy {
            bindings.push((crate::network::worker_subject(group), None));
        }
        versioned.sort();
        for (function, version) in versioned {
            bindings.push((
                crate::network::versioned_worker_subject(group, &version),
                Some(crate::network::versioned_queue_group(&function, &version)),
            ));
        }
        bindings
    }

    fn mark_started(&self) {
        self.started.store(true, Ordering::SeqCst);
    }

    fn log_version_mismatch_once(&self, task_id: &str, version: i32) -> bool {
        let mut seen = self
            .version_mismatches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = (task_id.to_owned(), version);
        if seen.len() >= VERSION_MISMATCH_LOG_CAPACITY && !seen.contains(&key) {
            seen.clear();
        }
        seen.insert(key)
    }

    /// Application failures charged to `task_id` in this worker process.
    ///
    /// This is the worker-local counter behind the application retry budget.
    /// It is `0` on the first execution in this worker and increases only
    /// when an application error is charged to the retry policy. Transport
    /// failures, lease loss, suspension and replay divergence do not
    /// increment it. It is not durable: a replacement worker starts at `0`.
    pub fn retry_attempt(&self, task_id: &str) -> u32 {
        self.failures.failed_attempts(task_id).count()
    }

    #[doc(hidden)]
    pub fn __failure_entries_for_test(&self) -> usize {
        self.failures
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

// ─── FailureLedger ───────────────────────────────────────────────────────────

/// Failed attempts per task id in this worker process, the count the retry
/// policy is checked against.
#[derive(Clone, Default)]
struct FailureLedger {
    counts: Arc<StdMutex<HashMap<String, FailedAttempts>>>,
}

impl FailureLedger {
    fn failed_attempts(&self, task_id: &str) -> FailedAttempts {
        self.counts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(task_id)
            .copied()
            .unwrap_or(FailedAttempts::NONE)
    }

    fn record_failure(&self, task_id: &str) -> FailedAttempts {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if !counts.contains_key(task_id) && counts.len() >= FAILURE_LEDGER_CAPACITY {
            counts.clear();
        }
        let failed = counts.entry(task_id.to_owned()).or_default();
        *failed = failed.next();
        *failed
    }

    fn set(&self, task_id: &str, failed: FailedAttempts) {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if !counts.contains_key(task_id) && counts.len() >= FAILURE_LEDGER_CAPACITY {
            counts.clear();
        }
        counts.insert(task_id.to_owned(), failed);
    }

    fn forget(&self, task_id: &str) {
        self.counts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id);
    }
}

// ─── Heartbeat ───────────────────────────────────────────────────────────────

struct HeartbeatTask {
    version: i32,
    sequencer: Option<Arc<ChildIdSequencer>>,
    cancellation: Option<RunCancellation>,
}

/// How many lost task versions the worker remembers having warned about.
///
/// The record only suppresses a duplicate warning, so it starts over when
/// full instead of growing for the life of the worker.
const WARNED_LOST_CAPACITY: usize = 1_024;

/// How many refused task versions the worker remembers having logged. The
/// record only suppresses duplicate debug lines, so it starts over when full.
const VERSION_MISMATCH_LOG_CAPACITY: usize = 1_024;

/// Maximum number of unresolved failed task ids retained by one worker.
///
/// The ledger only tracks retry telemetry. Reaching the bound clears the
/// record before inserting a new task so an unbounded set of failed ids
/// cannot accumulate for the life of the process.
const FAILURE_LEDGER_CAPACITY: usize = 10_000;

pub(crate) fn warn_ownership_lost_once(
    warned: &StdMutex<HashSet<(String, i32)>>,
    task_id: &str,
    version: i32,
) {
    let first = {
        let mut warned = warned.lock().unwrap_or_else(|e| e.into_inner());
        let key = (task_id.to_owned(), version);
        if warned.len() >= WARNED_LOST_CAPACITY && !warned.contains(&key) {
            warned.clear();
        }
        let first = warned.insert(key);
        counters::set_heartbeat_warned_entries(warned.len());
        first
    };
    if first {
        tracing::warn!(
            task_id = %task_id,
            version,
            "task ownership lost; abandoning attempt"
        );
    }
}

pub(crate) struct Heartbeat {
    pid: String,
    interval_ms: u64,
    transport: Arc<Transport>,
    events: Option<Arc<EventRuntime>>,
    tasks: Arc<Mutex<HashMap<String, HeartbeatTask>>>,
    warned_lost: Arc<StdMutex<HashSet<(String, i32)>>>,
    handle: Arc<StdMutex<Option<tokio::task::JoinHandle<()>>>>,
    closed: Arc<AtomicBool>,
    cleanup_timeout: Duration,
}

impl Heartbeat {
    pub fn new(pid: String, ttl_ms: i64, transport: Arc<Transport>) -> Self {
        let interval_ms = (ttl_ms / 2).max(500) as u64;
        Self {
            pid,
            interval_ms,
            transport,
            events: None,
            tasks: Arc::new(Mutex::new(HashMap::new())),
            warned_lost: Arc::new(StdMutex::new(HashSet::new())),
            handle: Arc::new(StdMutex::new(None)),
            closed: Arc::new(AtomicBool::new(false)),
            cleanup_timeout: DEFAULT_CLEANUP_TIMEOUT,
        }
    }

    pub(crate) fn with_cleanup_timeout(mut self, cleanup_timeout: Duration) -> Self {
        self.cleanup_timeout = cleanup_timeout;
        self
    }

    pub(crate) fn cleanup_timeout(&self) -> Duration {
        self.cleanup_timeout
    }

    pub(crate) fn with_events(mut self, events: Option<Arc<EventRuntime>>) -> Self {
        self.events = events;
        self
    }

    /// Add a task to the heartbeat set; starts the background loop if needed.
    #[cfg(test)]
    pub async fn start(&self, task_id: String, version: i32) {
        self.start_inner(task_id, version, None, None).await;
    }

    /// Add a task whose attempt must stop if a heartbeat reply is
    /// unrecognized or proves the lease moved.
    #[cfg(test)]
    pub async fn start_with_sequencer(
        &self,
        task_id: String,
        version: i32,
        sequencer: Arc<ChildIdSequencer>,
    ) {
        self.start_inner(task_id, version, Some(sequencer), None)
            .await;
    }

    pub(crate) async fn start_with_cancellation(
        &self,
        task_id: String,
        version: i32,
        sequencer: Arc<ChildIdSequencer>,
        cancellation: RunCancellation,
    ) {
        self.start_inner(task_id, version, Some(sequencer), Some(cancellation))
            .await;
    }

    async fn start_inner(
        &self,
        task_id: String,
        version: i32,
        sequencer: Option<Arc<ChildIdSequencer>>,
        cancellation: Option<RunCancellation>,
    ) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let mut tasks = self.tasks.lock().await;
        tasks.insert(
            task_id.clone(),
            HeartbeatTask {
                version,
                sequencer,
                cancellation,
            },
        );
        counters::set_heartbeat_tasks(tasks.len());
        let mut handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::SeqCst) {
            tasks.remove(&task_id);
            counters::set_heartbeat_tasks(tasks.len());
            return;
        }
        if handle.is_none() {
            let interval = std::time::Duration::from_millis(self.interval_ms);
            let transport = self.transport.clone();
            let pid = self.pid.clone();
            let task_map = self.tasks.clone();
            let warned_lost = self.warned_lost.clone();
            let events = self.events.clone();

            *handle = Some(tokio::spawn(async move {
                let _loop_guard = counters::heartbeat_loop();
                let mut ticker = tokio::time::interval(interval);
                let _interval_guard = counters::interval();
                loop {
                    ticker.tick().await;
                    let tasks: Vec<HeartbeatItem> = {
                        let task_map = task_map.lock().await;
                        task_map
                            .iter()
                            .map(|(id, task)| HeartbeatItem {
                                id: id.clone(),
                                version: task.version,
                            })
                            .collect()
                    };
                    if tasks.is_empty() {
                        continue;
                    }
                    match task_heartbeat_with_cancellations(&transport, &pid, tasks).await {
                        Ok(notices) => {
                            for notice in notices {
                                observe_heartbeat_cancellation(&task_map, &notice).await;
                            }
                        }
                        Err(e) => {
                            if e.is_ambiguous_reply() {
                                let tasks = {
                                    let mut map = task_map.lock().await;
                                    std::mem::take(&mut *map)
                                };
                                for task in tasks.into_values() {
                                    if let Some(sequencer) = task.sequencer {
                                        sequencer.mark_ambiguous();
                                    }
                                }
                                tracing::error!(error = %e, "heartbeat reply was not recognized; leaving task for reconciliation");
                                continue;
                            }
                            if matches!(e, ClientError::ServerError { code: 409, .. }) {
                                let tasks = {
                                    let mut map = task_map.lock().await;
                                    std::mem::take(&mut *map)
                                };
                                for (task_id, task) in tasks {
                                    if let Some(sequencer) = task.sequencer {
                                        sequencer.mark_ownership_lost();
                                    }
                                    if let Some(events) = &events {
                                        events.emit_ownership_lost(
                                            &task_id,
                                            task.version,
                                            OwnershipLossReason::LeaseConflict,
                                        );
                                    }
                                    warn_ownership_lost_once(&warned_lost, &task_id, task.version);
                                }
                                continue;
                            }
                            if is_transport_detail(&e) {
                                tracing::debug!(error = %e, "heartbeat failed");
                            } else {
                                tracing::warn!(error = %e, "heartbeat failed");
                            }
                        }
                    }
                }
            }));
        }
    }

    /// Remove one task version without disturbing a newer acquisition of the
    /// same task id.
    async fn remove_version(&self, task_id: &str, version: i32) -> Option<HeartbeatTask> {
        let mut tasks = self.tasks.lock().await;
        let removed = tasks
            .get(task_id)
            .is_some_and(|task| task.version == version);
        if !removed {
            return None;
        }
        let task = tasks.remove(task_id);
        counters::set_heartbeat_tasks(tasks.len());
        let handle = if removed && tasks.is_empty() {
            self.handle.lock().unwrap_or_else(|e| e.into_inner()).take()
        } else {
            None
        };
        drop(tasks);
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
        task
    }

    /// Remove one task version without disturbing a newer acquisition of the
    /// same task id.
    pub async fn stop_version(&self, task_id: &str, version: i32) {
        let _ = self.remove_version(task_id, version).await;
    }

    /// Record one lost task version, stop only its heartbeat, and emit at most
    /// one warning for that version in this worker.
    pub async fn mark_ownership_lost(
        &self,
        task_id: &str,
        version: i32,
        sequencer: Option<&Arc<ChildIdSequencer>>,
    ) {
        let removed = self.remove_version(task_id, version).await;
        let had_removed = removed.is_some();
        if let Some(task) = removed {
            if let Some(sequencer) = task.sequencer {
                sequencer.mark_ownership_lost();
            }
        }
        if let Some(sequencer) = sequencer {
            sequencer.mark_ownership_lost();
        }
        if had_removed || sequencer.is_some() {
            if let Some(events) = &self.events {
                events.emit_ownership_lost(task_id, version, OwnershipLossReason::LeaseConflict);
            }
        }
        warn_ownership_lost_once(&self.warned_lost, task_id, version);
    }

    /// Stop every heartbeat loop when the worker is forced to abandon handlers.
    /// Aborted handlers cannot run their normal per-task cleanup path.
    pub async fn stop_all(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let handle = {
            let mut tasks = self.tasks.lock().await;
            tasks.clear();
            counters::set_heartbeat_tasks(0);
            self.handle.lock().unwrap_or_else(|e| e.into_inner()).take()
        };
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
    }

    fn abort_all_now(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            handle.abort();
        }
        counters::set_heartbeat_tasks(0);
    }
}

async fn observe_heartbeat_cancellation(
    task_map: &Arc<Mutex<HashMap<String, HeartbeatTask>>>,
    notice: &CancellationNotice,
) {
    let cancellation = {
        let tasks = task_map.lock().await;
        tasks
            .get(&notice.id)
            .and_then(|task| task.cancellation.clone())
    };
    if let Some(cancellation) = cancellation {
        cancellation.observe_from_notice(notice);
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        counters::set_heartbeat_tasks(0);
        counters::set_heartbeat_warned_entries(0);
    }
}

struct HeartbeatGuard {
    heartbeat: Arc<Heartbeat>,
}

impl Drop for HeartbeatGuard {
    fn drop(&mut self) {
        self.heartbeat.abort_all_now();
    }
}

// ─── Delivery dedup ──────────────────────────────────────────────────────────

/// Identity of one delivered `execute` message: the task and the version the
/// server published it at. A redelivery of the same attempt carries the same
/// identity; a later attempt carries a higher version.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TaskDelivery {
    pub task_id: String,
    pub version: i32,
}

impl TaskDelivery {
    pub fn new(task_id: impl Into<String>, version: i32) -> Self {
        Self {
            task_id: task_id.into(),
            version,
        }
    }
}

/// Deliveries this worker is currently handling.
///
/// The server publishes `execute` messages on core NATS, so the same delivery
/// can arrive more than once. A delivery already held is dropped instead of
/// acquired and run again.
#[derive(Clone, Default)]
pub struct InflightDeliveries {
    held: Arc<StdMutex<HashSet<TaskDelivery>>>,
}

impl InflightDeliveries {
    pub fn new() -> Self {
        Self::default()
    }

    /// Claim `delivery`, or return `None` when it is already held. The claim is
    /// released when the returned guard is dropped, whatever the outcome.
    pub fn claim(&self, delivery: TaskDelivery) -> Option<DeliveryClaim> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if !held.insert(delivery.clone()) {
            tracing::debug!(
                task_id = %delivery.task_id,
                version = %delivery.version,
                "duplicate task delivery dropped"
            );
            return None;
        }
        counters::add_delivery_dedupe_entry();
        Some(DeliveryClaim {
            held: self.held.clone(),
            delivery,
        })
    }
}

/// Releases its delivery from [`InflightDeliveries`] on drop.
pub struct DeliveryClaim {
    held: Arc<StdMutex<HashSet<TaskDelivery>>>,
    delivery: TaskDelivery,
}

impl Drop for DeliveryClaim {
    fn drop(&mut self) {
        let removed = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.delivery);
        if removed {
            counters::remove_delivery_dedupe_entry();
        }
    }
}

// ─── WorkerConfig ────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub nats_url: String,
    pub group: String,
    pub pid: String,
    pub ttl: i64,
    pub cleanup_timeout: Duration,
    pub required_capabilities: BTreeSet<String>,
    pub optional_capabilities: BTreeSet<String>,
    #[cfg(feature = "payload-protection")]
    pub payload_protection: Option<PayloadProtection>,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            nats_url: String::new(),
            group: String::new(),
            pid: String::new(),
            ttl: 0,
            cleanup_timeout: DEFAULT_CLEANUP_TIMEOUT,
            required_capabilities: BTreeSet::new(),
            optional_capabilities: BTreeSet::new(),
            #[cfg(feature = "payload-protection")]
            payload_protection: None,
        }
    }
}

/// One broker subscription the worker opens at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSubscription {
    pub subject: String,
    /// Queue group for versioned subjects. Legacy subscriptions fan out.
    pub queue_group: Option<String>,
}

impl WorkerConfig {
    pub fn new(
        nats_url: impl Into<String>,
        group: impl Into<String>,
        pid: impl Into<String>,
        ttl: i64,
    ) -> Self {
        Self {
            nats_url: nats_url.into(),
            group: group.into(),
            pid: pid.into(),
            ttl,
            cleanup_timeout: DEFAULT_CLEANUP_TIMEOUT,
            ..Self::default()
        }
    }

    pub fn cleanup_timeout(mut self, cleanup_timeout: Duration) -> Self {
        self.cleanup_timeout = cleanup_timeout;
        self
    }

    pub fn required_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.required_capabilities = capabilities.into_iter().map(Into::into).collect();
        self
    }

    pub fn optional_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.optional_capabilities = capabilities.into_iter().map(Into::into).collect();
        self
    }

    pub fn engine_requirements(mut self, requirements: EngineRequirements) -> Self {
        self.required_capabilities = requirements.required_capabilities().clone();
        self.optional_capabilities = requirements.optional_capabilities().clone();
        self
    }

    #[cfg(feature = "payload-protection")]
    pub fn payload_protection(mut self, protection: PayloadProtection) -> Self {
        self.payload_protection = Some(protection);
        self
    }
}

// ─── Worker ──────────────────────────────────────────────────────────────────

/// The worker subscribes to NATS for `execute` messages, dispatches tasks to
/// registered functions, and fulfills / retries / suspends them on the server.
pub struct Worker {
    config: WorkerConfig,
    registry: Arc<Registry>,
    transport: Arc<Transport>,
    base_transport: Arc<Transport>,
    deps: Arc<DependencyMap>,
    max_concurrency: Option<usize>,
    engine_requirements: EngineRequirements,
    admission: StdMutex<AdmissionState>,
    readiness: Arc<ReadinessTracker>,
    delivery_network: Option<Arc<dyn Network>>,
    operational_events: Option<Arc<dyn WorkerEventObserver>>,
    event_stats: Arc<EventStatsSlot>,
    retry_accounting: Arc<RetryAccounting>,
}

#[derive(Debug, Default)]
struct AdmissionState {
    engine_info: Option<EngineInfo>,
    missing_optional_capabilities: BTreeSet<String>,
}

/// Result of a deadline-aware worker drain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerStopResult {
    /// Every active handler joined before the drain deadline.
    Drained,
    /// The deadline expired while handlers were still active. Their effects
    /// remain unknown and must be reconciled through durable task identity.
    Deadline { active_handlers: usize },
}

/// Transport named by a [`WorkerReadiness::Degraded`] value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerTransport {
    Delivery,
    Request,
}

impl WorkerTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delivery => "delivery",
            Self::Request => "request",
        }
    }
}

impl std::fmt::Display for WorkerTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Terminal reason reported by [`WorkerReadiness::Closed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerClosedReason {
    Stopped,
    StartFailed,
    EngineIncompatible,
    ConnectionClosed,
}

impl WorkerClosedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::StartFailed => "start_failed",
            Self::EngineIncompatible => "engine_incompatible",
            Self::ConnectionClosed => "connection_closed",
        }
    }
}

impl std::fmt::Display for WorkerClosedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Synchronous point-in-time readiness of one worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerReadiness {
    Startup,
    Healthy,
    Degraded { transport: WorkerTransport },
    Draining { active: usize },
    Closed { reason: WorkerClosedReason },
}

impl WorkerReadiness {
    /// Stable lowercase state name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Healthy => "healthy",
            Self::Degraded { .. } => "degraded",
            Self::Draining { .. } => "draining",
            Self::Closed { .. } => "closed",
        }
    }
}

impl std::fmt::Display for WorkerReadiness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

type DeliveryProbe = Arc<dyn Fn() -> NetworkConnectionState + Send + Sync>;

#[derive(Debug)]
struct OutageState {
    started_at: tokio::time::Instant,
    operation: RequestOperation,
    reason: RequestFailureReason,
    last_reason: RequestFailureReason,
    failures: BTreeMap<RequestOperation, u64>,
    probe: bool,
}

impl OutageState {
    fn new(operation: RequestOperation, reason: RequestFailureReason, probe: bool) -> Self {
        let mut failures = BTreeMap::new();
        failures.insert(operation, 1);
        Self {
            started_at: tokio::time::Instant::now(),
            operation,
            reason,
            last_reason: reason,
            failures,
            probe,
        }
    }

    fn record(&mut self, operation: RequestOperation, reason: RequestFailureReason) {
        *self.failures.entry(operation).or_insert(0) += 1;
        self.last_reason = reason;
    }

    fn failure_summary(&self) -> String {
        if self.failures.is_empty() {
            return "none".to_owned();
        }
        self.failures
            .iter()
            .map(|(operation, count)| format!("{}:{count}", operation.as_str()))
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn request_next_action(operation: RequestOperation) -> &'static str {
    match operation {
        RequestOperation::TaskHeartbeat => "keep lease renewal on the TTL cadence",
        RequestOperation::TaskAcquire
        | RequestOperation::TaskFulfill
        | RequestOperation::TaskRelease
        | RequestOperation::TaskSuspend
        | RequestOperation::PromiseCreate
        | RequestOperation::PromiseSettle => "leave work for lease expiry and redelivery",
        _ => "continue bounded recovery without spending function retries",
    }
}

fn is_transport_detail(error: &ClientError) -> bool {
    error.is_infrastructure() && !error.is_ambiguous_reply()
}

/// Shared readiness inputs. Reads are synchronous and never start a request.
pub(crate) struct ReadinessTracker {
    subscribed_once: AtomicBool,
    subscription_active: AtomicBool,
    stop_requested: AtomicBool,
    closed_reason: StdMutex<Option<WorkerClosedReason>>,
    delivery_probe: StdMutex<Option<DeliveryProbe>>,
    has_request_result: AtomicBool,
    request_available: AtomicBool,
    last_request_result_at: StdMutex<Option<tokio::time::Instant>>,
    active_attempts: Arc<AtomicUsize>,
    generation: Arc<AtomicU64>,
    probe_token: AtomicU64,
    probe_in_flight: AtomicBool,
    probe_wakeup: Notify,
    probe_stop: StdMutex<Option<watch::Sender<bool>>>,
    request_outage: StdMutex<Option<OutageState>>,
    delivery_outage: StdMutex<Option<OutageState>>,
}

impl Default for ReadinessTracker {
    fn default() -> Self {
        Self {
            subscribed_once: AtomicBool::new(false),
            subscription_active: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            closed_reason: StdMutex::new(None),
            delivery_probe: StdMutex::new(None),
            has_request_result: AtomicBool::new(false),
            request_available: AtomicBool::new(false),
            last_request_result_at: StdMutex::new(None),
            active_attempts: Arc::new(AtomicUsize::new(0)),
            generation: Arc::new(AtomicU64::new(0)),
            probe_token: AtomicU64::new(0),
            probe_in_flight: AtomicBool::new(false),
            probe_wakeup: Notify::new(),
            probe_stop: StdMutex::new(None),
            request_outage: StdMutex::new(None),
            delivery_outage: StdMutex::new(None),
        }
    }
}

impl ReadinessTracker {
    fn generation_handle(&self) -> Arc<AtomicU64> {
        self.generation.clone()
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn start_run(&self) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.probe_token.fetch_add(1, Ordering::SeqCst);
        self.subscribed_once.store(false, Ordering::SeqCst);
        self.subscription_active.store(false, Ordering::SeqCst);
        self.stop_requested.store(false, Ordering::SeqCst);
        *self
            .closed_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .delivery_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.has_request_result.store(false, Ordering::SeqCst);
        self.request_available.store(false, Ordering::SeqCst);
        *self
            .last_request_result_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.active_attempts.store(0, Ordering::SeqCst);
        self.probe_in_flight.store(false, Ordering::SeqCst);
        *self
            .probe_stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .request_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .delivery_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        generation
    }

    fn set_probe_stop(&self, sender: watch::Sender<bool>) {
        *self
            .probe_stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
    }

    fn signal_probe_stop(&self) {
        if let Some(sender) = self
            .probe_stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            let _ = sender.send(true);
        }
    }

    fn mark_subscribed(&self, probe: DeliveryProbe) {
        *self
            .delivery_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(probe);
        self.subscribed_once.store(true, Ordering::SeqCst);
        self.subscription_active.store(true, Ordering::SeqCst);
        self.recover_delivery();
    }

    fn set_subscription_active(&self, active: bool) {
        self.subscription_active.store(active, Ordering::SeqCst);
    }

    fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        self.subscription_active.store(false, Ordering::SeqCst);
        self.signal_probe_stop();
    }

    fn close(&self, reason: WorkerClosedReason) {
        *self
            .closed_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(reason);
        self.signal_probe_stop();
    }

    fn finish_stop(&self) {
        let mut closed = self
            .closed_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if closed.is_none() {
            *closed = Some(WorkerClosedReason::Stopped);
        }
        drop(closed);
        self.signal_probe_stop();
        *self
            .probe_stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .delivery_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .request_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .delivery_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    fn closed_reason(&self) -> Option<WorkerClosedReason> {
        *self
            .closed_reason
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn delivery_connected(&self) -> bool {
        let probe = self
            .delivery_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        probe.is_some_and(|probe| probe() == NetworkConnectionState::Connected)
    }

    fn record_request_result(
        &self,
        generation: u64,
        reached: bool,
        operation: RequestOperation,
        reason: Option<RequestFailureReason>,
    ) {
        if generation != self.generation() {
            return;
        }
        self.has_request_result.store(true, Ordering::SeqCst);
        self.request_available.store(reached, Ordering::SeqCst);
        *self
            .last_request_result_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tokio::time::Instant::now());
        self.probe_wakeup.notify_one();
        if reached {
            self.recover_request(generation);
        } else {
            self.record_request_failure(
                generation,
                operation,
                reason.unwrap_or(RequestFailureReason::Other),
                false,
            );
        }
    }

    fn record_request_failure(
        &self,
        generation: u64,
        operation: RequestOperation,
        reason: RequestFailureReason,
        probe: bool,
    ) {
        if generation != self.generation() {
            return;
        }
        let mut outage = self
            .request_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = outage.as_mut() {
            state.record(operation, reason);
            return;
        }
        let state = OutageState::new(operation, reason, probe);
        let next = if state.probe {
            "probe with bounded jitter"
        } else {
            request_next_action(operation)
        };
        tracing::warn!(
            transport = "request",
            operation = state.operation.as_str(),
            reason = state.reason.as_str(),
            next,
            "worker: request transport unavailable"
        );
        *outage = Some(state);
    }

    fn recover_request(&self, generation: u64) {
        if generation != self.generation() {
            return;
        }
        let outage = self
            .request_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(state) = outage {
            tracing::info!(
                transport = "request",
                duration_ms = state.started_at.elapsed().as_millis() as u64,
                failures = %state.failure_summary(),
                reason = state.last_reason.as_str(),
                "worker: request transport restored"
            );
        }
    }

    fn begin_delivery_outage(&self, reason: RequestFailureReason) {
        let mut outage = self
            .delivery_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if outage.is_some() {
            return;
        }
        let mut state = OutageState::new(RequestOperation::Subscribe, reason, false);
        state.failures.clear();
        tracing::warn!(
            transport = "delivery",
            operation = state.operation.as_str(),
            reason = state.reason.as_str(),
            next = "resubscribe with bounded backoff",
            "worker: delivery transport unavailable"
        );
        *outage = Some(state);
    }

    fn record_delivery_failure(&self, reason: RequestFailureReason) {
        let mut outage = self
            .delivery_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = outage.as_mut() {
            state.record(RequestOperation::Subscribe, reason);
            return;
        }
        let state = OutageState::new(RequestOperation::Subscribe, reason, false);
        tracing::warn!(
            transport = "delivery",
            operation = state.operation.as_str(),
            reason = state.reason.as_str(),
            next = "resubscribe with bounded backoff",
            "worker: delivery transport unavailable"
        );
        *outage = Some(state);
    }

    fn recover_delivery(&self) {
        let outage = self
            .delivery_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(state) = outage {
            tracing::info!(
                transport = "delivery",
                duration_ms = state.started_at.elapsed().as_millis() as u64,
                failures = %state.failure_summary(),
                reason = state.last_reason.as_str(),
                "worker: delivery transport restored"
            );
        }
    }

    fn has_request_result(&self) -> bool {
        self.has_request_result.load(Ordering::SeqCst)
    }

    fn last_request_result_at(&self) -> Option<tokio::time::Instant> {
        *self
            .last_request_result_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    fn active_attempts(&self) -> usize {
        self.active_attempts.load(Ordering::SeqCst)
    }

    fn try_begin_probe(&self) -> bool {
        if self.stop_requested() || self.closed_reason().is_some() {
            return false;
        }
        !self.probe_in_flight.swap(true, Ordering::SeqCst)
    }

    fn finish_probe(&self, generation: u64, reached: bool, reason: Option<RequestFailureReason>) {
        let current = generation == self.generation()
            && !self.stop_requested()
            && self.closed_reason().is_none();
        if current {
            self.request_available.store(reached, Ordering::SeqCst);
            *self
                .last_request_result_at
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some(tokio::time::Instant::now());
        }
        self.probe_in_flight.store(false, Ordering::SeqCst);
        if current {
            if reached {
                self.recover_request(generation);
            } else {
                self.record_request_failure(
                    generation,
                    RequestOperation::PromiseGet,
                    reason.unwrap_or(RequestFailureReason::Other),
                    true,
                );
            }
        }
    }

    fn cancel_probe(&self) {
        self.probe_in_flight.store(false, Ordering::SeqCst);
    }

    #[doc(hidden)]
    pub(crate) fn __resource_counts_for_test(&self) -> WorkerResourceCounts {
        let probe_stop_registered = self
            .probe_stop
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        let delivery_probe_registered = self
            .delivery_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        let request_outage = self
            .request_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let delivery_outage = self
            .delivery_outage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        WorkerResourceCounts {
            registry_failure_entries: 0,
            active_attempts: self.active_attempts.load(Ordering::SeqCst),
            probe_in_flight: self.probe_in_flight.load(Ordering::SeqCst),
            probe_stop_registered,
            delivery_probe_registered,
            request_outage_active: request_outage.is_some(),
            request_outage_failure_entries: request_outage
                .as_ref()
                .map(|state| state.failures.len())
                .unwrap_or(0),
            delivery_outage_active: delivery_outage.is_some(),
            delivery_outage_failure_entries: delivery_outage
                .as_ref()
                .map(|state| state.failures.len())
                .unwrap_or(0),
        }
    }

    pub(crate) fn snapshot(&self) -> WorkerReadiness {
        if let Some(reason) = self.closed_reason() {
            return WorkerReadiness::Closed { reason };
        }
        if self.stop_requested() {
            return WorkerReadiness::Draining {
                active: self.active_attempts(),
            };
        }
        if !self.subscribed_once.load(Ordering::SeqCst) {
            return WorkerReadiness::Startup;
        }
        if !self.subscription_active.load(Ordering::SeqCst) || !self.delivery_connected() {
            return WorkerReadiness::Degraded {
                transport: WorkerTransport::Delivery,
            };
        }
        if !self.has_request_result() {
            return WorkerReadiness::Startup;
        }
        if !self.request_available.load(Ordering::SeqCst) {
            return WorkerReadiness::Degraded {
                transport: WorkerTransport::Request,
            };
        }
        WorkerReadiness::Healthy
    }
}

/// Linearizes worker shutdown against lease acquisition.
///
/// A handler holds a read guard across `task.acquire`. Shutdown takes the write
/// guard, so a lease acquired before shutdown is admitted work, while a handler
/// that observes `stopping` must leave its delivery untouched.
struct AdmissionGate {
    stopping: Arc<RwLock<bool>>,
    admitted: Arc<AtomicUsize>,
}

impl AdmissionGate {
    fn new(admitted: Arc<AtomicUsize>) -> Self {
        Self {
            stopping: Arc::new(RwLock::new(false)),
            admitted,
        }
    }

    async fn is_stopping(&self) -> bool {
        *self.stopping.read().await
    }

    async fn stop(&self) {
        *self.stopping.write().await = true;
    }

    async fn admit_lease(self: &Arc<Self>) -> Option<LeaseAdmission> {
        let read = self.stopping.clone().read_owned().await;
        if *read {
            return None;
        }
        Some(LeaseAdmission {
            gate: self.clone(),
            _read: read,
        })
    }

    fn admitted(&self) -> usize {
        self.admitted.load(Ordering::SeqCst)
    }
}

struct LeaseAdmission {
    gate: Arc<AdmissionGate>,
    _read: OwnedRwLockReadGuard<bool>,
}

impl LeaseAdmission {
    fn commit(self) -> AdmittedHandler {
        self.gate.admitted.fetch_add(1, Ordering::SeqCst);
        AdmittedHandler {
            gate: self.gate.clone(),
        }
    }
}

struct AdmittedHandler {
    gate: Arc<AdmissionGate>,
}

impl Drop for AdmittedHandler {
    fn drop(&mut self) {
        self.gate.admitted.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Worker {
    pub fn new(
        config: WorkerConfig,
        registry: Registry,
        transport: Arc<Transport>,
        deps: Arc<DependencyMap>,
    ) -> Self {
        let engine_requirements = EngineRequirements::new()
            .required(config.required_capabilities.clone())
            .optional(config.optional_capabilities.clone());
        #[cfg(feature = "payload-protection")]
        let transport = match &config.payload_protection {
            Some(protection) => {
                let codec = PayloadCodec::for_origin(&config.group, Some(protection))
                    .unwrap_or(PayloadCodec::Clear);
                Arc::new(Transport::with_codec(
                    transport.network(),
                    transport.origin(),
                    codec,
                ))
            }
            None => transport,
        };
        let readiness = Arc::new(ReadinessTracker::default());
        let observed = observe_transport(&transport, &readiness);
        Self {
            config,
            registry: Arc::new(registry),
            transport: observed,
            base_transport: transport,
            deps,
            max_concurrency: None,
            engine_requirements,
            admission: StdMutex::new(AdmissionState::default()),
            readiness,
            delivery_network: None,
            operational_events: None,
            event_stats: Arc::new(EventStatsSlot::default()),
            retry_accounting: Arc::new(RetryAccounting::default()),
        }
    }

    /// Tasks parked by a protection failure in this worker process.
    #[cfg(feature = "payload-protection")]
    pub fn parked_tasks(&self) -> HashMap<String, String> {
        self.transport
            .parked_tasks()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn with_retry_accounting(mut self, retry_accounting: Arc<RetryAccounting>) -> Self {
        self.retry_accounting = retry_accounting;
        self
    }

    /// Register the observer for this worker's operational events.
    ///
    /// The observer runs on a dedicated thread behind a bounded queue. It does
    /// not receive identifiers or payloads. Without this option the worker
    /// performs no event work.
    pub fn with_operational_events<O>(mut self, observer: O) -> Self
    where
        O: WorkerEventObserver + 'static,
    {
        self.operational_events = Some(Arc::new(observer));
        self
    }

    /// Process-local observer delivery counters for the current or most
    /// recent worker run.
    pub fn operational_event_stats(&self) -> WorkerEventStats {
        self.event_stats.snapshot()
    }

    pub(crate) fn with_event_stats(mut self, event_stats: Arc<EventStatsSlot>) -> Self {
        self.event_stats = event_stats;
        self
    }

    /// Use an application-owned network for delivery subscriptions.
    ///
    /// The worker subscribes through this network and leaves it open when it
    /// stops. If the network reports
    /// [`NetworkConnectionState::Closed`], the worker becomes closed with
    /// `connection_closed` because it must not replace an application-owned
    /// connection.
    pub fn with_delivery_network(mut self, network: Arc<dyn Network>) -> Self {
        self.delivery_network = Some(network);
        self
    }

    pub(crate) fn with_readiness_tracker(mut self, readiness: Arc<ReadinessTracker>) -> Self {
        self.transport = observe_transport(&self.base_transport, &readiness);
        self.readiness = readiness;
        self
    }

    /// Synchronous readiness of this worker.
    ///
    /// This does not block, does not await, and does not start a request.
    pub fn readiness(&self) -> WorkerReadiness {
        self.readiness.snapshot()
    }

    /// Bound active handlers in this worker process. Deliveries beyond the
    /// bound wait for a local permit before acquiring a task lease, so they
    /// remain eligible for other workers until then.
    pub fn with_max_concurrency(mut self, max: usize) -> anyhow::Result<Self> {
        anyhow::ensure!(max > 0, "worker max_concurrency must be positive");
        self.max_concurrency = Some(max);
        Ok(self)
    }

    pub fn with_engine_requirements(mut self, requirements: EngineRequirements) -> Self {
        self.engine_requirements = requirements;
        self
    }

    pub fn with_required_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.engine_requirements = self.engine_requirements.required(capabilities);
        self
    }

    pub fn with_optional_capabilities<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.engine_requirements = self.engine_requirements.optional(capabilities);
        self
    }

    pub fn engine_info(&self) -> Option<EngineInfo> {
        self.admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .engine_info
            .clone()
    }

    /// Subscriptions this worker will open, derived from its registrations.
    pub fn subscription_bindings(&self) -> Vec<WorkerSubscription> {
        self.registry
            .subscription_bindings(&self.config.group)
            .into_iter()
            .map(|(subject, queue_group)| WorkerSubscription {
                subject,
                queue_group,
            })
            .collect()
    }

    /// The declaration this worker sends on acquire and announce.
    pub fn worker_declaration(&self) -> Result<Vec<WorkerFunction>> {
        self.registry.declaration().map_err(|reason| {
            ClientError::Terminal(format!("invalid worker declaration: {reason}"))
        })
    }

    /// Application failures charged to `task_id` in this worker process.
    ///
    /// This reads the same worker-local counter as
    /// [`Context::retry_attempt`]. It is `0` on the first execution in this
    /// worker and is not durable, so a replacement worker starts at `0`.
    pub fn retry_attempt(&self, task_id: &str) -> u32 {
        self.registry.retry_attempt(task_id)
    }

    /// Where the application retry budget is accounted after capability
    /// resolution. Before the first task this reports `worker-local` rather
    /// than claiming durability.
    pub fn retry_accounting_mode(&self) -> RetryAttemptScope {
        self.retry_accounting.mode()
    }

    #[doc(hidden)]
    pub fn __resource_counts_for_test(&self) -> WorkerResourceCounts {
        let mut counts = self.readiness.__resource_counts_for_test();
        counts.registry_failure_entries = self.registry.__failure_entries_for_test();
        counts
    }

    pub fn missing_optional_capabilities(&self) -> BTreeSet<String> {
        self.admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .missing_optional_capabilities
            .clone()
    }

    /// Check the configured engine capabilities without subscribing.
    ///
    /// Empty requirements return immediately without a discovery request.
    /// Missing optional capabilities are recorded but do not block. Legacy
    /// responses are tolerated only for optional-only requirements. Genuine
    /// transport, server and permission failures are returned to the caller.
    pub async fn admit(&self) -> Result<()> {
        let requirements = self.engine_requirements.clone();
        *self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = AdmissionState::default();
        if requirements.is_empty() {
            return Ok(());
        }

        let info = match crate::engine::discover_engine(&self.transport).await {
            Ok(info) => info,
            Err(error @ ClientError::EngineIncompatible { .. }) if !requirements.has_required() => {
                tracing::warn!(
                    %error,
                    "worker: optional engine discovery is incompatible; continuing"
                );
                return Ok(());
            }
            Err(error) => return Err(error),
        };

        let missing_required = requirements.missing_required(&info);
        let missing_optional = requirements.missing_optional(&info);
        let has_missing_required = !missing_required.is_empty();
        self.retry_accounting.observe_engine_info(&info);
        *self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = AdmissionState {
            engine_info: Some(info.clone()),
            missing_optional_capabilities: missing_optional.clone(),
        };

        if has_missing_required {
            return Err(ClientError::EngineIncompatible {
                message: format!(
                    "engine is missing required capabilities: {}",
                    missing_required
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                status: None,
                missing_capabilities: missing_required,
                engine_info: Some(Box::new(info)),
            });
        }
        if !missing_optional.is_empty() {
            tracing::warn!(
                missing = ?missing_optional,
                "worker: optional engine capabilities are unavailable"
            );
        }
        Ok(())
    }

    /// Start the worker until its NATS subscription closes.
    pub async fn start(&self) -> Result<()> {
        self.start_until(std::future::pending::<()>()).await
    }

    /// Start the worker until `shutdown` resolves, then join every active
    /// handler before returning. Callers that impose a forced-exit deadline
    /// must treat cancellation as an uncertain task outcome.
    pub async fn start_until<F>(&self, shutdown: F) -> Result<()>
    where
        F: Future<Output = ()> + Send,
    {
        self.start_until_with_deadline(shutdown, None).await?;
        Ok(())
    }

    /// Start until `shutdown` resolves, then drain active handlers for at most
    /// `deadline`. A deadline result is an explicit unknown-outcome signal.
    pub async fn start_until_with_deadline<F>(
        &self,
        shutdown: F,
        deadline: Option<Duration>,
    ) -> Result<WorkerStopResult>
    where
        F: Future<Output = ()> + Send,
    {
        self.readiness.start_run();
        self.event_stats.reset();
        self.retry_accounting.reset();
        self.registry.mark_started();
        if let Err(error) = self.admit().await {
            let reason = if matches!(error, ClientError::EngineIncompatible { .. }) {
                WorkerClosedReason::EngineIncompatible
            } else {
                WorkerClosedReason::StartFailed
            };
            self.readiness.close(reason);
            return Err(error);
        }

        if self.config.group.is_empty() {
            self.readiness.close(WorkerClosedReason::StartFailed);
            return Err(ClientError::Terminal(
                "worker group must not be empty".to_owned(),
            ));
        }
        let declaration = match self.registry.declaration() {
            Ok(declaration) => declaration,
            Err(reason) => {
                self.readiness.close(WorkerClosedReason::StartFailed);
                return Err(ClientError::Terminal(format!(
                    "invalid worker declaration: {reason}"
                )));
            }
        };
        let bindings = self.registry.subscription_bindings(&self.config.group);
        let has_versioned = declaration.iter().any(|pair| pair.version.is_some());
        tracing::info!(
            group = %self.config.group,
            subscriptions = bindings.len(),
            pid = %self.config.pid,
            "worker starting"
        );

        let source = match &self.delivery_network {
            Some(network) => DeliverySource::Network(network.clone()),
            None => DeliverySource::Owned {
                nats_url: self.config.nats_url.clone(),
            },
        };
        let mut delivery = Delivery::with_subscriptions(source, bindings.clone());
        let sub = match delivery.connect_and_subscribe().await {
            Ok(sub) => sub,
            Err(error) => {
                self.readiness.close(WorkerClosedReason::StartFailed);
                return Err(error);
            }
        };

        self.readiness.mark_subscribed(delivery.connection_probe());
        tracing::info!(subscriptions = bindings.len(), "worker subscribed");

        if has_versioned {
            self.announce_versioned_functions(declaration).await;
        }

        let (probe_stop, probe_rx) = watch::channel(false);
        self.readiness.set_probe_stop(probe_stop.clone());
        let probe_task = self.spawn_probe_loop(probe_rx);
        let run_stats = self.operational_events.as_ref().map(|_| {
            let stats = Arc::new(EventStatsShared::default());
            self.event_stats.begin(stats.clone());
            stats
        });
        let events = self.operational_events.as_ref().map(|observer| {
            Arc::new(EventRuntime::start(
                observer.clone(),
                DEFAULT_OBSERVER_QUEUE_CAPACITY,
                run_stats.clone().expect("observer stats are initialized"),
            ))
        });
        let result = self
            .run_subscription(delivery, sub, shutdown, deadline, events.clone())
            .await;
        let _ = probe_stop.send(true);
        let _ = probe_task.await;
        if let Some(events) = &events {
            events.shutdown();
        }
        self.event_stats.finish(run_stats.as_deref());
        result
    }

    async fn run_subscription<F>(
        &self,
        mut delivery: Delivery,
        mut sub: Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>,
        shutdown: F,
        deadline: Option<Duration>,
        events: Option<Arc<EventRuntime>>,
    ) -> Result<WorkerStopResult>
    where
        F: Future<Output = ()> + Send,
    {
        let heartbeat = Arc::new(
            Heartbeat::new(
                self.config.pid.clone(),
                self.config.ttl,
                self.transport.clone(),
            )
            .with_events(events.clone())
            .with_cleanup_timeout(self.config.cleanup_timeout),
        );
        let _heartbeat_guard = HeartbeatGuard {
            heartbeat: heartbeat.clone(),
        };

        let inflight = InflightDeliveries::new();
        let mut handlers = JoinSet::new();
        let admission = self
            .max_concurrency
            .map(|max| Arc::new(Semaphore::new(max)));
        let admission_gate = Arc::new(AdmissionGate::new(self.readiness.active_attempts.clone()));
        let mut shutdown = std::pin::pin!(shutdown);

        'outer: loop {
            let intake = tokio::select! {
                biased;
                _ = &mut shutdown => Intake::Shutdown,
                payload = sub.next() => match payload {
                    Some(msg) => Intake::Message(msg),
                    None => Intake::Ended,
                },
            };
            let msg = match intake {
                Intake::Shutdown => {
                    self.readiness.request_stop();
                    break 'outer;
                }
                Intake::Ended => {
                    self.readiness.set_subscription_active(false);
                    if subscription_end_is_terminal(delivery.connection_state()) {
                        self.readiness.close(WorkerClosedReason::ConnectionClosed);
                        break 'outer;
                    }
                    self.readiness
                        .begin_delivery_outage(RequestFailureReason::SubscriptionEnded);
                    match self.reconnect_delivery(&mut delivery, &mut shutdown).await {
                        ReconnectOutcome::Subscribed(new_sub) => {
                            self.readiness.mark_subscribed(delivery.connection_probe());
                            sub = new_sub;
                            continue 'outer;
                        }
                        ReconnectOutcome::Shutdown => {
                            self.readiness.request_stop();
                            break 'outer;
                        }
                        ReconnectOutcome::Closed => {
                            self.readiness.close(WorkerClosedReason::ConnectionClosed);
                            break 'outer;
                        }
                    }
                }
                Intake::Message(msg) => msg,
            };
            let raw = String::from_utf8_lossy(&msg).into_owned();

            let execute_msg: ExecuteMsg = match serde_json::from_str(&raw) {
                Ok(m) => m,
                Err(e) => {
                    tracing::warn!(error = %e, payload_bytes = msg.len(), "failed to parse execute message");
                    continue;
                }
            };

            if execute_msg.kind != "execute" {
                tracing::debug!(kind = %execute_msg.kind, "ignoring non-execute message");
                continue;
            }

            let task_id = execute_msg.data.task.id.clone();
            let version = execute_msg.data.task.version;

            let Some(claim) = inflight.claim(TaskDelivery::new(task_id.clone(), version)) else {
                continue;
            };

            tracing::debug!(task_id = %task_id, version = %version, "dispatching task");

            let registry = self.registry.clone();
            let transport = self.transport.clone();
            let pid = self.config.pid.clone();
            let ttl = self.config.ttl;
            let heartbeat = heartbeat.clone();
            let deps = self.deps.clone();
            let admission = admission.clone();
            let admission_gate = admission_gate.clone();
            let events = events.clone();
            let retry_accounting = self.retry_accounting.clone();
            let handler_guard = counters::handler_task();

            handlers.spawn(async move {
                let _handler_guard = handler_guard;
                let _permit = match admission {
                    Some(semaphore) => Some(
                        semaphore
                            .acquire_owned()
                            .await
                            .expect("worker admission semaphore is not closed"),
                    ),
                    None => None,
                };
                let _claim = claim;
                if let Err(e) = handle_task(
                    registry,
                    transport,
                    &task_id,
                    version,
                    &pid,
                    ttl,
                    heartbeat,
                    deps,
                    Some(admission_gate),
                    Arc::new(ChildIdSequencer::new()),
                    events,
                    retry_accounting,
                )
                .await
                {
                    if is_transport_detail(&e) {
                        tracing::debug!(task_id = %task_id, error = %e, "task handling failed");
                    } else {
                        tracing::error!(task_id = %task_id, error = %e, "task handling failed");
                    }
                }
            });
        }

        drop(sub);
        self.readiness.set_subscription_active(false);
        admission_gate.stop().await;
        let result = match deadline {
            None => {
                while let Some(result) = handlers.join_next().await {
                    if let Err(error) = result {
                        tracing::error!(%error, "worker handler task failed during drain");
                    }
                }
                WorkerStopResult::Drained
            }
            Some(deadline) => {
                let _timer = counters::sleep();
                let sleep = tokio::time::sleep(deadline);
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        joined = handlers.join_next() => match joined {
                            Some(Err(error)) => tracing::error!(%error, "worker handler task failed during drain"),
                            Some(Ok(())) => {}
                            None => break WorkerStopResult::Drained,
                        },
                        _ = &mut sleep => {
                            while let Some(joined) = handlers.try_join_next() {
                                if let Err(error) = joined {
                                    tracing::error!(%error, "worker handler task failed before drain deadline");
                                }
                            }
                            let active_handlers = admission_gate.admitted();
                            handlers.abort_all();
                            while let Some(joined) = handlers.join_next().await {
                                if let Err(error) = joined {
                                    if !error.is_cancelled() {
                                        tracing::error!(%error, "worker handler task failed while aborting");
                                    }
                                }
                            }
                            break WorkerStopResult::Deadline { active_handlers };
                        }
                    }
                }
            }
        };
        heartbeat.stop_all().await;
        self.readiness.finish_stop();
        Ok(result)
    }

    async fn announce_versioned_functions(&self, declaration: Vec<WorkerFunction>) {
        use crate::wire::WorkerAnnounceData;

        let data = WorkerAnnounceData {
            group: self.config.group.clone(),
            declaration,
        };
        if let Err(error) = self.transport.send("worker.announce", &data).await {
            tracing::warn!(%error, "worker announce failed; parked tasks will use the backstop");
        }
    }

    async fn reconnect_delivery<F>(
        &self,
        delivery: &mut Delivery,
        shutdown: &mut Pin<&mut F>,
    ) -> ReconnectOutcome
    where
        F: Future<Output = ()> + Send,
    {
        self.reconnect_with_backoff(delivery, shutdown).await
    }

    async fn reconnect_with_backoff<F, T>(
        &self,
        transport: &mut T,
        shutdown: &mut Pin<&mut F>,
    ) -> ReconnectOutcome
    where
        F: Future<Output = ()> + Send,
        T: ReconnectTransport,
    {
        let _timer_loop = counters::timer_loop();
        let mut attempt = 0u32;
        let mut rng = seeded_rng();
        loop {
            if self.readiness.stop_requested() {
                return ReconnectOutcome::Shutdown;
            }
            let state = transport.connection_state();
            if state == NetworkConnectionState::Closed {
                return ReconnectOutcome::Closed;
            }
            if state == NetworkConnectionState::Disconnected {
                self.readiness
                    .begin_delivery_outage(RequestFailureReason::Disconnected);
            }
            let waits_for_connection = transport.waits_for_connection();
            let delay = jitter_half_to_full(reconnect_delay(attempt), &mut rng);
            if wait_for_reconnect(shutdown, delay).await {
                self.readiness.request_stop();
                return ReconnectOutcome::Shutdown;
            }
            attempt = attempt.saturating_add(1);
            if waits_for_connection {
                continue;
            }
            match transport.resubscribe().await {
                Ok(stream) => {
                    return ReconnectOutcome::Subscribed(stream);
                }
                Err(error) => {
                    self.readiness
                        .record_delivery_failure(failure_reason_from_error(&error));
                    if reconnect_failure_is_terminal(transport.connection_state()) {
                        return ReconnectOutcome::Closed;
                    }
                }
            }
        }
    }

    fn spawn_probe_loop(&self, stop: watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
        let transport = self.transport.clone();
        let readiness = self.readiness.clone();
        let ttl = self.config.ttl;
        tokio::spawn(async move {
            run_probe_loop(transport, readiness, ttl, stop).await;
        })
    }
}

fn observe_transport(
    transport: &Arc<Transport>,
    readiness: &Arc<ReadinessTracker>,
) -> Arc<Transport> {
    let generation = readiness.generation_handle();
    let observer_readiness = readiness.clone();
    let observer: RequestObserver = Arc::new(move |observation| {
        observer_readiness.record_request_result(
            observation.generation,
            observation.reached,
            observation.operation,
            observation.reason,
        );
    });
    Arc::new(transport.with_result_observer(generation, observer))
}

type DeliveryStream = Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>;

#[derive(Clone)]
enum DeliverySource {
    Owned { nats_url: String },
    Network(Arc<dyn Network>),
}

struct Delivery {
    source: DeliverySource,
    subscriptions: Vec<(String, Option<String>)>,
    client: Option<async_nats::Client>,
}

impl Delivery {
    fn with_subscriptions(
        source: DeliverySource,
        subscriptions: Vec<(String, Option<String>)>,
    ) -> Self {
        Self {
            source,
            subscriptions,
            client: None,
        }
    }

    fn is_application_owned(&self) -> bool {
        matches!(self.source, DeliverySource::Network(_))
    }

    fn waits_for_connection(&self, state: NetworkConnectionState) -> bool {
        self.is_application_owned() && state == NetworkConnectionState::Disconnected
    }

    fn connection_state(&self) -> NetworkConnectionState {
        match &self.source {
            DeliverySource::Owned { .. } => self
                .client
                .as_ref()
                .map(|client| match client.connection_state() {
                    async_nats::connection::State::Connected => NetworkConnectionState::Connected,
                    async_nats::connection::State::Pending
                    | async_nats::connection::State::Disconnected => {
                        NetworkConnectionState::Disconnected
                    }
                })
                .unwrap_or(NetworkConnectionState::Disconnected),
            DeliverySource::Network(network) => network.connection_state(),
        }
    }

    fn connection_probe(&self) -> DeliveryProbe {
        match &self.source {
            DeliverySource::Owned { .. } => {
                let client = self.client.clone();
                Arc::new(move || {
                    client
                        .as_ref()
                        .map(|client| match client.connection_state() {
                            async_nats::connection::State::Connected => {
                                NetworkConnectionState::Connected
                            }
                            async_nats::connection::State::Pending
                            | async_nats::connection::State::Disconnected => {
                                NetworkConnectionState::Disconnected
                            }
                        })
                        .unwrap_or(NetworkConnectionState::Disconnected)
                })
            }
            DeliverySource::Network(network) => {
                let network = network.clone();
                Arc::new(move || network.connection_state())
            }
        }
    }

    async fn connect_and_subscribe(&mut self) -> Result<DeliveryStream> {
        if self.subscriptions.is_empty() {
            return Ok(Box::pin(futures::stream::pending()));
        }
        let mut streams: Vec<DeliveryStream> = Vec::with_capacity(self.subscriptions.len());
        match &self.source {
            DeliverySource::Owned { nats_url } => {
                let client = async_nats::connect(nats_url.clone())
                    .await
                    .map_err(|e| ClientError::ConnectionError(e.to_string()))?;
                self.client = Some(client.clone());
                for (subject, queue_group) in &self.subscriptions {
                    let sub = match queue_group {
                        Some(queue_group) => client
                            .queue_subscribe(subject.clone(), queue_group.clone())
                            .await
                            .map_err(|e| {
                                ClientError::NetworkError(anyhow::anyhow!(
                                    "queue subscribe worker subject {subject} in {queue_group}: {e}"
                                ))
                            })?,
                        None => client.subscribe(subject.clone()).await.map_err(|e| {
                            ClientError::NetworkError(anyhow::anyhow!(
                                "subscribe worker subject {subject}: {e}"
                            ))
                        })?,
                    };
                    streams.push(Box::pin(sub.map(|msg| msg.payload.to_vec())));
                }
                client.flush().await.map_err(|e| {
                    ClientError::NetworkError(anyhow::anyhow!("flush worker subscriptions: {e}"))
                })?;
            }
            DeliverySource::Network(network) => {
                let network = network.clone();
                for (subject, queue_group) in &self.subscriptions {
                    let stream = match queue_group {
                        Some(queue_group) => network.queue_subscribe(subject, queue_group).await?,
                        None => network.subscribe(subject).await?,
                    };
                    streams.push(stream);
                }
                network.flush().await?;
            }
        }
        Ok(Box::pin(futures::stream::select_all(streams)))
    }

    async fn resubscribe(&mut self) -> Result<DeliveryStream> {
        match &self.source {
            DeliverySource::Owned { .. } => {
                self.client = None;
            }
            DeliverySource::Network(_) => {}
        }
        self.connect_and_subscribe().await
    }
}

#[async_trait::async_trait]
trait ReconnectTransport {
    fn connection_state(&self) -> NetworkConnectionState;
    fn waits_for_connection(&self) -> bool;
    async fn resubscribe(&mut self) -> Result<DeliveryStream>;
}

#[async_trait::async_trait]
impl ReconnectTransport for Delivery {
    fn connection_state(&self) -> NetworkConnectionState {
        Delivery::connection_state(self)
    }

    fn waits_for_connection(&self) -> bool {
        let state = Delivery::connection_state(self);
        Delivery::waits_for_connection(self, state)
    }

    async fn resubscribe(&mut self) -> Result<DeliveryStream> {
        Delivery::resubscribe(self).await
    }
}

enum Intake {
    Shutdown,
    Ended,
    Message(Vec<u8>),
}

enum ReconnectOutcome {
    Subscribed(DeliveryStream),
    Shutdown,
    Closed,
}

fn reconnect_delay(attempt: u32) -> Duration {
    let exponent = attempt.min(5);
    let millis = 250u64.saturating_mul(1u64 << exponent).min(5_000);
    Duration::from_millis(millis)
}

fn subscription_end_is_terminal(state: NetworkConnectionState) -> bool {
    state != NetworkConnectionState::Disconnected
}

fn reconnect_failure_is_terminal(state: NetworkConnectionState) -> bool {
    state != NetworkConnectionState::Disconnected
}

async fn wait_for_reconnect<F>(shutdown: &mut Pin<&mut F>, delay: Duration) -> bool
where
    F: Future<Output = ()> + Send,
{
    tokio::select! {
        biased;
        _ = shutdown.as_mut() => true,
        _ = sleep_with_counter(delay) => false,
    }
}

async fn sleep_with_counter(delay: Duration) {
    let _timer = counters::sleep();
    tokio::time::sleep(delay).await;
}

const READINESS_PROBE_ID: &str = "__durable_worker_readiness_probe__";
const READINESS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

async fn run_probe_loop(
    transport: Arc<Transport>,
    readiness: Arc<ReadinessTracker>,
    ttl: i64,
    mut stop: watch::Receiver<bool>,
) {
    let _timer_loop = counters::timer_loop();
    if !readiness.has_request_result() {
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => return,
                _ = readiness.probe_wakeup.notified() => {
                    if readiness.has_request_result() {
                        break;
                    }
                }
            }
        }
    }

    let cadence = Duration::from_millis((ttl / 2).max(1_000) as u64);
    let mut delay = cadence;
    let mut rng = seeded_rng();
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => return,
            _ = sleep_with_counter(delay) => {}
        }
        if !readiness.try_begin_probe() {
            if readiness.stop_requested() || readiness.closed_reason().is_some() {
                return;
            }
            delay = cadence;
            continue;
        }
        let Some(last) = readiness.last_request_result_at() else {
            readiness.cancel_probe();
            delay = cadence;
            continue;
        };
        if last.elapsed() < cadence {
            readiness.cancel_probe();
            delay = cadence;
            continue;
        }
        let generation = readiness.generation();
        let result = tokio::select! {
            biased;
            _ = stop.changed() => {
                readiness.cancel_probe();
                return;
            }
            result = tokio::time::timeout(
                READINESS_PROBE_TIMEOUT,
                transport.send_unobserved(
                    "promise.get",
                    serde_json::json!({ "id": READINESS_PROBE_ID }),
                ),
            ) => result,
        };
        let (reached, reason) = match result {
            Ok(Ok(_)) => (true, None),
            Ok(Err(error)) => {
                let reason = failure_reason_from_error(&error);
                (reply_reached_engine(&Err(error)), Some(reason))
            }
            Err(_) => (false, Some(RequestFailureReason::Timeout)),
        };
        delay = if reached {
            cadence
        } else {
            jitter_full_to_double(cadence, &mut rng)
        };
        readiness.finish_probe(generation, reached, reason);
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use crate::local_network::LocalNetwork;
    use crate::network::Network;
    use crate::promises::task_acquire;
    use crate::promises::CreateOptions;
    use async_trait::async_trait;
    use serde_json::json;
    use tokio::sync::{mpsc, Notify};
    use tokio_stream::wrappers::UnboundedReceiverStream;

    #[derive(Default)]
    struct HeartbeatProbe {
        sends: AtomicUsize,
        active: AtomicUsize,
        block_next: std::sync::atomic::AtomicBool,
        started_tx: StdMutex<Option<mpsc::UnboundedSender<()>>>,
        release: Notify,
    }

    impl HeartbeatProbe {
        fn observe(&self) -> mpsc::UnboundedReceiver<()> {
            let (tx, rx) = mpsc::unbounded_channel();
            *self.started_tx.lock().unwrap() = Some(tx);
            rx
        }
    }

    struct ActiveHeartbeat(Arc<HeartbeatProbe>);

    impl Drop for ActiveHeartbeat {
        fn drop(&mut self) {
            self.0.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    struct TestNetwork {
        inner: Arc<LocalNetwork>,
        delivery_tx: StdMutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
        delivered_tx: mpsc::UnboundedSender<()>,
        heartbeat: Arc<HeartbeatProbe>,
    }

    #[async_trait]
    impl Network for TestNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let is_heartbeat = serde_json::from_str::<serde_json::Value>(&request_json)
                .ok()
                .and_then(|request| {
                    request
                        .get("kind")?
                        .as_str()
                        .map(|kind| kind == "task.heartbeat")
                })
                .unwrap_or(false);
            if is_heartbeat {
                self.heartbeat.sends.fetch_add(1, Ordering::SeqCst);
                self.heartbeat.active.fetch_add(1, Ordering::SeqCst);
                let _active = ActiveHeartbeat(self.heartbeat.clone());
                if let Some(tx) = self.heartbeat.started_tx.lock().unwrap().as_ref() {
                    let _ = tx.send(());
                }
                if self.heartbeat.block_next.swap(false, Ordering::SeqCst) {
                    self.heartbeat.release.notified().await;
                }
            }
            self.inner.send(request_json).await
        }

        async fn subscribe(
            &self,
            subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            self.inner.subscribe(subject).await
        }

        fn new_inbox(&self) -> String {
            self.inner.new_inbox()
        }
    }

    struct TestEndpoint {
        network: Arc<TestNetwork>,
        delivered_rx: mpsc::UnboundedReceiver<()>,
    }

    impl TestEndpoint {
        fn new(inner: Arc<LocalNetwork>) -> Self {
            let (delivered_tx, delivered_rx) = mpsc::unbounded_channel();
            let network = Arc::new(TestNetwork {
                inner,
                delivery_tx: StdMutex::new(None),
                delivered_tx,
                heartbeat: Arc::new(HeartbeatProbe::default()),
            });
            Self {
                network,
                delivered_rx,
            }
        }

        fn transport(&self) -> Arc<Transport> {
            Arc::new(Transport::new(self.network.clone(), "worker-test"))
        }

        fn heartbeat(&self) -> Arc<HeartbeatProbe> {
            self.network.heartbeat.clone()
        }

        fn subscription(&self) -> Pin<Box<dyn Stream<Item = Vec<u8>> + Send>> {
            let (tx, rx) = mpsc::unbounded_channel();
            *self.network.delivery_tx.lock().unwrap() = Some(tx);
            let delivered_tx = self.network.delivered_tx.clone();
            let stream = UnboundedReceiverStream::new(rx).map(move |payload| {
                let _ = delivered_tx.send(());
                payload
            });
            Box::pin(stream)
        }

        fn deliver(&self, task_id: &str, version: i32) -> bool {
            let payload = serde_json::to_vec(&json!({
                "kind": "execute",
                "data": { "task": { "id": task_id, "version": version } }
            }))
            .unwrap();
            self.network
                .delivery_tx
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|tx| tx.send(payload).is_ok())
        }

        async fn wait_delivery(&mut self) {
            self.delivered_rx
                .recv()
                .await
                .expect("execute delivery observed");
        }

        fn assert_no_delivery(&mut self) {
            assert!(self.delivered_rx.try_recv().is_err());
        }
    }

    struct FailingNetwork {
        fallback: Arc<LocalNetwork>,
        kind: &'static str,
        id: String,
    }

    #[async_trait]
    impl Network for FailingNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: serde_json::Value = serde_json::from_str(&request_json)?;
            if request["kind"] == self.kind && request["data"]["id"] == self.id {
                return Err(ClientError::ServerError {
                    code: 418,
                    message: "scripted failure".to_owned(),
                });
            }
            self.fallback.send(request_json).await
        }

        async fn subscribe(
            &self,
            subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            self.fallback.subscribe(subject).await
        }

        fn new_inbox(&self) -> String {
            self.fallback.new_inbox()
        }
    }

    async fn create_task(transport: &Arc<Transport>, id: &str, group: &str, function: &str) {
        PromiseClient::new(transport.clone())
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag(
                        "workflow:target",
                        format!("nats://{}", crate::network::worker_subject(group)),
                    )
                    .tag("workflow:fn", function),
            )
            .await
            .unwrap();
    }

    async fn task_state(transport: &Arc<Transport>, id: &str) -> (String, i32, Option<String>) {
        let response = transport
            .send("task.get", json!({ "id": id }))
            .await
            .unwrap();
        let task = &response.data["task"];
        (
            task["state"].as_str().unwrap().to_owned(),
            task["version"].as_i64().unwrap() as i32,
            task["pid"].as_str().map(str::to_owned),
        )
    }

    async fn run_attempt_for_cleanup(
        transport: Arc<Transport>,
        heartbeat: Arc<Heartbeat>,
        registry: Arc<Registry>,
        id: &str,
    ) -> Result<()> {
        let (_, version, _) = task_state(&transport, id).await;
        run_attempt(
            registry,
            transport,
            id,
            version,
            "worker",
            30_000,
            heartbeat,
            Arc::new(DependencyMap::new()),
            None,
            Arc::new(ChildIdSequencer::new()),
            None,
            Arc::new(RetryAccounting::default()),
        )
        .await
    }

    fn non_idempotent_registry() -> Arc<Registry> {
        let mut registry = Registry::new();
        registry.register_with_options(
            "work",
            |_ctx, _args| async { Ok(Value::default()) },
            RegistrationOptions::new().not_idempotent(),
        );
        Arc::new(registry)
    }

    fn ok_registry() -> Arc<Registry> {
        let mut registry = Registry::new();
        registry.register("work", |_ctx, _args| async { Ok(Value::default()) });
        Arc::new(registry)
    }

    fn test_worker(
        endpoint: &TestEndpoint,
        group: &str,
        pid: &str,
        registry: Registry,
        max_concurrency: Option<usize>,
        ttl: i64,
    ) -> Worker {
        let mut worker = Worker::new(
            WorkerConfig {
                nats_url: "nats://unused".to_owned(),
                group: group.to_owned(),
                pid: pid.to_owned(),
                ttl,
                ..WorkerConfig::default()
            },
            registry,
            endpoint.transport(),
            Arc::new(DependencyMap::new()),
        );
        if let Some(max) = max_concurrency {
            worker = worker.with_max_concurrency(max).unwrap();
        }
        worker
    }

    #[tokio::test]
    async fn versioned_delivery_from_two_subscriptions_is_deduplicated() {
        let payload = serde_json::to_vec(&serde_json::json!({
            "kind": "execute",
            "data": {"task": {"id": "task", "version": 0}}
        }))
        .unwrap();

        struct DualSubscriptionNetwork {
            payload: Vec<u8>,
        }

        #[async_trait::async_trait]
        impl Network for DualSubscriptionNetwork {
            async fn send(&self, _request_json: String) -> Result<String> {
                unreachable!("subscription test does not send requests")
            }

            async fn subscribe(
                &self,
                _subject: &str,
            ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
                Ok(Box::pin(futures::stream::iter(vec![self.payload.clone()])))
            }

            async fn queue_subscribe(
                &self,
                _subject: &str,
                _queue_group: &str,
            ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
                Ok(Box::pin(futures::stream::iter(vec![self.payload.clone()])))
            }

            fn new_inbox(&self) -> String {
                "_INBOX.dual".to_owned()
            }
        }

        let network = Arc::new(DualSubscriptionNetwork {
            payload: payload.clone(),
        });
        let mut delivery = Delivery::with_subscriptions(
            DeliverySource::Network(network),
            vec![
                ("workers.g.v1".to_owned(), Some("a.v1".to_owned())),
                ("workers.g.v1".to_owned(), Some("b.v1".to_owned())),
            ],
        );
        let mut stream = delivery.connect_and_subscribe().await.unwrap();
        let first = stream.next().await.expect("first subscription delivery");
        let second = stream.next().await.expect("second subscription delivery");
        assert_eq!(first, payload);
        assert_eq!(second, payload);

        let execute: ExecuteMsg = serde_json::from_slice(&first).unwrap();
        let inflight = InflightDeliveries::new();
        let delivery = TaskDelivery::new(execute.data.task.id.clone(), execute.data.task.version);
        let first_claim = inflight.claim(delivery.clone());
        assert!(first_claim.is_some());
        assert!(inflight.claim(delivery).is_none());
        drop(first_claim);
    }

    fn spawn_worker(
        worker: Worker,
        sub: Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>,
        shutdown: impl Future<Output = ()> + Send + 'static,
        deadline: Option<Duration>,
    ) -> tokio::task::JoinHandle<Result<WorkerStopResult>> {
        let delivery = Delivery::with_subscriptions(
            DeliverySource::Network(Arc::new(LocalNetwork::new())),
            Vec::new(),
        );
        tokio::spawn(async move {
            worker
                .run_subscription(delivery, sub, shutdown, deadline, None)
                .await
        })
    }

    fn blocking_registry(
        function: &str,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        calls: Arc<AtomicUsize>,
    ) -> Registry {
        let mut registry = Registry::new();
        registry.register(function, move |_ctx, _args| {
            let entered = entered.clone();
            let release = release.clone();
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                entered.notify_one();
                release.notified().await;
                crate::codec::encode(&"done")
            }
        });
        registry
    }

    async fn claim_with_second_worker(
        local: Arc<LocalNetwork>,
        group: &str,
        task_id: &str,
        version: i32,
    ) -> usize {
        let mut endpoint = TestEndpoint::new(local);
        let calls = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(Notify::new());
        let mut registry = Registry::new();
        {
            let calls = calls.clone();
            let done = done.clone();
            registry.register("work", move |_ctx, _args| {
                let calls = calls.clone();
                let done = done.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    done.notify_one();
                    crate::codec::encode(&"second")
                }
            });
        }
        let worker = test_worker(&endpoint, group, "worker-b", registry, None, 30_000);
        let shutdown = Arc::new(Notify::new());
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            {
                let shutdown = shutdown.clone();
                async move { shutdown.notified().await }
            },
            None,
        );
        assert!(endpoint.deliver(task_id, version));
        endpoint.wait_delivery().await;
        done.notified().await;
        shutdown.notify_one();
        assert_eq!(
            worker_task.await.unwrap().unwrap(),
            WorkerStopResult::Drained
        );
        calls.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn stop_all_retires_the_heartbeat_loop() {
        let transport = Arc::new(Transport::new(
            Arc::new(LocalNetwork::new()),
            "heartbeat-test",
        ));
        let heartbeat = Heartbeat::new("worker".to_owned(), 30_000, transport);

        heartbeat.start("task".to_owned(), 1).await;
        assert!(heartbeat.handle.lock().unwrap().is_some());

        heartbeat.stop_all().await;

        assert!(heartbeat.tasks.lock().await.is_empty());
        assert!(heartbeat.handle.lock().unwrap().is_none());
    }

    /// Answers the first heartbeat with the scripted status and every later
    /// one with success, recording the task ids each request carried.
    struct ScriptedHeartbeatNetwork {
        first_status: i32,
        reply_kind: &'static str,
        seen: StdMutex<Vec<Vec<String>>>,
    }

    #[async_trait]
    impl Network for ScriptedHeartbeatNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: serde_json::Value = serde_json::from_str(&request_json)?;
            let ids = request["data"]["tasks"]
                .as_array()
                .map(|tasks| {
                    tasks
                        .iter()
                        .filter_map(|task| task["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let status = {
                let mut seen = self.seen.lock().unwrap();
                seen.push(ids);
                if seen.len() == 1 {
                    self.first_status
                } else {
                    200
                }
            };
            Ok(json!({
                "kind": self.reply_kind,
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": status,
                    "version": crate::wire::VERSION,
                },
                "data": {},
            })
            .to_string())
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            Ok(Box::pin(futures::stream::empty()))
        }

        fn new_inbox(&self) -> String {
            "_INBOX.scripted".to_owned()
        }
    }

    async fn heartbeat_continues_for_a_later_task(first_status: i32) {
        let network = Arc::new(ScriptedHeartbeatNetwork {
            first_status,
            reply_kind: "task.heartbeat",
            seen: StdMutex::new(Vec::new()),
        });
        let transport = Arc::new(Transport::new(network.clone(), "heartbeat-test"));
        let heartbeat = Heartbeat::new("worker".to_owned(), 1_000, transport);
        let first = Arc::new(ChildIdSequencer::new());
        let second = Arc::new(ChildIdSequencer::new());

        heartbeat
            .start_with_sequencer("first".to_owned(), 1, first.clone())
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(network.seen.lock().unwrap().len(), 1);
        assert!(first.ambiguous() || first.ownership_lost());

        heartbeat
            .start_with_sequencer("second".to_owned(), 1, second.clone())
            .await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;

        let seen = network.seen.lock().unwrap().clone();
        assert!(
            seen.len() >= 2,
            "a task acquired after the stopped one received no heartbeat"
        );
        assert!(seen[1..].iter().all(|ids| ids == &["second".to_owned()]));
        assert!(!second.ambiguous() && !second.ownership_lost());
        heartbeat.stop_all().await;
    }

    #[tokio::test(start_paused = true)]
    async fn unrecognized_heartbeat_reply_keeps_heartbeating_later_tasks() {
        heartbeat_continues_for_a_later_task(299).await;
    }

    #[tokio::test(start_paused = true)]
    async fn refused_heartbeat_keeps_heartbeating_later_tasks() {
        heartbeat_continues_for_a_later_task(409).await;
    }

    #[tokio::test(start_paused = true)]
    async fn unrecognized_409_heartbeat_is_not_lost_ownership() {
        let network = Arc::new(ScriptedHeartbeatNetwork {
            first_status: 409,
            reply_kind: "future.operation",
            seen: StdMutex::new(Vec::new()),
        });
        let transport = Arc::new(Transport::new(network, "heartbeat-test"));
        let heartbeat = Heartbeat::new("worker".to_owned(), 1_000, transport);
        let sequencer = Arc::new(ChildIdSequencer::new());

        heartbeat
            .start_with_sequencer("task".to_owned(), 1, sequencer.clone())
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert!(sequencer.ambiguous());
        assert!(!sequencer.ownership_lost());
        assert!(heartbeat.tasks.lock().await.is_empty());
        heartbeat.stop_all().await;
    }

    struct RecordingHeartbeatNetwork {
        status: i32,
        seen: StdMutex<Vec<Vec<(String, i32)>>>,
    }

    #[async_trait]
    impl Network for RecordingHeartbeatNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: serde_json::Value = serde_json::from_str(&request_json)?;
            let tasks = request["data"]["tasks"]
                .as_array()
                .map(|tasks| {
                    tasks
                        .iter()
                        .filter_map(|task| {
                            Some((
                                task["id"].as_str()?.to_owned(),
                                task["version"].as_i64()? as i32,
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.seen.lock().unwrap().push(tasks);
            Ok(json!({
                "kind": "task.heartbeat",
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": self.status,
                    "version": crate::wire::VERSION,
                },
                "data": {},
            })
            .to_string())
        }

        async fn subscribe(
            &self,
            _subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            Ok(Box::pin(futures::stream::empty()))
        }

        fn new_inbox(&self) -> String {
            "_INBOX.recording".to_owned()
        }
    }

    #[derive(Clone, Default)]
    struct LogBuffer(Arc<StdMutex<Vec<u8>>>);

    struct LogWriter(Arc<StdMutex<Vec<u8>>>);

    impl std::io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
        type Writer = LogWriter;

        fn make_writer(&'a self) -> Self::Writer {
            LogWriter(self.0.clone())
        }
    }

    impl LogBuffer {
        fn subscriber_with_level(
            &self,
            level: tracing::Level,
        ) -> impl tracing::Subscriber + Send + Sync {
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_target(false)
                .with_max_level(level)
                .with_writer(self.clone())
                .finish()
        }

        /// Run `f` with this buffer receiving warnings on the current thread.
        ///
        /// The ownership warning caches whether anyone is listening when a
        /// thread first reaches it, and a parallel test without a subscriber
        /// can win that race and cache "nobody". Reach the warning here, give
        /// a concurrent first use time to finish, then recompute the cached
        /// answer for this thread's subscriber before the captured section.
        fn capture<R>(&self, f: impl FnOnce() -> R) -> R {
            self.capture_with_level(tracing::Level::WARN, f)
        }

        fn capture_with_level<R>(&self, level: tracing::Level, f: impl FnOnce() -> R) -> R {
            tracing::subscriber::with_default(self.subscriber_with_level(level), || {
                warn_ownership_lost_once(&StdMutex::new(HashSet::new()), "capture-warm-up", 0);
                std::thread::sleep(Duration::from_millis(5));
                tracing::callsite::rebuild_interest_cache();
                self.0.lock().unwrap().clear();
                f()
            })
        }

        fn contents(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn different_task_keeps_heartbeat_when_one_version_is_refused() {
        let network = Arc::new(RecordingHeartbeatNetwork {
            status: 200,
            seen: StdMutex::new(Vec::new()),
        });
        let transport = Arc::new(Transport::new(network.clone(), "heartbeat-test"));
        let heartbeat = Heartbeat::new("worker".to_owned(), 1_000, transport);
        let stale = Arc::new(ChildIdSequencer::new());
        let healthy = Arc::new(ChildIdSequencer::new());

        heartbeat
            .start_with_sequencer("stale".to_owned(), 1, stale.clone())
            .await;
        heartbeat
            .start_with_sequencer("healthy".to_owned(), 1, healthy.clone())
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        heartbeat
            .mark_ownership_lost("stale", 1, Some(&stale))
            .await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;

        let seen = network.seen.lock().unwrap().clone();
        assert!(seen.len() >= 3, "{seen:?}");
        assert!(
            seen[1..]
                .iter()
                .all(|tasks| tasks == &[("healthy".to_owned(), 1)]),
            "{seen:?}"
        );
        assert!(stale.ownership_lost());
        assert!(!healthy.ownership_lost());
        heartbeat.stop_all().await;
    }

    #[tokio::test(start_paused = true)]
    async fn newer_version_keeps_heartbeat_when_older_version_is_refused() {
        let network = Arc::new(RecordingHeartbeatNetwork {
            status: 200,
            seen: StdMutex::new(Vec::new()),
        });
        let transport = Arc::new(Transport::new(network.clone(), "heartbeat-test"));
        let heartbeat = Heartbeat::new("worker".to_owned(), 1_000, transport);
        let old = Arc::new(ChildIdSequencer::new());
        let new = Arc::new(ChildIdSequencer::new());

        heartbeat
            .start_with_sequencer("task".to_owned(), 1, old.clone())
            .await;
        heartbeat
            .start_with_sequencer("task".to_owned(), 2, new.clone())
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            network.seen.lock().unwrap().last().unwrap(),
            &[("task".to_owned(), 2)]
        );

        heartbeat.mark_ownership_lost("task", 1, Some(&old)).await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;

        let seen = network.seen.lock().unwrap().clone();
        assert!(seen.len() >= 3, "{seen:?}");
        assert!(
            seen.iter().all(|tasks| tasks == &[("task".to_owned(), 2)]),
            "{seen:?}"
        );
        assert!(old.ownership_lost());
        assert!(!new.ownership_lost());
        heartbeat.stop_all().await;
    }

    #[tokio::test]
    async fn completed_attempt_leaves_newer_version_heartbeat_running() {
        let transport = Arc::new(Transport::new(
            Arc::new(LocalNetwork::new()),
            "heartbeat-test",
        ));
        create_task(&transport, "shared", "g", "work").await;
        let calls = Arc::new(AtomicUsize::new(0));
        let first_entered = Arc::new(Notify::new());
        let second_entered = Arc::new(Notify::new());
        let first_release = Arc::new(Notify::new());
        let second_release = Arc::new(Notify::new());
        let mut registry = Registry::new();
        {
            let (calls, first_entered, second_entered) =
                (calls.clone(), first_entered.clone(), second_entered.clone());
            let (first_release, second_release) = (first_release.clone(), second_release.clone());
            registry.register("work", move |_ctx, _args| {
                let index = calls.fetch_add(1, Ordering::SeqCst);
                let entered = if index == 0 {
                    first_entered.clone()
                } else {
                    second_entered.clone()
                };
                let release = if index == 0 {
                    first_release.clone()
                } else {
                    second_release.clone()
                };
                async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(Value::default())
                }
            });
        }
        let registry = Arc::new(registry);
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));
        let (_, pending_version, _) = task_state(&transport, "shared").await;

        let first = tokio::spawn(run_attempt(
            registry.clone(),
            transport.clone(),
            "shared",
            pending_version,
            "worker",
            30_000,
            heartbeat.clone(),
            Arc::new(DependencyMap::new()),
            None,
            Arc::new(ChildIdSequencer::new()),
            None,
            Arc::new(RetryAccounting::default()),
        ));
        first_entered.notified().await;
        let (_, first_version, _) = task_state(&transport, "shared").await;
        task_release(&transport, "shared", first_version)
            .await
            .unwrap();

        let second_sequencer = Arc::new(ChildIdSequencer::new());
        let second = tokio::spawn(run_attempt(
            registry.clone(),
            transport.clone(),
            "shared",
            first_version,
            "worker",
            30_000,
            heartbeat.clone(),
            Arc::new(DependencyMap::new()),
            None,
            second_sequencer.clone(),
            None,
            Arc::new(RetryAccounting::default()),
        ));
        second_entered.notified().await;
        let (_, second_version, _) = task_state(&transport, "shared").await;
        assert!(second_version > first_version);
        assert_eq!(
            heartbeat.tasks.lock().await.get("shared").unwrap().version,
            second_version
        );

        first_release.notify_one();
        let first_result = first.await.unwrap();
        assert!(matches!(
            first_result,
            Err(ClientError::LeaseLost(lease)) if lease.version == first_version
        ));
        assert_eq!(
            heartbeat.tasks.lock().await.get("shared").unwrap().version,
            second_version
        );
        assert!(!second_sequencer.ownership_lost());

        second_release.notify_one();
        assert!(second.await.unwrap().is_ok());
        assert!(heartbeat.tasks.lock().await.is_empty());
    }

    struct AckOrderingNetwork {
        fallback: Arc<LocalNetwork>,
        pid: String,
        ack_started: Arc<Notify>,
        ack_release: Arc<Notify>,
        fulfill_seen: Arc<Notify>,
        order: Arc<StdMutex<Vec<&'static str>>>,
    }

    fn cancellation_reply_data(id: &str, pid: &str, version: i32) -> serde_json::Value {
        json!({
            "cancellation": {
                "id": id,
                "cancelId": "cancel-1",
                "rootId": id,
                "rootCancelId": "cancel-1",
                "stage": "acknowledged",
                "winner": "canceled",
                "reason": {
                    "version": 1,
                    "code": "stop",
                    "detail": "",
                    "requesterAuthenticated": false,
                    "requestedAt": 1,
                },
                "lease": {"pid": pid, "version": version},
                "effect": {"certainty": "unknown"},
                "children": [],
                "detached": [],
                "childrenTruncated": false,
                "detachedTruncated": false,
                "acceptedAt": 1,
                "rootState": "rejected_canceled",
                "intentDigest": "digest",
            },
            "promise": {
                "id": id,
                "state": "rejected_canceled",
                "param": {},
                "value": {},
                "tags": {},
                "timeoutAt": 1,
                "createdAt": 1,
            },
        })
    }

    fn ack_ordering_reply(
        request: &serde_json::Value,
        kind: &str,
        data: serde_json::Value,
    ) -> String {
        json!({
            "kind": kind,
            "head": {
                "corrId": request["head"]["corrId"],
                "status": 200,
                "version": crate::wire::VERSION,
            },
            "data": data,
        })
        .to_string()
    }

    #[async_trait]
    impl Network for AckOrderingNetwork {
        async fn send(&self, request_json: String) -> Result<String> {
            let request: serde_json::Value = serde_json::from_str(&request_json)?;
            let kind = request["kind"].as_str().unwrap_or_default();
            match kind {
                "task.heartbeat" => {
                    let cancellations: Vec<serde_json::Value> = request["data"]["tasks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|task| {
                            json!({
                                "id": task["id"],
                                "cancelId": "cancel-1",
                                "stage": "worker_observed",
                                "reason": {
                                    "version": 1,
                                    "code": "stop",
                                    "detail": "",
                                    "requesterAuthenticated": false,
                                    "requestedAt": 1,
                                },
                                "lease": {"pid": self.pid.as_str(), "version": task["version"]},
                                "effect": {"certainty": "none"},
                                "acceptedAt": 1,
                            })
                        })
                        .collect();
                    Ok(ack_ordering_reply(
                        &request,
                        kind,
                        json!({"cancellations": cancellations}),
                    ))
                }
                "cancel.ack" => {
                    self.ack_started.notify_one();
                    self.ack_release.notified().await;
                    let id = request["data"]["id"].as_str().unwrap_or_default();
                    let pid = request["data"]["pid"].as_str().unwrap_or_default();
                    let version = request["data"]["version"].as_i64().unwrap_or_default() as i32;
                    self.order.lock().unwrap().push("ack");
                    Ok(ack_ordering_reply(
                        &request,
                        kind,
                        cancellation_reply_data(id, pid, version),
                    ))
                }
                "task.fulfill" => {
                    self.order.lock().unwrap().push("fulfill");
                    self.fulfill_seen.notify_one();
                    self.fallback.send(request_json).await
                }
                _ => self.fallback.send(request_json).await,
            }
        }

        async fn subscribe(
            &self,
            subject: &str,
        ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
            self.fallback.subscribe(subject).await
        }

        fn new_inbox(&self) -> String {
            self.fallback.new_inbox()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn canceled_handler_that_returns_ok_still_waits_for_the_ack_before_fulfilling() {
        let fallback = Arc::new(LocalNetwork::new());
        let control = Arc::new(Transport::new(fallback.clone(), "ack-order-test"));
        create_task(&control, "ack-order", "g", "work").await;
        let (_, pending_version, _) = task_state(&control, "ack-order").await;

        let ack_started = Arc::new(Notify::new());
        let ack_release = Arc::new(Notify::new());
        let fulfill_seen = Arc::new(Notify::new());
        let order = Arc::new(StdMutex::new(Vec::new()));
        let network = Arc::new(AckOrderingNetwork {
            fallback,
            pid: "worker".to_owned(),
            ack_started: ack_started.clone(),
            ack_release: ack_release.clone(),
            fulfill_seen: fulfill_seen.clone(),
            order: order.clone(),
        });
        let transport = Arc::new(Transport::new(network, "ack-order-test"));

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let mut registry = Registry::new();
        {
            let entered = entered.clone();
            let release = release.clone();
            registry.register("work", move |_ctx, _args| {
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(Value::default())
                }
            });
        }
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));
        let attempt = tokio::spawn(run_attempt(
            Arc::new(registry),
            transport.clone(),
            "ack-order",
            pending_version,
            "worker",
            30_000,
            heartbeat,
            Arc::new(DependencyMap::new()),
            None,
            Arc::new(ChildIdSequencer::new()),
            None,
            Arc::new(RetryAccounting::default()),
        ));

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("handler started");
        tokio::time::timeout(Duration::from_secs(5), ack_started.notified())
            .await
            .expect("heartbeat notice started the acknowledgement");
        release.notify_one();

        let fulfilled_early = tokio::time::timeout(Duration::from_secs(5), fulfill_seen.notified())
            .await
            .is_ok();
        ack_release.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(5), attempt)
            .await
            .expect("attempt finishes after the acknowledgement");

        assert!(
            !fulfilled_early,
            "the attempt fulfilled the task before its cancellation acknowledgement"
        );
        assert!(result.unwrap().is_ok());
        assert_eq!(order.lock().unwrap().as_slice(), ["ack", "fulfill"]);
    }

    #[tokio::test]
    async fn interrupted_marker_cleanup_stops_only_the_acquired_version() {
        let transport = Arc::new(Transport::new(
            Arc::new(LocalNetwork::new()),
            "heartbeat-test",
        ));
        create_task(&transport, "inflight-interrupted", "g", "work").await;
        PromiseClient::new(transport.clone())
            .create(CreateOptions::new(
                "inflight-interrupted/inflight/0",
                i64::MAX,
            ))
            .await
            .unwrap();
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));

        let result = run_attempt_for_cleanup(
            transport,
            heartbeat.clone(),
            non_idempotent_registry(),
            "inflight-interrupted",
        )
        .await;

        assert!(result.is_ok(), "{result:?}");
        assert!(heartbeat
            .tasks
            .lock()
            .await
            .get("inflight-interrupted")
            .is_none());
    }

    #[tokio::test]
    async fn marker_failure_cleanup_stops_only_the_acquired_version() {
        let fallback = Arc::new(LocalNetwork::new());
        let control = Arc::new(Transport::new(fallback.clone(), "heartbeat-test"));
        create_task(&control, "inflight-error", "g", "work").await;
        let network = Arc::new(FailingNetwork {
            fallback,
            kind: "promise.get",
            id: "inflight-error/inflight/0".to_owned(),
        });
        let transport = Arc::new(Transport::new(network, "heartbeat-test"));
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));

        let result = run_attempt_for_cleanup(
            transport,
            heartbeat.clone(),
            non_idempotent_registry(),
            "inflight-error",
        )
        .await;

        assert!(result.is_err(), "{result:?}");
        assert!(heartbeat.tasks.lock().await.get("inflight-error").is_none());
    }

    #[tokio::test]
    async fn journal_failure_cleanup_stops_only_the_acquired_version() {
        let fallback = Arc::new(LocalNetwork::new());
        let control = Arc::new(Transport::new(fallback.clone(), "heartbeat-test"));
        create_task(&control, "journal-error", "g", "work").await;
        let network = Arc::new(FailingNetwork {
            fallback,
            kind: "promise.get",
            id: "journal-error/0".to_owned(),
        });
        let transport = Arc::new(Transport::new(network, "heartbeat-test"));
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));

        let result =
            run_attempt_for_cleanup(transport, heartbeat.clone(), ok_registry(), "journal-error")
                .await;

        assert!(result.is_err(), "{result:?}");
        assert!(heartbeat.tasks.lock().await.get("journal-error").is_none());
    }

    async fn create_parented_task(transport: &Arc<Transport>, id: &str) {
        PromiseClient::new(transport.clone())
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag(
                        "workflow:target",
                        format!("nats://{}", crate::network::worker_subject("g")),
                    )
                    .tag("workflow:fn", "work")
                    .tag("workflow:parent", "missing-parent"),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn ancestry_reply_cleanup_stops_only_the_acquired_version() {
        let fallback = Arc::new(LocalNetwork::new());
        let control = Arc::new(Transport::new(fallback.clone(), "heartbeat-test"));
        create_parented_task(&control, "ancestry-reply").await;
        let network = Arc::new(FailingNetwork {
            fallback,
            kind: "promise.get",
            id: "missing-parent".to_owned(),
        });
        let transport = Arc::new(Transport::new(network, "heartbeat-test"));
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));

        let result = run_attempt_for_cleanup(
            transport,
            heartbeat.clone(),
            ok_registry(),
            "ancestry-reply",
        )
        .await;

        assert!(result.is_err(), "{result:?}");
        assert!(heartbeat.tasks.lock().await.get("ancestry-reply").is_none());
    }

    #[tokio::test]
    async fn indeterminate_ancestry_cleanup_stops_only_the_acquired_version() {
        let transport = Arc::new(Transport::new(
            Arc::new(LocalNetwork::new()),
            "heartbeat-test",
        ));
        create_parented_task(&transport, "ancestry-indeterminate").await;
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));

        let result = run_attempt_for_cleanup(
            transport,
            heartbeat.clone(),
            ok_registry(),
            "ancestry-indeterminate",
        )
        .await;

        assert!(matches!(result, Err(ClientError::Transient(_))));
        assert!(heartbeat
            .tasks
            .lock()
            .await
            .get("ancestry-indeterminate")
            .is_none());
    }

    #[tokio::test]
    async fn schedule_root_with_self_parent_resolves_to_itself() {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "sched-test"));
        let tags = HashMap::from([
            ("workflow:origin".to_owned(), "sched-test".to_owned()),
            ("workflow:branch".to_owned(), "scheduled-1".to_owned()),
            ("workflow:parent".to_owned(), "scheduled-1".to_owned()),
            ("workflow:prefix".to_owned(), "scheduled-1".to_owned()),
            ("workflow:schedule".to_owned(), "schedule-1".to_owned()),
        ]);
        let promise = DurablePromise {
            id: "scheduled-1".to_owned(),
            state: "pending".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags,
            timeout_at: i64::MAX,
            created_at: 0,
            settled_at: None,
            settlement_seq: None,
        };

        let run_id = match resolve_run_id(&transport, "scheduled-1", &promise).await {
            Ok(run_id) => run_id,
            Err(_) => panic!("a schedule-fired root must be its own run"),
        };

        assert_eq!(run_id, "scheduled-1");
    }

    #[tokio::test]
    async fn a_branch_opening_child_with_another_parent_resolves_to_that_parent() {
        let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "sched-test"));
        PromiseClient::new(transport.clone())
            .create(
                CreateOptions::new("root-1", i64::MAX)
                    .tag("workflow:origin", "sched-test")
                    .tag("workflow:branch", "root-1"),
            )
            .await
            .unwrap();
        let tags = HashMap::from([
            ("workflow:origin".to_owned(), "sched-test".to_owned()),
            ("workflow:branch".to_owned(), "child-1".to_owned()),
            ("workflow:parent".to_owned(), "root-1".to_owned()),
        ]);
        let promise = DurablePromise {
            id: "child-1".to_owned(),
            state: "pending".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags,
            timeout_at: i64::MAX,
            created_at: 0,
            settled_at: None,
            settlement_seq: None,
        };

        let run_id = match resolve_run_id(&transport, "child-1", &promise).await {
            Ok(run_id) => run_id,
            Err(_) => panic!("a child that opens a branch still belongs to its parent's run"),
        };

        assert_eq!(run_id, "root-1");
    }

    #[tokio::test]
    async fn argument_decode_cleanup_stops_only_the_acquired_version() {
        let transport = Arc::new(Transport::new(
            Arc::new(LocalNetwork::new()),
            "heartbeat-test",
        ));
        PromiseClient::new(transport.clone())
            .create(
                CreateOptions::new("args-error", i64::MAX)
                    .param(Value {
                        headers: None,
                        data: Some("bm90IGpzb24".to_owned()),
                    })
                    .tag(
                        "workflow:target",
                        format!("nats://{}", crate::network::worker_subject("g")),
                    )
                    .tag("workflow:fn", "work")
                    .tag(crate::durable::ARGS_TAG, "digest"),
            )
            .await
            .unwrap();
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));

        let result =
            run_attempt_for_cleanup(transport, heartbeat.clone(), ok_registry(), "args-error")
                .await;

        assert!(result.is_ok(), "{result:?}");
        assert!(heartbeat.tasks.lock().await.get("args-error").is_none());
    }

    #[test]
    fn ownership_warning_record_stays_bounded() {
        let warned = StdMutex::new(HashSet::new());

        for version in 0..(WARNED_LOST_CAPACITY as i32 * 2 + 1) {
            warn_ownership_lost_once(&warned, "task", version);
            assert!(warned.lock().unwrap().len() <= WARNED_LOST_CAPACITY);
        }

        let before = warned.lock().unwrap().len();
        warn_ownership_lost_once(&warned, "task", WARNED_LOST_CAPACITY as i32 * 2);
        assert_eq!(warned.lock().unwrap().len(), before);
    }

    #[test]
    fn full_ownership_warning_record_still_suppresses_a_repeat() {
        let warned = StdMutex::new(HashSet::new());
        for version in 0..WARNED_LOST_CAPACITY as i32 {
            warn_ownership_lost_once(&warned, "task", version);
        }

        // A version already on record must not start the record over, or a
        // full record would warn about that version a second time.
        warn_ownership_lost_once(&warned, "task", 0);

        assert_eq!(warned.lock().unwrap().len(), WARNED_LOST_CAPACITY);
    }

    #[test]
    fn failure_ledger_stays_bounded() {
        let ledger = FailureLedger::default();
        for index in 0..(FAILURE_LEDGER_CAPACITY + 10) {
            ledger.record_failure(&format!("task-{index}"));
        }
        for index in 0..(FAILURE_LEDGER_CAPACITY + 10) {
            ledger.set(
                &format!("set-task-{index}"),
                FailedAttempts::new(index as u32),
            );
        }
        assert!(
            ledger.counts.lock().unwrap().len() <= FAILURE_LEDGER_CAPACITY,
            "failure ledger must stay bounded"
        );

        let registry = Registry::new();
        registry.failures.record_failure("observed");
        assert_eq!(registry.__failure_entries_for_test(), 1);
    }

    #[test]
    fn ownership_warning_is_logged_once_per_task_version() {
        let buffer = LogBuffer::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        buffer.capture(|| {
            runtime.block_on(async {
                let transport = Arc::new(Transport::new(
                    Arc::new(LocalNetwork::new()),
                    "heartbeat-test",
                ));
                create_task(&transport, "warn-once", "g", "work").await;
                let (_, pending_version, _) = task_state(&transport, "warn-once").await;
                let entered = Arc::new(Notify::new());
                let release = Arc::new(Notify::new());
                let calls = Arc::new(AtomicUsize::new(0));
                let registry = Arc::new(blocking_registry(
                    "work",
                    entered.clone(),
                    release.clone(),
                    calls,
                ));
                let heartbeat = Arc::new(Heartbeat::new(
                    "worker".to_owned(),
                    30_000,
                    transport.clone(),
                ));
                let sequencer = Arc::new(ChildIdSequencer::new());
                let task = tokio::spawn(handle_task(
                    registry,
                    transport.clone(),
                    "warn-once",
                    pending_version,
                    "worker",
                    30_000,
                    heartbeat.clone(),
                    Arc::new(DependencyMap::new()),
                    None,
                    sequencer.clone(),
                    None,
                    Arc::new(RetryAccounting::default()),
                ));

                entered.notified().await;
                let (_, version, _) = task_state(&transport, "warn-once").await;
                PromiseClient::new(transport.clone())
                    .resolve("warn-once", Value::default())
                    .await
                    .unwrap();
                release.notify_one();
                task.await.unwrap().unwrap();
                assert_eq!(buffer.contents().matches("task ownership lost").count(), 1);

                heartbeat
                    .mark_ownership_lost("warn-once", version, Some(&sequencer))
                    .await;
                assert_eq!(buffer.contents().matches("task ownership lost").count(), 1);
                heartbeat
                    .mark_ownership_lost("warn-once", version + 1, None)
                    .await;
                assert_eq!(buffer.contents().matches("task ownership lost").count(), 2);
            });
        });

        let logs = buffer.contents();
        assert_eq!(logs.matches("task ownership lost").count(), 2, "{logs}");
        assert!(logs.contains("task_id=warn-once"), "{logs}");
        assert!(logs.contains("version=1"), "{logs}");
        assert!(logs.contains("version=2"), "{logs}");
    }

    #[tokio::test]
    async fn acquire_conflict_clears_the_local_failure_count() {
        let transport = Arc::new(Transport::new(
            Arc::new(LocalNetwork::new()),
            "failure-count-test",
        ));
        create_task(&transport, "acquire-conflict-count", "g", "work").await;
        let (_, version, _) = task_state(&transport, "acquire-conflict-count").await;
        task_acquire(
            &transport,
            "acquire-conflict-count",
            version,
            "other",
            30_000,
        )
        .await
        .unwrap();
        let registry = ok_registry();
        let failures = registry.failures.clone();
        failures.record_failure("acquire-conflict-count");
        let heartbeat = Arc::new(Heartbeat::new(
            "worker".to_owned(),
            30_000,
            transport.clone(),
        ));

        let result = handle_task(
            registry,
            transport,
            "acquire-conflict-count",
            version,
            "worker",
            30_000,
            heartbeat,
            Arc::new(DependencyMap::new()),
            None,
            Arc::new(ChildIdSequencer::new()),
            None,
            Arc::new(RetryAccounting::default()),
        )
        .await;

        assert!(matches!(
            result,
            Err(ClientError::ServerError { code: 409, .. })
        ));
        assert_eq!(
            failures.failed_attempts("acquire-conflict-count").count(),
            0
        );
    }

    #[test]
    fn acquire_conflict_logs_the_requested_version_once() {
        let buffer = LogBuffer::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        buffer.capture(|| {
            runtime.block_on(async {
                let transport = Arc::new(Transport::new(
                    Arc::new(LocalNetwork::new()),
                    "heartbeat-test",
                ));
                create_task(&transport, "acquire-conflict", "g", "work").await;
                let (_, version, _) = task_state(&transport, "acquire-conflict").await;
                task_acquire(&transport, "acquire-conflict", version, "other", 30_000)
                    .await
                    .unwrap();
                let mut registry = Registry::new();
                registry.register("work", |_ctx, _args| async { Ok(Value::default()) });
                let heartbeat = Arc::new(Heartbeat::new(
                    "worker".to_owned(),
                    30_000,
                    transport.clone(),
                ));

                let result = handle_task(
                    Arc::new(registry),
                    transport,
                    "acquire-conflict",
                    version,
                    "worker",
                    30_000,
                    heartbeat,
                    Arc::new(DependencyMap::new()),
                    None,
                    Arc::new(ChildIdSequencer::new()),
                    None,
                    Arc::new(RetryAccounting::default()),
                )
                .await;

                assert!(matches!(
                    result,
                    Err(ClientError::ServerError { code: 409, .. })
                ));
            });
        });

        let logs = buffer.contents();
        assert_eq!(logs.matches("task ownership lost").count(), 1, "{logs}");
        assert!(logs.contains("task_id=acquire-conflict"), "{logs}");
        assert!(logs.contains("version=0"), "{logs}");
    }

    #[test]
    fn batched_heartbeat_conflict_warns_once_for_each_held_version() {
        let buffer = LogBuffer::default();
        let network = Arc::new(RecordingHeartbeatNetwork {
            status: 409,
            seen: StdMutex::new(Vec::new()),
        });
        let transport = Arc::new(Transport::new(network, "heartbeat-test"));
        let heartbeat = Heartbeat::new("worker".to_owned(), 1_000, transport);
        let first = Arc::new(ChildIdSequencer::new());
        let second = Arc::new(ChildIdSequencer::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        buffer.capture(|| {
            runtime.block_on(async {
                heartbeat
                    .start_with_sequencer("first".to_owned(), 1, first.clone())
                    .await;
                heartbeat
                    .start_with_sequencer("second".to_owned(), 2, second.clone())
                    .await;
                tokio::time::sleep(Duration::from_millis(700)).await;
            });
        });

        let logs = buffer.contents();
        assert_eq!(logs.matches("task ownership lost").count(), 2, "{logs}");
        assert!(logs.contains("task_id=first"), "{logs}");
        assert!(logs.contains("version=1"), "{logs}");
        assert!(logs.contains("task_id=second"), "{logs}");
        assert!(logs.contains("version=2"), "{logs}");
        assert!(first.ownership_lost());
        assert!(second.ownership_lost());
    }

    #[test]
    fn heartbeat_and_settlement_share_one_warning() {
        let buffer = LogBuffer::default();
        let network = Arc::new(RecordingHeartbeatNetwork {
            status: 409,
            seen: StdMutex::new(Vec::new()),
        });
        let transport = Arc::new(Transport::new(network, "heartbeat-test"));
        let heartbeat = Heartbeat::new("worker".to_owned(), 1_000, transport);
        let sequencer = Arc::new(ChildIdSequencer::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        buffer.capture(|| {
            runtime.block_on(async {
                heartbeat
                    .start_with_sequencer("shared-warning".to_owned(), 3, sequencer.clone())
                    .await;
                tokio::time::sleep(Duration::from_millis(700)).await;
                heartbeat
                    .mark_ownership_lost("shared-warning", 3, Some(&sequencer))
                    .await;
            });
        });

        let logs = buffer.contents();
        assert_eq!(logs.matches("task ownership lost").count(), 1, "{logs}");
        assert!(logs.contains("task_id=shared-warning"), "{logs}");
        assert!(logs.contains("version=3"), "{logs}");
    }

    #[tokio::test]
    async fn delivery_just_before_stop_is_not_admitted() {
        let local = Arc::new(LocalNetwork::new());
        let mut endpoint = TestEndpoint::new(local.clone());
        let transport = endpoint.transport();
        create_task(&transport, "blocker", "g", "blocker").await;
        create_task(&transport, "before", "g", "work").await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let blocker_calls = Arc::new(AtomicUsize::new(0));
        let before_calls = Arc::new(AtomicUsize::new(0));
        let mut registry = blocking_registry(
            "blocker",
            entered.clone(),
            release.clone(),
            blocker_calls.clone(),
        );
        {
            let calls = before_calls.clone();
            registry.register("work", move |_ctx, _args| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    crate::codec::encode(&"before")
                }
            });
        }

        let worker = test_worker(&endpoint, "g", "worker-a", registry, Some(1), 30_000);
        let shutdown = Arc::new(Notify::new());
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            {
                let shutdown = shutdown.clone();
                async move { shutdown.notified().await }
            },
            Some(Duration::from_secs(5)),
        );

        assert!(endpoint.deliver("blocker", 0));
        endpoint.wait_delivery().await;
        entered.notified().await;
        assert!(endpoint.deliver("before", 0));
        endpoint.wait_delivery().await;

        shutdown.notify_one();
        release.notify_one();
        assert_eq!(
            worker_task.await.unwrap().unwrap(),
            WorkerStopResult::Drained
        );

        assert_eq!(blocker_calls.load(Ordering::SeqCst), 1);
        assert_eq!(before_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            task_state(&transport, "before").await,
            ("pending".to_owned(), 0, None)
        );
        let blocker = PromiseClient::new(transport.clone())
            .get("blocker")
            .await
            .unwrap();
        assert_eq!(blocker.state, "resolved");
        assert_eq!(claim_with_second_worker(local, "g", "before", 0).await, 1);
    }

    #[tokio::test]
    async fn delivery_just_after_stop_is_not_admitted() {
        let local = Arc::new(LocalNetwork::new());
        let mut endpoint = TestEndpoint::new(local.clone());
        let transport = endpoint.transport();
        create_task(&transport, "blocker", "g", "blocker").await;
        create_task(&transport, "after", "g", "work").await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let blocker_calls = Arc::new(AtomicUsize::new(0));
        let after_calls = Arc::new(AtomicUsize::new(0));
        let mut registry = blocking_registry(
            "blocker",
            entered.clone(),
            release.clone(),
            blocker_calls.clone(),
        );
        {
            let calls = after_calls.clone();
            registry.register("work", move |_ctx, _args| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    crate::codec::encode(&"after")
                }
            });
        }

        let worker = test_worker(&endpoint, "g", "worker-a", registry, Some(1), 30_000);
        let shutdown = Arc::new(Notify::new());
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            {
                let shutdown = shutdown.clone();
                async move { shutdown.notified().await }
            },
            Some(Duration::from_secs(5)),
        );

        assert!(endpoint.deliver("blocker", 0));
        endpoint.wait_delivery().await;
        entered.notified().await;

        shutdown.notify_one();
        assert!(endpoint.deliver("after", 0));
        release.notify_one();
        assert_eq!(
            worker_task.await.unwrap().unwrap(),
            WorkerStopResult::Drained
        );

        assert_eq!(blocker_calls.load(Ordering::SeqCst), 1);
        assert_eq!(after_calls.load(Ordering::SeqCst), 0);
        endpoint.assert_no_delivery();
        assert_eq!(
            task_state(&transport, "after").await,
            ("pending".to_owned(), 0, None)
        );
        assert_eq!(claim_with_second_worker(local, "g", "after", 0).await, 1);
    }

    #[tokio::test]
    async fn permit_waiter_does_not_run_when_active_handler_finishes_during_drain() {
        let local = Arc::new(LocalNetwork::new());
        let mut endpoint = TestEndpoint::new(local.clone());
        let transport = endpoint.transport();
        create_task(&transport, "blocker", "g", "blocker").await;
        create_task(&transport, "queued", "g", "work").await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let blocker_calls = Arc::new(AtomicUsize::new(0));
        let queued_calls = Arc::new(AtomicUsize::new(0));
        let mut registry = blocking_registry(
            "blocker",
            entered.clone(),
            release.clone(),
            blocker_calls.clone(),
        );
        {
            let calls = queued_calls.clone();
            registry.register("work", move |_ctx, _args| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    crate::codec::encode(&"queued")
                }
            });
        }

        let worker = test_worker(&endpoint, "g", "worker-a", registry, Some(1), 30_000);
        let shutdown = Arc::new(Notify::new());
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            {
                let shutdown = shutdown.clone();
                async move { shutdown.notified().await }
            },
            Some(Duration::from_secs(5)),
        );

        assert!(endpoint.deliver("blocker", 0));
        endpoint.wait_delivery().await;
        entered.notified().await;
        assert!(endpoint.deliver("queued", 0));
        endpoint.wait_delivery().await;

        shutdown.notify_one();
        tokio::task::yield_now().await;
        release.notify_one();
        assert_eq!(
            worker_task.await.unwrap().unwrap(),
            WorkerStopResult::Drained
        );

        assert_eq!(blocker_calls.load(Ordering::SeqCst), 1);
        assert_eq!(queued_calls.load(Ordering::SeqCst), 0);
        let blocker = PromiseClient::new(transport.clone())
            .get("blocker")
            .await
            .unwrap();
        assert_eq!(blocker.state, "resolved");
        assert_eq!(
            task_state(&transport, "queued").await,
            ("pending".to_owned(), 0, None)
        );
        assert_eq!(claim_with_second_worker(local, "g", "queued", 0).await, 1);
    }

    #[tokio::test]
    async fn admitted_handler_finishes_and_settles_during_drain() {
        let local = Arc::new(LocalNetwork::new());
        let mut endpoint = TestEndpoint::new(local);
        let transport = endpoint.transport();
        create_task(&transport, "active", "g", "work").await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = blocking_registry("work", entered.clone(), release.clone(), calls.clone());

        let worker = test_worker(&endpoint, "g", "worker-a", registry, None, 30_000);
        let shutdown = Arc::new(Notify::new());
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            {
                let shutdown = shutdown.clone();
                async move { shutdown.notified().await }
            },
            Some(Duration::from_secs(5)),
        );

        assert!(endpoint.deliver("active", 0));
        endpoint.wait_delivery().await;
        entered.notified().await;
        shutdown.notify_one();
        release.notify_one();

        assert_eq!(
            worker_task.await.unwrap().unwrap(),
            WorkerStopResult::Drained
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let promise = PromiseClient::new(transport.clone())
            .get("active")
            .await
            .unwrap();
        assert_eq!(promise.state, "resolved");
        assert_eq!(
            task_state(&transport, "active").await,
            ("fulfilled".to_owned(), 1, None)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn admitted_handler_outliving_deadline_reports_unknown_outcome() {
        let local = Arc::new(LocalNetwork::new());
        let mut endpoint = TestEndpoint::new(local);
        let transport = endpoint.transport();
        create_task(&transport, "slow", "g", "slow").await;

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = blocking_registry("slow", entered.clone(), release.clone(), calls.clone());

        let worker = test_worker(&endpoint, "g", "worker-a", registry, None, 30_000);
        let shutdown = Arc::new(Notify::new());
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            {
                let shutdown = shutdown.clone();
                async move { shutdown.notified().await }
            },
            Some(Duration::from_secs(1)),
        );

        assert!(endpoint.deliver("slow", 0));
        endpoint.wait_delivery().await;
        entered.notified().await;
        shutdown.notify_one();

        assert_eq!(
            worker_task.await.unwrap().unwrap(),
            WorkerStopResult::Deadline { active_handlers: 1 }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let (state, _version, pid) = task_state(&transport, "slow").await;
        assert_eq!(state, "acquired");
        assert_eq!(pid.as_deref(), Some("worker-a"));
        let promise = PromiseClient::new(transport).get("slow").await.unwrap();
        assert_eq!(promise.state, "pending");
        release.notify_one();
    }

    #[tokio::test(start_paused = true)]
    async fn heartbeat_in_flight_at_stop_does_not_outlive_the_worker() {
        let local = Arc::new(LocalNetwork::new());
        let mut endpoint = TestEndpoint::new(local);
        let transport = endpoint.transport();
        create_task(&transport, "slow", "g", "slow").await;
        let probe = endpoint.heartbeat();
        let mut heartbeat_rx = probe.observe();

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = blocking_registry("slow", entered.clone(), release.clone(), calls.clone());

        let worker = test_worker(&endpoint, "g", "worker-a", registry, None, 1_000);
        let shutdown = Arc::new(Notify::new());
        let stop_began = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            {
                let shutdown = shutdown.clone();
                let stop_began = stop_began.clone();
                async move {
                    shutdown.notified().await;
                    stop_began.store(true, Ordering::SeqCst);
                }
            },
            Some(Duration::from_secs(2)),
        );

        assert!(endpoint.deliver("slow", 0));
        endpoint.wait_delivery().await;
        entered.notified().await;
        heartbeat_rx.recv().await.expect("initial heartbeat");

        shutdown.notify_one();
        while !stop_began.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        probe.block_next.store(true, Ordering::SeqCst);
        tokio::time::advance(Duration::from_millis(500)).await;
        heartbeat_rx.recv().await.expect("delayed heartbeat");
        assert_eq!(probe.active.load(Ordering::SeqCst), 1);

        assert_eq!(
            worker_task.await.unwrap().unwrap(),
            WorkerStopResult::Deadline { active_handlers: 1 }
        );
        assert_eq!(probe.active.load(Ordering::SeqCst), 0);
        let sends = probe.sends.load(Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(probe.sends.load(Ordering::SeqCst), sends);
        release.notify_one();
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_worker_future_stops_heartbeats_and_leaves_the_lease() {
        let local = Arc::new(LocalNetwork::new());
        let mut endpoint = TestEndpoint::new(local);
        let transport = endpoint.transport();
        create_task(&transport, "slow", "g", "slow").await;
        let probe = endpoint.heartbeat();
        let mut heartbeat_rx = probe.observe();

        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = blocking_registry("slow", entered.clone(), release.clone(), calls.clone());

        let worker = test_worker(&endpoint, "g", "worker-a", registry, None, 1_000);
        let worker_task = spawn_worker(
            worker,
            endpoint.subscription(),
            std::future::pending::<()>(),
            None,
        );

        assert!(endpoint.deliver("slow", 0));
        endpoint.wait_delivery().await;
        entered.notified().await;
        heartbeat_rx.recv().await.expect("initial heartbeat");

        worker_task.abort();
        let _ = worker_task.await;
        let sends = probe.sends.load(Ordering::SeqCst);
        tokio::time::advance(Duration::from_secs(5)).await;

        assert_eq!(probe.sends.load(Ordering::SeqCst), sends);
        assert_eq!(probe.active.load(Ordering::SeqCst), 0);
        let (state, _version, pid) = task_state(&transport, "slow").await;
        assert_eq!(state, "acquired");
        assert_eq!(pid.as_deref(), Some("worker-a"));
        release.notify_one();
    }
}

// ─── process_task ────────────────────────────────────────────────────────────

/// Run a single delivered task to its next state (fulfilled, suspended, or
/// released), exactly as the worker loop does for one `execute` message.
///
/// Useful for driving a task deterministically against a `LocalNetwork`.
pub async fn process_task(
    registry: Arc<Registry>,
    transport: Arc<Transport>,
    task_id: &str,
    version: i32,
    pid: &str,
    ttl: i64,
    deps: Arc<DependencyMap>,
) -> Result<()> {
    let heartbeat = Arc::new(Heartbeat::new(pid.to_owned(), ttl, transport.clone()));
    let _heartbeat_guard = HeartbeatGuard {
        heartbeat: heartbeat.clone(),
    };
    let sequencer = Arc::new(ChildIdSequencer::new());
    handle_task(
        registry,
        transport,
        task_id,
        version,
        pid,
        ttl,
        heartbeat,
        deps,
        None,
        sequencer,
        None,
        Arc::new(RetryAccounting::default()),
    )
    .await
}

/// Like [`process_task`], but drops the delivery when `inflight` already holds
/// the same task and version, exactly as the worker loop does. Returns whether
/// the delivery was handled.
#[allow(clippy::too_many_arguments)]
pub async fn process_delivery(
    inflight: &InflightDeliveries,
    registry: Arc<Registry>,
    transport: Arc<Transport>,
    task_id: &str,
    version: i32,
    pid: &str,
    ttl: i64,
    deps: Arc<DependencyMap>,
) -> Result<bool> {
    let Some(_claim) = inflight.claim(TaskDelivery::new(task_id, version)) else {
        return Ok(false);
    };
    process_task(registry, transport, task_id, version, pid, ttl, deps).await?;
    Ok(true)
}

fn function_name(promise: &DurablePromise) -> String {
    promise
        .tags
        .get("workflow:fn")
        .or_else(|| promise.tags.get("workflow:target"))
        .cloned()
        .unwrap_or_else(|| promise.id.clone())
}

fn function_version(promise: &DurablePromise) -> Option<&str> {
    promise.tags.get(FUNCTION_VERSION_TAG).map(String::as_str)
}

fn retry_policy_mismatch_value(error: &ClientError) -> Value {
    let ClientError::RetryPolicyMismatch {
        task_id,
        version,
        expected_policy_id,
        provided_policy_id,
    } = error
    else {
        return Value {
            headers: None,
            data: Some(error.to_string()),
        };
    };
    let detail = serde_json::json!({
        "name": "RetryPolicyMismatch",
        "code": crate::wire::RETRY_POLICY_MISMATCH_CODE,
        "message": format!(
            "retry policy mismatch on task {task_id}: retained {}, worker registered {}",
            expected_policy_id.as_deref().unwrap_or("unknown"),
            provided_policy_id.as_deref().unwrap_or("unknown")
        ),
        "taskId": task_id,
        "version": version,
        "expectedPolicyId": expected_policy_id,
        "providedPolicyId": provided_policy_id,
    })
    .to_string();
    Value {
        headers: Some(HashMap::from([
            (
                crate::durable::ERROR_HEADER.to_owned(),
                crate::wire::RETRY_POLICY_MISMATCH_CODE.to_owned(),
            ),
            ("error".to_owned(), detail.clone()),
        ])),
        data: Some(detail),
    }
}

fn retry_exhausted_value(retained: FailedAttempts, policy: &RetryPolicy) -> Value {
    Value {
        headers: None,
        data: Some(format!(
            "retry attempts exhausted after {} charged failure(s) with max_attempts={}",
            retained.count(),
            policy.max_attempts
        )),
    }
}

fn is_payload_too_large_failure(value: &Value) -> bool {
    value
        .headers
        .as_ref()
        .and_then(|headers| headers.get(crate::durable::ERROR_HEADER))
        .is_some_and(|code| code == crate::error::PAYLOAD_TOO_LARGE_CODE)
}

/// Settle a rejection, replacing an oversized failure with the compact
/// payload-limit value. Returns whether a rejection was stored. A compact
/// rejection that is itself refused stops the settlement attempt so the
/// worker does not resend the original value forever.
async fn fulfill_rejection(
    transport: &Transport,
    task_id: &str,
    version: i32,
    value: Value,
) -> Result<bool> {
    let already_compact = is_payload_too_large_failure(&value);
    match task_fulfill(transport, task_id, version, "rejected", value).await {
        Ok(_) => Ok(true),
        Err(error) if error.is_payload_too_large() => {
            if already_compact {
                tracing::error!(
                    task_id = %task_id,
                    error = %error,
                    "minimal payload-too-large rejection also refused; stopping settlement"
                );
                return Ok(false);
            }
            let Some(fallback) = error.payload_too_large_failure_value() else {
                return Err(error);
            };
            tracing::error!(
                task_id = %task_id,
                error = %error,
                "rejection exceeded payload limit; settling compact refusal"
            );
            match task_fulfill(transport, task_id, version, "rejected", fallback).await {
                Ok(_) => Ok(true),
                Err(error) if error.is_payload_too_large() => {
                    tracing::error!(
                        task_id = %task_id,
                        error = %error,
                        "minimal payload-too-large rejection also refused; stopping settlement"
                    );
                    Ok(false)
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Settle a detached child whose application failure cannot be encoded.
///
/// The original failure is not leaked. The child is settled with a redacted
/// `protection_failed` failure so it does not remain pending.
pub async fn settle_detached_failure(
    transport: &Transport,
    task_id: &str,
    version: i32,
) -> Result<bool> {
    let failure = serde_json::json!({
        "name": "ProtectionError",
        "message": "detached child failure could not be encoded",
    });
    let encoded = crate::codec::encode(&failure)?;
    let value = Value {
        headers: Some(HashMap::from([(
            crate::durable::ERROR_HEADER.to_owned(),
            "protection_failed".to_owned(),
        )])),
        data: encoded.data,
    };
    fulfill_rejection(transport, task_id, version, value).await
}

async fn fulfill_rejection_or_redacted(
    transport: &Transport,
    task_id: &str,
    version: i32,
    value: Value,
    detached: bool,
) -> Result<bool> {
    match fulfill_rejection(transport, task_id, version, value).await {
        Err(error) if detached && error.is_protection_error() => {
            tracing::error!(
                task_id = %task_id,
                error = %error,
                "detached child failure could not be encoded; settling redacted protection failure"
            );
            settle_detached_failure(transport, task_id, version).await
        }
        other => other,
    }
}

/// Settle a successful result, converting a transport or state refusal into
/// the compact rejection. Returns whether the task was settled.
async fn fulfill_resolved(
    transport: &Transport,
    task_id: &str,
    version: i32,
    value: Value,
) -> Result<bool> {
    match task_fulfill(transport, task_id, version, "resolved", value).await {
        Ok(_) => Ok(true),
        Err(error) if error.is_payload_too_large() => {
            let Some(fallback) = error.payload_too_large_failure_value() else {
                return Err(error);
            };
            tracing::error!(
                task_id = %task_id,
                error = %error,
                "result exceeded payload limit; settling compact refusal"
            );
            fulfill_rejection(transport, task_id, version, fallback).await
        }
        Err(error) => Err(error),
    }
}

const MAX_RUN_ANCESTRY_HOPS: usize = 64;

#[derive(Debug)]
struct IndeterminateRun {
    task_id: String,
    reason: String,
}

impl IndeterminateRun {
    fn new(task_id: &str, reason: impl Into<String>) -> Self {
        Self {
            task_id: task_id.to_owned(),
            reason: reason.into(),
        }
    }
}

impl std::fmt::Display for IndeterminateRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "root run identity for {} is indeterminate: {}",
            self.task_id, self.reason
        )
    }
}

fn tagged_run_id(promise: &DurablePromise) -> Option<&str> {
    promise
        .tags
        .get(RUN_TAG)
        .map(String::as_str)
        .filter(|run_id| !run_id.is_empty())
}

/// Resolve the root run of a task from retained tags.
///
/// New children carry `workflow:run`. Legacy children only carry the
/// immediate parent in `workflow:branch`, so follow those links to the
/// root. IDs are opaque: a child-looking ID is still a root when it has no
/// branch tag. Missing parents, cycles, and over-deep chains are
/// indeterminate and must not execute user code.
#[allow(clippy::result_large_err)]
async fn resolve_run_id(
    transport: &Arc<Transport>,
    task_id: &str,
    promise: &DurablePromise,
) -> std::result::Result<String, ResolveRunError> {
    if let Some(run_id) = tagged_run_id(promise) {
        return Ok(run_id.to_owned());
    }

    let promises = PromiseClient::new(transport.clone());
    let mut current_id = task_id.to_owned();
    let mut current = promise.clone();
    let mut visited = HashSet::new();
    visited.insert(current_id.clone());

    for hops in 0..=MAX_RUN_ANCESTRY_HOPS {
        let parent = current.tags.get("workflow:parent");
        let branch = current.tags.get("workflow:branch");
        // A TypeScript root opens its own branch. A schedule-fired root
        // also names itself as parent. A remote child can open a branch too,
        // but carries an explicit link to a different parent.
        let self_parent = parent == Some(&current_id);
        if (parent.is_none() || self_parent)
            && branch == Some(&current_id)
            && current.tags.get("workflow:origin").map(String::as_str) == Some(transport.origin())
        {
            return Ok(current_id);
        }
        let Some(parent_id) = parent.or(branch) else {
            return Ok(current_id);
        };
        if parent_id.is_empty() {
            return Err(IndeterminateRun::new(
                task_id,
                format!("{current_id} has an empty workflow:branch"),
            )
            .into());
        }
        if !visited.insert(parent_id.clone()) {
            return Err(IndeterminateRun::new(
                task_id,
                format!("workflow:branch cycle at {parent_id}"),
            )
            .into());
        }
        if hops == MAX_RUN_ANCESTRY_HOPS {
            break;
        }
        let parent = promises.get(parent_id).await.map_err(|error| {
            if error.is_ambiguous_reply() {
                ResolveRunError::Reply(error)
            } else {
                IndeterminateRun::new(
                    task_id,
                    format!("cannot read parent {parent_id} of {current_id}: {error}"),
                )
                .into()
            }
        })?;
        if parent.id.as_str() != parent_id.as_str() {
            return Err(IndeterminateRun::new(
                task_id,
                format!("parent read for {parent_id} returned {}", parent.id),
            )
            .into());
        }
        if let Some(run_id) = tagged_run_id(&parent) {
            return Ok(run_id.to_owned());
        }
        current_id = parent.id.clone();
        current = parent;
    }

    Err(IndeterminateRun::new(
        task_id,
        format!("workflow:branch ancestry exceeds {MAX_RUN_ANCESTRY_HOPS} hops"),
    )
    .into())
}

enum ResolveRunError {
    Indeterminate(IndeterminateRun),
    Reply(ClientError),
}

impl From<IndeterminateRun> for ResolveRunError {
    fn from(error: IndeterminateRun) -> Self {
        Self::Indeterminate(error)
    }
}

/// A child created by `ctx` carries its arguments as an encoded list; any
/// other promise passes its param through as the single argument.
fn task_args(_transport: &Transport, promise: &DurablePromise) -> Result<Vec<Value>> {
    #[cfg(feature = "payload-protection")]
    if _transport.codec().is_protected() {
        _transport.codec().validate_tags(&promise.tags)?;
        if !promise.tags.contains_key(crate::durable::ARGS_TAG) {
            let value = _transport.codec().decode_to_clear(
                &promise.param,
                &promise.id,
                crate::protection::Field::Param,
                None,
                None,
            )?;
            return _transport
                .codec()
                .normalize_argument_values(vec![value], &promise.id);
        }
        if promise.param.data.is_none() {
            return Ok(Vec::new());
        }
        let clear = _transport.codec().decode_to_clear(
            &promise.param,
            &promise.id,
            crate::protection::Field::Param,
            None,
            None,
        )?;
        let values = crate::codec::decode::<Vec<Value>>(&clear)?.unwrap_or_default();
        return _transport
            .codec()
            .normalize_argument_values(values, &promise.id);
    }
    if !promise.tags.contains_key(crate::durable::ARGS_TAG) {
        return Ok(vec![promise.param.clone()]);
    }
    if promise.param.data.is_none() {
        return Ok(Vec::new());
    }
    Ok(crate::codec::decode::<Vec<Value>>(&promise.param)?.unwrap_or_default())
}

#[cfg(feature = "payload-protection")]
fn park_protection_failure(transport: &Transport, task_id: &str, error: &ClientError) {
    let reason = error.protection_reason().unwrap_or("protection_failed");
    transport
        .parked_tasks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(task_id.to_owned(), reason.to_owned());
}

#[cfg(not(feature = "payload-protection"))]
fn park_protection_failure(_transport: &Transport, _task_id: &str, _error: &ClientError) {}

#[cfg(feature = "payload-protection")]
fn application_error_logging_enabled(transport: &Transport) -> bool {
    !transport.codec().is_protected()
}

#[cfg(not(feature = "payload-protection"))]
fn application_error_logging_enabled(_transport: &Transport) -> bool {
    true
}

// ─── in-flight markers ───────────────────────────────────────────────────────

enum Inflight {
    Interrupted(String),
    Started(String),
}

async fn begin_inflight(transport: &Arc<Transport>, task_id: &str) -> Result<Inflight> {
    let promises = PromiseClient::new(transport.clone());
    let mut n: u32 = 0;
    let mut last: Option<DurablePromise> = None;
    loop {
        match promises.get(&format!("{task_id}/inflight/{n}")).await {
            Ok(p) => {
                last = Some(p);
                n += 1;
            }
            Err(ClientError::ServerError { code: 404, .. }) => break,
            Err(e) => return Err(inflight_transient(&format!("{task_id}/inflight/{n}"), e)),
        }
    }

    if let Some(marker) = last {
        if marker.is_pending() {
            return Ok(Inflight::Interrupted(marker.id));
        }
    }

    let marker_id = format!("{task_id}/inflight/{n}");
    promises
        .create(CreateOptions::new(&marker_id, i64::MAX).tag("workflow:marker", "inflight"))
        .await
        .map_err(|e| inflight_transient(&marker_id, e))?;
    Ok(Inflight::Started(marker_id))
}

fn inflight_transient(marker_id: &str, error: ClientError) -> ClientError {
    if error.is_ambiguous_reply() {
        return error;
    }
    ClientError::Transient(format!("in-flight marker {marker_id}: {error}"))
}

async fn end_inflight(transport: &Arc<Transport>, marker: Option<String>) {
    if let Some(marker_id) = marker {
        if let Err(e) = PromiseClient::new(transport.clone())
            .resolve_empty(&marker_id)
            .await
        {
            if is_transport_detail(&e) {
                tracing::debug!(marker_id = %marker_id, error = %e, "failed to resolve in-flight marker");
            } else {
                tracing::warn!(marker_id = %marker_id, error = %e, "failed to resolve in-flight marker");
            }
        }
    }
}

// ─── handle_task ─────────────────────────────────────────────────────────────

/// A lost lease means another worker owns the task now, so the attempt is
/// abandoned: nothing is settled or released and no retry is spent.
#[allow(clippy::too_many_arguments)]
async fn handle_task(
    registry: Arc<Registry>,
    transport: Arc<Transport>,
    task_id: &str,
    version: i32,
    pid: &str,
    ttl: i64,
    heartbeat: Arc<Heartbeat>,
    deps: Arc<DependencyMap>,
    admission_gate: Option<Arc<AdmissionGate>>,
    sequencer: Arc<ChildIdSequencer>,
    events: Option<Arc<EventRuntime>>,
    retry_accounting: Arc<RetryAccounting>,
) -> Result<()> {
    if let Some(gate) = &admission_gate {
        if gate.is_stopping().await {
            tracing::debug!(task_id = %task_id, "worker stopping; leaving delivery unexecuted");
            return Ok(());
        }
    }
    let failures = registry.failures.clone();
    let loss_heartbeat = heartbeat.clone();
    let loss_sequencer = sequencer.clone();
    let attempt = run_attempt(
        registry,
        transport,
        task_id,
        version,
        pid,
        ttl,
        heartbeat,
        deps,
        admission_gate,
        sequencer,
        events,
        retry_accounting,
    );
    match durable_nats_tracing::operation("process task", Box::pin(attempt)).await {
        Err(ClientError::LeaseLost(lease)) => {
            failures.forget(task_id);
            loss_heartbeat
                .mark_ownership_lost(&lease.task_id, lease.version, Some(&loss_sequencer))
                .await;
            Ok(())
        }
        other => other,
    }
}

async fn discover_late_lease_loss(cancellation: &RunCancellation, error: &ClientError) {
    if matches!(error, ClientError::LeaseLost(_)) {
        cancellation.discover_late().await;
        if cancellation.is_canceled() {
            cancellation.wait_for_ack().await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_attempt(
    registry: Arc<Registry>,
    transport: Arc<Transport>,
    task_id: &str,
    version: i32,
    pid: &str,
    ttl: i64,
    heartbeat: Arc<Heartbeat>,
    deps: Arc<DependencyMap>,
    admission_gate: Option<Arc<AdmissionGate>>,
    sequencer: Arc<ChildIdSequencer>,
    events: Option<Arc<EventRuntime>>,
    retry_accounting: Arc<RetryAccounting>,
) -> Result<()> {
    let failures = registry.failures.clone();
    let declaration = match registry.declaration() {
        Ok(declaration) => declaration,
        Err(reason) => {
            return Err(ClientError::Terminal(format!(
                "invalid worker declaration: {reason}"
            )))
        }
    };
    // A worker with no versioned registration keeps the legacy acquire shape.
    let declaration = if declaration.iter().any(|pair| pair.version.is_some()) {
        declaration
    } else {
        Vec::new()
    };

    // 0. Leave the task alone when this worker cannot run its function, so a
    // worker in the group that can is not locked out by an unusable lease.
    // When the promise cannot be read the task is left for the server's retry.
    match PromiseClient::new(transport.clone()).get(task_id).await {
        Ok(promise) => {
            let fn_name = function_name(&promise);
            let version = function_version(&promise);
            if registry.get_versioned(&fn_name, version).is_none() {
                tracing::debug!(task_id = %task_id, fn_name = %fn_name, version = ?version, "function not registered here; ignoring task");
                return Ok(());
            }
        }
        Err(e) if e.is_ambiguous_reply() => {
            tracing::error!(task_id = %task_id, error = %e, "unrecognized task promise reply; leaving task for reconciliation");
            return Err(e);
        }
        Err(error) if error.is_protection_error() => {
            park_protection_failure(&transport, task_id, &error);
            failures.forget(task_id);
        }
        Err(e) => {
            if is_transport_detail(&e) {
                tracing::debug!(task_id = %task_id, error = %e, "cannot read task promise; leaving task for retry");
            } else {
                tracing::warn!(task_id = %task_id, error = %e, "cannot read task promise; leaving task for retry");
            }
            return Ok(());
        }
    }

    // 1. Acquire the task (claim the lease). The read guard is held across the
    // acquisition so shutdown cannot begin between the stopping check and the
    // lease becoming owned by this worker.
    let lease_admission = match admission_gate.as_ref() {
        Some(gate) => match gate.admit_lease().await {
            Some(admission) => Some(admission),
            None => {
                tracing::debug!(task_id = %task_id, "worker stopping; leaving task for another worker");
                return Ok(());
            }
        },
        None => None,
    };
    let (task, promise) = match task_acquire_with_declaration(
        &transport,
        task_id,
        version,
        pid,
        ttl,
        &declaration,
    )
    .await
    {
        Ok(acquired) => acquired,
        Err(error) if error.is_version_mismatch() => {
            if registry.log_version_mismatch_once(task_id, version) {
                tracing::debug!(
                    task_id = %task_id,
                    version,
                    "task requires a function version this worker does not serve; leaving it pending"
                );
            }
            return Ok(());
        }
        Err(ClientError::ServerError { code, message }) if code == 404 || code == 409 => {
            // The task moved to another worker or no longer exists. A count
            // held for the old delivery must not spend budget on a later one.
            failures.forget(task_id);
            if code == 409 {
                // No handler ran for this delivery, so only an attempt this
                // process still renews at the refused version is abandoned.
                heartbeat.mark_ownership_lost(task_id, version, None).await;
            }
            tracing::debug!(task_id = %task_id, status = code, "task already acquired or not found; cleared local application failure count");
            return Err(ClientError::ServerError { code, message });
        }
        Err(error) => return Err(error),
    };
    let _admitted = lease_admission.map(LeaseAdmission::commit);
    let acquired_version = task.version;
    tracing::debug!(task_id = %task.id, promise_id = %promise.id, version = %acquired_version, "task acquired");

    let attempt_events = events.as_ref().map(|runtime| {
        Arc::new(AttemptEvents::start(
            runtime.clone(),
            task_id,
            version,
            acquired_version,
        ))
    });

    // 2. Start heartbeat and the cancellation observer for the acquired task.
    let cancellation = RunCancellation::new(
        task_id,
        pid,
        acquired_version,
        transport.clone(),
        heartbeat.cleanup_timeout(),
    );
    heartbeat
        .start_with_cancellation(
            task_id.to_owned(),
            acquired_version,
            sequencer.clone(),
            cancellation.clone(),
        )
        .await;

    let result = run_admitted_attempt(AdmittedRun {
        registry,
        transport,
        task_id: task_id.to_owned(),
        acquired_version,
        heartbeat,
        deps,
        sequencer,
        failures,
        events: attempt_events.clone(),
        promise,
        task,
        retry_accounting,
        cancellation,
    })
    .await;

    if let Some(attempt) = &attempt_events {
        if matches!(&result, Err(ClientError::LeaseLost(_))) {
            attempt.set_outcome(HandlerOutcome::LostOwnership);
        }
    }
    result
}

struct AdmittedRun {
    registry: Arc<Registry>,
    transport: Arc<Transport>,
    task_id: String,
    acquired_version: i32,
    heartbeat: Arc<Heartbeat>,
    deps: Arc<DependencyMap>,
    sequencer: Arc<ChildIdSequencer>,
    failures: FailureLedger,
    events: Option<Arc<AttemptEvents>>,
    promise: DurablePromise,
    task: Task,
    retry_accounting: Arc<RetryAccounting>,
    cancellation: RunCancellation,
}

#[allow(clippy::too_many_arguments)]
async fn run_admitted_attempt(run: AdmittedRun) -> Result<()> {
    let AdmittedRun {
        registry,
        transport,
        task_id,
        acquired_version,
        heartbeat,
        deps,
        sequencer,
        failures,
        events,
        promise,
        task,
        retry_accounting,
        cancellation,
    } = run;
    let task_id = task_id.as_str();
    let effect_tracker = EffectTracker::default();
    let detached = promise.tags.get("workflow:scope").map(String::as_str) == Some("global");

    // 3. Look up the registered function name.
    //
    // `workflow:fn` holds the logical function name when `workflow:target` is a
    // routing URL (e.g. `nats://workers.my-group`). Fall back to `workflow:target`
    // for backwards-compatibility with callers that set the function name directly
    // on that tag, and finally to the promise ID.
    let fn_name = function_name(&promise);

    let version = function_version(&promise);
    let registration = match registry.registration(&fn_name, version) {
        Some(entry) => entry,
        None => {
            tracing::warn!(fn_name = %fn_name, "no registered function for target");
            // Nothing will run or settle this acquisition, so renewing its
            // lease would only keep the task from a worker that has the function.
            heartbeat.stop_version(task_id, acquired_version).await;
            return Err(ClientError::ServerError {
                code: 404,
                message: format!("no function registered for target: {fn_name}"),
            });
        }
    };

    let f = registration.f.as_ref();
    let policy = &registration.options.retry_policy;

    // 4. Every acquire bumps the task version, including resumes and
    // infrastructure releases. Run-wide mode uses the engine-retained
    // application count; the fallback uses only failures this process saw.
    let retry_scope = retry_accounting.resolve(&transport, true).await;
    let policy_id = match policy.resolve_policy_id() {
        Ok(policy_id) => policy_id,
        Err(reason) => {
            heartbeat.stop_version(task_id, acquired_version).await;
            return Err(ClientError::Terminal(format!(
                "invalid retry policy id: {reason}"
            )));
        }
    };
    let retained =
        FailedAttempts::new(u32::try_from(task.attempt_count.unwrap_or(0)).unwrap_or(u32::MAX));
    if retry_scope.is_run_wide() {
        if let Some(retained_policy) = task.policy_id.as_ref() {
            if retained_policy != &policy_id {
                let error = ClientError::RetryPolicyMismatch {
                    task_id: task_id.to_owned(),
                    version: acquired_version,
                    expected_policy_id: Some(retained_policy.to_string()),
                    provided_policy_id: Some(policy_id.to_string()),
                };
                tracing::error!(%error, "retry policy mismatch before execution; rejecting");
                heartbeat.stop_version(task_id, acquired_version).await;
                fulfill_rejection(
                    &transport,
                    task_id,
                    acquired_version,
                    retry_policy_mismatch_value(&error),
                )
                .await?;
                failures.forget(task_id);
                if let Some(events) = &events {
                    events.set_outcome(HandlerOutcome::Failed);
                }
                return Ok(());
            }
        }
        if !policy.may_execute(retained) {
            tracing::warn!(
                task_id = %task_id,
                retained = retained.count(),
                max = policy.max_attempts,
                "retry budget already exhausted before execution; rejecting"
            );
            heartbeat.stop_version(task_id, acquired_version).await;
            fulfill_rejection(
                &transport,
                task_id,
                acquired_version,
                retry_exhausted_value(retained, policy),
            )
            .await?;
            failures.forget(task_id);
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Failed);
            }
            return Ok(());
        }
        failures.set(task_id, retained);
    }
    let attempt = if retry_scope.is_run_wide() {
        retained.count()
    } else {
        failures.failed_attempts(task_id).count()
    };

    // 5. A function registered as not idempotent leaves an in-flight marker so
    // an attempt that dies mid-run is reported as interrupted, not run again.
    let marker = if registry.is_idempotent_versioned(&fn_name, version) {
        None
    } else {
        match begin_inflight(&transport, task_id).await {
            Ok(Inflight::Started(marker_id)) => Some(marker_id),
            Ok(Inflight::Interrupted(marker_id)) => {
                heartbeat.stop_version(task_id, acquired_version).await;
                tracing::warn!(task_id = %task_id, fn_name = %fn_name, "previous attempt was interrupted; rejecting without running");
                if fulfill_rejection(&transport, task_id, acquired_version, interrupted_value())
                    .await?
                {
                    end_inflight(&transport, Some(marker_id)).await;
                }
                if let Some(events) = &events {
                    events.set_outcome(HandlerOutcome::Failed);
                }
                return Ok(());
            }
            Err(e) => {
                heartbeat.stop_version(task_id, acquired_version).await;
                if e.is_ambiguous_reply() {
                    tracing::error!(task_id = %task_id, error = %e, "unrecognized in-flight marker reply; leaving task for reconciliation");
                    return Err(e);
                }
                if is_transport_detail(&e) {
                    tracing::debug!(task_id = %task_id, error = %e, "in-flight marker failed; releasing task");
                } else {
                    tracing::warn!(task_id = %task_id, error = %e, "in-flight marker failed; releasing task");
                }
                if let Some(events) = &events {
                    events.set_outcome(HandlerOutcome::Released);
                }
                task_release(&transport, task_id, acquired_version).await?;
                return Ok(());
            }
        }
    };

    // 6. Pre-load the journal for replay.
    let cache = Arc::new(EffectsCache::new());
    let engine = DurableEngine::new(transport.clone());
    let loaded = durable_nats_tracing::operation("load journal", async {
        if registration.options.application_checkpoints {
            engine.load_checkpoint_cache(task_id, &cache).await
        } else {
            engine.load_cache(task_id, &cache).await
        }
    })
    .await;
    if let Err(e) = loaded {
        heartbeat.stop_version(task_id, acquired_version).await;
        if e.is_ambiguous_reply() {
            tracing::error!(task_id = %task_id, error = %e, "unrecognized journal reply; leaving task for reconciliation");
            return Err(e);
        }
        end_inflight(&transport, marker).await;
        if is_transport_detail(&e) {
            tracing::debug!(task_id = %task_id, error = %e, "journal load failed; releasing task");
        } else {
            tracing::warn!(task_id = %task_id, error = %e, "journal load failed; releasing task");
        }
        if let Some(events) = &events {
            events.set_outcome(HandlerOutcome::Released);
        }
        task_release(&transport, task_id, acquired_version).await?;
        return Ok(());
    }

    // 7. Resolve the actual root run before any provider identity is used.
    // Legacy children only carry their immediate parent, so ancestry is
    // verified from stored tags. An indeterminate chain is not executed.
    let run_id = match resolve_run_id(&transport, task_id, &promise).await {
        Ok(run_id) => run_id,
        Err(ResolveRunError::Reply(error)) => {
            heartbeat.stop_version(task_id, acquired_version).await;
            tracing::error!(task_id = %task_id, error = %error, "unrecognized run ancestry reply; leaving task for reconciliation");
            return Err(error);
        }
        Err(ResolveRunError::Indeterminate(error)) => {
            heartbeat.stop_version(task_id, acquired_version).await;
            end_inflight(&transport, marker).await;
            tracing::error!(
                task_id = %task_id,
                error = %error,
                "root run identity is indeterminate; leaving task unexecuted"
            );
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Released);
            }
            task_release(&transport, task_id, acquired_version).await?;
            return Err(ClientError::Transient(error.to_string()));
        }
    };

    // 8. Build context.
    let ctx = Context::with_registry(
        task_id.to_owned(),
        acquired_version,
        attempt,
        cache.clone(),
        sequencer.clone(),
        registry.clone(),
        transport.clone(),
        deps,
    )
    .with_effect_tracker(effect_tracker.clone())
    .with_heartbeat(Some(heartbeat.clone()))
    .with_cancellation(cancellation.clone())
    .with_retry_attempt_scope(retry_scope)
    .with_run_id(run_id)
    .with_operational_events(events.clone())
    .with_worker_target(
        promise
            .tags
            .get("workflow:target")
            .filter(|t| t.starts_with("nats://"))
            .cloned(),
    );

    let args = match task_args(&transport, &promise) {
        Ok(args) => args,
        Err(e) => {
            heartbeat.stop_version(task_id, acquired_version).await;
            if e.is_protection_error() {
                if matches!(e, ClientError::KeyNotFound { .. }) {
                    end_inflight(&transport, marker).await;
                }
                park_protection_failure(&transport, task_id, &e);
                failures.forget(task_id);
                if let Some(events) = &events {
                    events.set_outcome(HandlerOutcome::Abandoned);
                }
                return Ok(());
            }
            #[cfg(feature = "payload-protection")]
            let message = if transport.codec().is_protected() {
                "failed to decode param".to_owned()
            } else {
                e.to_string()
            };
            #[cfg(not(feature = "payload-protection"))]
            let message = e.to_string();
            let settled = fulfill_rejection(
                &transport,
                task_id,
                acquired_version,
                Value {
                    headers: Some(HashMap::from([
                        (
                            crate::durable::ERROR_HEADER.to_owned(),
                            "decode_failed".to_owned(),
                        ),
                        ("workflow:decode_field".to_owned(), "param".to_owned()),
                    ])),
                    data: Some(message),
                },
            )
            .await?;
            if settled {
                end_inflight(&transport, marker).await;
            }
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Failed);
            }
            return Ok(());
        }
    };

    // 9. Execute the function.
    let result = f(ctx, args).await;
    let result = ensure_journal_consumed(result, task_id, &cache, &sequencer).await;
    if let Some(events) = &events {
        if matches!(&result, Err(ClientError::Nondeterminism { .. })) {
            events.mark_replay_diverged();
        }
    }

    // 10. Stop heartbeat before deciding outcome.
    heartbeat.stop_version(task_id, acquired_version).await;

    if cancellation.is_canceled() {
        cancellation.wait_for_ack().await;
    }

    // 11. Handle the outcome.
    if sequencer.ambiguous() {
        failures.forget(task_id);
        tracing::error!(
            task_id = %task_id,
            "unrecognized reply during the attempt; leaving task for reconciliation"
        );
        return Ok(());
    }
    if sequencer.ownership_lost() {
        failures.forget(task_id);
        if let Some(events) = &events {
            events.set_outcome(HandlerOutcome::LostOwnership);
        }
        return Ok(());
    }
    match result {
        Err(lost @ ClientError::LeaseLost(_)) => {
            return Err(lost);
        }
        Err(ClientError::RunCanceled { .. }) | Err(ClientError::ParentCanceled { .. }) => {
            cancellation.wait_for_ack().await;
            failures.forget(task_id);
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::LostOwnership);
            }
            return Ok(());
        }
        result if attempt_aborted(&result, &sequencer) => {
            tracing::debug!(task_id = %task_id, "a call failed on the server or the network; releasing task without consuming a retry");
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Released);
            }
            task_release(&transport, task_id, acquired_version).await?;
        }
        Ok(value) => {
            let settled = match fulfill_resolved(&transport, task_id, acquired_version, value).await
            {
                Ok(settled) => settled,
                Err(error) => {
                    discover_late_lease_loss(&cancellation, &error).await;
                    return Err(error);
                }
            };
            if settled {
                end_inflight(&transport, marker).await;
            }
            failures.forget(task_id);
            if let Some(events) = &events {
                events.set_outcome(if settled {
                    HandlerOutcome::Completed
                } else {
                    HandlerOutcome::Failed
                });
            }
            if settled {
                tracing::debug!(task_id = %task_id, "task fulfilled (resolved)");
            }
        }
        Err(ClientError::NetworkError(ref e)) if e.to_string().contains("task suspended") => {
            // The context suspended the task, not a failure, do nothing more.
            end_inflight(&transport, marker).await;
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Suspended);
                events.commit_suspension();
            }
            tracing::debug!(task_id = %task_id, "task suspended");
        }
        Err(ClientError::Nondeterminism {
            ref child_id,
            ref expected,
            ref found,
        }) => {
            tracing::error!(
                task_id = %task_id,
                child_id = %child_id,
                expected = %expected,
                found = %found,
                "nondeterminism detected; releasing task without consuming a retry"
            );
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Released);
            }
            task_release(&transport, task_id, acquired_version).await?;
        }
        Err(ClientError::Transient(ref reason)) => {
            tracing::debug!(task_id = %task_id, reason = %reason, "transient error; releasing task without consuming a retry");
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Released);
            }
            task_release(&transport, task_id, acquired_version).await?;
        }
        Err(error @ ClientError::PayloadTooLarge { .. }) => {
            tracing::error!(
                task_id = %task_id,
                error = %error,
                "payload too large; rejecting without retry"
            );
            let value = error
                .payload_too_large_failure_value()
                .unwrap_or_else(|| Value {
                    headers: None,
                    data: Some(error.to_string()),
                });
            let settled = fulfill_rejection(&transport, task_id, acquired_version, value).await?;
            if settled {
                end_inflight(&transport, marker).await;
            }
            failures.forget(task_id);
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Failed);
            }
        }
        Err(ClientError::Terminal(reason)) => {
            if application_error_logging_enabled(&transport) {
                tracing::warn!(task_id = %task_id, reason = %reason, "terminal failure; rejecting without retry");
            } else {
                tracing::warn!(task_id = %task_id, "terminal failure; rejecting without retry");
            }
            let err_value = Value {
                headers: None,
                data: Some(reason),
            };
            let settled = fulfill_rejection_or_redacted(
                &transport,
                task_id,
                acquired_version,
                err_value,
                detached,
            )
            .await?;
            if settled {
                end_inflight(&transport, marker).await;
            }
            failures.forget(task_id);
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Failed);
            }
        }
        Err(error) if error.is_protection_error() => {
            if matches!(error, ClientError::KeyNotFound { .. }) && !effect_tracker.started() {
                end_inflight(&transport, marker).await;
            }
            park_protection_failure(&transport, task_id, &error);
            failures.forget(task_id);
            if let Some(events) = &events {
                events.set_outcome(HandlerOutcome::Abandoned);
            }
        }
        Err(e) => {
            let failed = if retry_scope.is_run_wide() {
                retained.next()
            } else {
                // Charge the application failure before releasing. The release
                // may fail or race a redelivery, and the budget must still
                // reflect the failure this worker observed. A lost lease
                // clears it again.
                failures.record_failure(task_id)
            };
            if policy.retries_after(failed) {
                end_inflight(&transport, marker).await;
                let delay = policy.delay_after(failed);
                if retry_scope.is_run_wide() {
                    failures.set(task_id, failed);
                    let decision = TaskRetryDecision::new(
                        policy_id.clone(),
                        classify_retry_failure(&e),
                        retry_after_ms(delay),
                    )
                    .map_err(|reason| {
                        ClientError::Terminal(format!("invalid retry decision: {reason}"))
                    })?;
                    if application_error_logging_enabled(&transport) {
                        tracing::warn!(
                            task_id = %task_id,
                            failed = failed.count(),
                            max = policy.max_attempts,
                            error = %e,
                            retry_after_ms = decision.retry_after,
                            "task function failed, committing run-wide retry"
                        );
                    } else {
                        tracing::warn!(
                            task_id = %task_id,
                            failed = failed.count(),
                            max = policy.max_attempts,
                            retry_after_ms = decision.retry_after,
                            "task function failed, committing run-wide retry"
                        );
                    }
                    if let Some(events) = &events {
                        events.set_outcome(HandlerOutcome::Released);
                    }
                    match task_release_with_retry(
                        &transport,
                        task_id,
                        acquired_version,
                        Some(decision),
                    )
                    .await
                    {
                        Ok(()) => {}
                        Err(error @ ClientError::RetryPolicyMismatch { .. }) => {
                            tracing::error!(%error, "retry policy mismatch on release; rejecting");
                            fulfill_rejection(
                                &transport,
                                task_id,
                                acquired_version,
                                retry_policy_mismatch_value(&error),
                            )
                            .await?;
                            failures.forget(task_id);
                            if let Some(events) = &events {
                                events.set_outcome(HandlerOutcome::Failed);
                            }
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    if application_error_logging_enabled(&transport) {
                        tracing::warn!(
                            task_id = %task_id,
                            failed = failed.count(),
                            max = policy.max_attempts,
                            error = %e,
                            "task function failed, releasing for retry"
                        );
                    } else {
                        tracing::warn!(
                            task_id = %task_id,
                            failed = failed.count(),
                            max = policy.max_attempts,
                            "task function failed, releasing for retry"
                        );
                    }
                    if !delay.is_zero() {
                        let _timer = counters::sleep();
                        tokio::time::sleep(delay).await;
                    }
                    if let Some(events) = &events {
                        events.set_outcome(HandlerOutcome::Released);
                    }
                    task_release(&transport, task_id, acquired_version).await?;
                }
            } else {
                if application_error_logging_enabled(&transport) {
                    tracing::warn!(task_id = %task_id, error = %e, "task function failed (no retries left); rejecting");
                } else {
                    tracing::warn!(task_id = %task_id, "task function failed (no retries left); rejecting");
                }
                let err_value = Value {
                    headers: None,
                    data: Some(e.to_string()),
                };
                let settled = fulfill_rejection_or_redacted(
                    &transport,
                    task_id,
                    acquired_version,
                    err_value,
                    detached,
                )
                .await?;
                if settled {
                    end_inflight(&transport, marker).await;
                }
                failures.forget(task_id);
                if let Some(events) = &events {
                    events.set_outcome(HandlerOutcome::Failed);
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod readiness_contract_tests {
    use super::*;
    use crate::local_network::LocalNetwork;
    use crate::wire::{ResponseEnvelope, ResponseHead, VERSION};

    fn connected_probe() -> DeliveryProbe {
        Arc::new(|| NetworkConnectionState::Connected)
    }

    fn reply(status: i32) -> Result<ResponseEnvelope> {
        Err(ClientError::ServerError {
            code: status,
            message: "scripted".to_owned(),
        })
    }

    #[test]
    fn reply_classes_decide_request_reachability() {
        let ok = Ok(ResponseEnvelope {
            kind: "promise.get".to_owned(),
            head: ResponseHead {
                corr_id: "corr".to_owned(),
                status: 200,
                version: VERSION.to_owned(),
            },
            data: serde_json::json!({}),
        });
        assert!(reply_reached_engine(&ok));

        for status in [200, 400, 404, 409, 422] {
            assert!(reply_reached_engine(&reply(status)), "status {status}");
        }
        for status in [0, 401, 403, 408, 429, 500, 503] {
            assert!(!reply_reached_engine(&reply(status)), "status {status}");
        }
        assert!(!reply_reached_engine(&Err(ClientError::NetworkError(
            anyhow::anyhow!("transport")
        ))));
        assert!(!reply_reached_engine(&Err(ClientError::RequestTimeout {
            millis: 1
        })));
        assert!(!reply_reached_engine(&Err(ClientError::AwaitTimeout)));
        let payload_refusal = |kind| {
            Err(ClientError::PayloadTooLarge {
                operation: "promise.create".to_owned(),
                observed: Some(11),
                limit: 10,
                kind,
                status: 400,
            })
        };
        assert!(!reply_reached_engine(&payload_refusal(
            crate::error::PayloadLimitKind::Transport
        )));
        assert!(reply_reached_engine(&payload_refusal(
            crate::error::PayloadLimitKind::State
        )));
    }

    #[test]
    fn readiness_uses_the_documented_precedence() {
        let tracker = ReadinessTracker::default();
        assert_eq!(tracker.snapshot(), WorkerReadiness::Startup);

        let generation = tracker.start_run();
        assert_eq!(tracker.snapshot(), WorkerReadiness::Startup);

        tracker.mark_subscribed(connected_probe());
        assert_eq!(tracker.snapshot(), WorkerReadiness::Startup);

        tracker.record_request_result(generation, true, RequestOperation::PromiseGet, None);
        assert_eq!(tracker.snapshot(), WorkerReadiness::Healthy);

        tracker.record_request_result(
            generation,
            false,
            RequestOperation::PromiseGet,
            Some(RequestFailureReason::Other),
        );
        assert_eq!(
            tracker.snapshot(),
            WorkerReadiness::Degraded {
                transport: WorkerTransport::Request
            }
        );

        tracker.set_subscription_active(false);
        assert_eq!(
            tracker.snapshot(),
            WorkerReadiness::Degraded {
                transport: WorkerTransport::Delivery
            }
        );

        tracker.active_attempts.store(2, Ordering::SeqCst);
        tracker.request_stop();
        assert_eq!(tracker.snapshot(), WorkerReadiness::Draining { active: 2 });

        tracker.close(WorkerClosedReason::ConnectionClosed);
        assert_eq!(
            tracker.snapshot(),
            WorkerReadiness::Closed {
                reason: WorkerClosedReason::ConnectionClosed
            }
        );
    }

    #[test]
    fn probe_guard_allows_one_probe_and_resets_on_cancel() {
        let tracker = ReadinessTracker::default();
        tracker.start_run();
        assert!(tracker.try_begin_probe());
        assert!(!tracker.try_begin_probe());
        tracker.cancel_probe();
        assert!(tracker.try_begin_probe());
        tracker.cancel_probe();
        tracker.request_stop();
        assert!(!tracker.try_begin_probe());
    }

    #[test]
    fn probe_results_after_stop_do_not_change_request_availability() {
        let tracker = ReadinessTracker::default();
        let generation = tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.record_request_result(generation, true, RequestOperation::PromiseGet, None);
        tracker.request_stop();
        tracker.finish_probe(generation, false, Some(RequestFailureReason::Other));
        assert!(tracker.request_available.load(Ordering::SeqCst));

        let tracker = ReadinessTracker::default();
        let generation = tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.record_request_result(generation, true, RequestOperation::PromiseGet, None);
        tracker.close(WorkerClosedReason::ConnectionClosed);
        tracker.finish_probe(generation, false, Some(RequestFailureReason::Other));
        assert!(tracker.request_available.load(Ordering::SeqCst));
        assert!(!tracker.try_begin_probe());
    }

    #[test]
    fn probe_result_does_not_create_the_first_request_result() {
        let tracker = ReadinessTracker::default();
        let generation = tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.finish_probe(generation, true, None);
        assert_eq!(tracker.snapshot(), WorkerReadiness::Startup);

        tracker.record_request_result(generation, true, RequestOperation::PromiseGet, None);
        assert_eq!(tracker.snapshot(), WorkerReadiness::Healthy);
        tracker.finish_probe(generation, false, Some(RequestFailureReason::Other));
        assert_eq!(
            tracker.snapshot(),
            WorkerReadiness::Degraded {
                transport: WorkerTransport::Request
            }
        );
    }

    #[test]
    fn stale_generation_results_are_ignored() {
        let tracker = ReadinessTracker::default();
        let first = tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.record_request_result(first, true, RequestOperation::PromiseGet, None);
        assert_eq!(tracker.snapshot(), WorkerReadiness::Healthy);

        let second = tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.record_request_result(
            first,
            false,
            RequestOperation::PromiseGet,
            Some(RequestFailureReason::Other),
        );
        assert_eq!(tracker.snapshot(), WorkerReadiness::Startup);
        tracker.record_request_result(second, true, RequestOperation::PromiseGet, None);
        assert_eq!(tracker.snapshot(), WorkerReadiness::Healthy);
    }

    #[test]
    fn stale_probe_results_are_ignored() {
        let tracker = ReadinessTracker::default();
        let first = tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.record_request_result(first, true, RequestOperation::PromiseGet, None);

        let second = tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.record_request_result(second, true, RequestOperation::PromiseGet, None);
        tracker.finish_probe(first, false, Some(RequestFailureReason::Other));
        assert!(tracker.request_available.load(Ordering::SeqCst));
    }

    #[test]
    fn reconnect_backoff_is_bounded() {
        let delays: Vec<u64> = (0..9)
            .map(|attempt| reconnect_delay(attempt).as_millis() as u64)
            .collect();
        assert_eq!(
            delays,
            vec![250, 500, 1_000, 2_000, 4_000, 5_000, 5_000, 5_000, 5_000]
        );
    }

    #[derive(Clone, Default)]
    struct ReconnectLog(Arc<StdMutex<Vec<u8>>>);

    struct ReconnectLogWriter(Arc<StdMutex<Vec<u8>>>);

    impl std::io::Write for ReconnectLogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ReconnectLog {
        type Writer = ReconnectLogWriter;

        fn make_writer(&'a self) -> Self::Writer {
            ReconnectLogWriter(self.0.clone())
        }
    }

    impl ReconnectLog {
        fn capture<R>(&self, f: impl FnOnce() -> R) -> R {
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_target(false)
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(self.clone())
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                warn_ownership_lost_once(&StdMutex::new(HashSet::new()), "reconnect-warm-up", 0);
                std::thread::sleep(Duration::from_millis(5));
                tracing::callsite::rebuild_interest_cache();
                self.0.lock().unwrap().clear();
                f()
            })
        }

        fn contents(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    struct FakeReconnectTransport {
        state: NetworkConnectionState,
        waits_for_connection: bool,
        failures_remaining: usize,
        attempts: Arc<StdMutex<Vec<tokio::time::Instant>>>,
    }

    #[async_trait::async_trait]
    impl ReconnectTransport for FakeReconnectTransport {
        fn connection_state(&self) -> NetworkConnectionState {
            self.state
        }

        fn waits_for_connection(&self) -> bool {
            self.waits_for_connection
        }

        async fn resubscribe(&mut self) -> Result<DeliveryStream> {
            self.attempts
                .lock()
                .unwrap()
                .push(tokio::time::Instant::now());
            if self.failures_remaining > 0 {
                self.failures_remaining = self.failures_remaining.saturating_sub(1);
                return Err(ClientError::NetworkError(anyhow::anyhow!("secret-token")));
            }
            Ok(Box::pin(futures::stream::empty()))
        }
    }

    fn reconnect_test_worker(tracker: Arc<ReadinessTracker>) -> Worker {
        let transport = Arc::new(Transport::new(
            Arc::new(LocalNetwork::new()),
            "reconnect-test",
        ));
        Worker::new(
            WorkerConfig::new("nats://unused", "reconnect-test", "pid", 1_000),
            Registry::new(),
            transport,
            Arc::new(DependencyMap::new()),
        )
        .with_readiness_tracker(tracker)
    }

    #[test]
    fn reconnect_jitter_stays_within_half_to_full_across_three_seeds() {
        use rand::{rngs::StdRng, SeedableRng};

        let mut values = std::collections::BTreeSet::new();
        for seed in 1..=3 {
            let mut rng = StdRng::seed_from_u64(seed);
            for attempt in 0..6 {
                let base = reconnect_delay(attempt);
                let delay = jitter_half_to_full(base, &mut rng);
                assert!(
                    delay >= base / 2 && delay <= base,
                    "seed {seed} attempt {attempt}: {delay:?}"
                );
                values.insert(delay.as_millis());
            }
        }
        assert!(values.len() >= 3, "{values:?}");
    }

    #[test]
    fn probe_jitter_spans_one_to_two_cadences_across_three_seeds() {
        use rand::{rngs::StdRng, SeedableRng};

        let mut values = std::collections::BTreeSet::new();
        for seed in 1..=3 {
            let cadence = Duration::from_secs(1);
            let delay = jitter_full_to_double(cadence, &mut StdRng::seed_from_u64(seed));
            assert!(
                (1_000..2_000).contains(&delay.as_millis()),
                "seed {seed}: {delay:?}"
            );
            values.insert(delay.as_millis());
        }
        assert!(values.len() >= 2, "{values:?}");
    }

    #[test]
    fn outage_counts_use_the_bounded_operation_vocabulary() {
        let mut state = OutageState::new(
            RequestOperation::TaskHeartbeat,
            RequestFailureReason::Timeout,
            false,
        );
        let operations = [
            RequestOperation::PromiseCreate,
            RequestOperation::PromiseGet,
            RequestOperation::PromiseRegisterListener,
            RequestOperation::PromiseSearch,
            RequestOperation::PromiseSettle,
            RequestOperation::TaskAcquire,
            RequestOperation::TaskFulfill,
            RequestOperation::TaskHeartbeat,
            RequestOperation::TaskRelease,
            RequestOperation::TaskSuspend,
            RequestOperation::ScheduleCreate,
            RequestOperation::ScheduleGet,
            RequestOperation::ScheduleDelete,
            RequestOperation::EngineInfo,
            RequestOperation::Subscribe,
            RequestOperation::Other,
        ];
        for operation in operations {
            state.record(operation, RequestFailureReason::Other);
        }
        assert_eq!(state.failures.len(), operations.len());
        assert!(state.failure_summary().contains("task.heartbeat:2"));
        assert!(state.failure_summary().contains("other:1"));
    }

    #[test]
    fn starting_a_worker_resets_outage_state() {
        let tracker = ReadinessTracker::default();
        let generation = tracker.start_run();
        tracker.record_request_result(
            generation,
            false,
            RequestOperation::TaskHeartbeat,
            Some(RequestFailureReason::Timeout),
        );
        assert!(tracker.request_outage.lock().unwrap().is_some());
        tracker.begin_delivery_outage(RequestFailureReason::Disconnected);
        assert!(tracker.delivery_outage.lock().unwrap().is_some());

        tracker.start_run();
        assert!(tracker.request_outage.lock().unwrap().is_none());
        assert!(tracker.delivery_outage.lock().unwrap().is_none());
    }

    #[test]
    fn transport_detail_excludes_application_and_ambiguous_errors() {
        assert!(is_transport_detail(&ClientError::NetworkError(
            anyhow::anyhow!("connection closed")
        )));
        assert!(is_transport_detail(&ClientError::Transient(
            "temporary".to_owned()
        )));
        assert!(!is_transport_detail(&ClientError::Terminal(
            "terminal".to_owned()
        )));
        assert!(!is_transport_detail(&ClientError::ServerError {
            code: 400,
            message: "bad request".to_owned()
        }));
        assert!(!is_transport_detail(&ClientError::MalformedReply(
            serde_json::from_str::<serde_json::Value>("{{").unwrap_err()
        )));
    }

    #[test]
    fn next_actions_use_the_bounded_vocabulary() {
        assert_eq!(
            request_next_action(RequestOperation::TaskHeartbeat),
            "keep lease renewal on the TTL cadence"
        );
        for operation in [
            RequestOperation::TaskAcquire,
            RequestOperation::TaskFulfill,
            RequestOperation::TaskRelease,
            RequestOperation::TaskSuspend,
            RequestOperation::PromiseCreate,
            RequestOperation::PromiseSettle,
        ] {
            assert_eq!(
                request_next_action(operation),
                "leave work for lease expiry and redelivery"
            );
        }
        assert_eq!(
            request_next_action(RequestOperation::Other),
            "continue bounded recovery without spending function retries"
        );
    }

    #[test]
    fn stale_recovery_does_not_clear_the_current_outage() {
        let tracker = ReadinessTracker::default();
        let first = tracker.start_run();
        tracker.record_request_result(
            first,
            false,
            RequestOperation::TaskHeartbeat,
            Some(RequestFailureReason::Timeout),
        );
        let second = tracker.start_run();
        tracker.record_request_result(
            second,
            false,
            RequestOperation::TaskHeartbeat,
            Some(RequestFailureReason::Timeout),
        );
        tracker.recover_request(first);
        assert!(tracker.request_outage.lock().unwrap().is_some());
    }

    #[test]
    fn delivery_resubscribe_is_bounded_jittered_and_logged_once() {
        let buffer = ReconnectLog::default();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let attempts = Arc::new(StdMutex::new(Vec::new()));
        let tracker = Arc::new(ReadinessTracker::default());
        let worker = reconnect_test_worker(tracker.clone());
        let mut transport = FakeReconnectTransport {
            state: NetworkConnectionState::Disconnected,
            waits_for_connection: false,
            failures_remaining: 4,
            attempts: attempts.clone(),
        };

        buffer.capture(|| {
            runtime.block_on(async {
                tokio::time::pause();
                let mut shutdown = Box::pin(std::future::pending::<()>());
                let task_tracker = tracker.clone();
                let task = tokio::spawn(async move {
                    let mut shutdown_ref = shutdown.as_mut();
                    worker
                        .reconnect_with_backoff(&mut transport, &mut shutdown_ref)
                        .await
                });
                for _ in 0..2_000 {
                    if task.is_finished() {
                        break;
                    }
                    tokio::time::advance(Duration::from_millis(10)).await;
                    for _ in 0..4 {
                        tokio::task::yield_now().await;
                    }
                }
                assert!(matches!(
                    task.await.unwrap(),
                    ReconnectOutcome::Subscribed(_)
                ));
                task_tracker.mark_subscribed(connected_probe());
            });
        });

        let logs = buffer.contents();
        assert_eq!(
            logs.matches("worker: delivery transport unavailable")
                .count(),
            1,
            "{logs}"
        );
        assert_eq!(
            logs.matches("worker: delivery transport restored").count(),
            1,
            "{logs}"
        );
        assert!(logs.contains("failures=subscribe:4"), "{logs}");
        assert!(!logs.contains("secret-token"), "{logs}");

        let times = attempts.lock().unwrap().clone();
        assert_eq!(times.len(), 5);
        let spacings: Vec<u128> = times
            .windows(2)
            .map(|pair| pair[1].duration_since(pair[0]).as_millis())
            .collect();
        println!(
            "OUTAGE_MEASURE scenario=delivery_resubscribe attempts={} spacings_ms={spacings:?}",
            times.len()
        );
        let expected = [(250, 500), (500, 1_000), (1_000, 2_000), (2_000, 4_000)];
        for (pair, (lower, upper)) in times.windows(2).zip(expected) {
            let spacing = pair[1].duration_since(pair[0]).as_millis();
            assert!(
                (lower - 10..=upper + 10).contains(&spacing),
                "spacing {spacing} outside {lower}..={upper}"
            );
        }
        assert!(
            spacings
                .iter()
                .zip([500, 1_000, 2_000, 4_000])
                .any(|(spacing, fixed)| *spacing < fixed),
            "fixed reconnect backoff produced {spacings:?}"
        );

        buffer.0.lock().unwrap().clear();
        buffer.capture(|| {
            tracker.begin_delivery_outage(RequestFailureReason::Disconnected);
            tracker.record_delivery_failure(RequestFailureReason::Timeout);
            tracker.recover_delivery();
        });
        let next = buffer.contents();
        assert!(next.contains("failures=subscribe:1"), "{next}");
        assert!(!next.contains("failures=subscribe:5"), "{next}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn immediate_reconnect_failures_yield_to_a_timer() {
        let attempts = Arc::new(StdMutex::new(Vec::new()));
        let tracker = Arc::new(ReadinessTracker::default());
        let worker = reconnect_test_worker(tracker);
        let mut transport = FakeReconnectTransport {
            state: NetworkConnectionState::Disconnected,
            waits_for_connection: false,
            failures_remaining: usize::MAX,
            attempts: attempts.clone(),
        };
        let mut shutdown = Box::pin(std::future::pending::<()>());
        let task = tokio::spawn(async move {
            let mut shutdown_ref = shutdown.as_mut();
            worker
                .reconnect_with_backoff(&mut transport, &mut shutdown_ref)
                .await
        });

        tokio::time::sleep(Duration::from_millis(500)).await;
        task.abort();
        let _ = tokio::time::timeout(Duration::from_millis(250), task).await;
        let count = attempts.lock().unwrap().len();
        if count == 0 || count > 6 {
            eprintln!("{count} reconnect attempts in 500 ms");
            std::process::exit(1);
        }
    }

    #[test]
    fn delivery_state_rules_distinguish_recovery_from_terminal_loss() {
        let network_delivery = Delivery::with_subscriptions(
            DeliverySource::Network(Arc::new(LocalNetwork::new())),
            vec![("workers.test".to_owned(), None)],
        );
        let owned_delivery = Delivery::with_subscriptions(
            DeliverySource::Owned {
                nats_url: "nats://unused".to_owned(),
            },
            vec![("workers.test".to_owned(), None)],
        );

        assert!(network_delivery.waits_for_connection(NetworkConnectionState::Disconnected));
        assert!(!network_delivery.waits_for_connection(NetworkConnectionState::Connected));
        assert!(!network_delivery.waits_for_connection(NetworkConnectionState::Closed));
        assert!(!owned_delivery.waits_for_connection(NetworkConnectionState::Disconnected));

        assert!(!subscription_end_is_terminal(
            NetworkConnectionState::Disconnected
        ));
        assert!(subscription_end_is_terminal(
            NetworkConnectionState::Connected
        ));
        assert!(subscription_end_is_terminal(NetworkConnectionState::Closed));

        assert!(!reconnect_failure_is_terminal(
            NetworkConnectionState::Disconnected
        ));
        assert!(reconnect_failure_is_terminal(
            NetworkConnectionState::Connected
        ));
        assert!(reconnect_failure_is_terminal(
            NetworkConnectionState::Closed
        ));
    }

    #[test]
    fn request_stop_clears_the_subscription_flag() {
        let tracker = ReadinessTracker::default();
        tracker.start_run();
        tracker.mark_subscribed(connected_probe());
        tracker.request_stop();
        assert!(!tracker.subscription_active.load(Ordering::SeqCst));
    }

    #[test]
    fn finish_stop_releases_probe_and_outage_state() {
        let tracker = ReadinessTracker::default();
        let (probe_stop, _probe_rx) = watch::channel(false);
        tracker.set_probe_stop(probe_stop);
        *tracker
            .delivery_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(Arc::new(|| NetworkConnectionState::Connected));
        tracker.record_request_failure(
            tracker.generation(),
            RequestOperation::PromiseGet,
            RequestFailureReason::Timeout,
            false,
        );
        tracker.begin_delivery_outage(RequestFailureReason::Disconnected);

        let before = tracker.__resource_counts_for_test();
        assert!(before.probe_stop_registered);
        assert!(before.delivery_probe_registered);
        assert!(before.request_outage_active);
        assert_eq!(before.request_outage_failure_entries, 1);
        assert!(before.delivery_outage_active);

        tracker.finish_stop();

        let counts = tracker.__resource_counts_for_test();
        assert!(!counts.probe_stop_registered);
        assert!(!counts.delivery_probe_registered);
        assert!(!counts.request_outage_active);
        assert!(!counts.delivery_outage_active);
        assert_eq!(counts.request_outage_failure_entries, 0);
        assert_eq!(counts.delivery_outage_failure_entries, 0);
    }

    #[tokio::test]
    async fn unobserved_requests_do_not_reach_the_result_observer() {
        let transport = Transport::new(Arc::new(LocalNetwork::new()), "observer-test");
        let called = Arc::new(AtomicBool::new(false));
        let observer_called = called.clone();
        let observer = Arc::new(move |observation: crate::network::RequestObservation| {
            assert_eq!(observation.generation, 7);
            assert!(observation.reached);
            observer_called.store(true, Ordering::SeqCst);
        });
        let observed = transport.with_result_observer(Arc::new(AtomicU64::new(7)), observer);

        let _ = observed
            .send_unobserved("engine.info", serde_json::json!({}))
            .await;
        assert!(!called.load(Ordering::SeqCst));

        let _ = observed.send("engine.info", serde_json::json!({})).await;
        assert!(called.load(Ordering::SeqCst));
    }

    #[test]
    fn version_mismatch_log_is_deduplicated_and_bounded() {
        let registry = Registry::new();
        assert!(registry.log_version_mismatch_once("task", 0));
        assert!(!registry.log_version_mismatch_once("task", 0));
        assert!(registry.log_version_mismatch_once("task", 1));
        assert!(registry.log_version_mismatch_once("task", 2));
        assert_eq!(
            registry
                .version_mismatches
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len(),
            3
        );

        for index in 0..(VERSION_MISMATCH_LOG_CAPACITY + 8) {
            registry.log_version_mismatch_once(&format!("task-{index}"), 0);
        }
        let entries = registry
            .version_mismatches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        assert!(entries <= VERSION_MISMATCH_LOG_CAPACITY, "{entries}");

        let full = Registry::new();
        for index in 0..VERSION_MISMATCH_LOG_CAPACITY {
            full.log_version_mismatch_once(&format!("full-{index}"), 0);
        }
        assert!(!full.log_version_mismatch_once("full-0", 0));
        assert!(full.log_version_mismatch_once("one-more", 0));
    }
}
