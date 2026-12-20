//! Execution context passed into registered worker functions.
//!
//! The context carries the parent task identity and shared state needed to
//! issue child durable calls. Every `ctx.step / ctx.sleep / ctx.rpc /
//! ctx.detached` call:
//!
//! 1. Claims the next child ID from the `ChildIdSequencer`.
//! 2. Checks the `EffectsCache` - if the child promise is already settled,
//!    returns the cached value immediately (replay path).
//! 3. Otherwise executes the child (inline if locally registered, or via the
//!    server's task/promise protocol) and caches the result.
//!
//! For remote / non-locally-registered functions: creates the child promise +
//! task on the server, then suspends the parent task waiting for the child to
//! settle. The suspension shortcut is surfaced as a `ContextSuspended` error
//! that the worker catches and handles.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::any::TypeId;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::cancellation::{CleanupHookResult, RunCancellation, DEFAULT_CLEANUP_TIMEOUT};
use crate::codec;
use crate::durable::{
    ensure_journal_consumed, interrupted_value, is_interrupted, ArgsDigest, ChildIdSequencer,
    ChildIdentity, DurableEngine, EffectsCache, ParamHeaders, RUN_TAG,
};
use crate::engine::{discover_engine, require_capability, SETTLEMENT_SEQUENCE_CAPABILITY};
use crate::error::{ClientError, Result};
use crate::events::{with_attempt, AttemptEvents};
use crate::network::Transport;
use crate::promises::{CreateOptions, PromiseClient, TaskLease};
#[cfg(feature = "payload-protection")]
use crate::protection::{
    is_empty_value, is_lifecycle_settlement, Field, KeyAlias, Outcome, PayloadCodec,
};
use crate::provider::ProviderKey;
use crate::recorded::{
    EpochMillis, UnitInterval, Uuid, FLUSH_FUNCTION, NOW_FUNCTION, RANDOM_FUNCTION, UUID_FUNCTION,
};
use crate::replay::{ReplayCall, ReplayOutcome, ReplaySink, StoredOutcome};
use crate::retry::RetryAttemptScope;
use crate::signals::{
    SignalBindOptions, SignalBindOutcome, SignalClient, SignalReceiveOptions, SignalReceiveOutcome,
};
use crate::wire::{validate_function_version, DurablePromise, Value};
use crate::worker::{Heartbeat, Registry};

// ─── DependencyMap ────────────────────────────────────────────────────────────

/// Type-keyed dependency container for injecting values into durable functions.
pub struct DependencyMap {
    inner: HashMap<TypeId, Box<dyn std::any::Any + Send + Sync>>,
}

impl DependencyMap {
    pub fn new() -> Self {
        Self {
            inner: HashMap::new(),
        }
    }

    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.inner.insert(TypeId::of::<T>(), Box::new(value));
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.inner
            .get(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast_ref::<T>())
    }
}

impl Default for DependencyMap {
    fn default() -> Self {
        Self::new()
    }
}

// ─── ContextSuspended ─────────────────────────────────────────────────────────

/// Marker error returned when the context suspends the parent task.
///
/// The worker must catch this error and treat the task as suspended
/// (not as a real failure requiring a retry).
#[derive(Debug)]
pub struct ContextSuspended;

/// Options for one child function invocation.
#[derive(Debug, Clone, Default)]
pub struct ChildOptions {
    version: Option<String>,
    headers: ParamHeaders,
}

impl ChildOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Invoke the exact deployment version of the child function.
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    /// Attach headers to the child param.
    pub fn headers(mut self, headers: ParamHeaders) -> Self {
        self.headers = headers;
        self
    }

    /// Add one child-param header.
    pub fn header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers = self.headers.with(key, value);
        self
    }

    fn into_parts(self) -> Result<(Option<String>, ParamHeaders)> {
        if let Some(version) = self.version.as_deref() {
            validate_function_version(version).map_err(ClientError::Terminal)?;
        }
        Ok((self.version, self.headers))
    }
}

impl std::fmt::Display for ContextSuspended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "task suspended: waiting for child promise")
    }
}

// ─── Context ──────────────────────────────────────────────────────────────────

/// Tracks whether an attempt performed a new effect.
///
/// A missing key discovered while only replaying completed children leaves
/// the attempt without new effects, so its in-flight marker can be closed.
#[derive(Debug, Clone, Default)]
pub(crate) struct EffectTracker {
    started: Arc<AtomicBool>,
}

impl EffectTracker {
    pub(crate) fn mark(&self) {
        self.started.store(true, Ordering::SeqCst);
    }

    pub(crate) fn started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }
}

/// Execution context for durable worker functions.
///
/// Clone-cheap: all heavy state is behind `Arc`.
#[derive(Clone)]
pub struct Context {
    /// The task ID of the parent (i.e. the executing function's promise ID).
    task_id: String,
    /// The root workflow run this execution belongs to.
    run_id: String,
    /// The root task the worker holds. Children are promises, not tasks, so a
    /// call made anywhere under the task suspends this one.
    lease: TaskLease,
    /// Application failures charged to this task before this execution.
    ///
    /// With run-wide accounting this is the engine-retained count. Without it
    /// the count is worker-local and a replacement starts at zero.
    attempt: u32,
    /// Where the application retry budget for this execution is accounted.
    retry_attempt_scope: RetryAttemptScope,
    /// Shared cache of settled child promises (preloaded on resume).
    cache: Arc<EffectsCache>,
    /// Monotonic child-ID counter.
    sequencer: Arc<ChildIdSequencer>,
    /// Registry of locally registered functions.
    registry: Arc<Registry>,
    /// Transport for server communication.
    transport: Arc<Transport>,
    /// Typed dependency injection map.
    deps: Arc<DependencyMap>,
    /// Present when the context replays a stored execution read-only.
    replay: Option<Arc<ReplaySink>>,
    /// Whether this attempt has started a new effect.
    effect_tracker: EffectTracker,
    /// Address of the worker group running this task. Children that must be
    /// delivered to a worker are addressed to it.
    worker_target: Option<String>,
    /// Worker heartbeat for this task version, when running under a worker.
    heartbeat: Option<Arc<Heartbeat>>,
    /// Observation signal for cancellation of this run lease.
    cancellation: RunCancellation,
    /// Worker operational event state for this attempt, when an observer is
    /// configured.
    operational: Option<Arc<AttemptEvents>>,
}

/// The child the next call will claim and what the journal holds for it.
#[derive(Debug, Clone)]
pub struct NextChild {
    pub id: String,
    pub stored: Option<DurablePromise>,
}

/// Which `ctx` call created a child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Step,
    Rpc,
    Detached,
    Sleep,
    External,
    Now,
    Random,
    Uuid,
}

/// Reserved identity of the child that records one race's winner.
const RACE_FUNCTION: &str = "durable-nats:race";
const RACE_CHOICE_VERSION: u32 = 1;

/// Reserved identity of an application checkpoint.
pub const CHECKPOINT_FUNCTION: &str = "durable-nats:checkpoint";

/// A set of branches to race, in the order they were added.
///
/// Every child-producing branch needs a finite timeout, set with
/// [`Race::timeout`] or [`Race::timeout_at`] on the branch just added. The
/// timeout bounds a losing child so it cannot run forever.
#[derive(Debug, Clone, Default)]
pub struct Race {
    branches: Vec<RaceBranch>,
}

#[derive(Debug, Clone)]
struct RaceBranch {
    kind: RaceBranchKind,
    timeout_at: Option<i64>,
}

#[derive(Debug, Clone)]
enum RaceBranchKind {
    Child {
        fn_name: String,
        args: Vec<Value>,
        rpc: bool,
        version: Option<String>,
    },
    External {
        id: String,
    },
    Timer,
}

/// The branch a race selected, and that branch's typed outcome.
///
/// `value` is `Ok` for a resolved branch and the stored rejection for a
/// branch that failed first. Infrastructure failures are returned by
/// [`Context::race`] itself.
#[derive(Debug)]
pub struct RaceOutcome {
    /// Zero-based position of the winning branch in the `Race`.
    pub branch: usize,
    /// The promise that settled first.
    pub promise_id: String,
    /// The winning branch's outcome.
    pub value: Result<Value>,
}

impl Race {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a child-function branch. Set its bound with [`Race::timeout`].
    pub fn step(mut self, fn_name: impl Into<String>, args: Vec<Value>) -> Self {
        self.branches.push(RaceBranch {
            kind: RaceBranchKind::Child {
                fn_name: fn_name.into(),
                args,
                rpc: false,
                version: None,
            },
            timeout_at: None,
        });
        self
    }

    /// Add a child-function branch for one deployment version.
    pub fn step_with_version(
        mut self,
        fn_name: impl Into<String>,
        args: Vec<Value>,
        version: impl Into<String>,
    ) -> Self {
        self.branches.push(RaceBranch {
            kind: RaceBranchKind::Child {
                fn_name: fn_name.into(),
                args,
                rpc: false,
                version: Some(version.into()),
            },
            timeout_at: None,
        });
        self
    }

    /// Add an RPC child-function branch. Set its bound with [`Race::timeout`].
    pub fn rpc(mut self, fn_name: impl Into<String>, args: Vec<Value>) -> Self {
        self.branches.push(RaceBranch {
            kind: RaceBranchKind::Child {
                fn_name: fn_name.into(),
                args,
                rpc: true,
                version: None,
            },
            timeout_at: None,
        });
        self
    }

    /// Add an RPC child-function branch for one deployment version.
    pub fn rpc_with_version(
        mut self,
        fn_name: impl Into<String>,
        args: Vec<Value>,
        version: impl Into<String>,
    ) -> Self {
        self.branches.push(RaceBranch {
            kind: RaceBranchKind::Child {
                fn_name: fn_name.into(),
                args,
                rpc: true,
                version: Some(version.into()),
            },
            timeout_at: None,
        });
        self
    }

    /// Add an external-wait branch. Set its bound with [`Race::timeout`].
    pub fn external(mut self, id: impl Into<String>) -> Self {
        self.branches.push(RaceBranch {
            kind: RaceBranchKind::External { id: id.into() },
            timeout_at: None,
        });
        self
    }

    /// Add a timer branch that fires after `after`.
    pub fn timer(self, after: Duration) -> Self {
        self.timer_until(EpochMillis::new(deadline_after(after)))
    }

    /// Add a timer branch that fires at the absolute Unix-millisecond
    /// `deadline`.
    pub fn timer_until(mut self, deadline: EpochMillis) -> Self {
        self.branches.push(RaceBranch {
            kind: RaceBranchKind::Timer,
            timeout_at: Some(deadline.as_i64()),
        });
        self
    }

    /// Bound the branch just added. For a child or external branch this is
    /// its deadline; for a timer it replaces the deadline.
    pub fn timeout(self, timeout: Duration) -> Self {
        self.timeout_at(EpochMillis::new(deadline_after(timeout)))
    }

    /// Bound the branch just added with an absolute Unix-millisecond
    /// deadline.
    pub fn timeout_at(mut self, deadline: EpochMillis) -> Self {
        if let Some(branch) = self.branches.last_mut() {
            branch.timeout_at = Some(deadline.as_i64());
        }
        self
    }

    /// Internal timed-wait shape: the external wait may be unbounded because
    /// the timer branch bounds the whole race.
    fn external_unbounded(mut self, id: impl Into<String>) -> Self {
        self.branches.push(RaceBranch {
            kind: RaceBranchKind::External { id: id.into() },
            timeout_at: None,
        });
        self
    }
}

fn deadline_after(duration: Duration) -> i64 {
    let millis = duration.as_millis().min(i64::MAX as u128) as i64;
    unix_now_ms().saturating_add(millis)
}

fn unix_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Debug, Clone)]
enum ResolvedRaceBranchKind {
    Child {
        fn_name: String,
        args: Vec<Value>,
        rpc: bool,
        version: Option<String>,
    },
    External {
        id: String,
    },
    Timer,
}

#[derive(Debug, Clone)]
struct ResolvedRaceBranch {
    kind: ResolvedRaceBranchKind,
    timeout_at: i64,
}

#[derive(Debug, Clone)]
enum PreparedRaceBranchKind {
    Child { fn_name: String },
    External,
    Timer,
}

#[derive(Debug, Clone)]
struct PreparedRaceBranch {
    id: String,
    kind: PreparedRaceBranchKind,
    promise: Option<DurablePromise>,
    #[cfg_attr(not(feature = "payload-protection"), allow(dead_code))]
    arguments: Option<Vec<Value>>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct RaceChoice {
    version: u32,
    winner: usize,
    promise_id: String,
    branches: Vec<RaceChoiceBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct RaceChoiceBranch {
    kind: String,
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    args: Option<String>,
}

impl PreparedRaceBranch {
    fn choice_branch(&self) -> RaceChoiceBranch {
        let (kind, function) = match &self.kind {
            PreparedRaceBranchKind::Child { fn_name } => ("child", Some(fn_name.clone())),
            PreparedRaceBranchKind::External => ("external", None),
            PreparedRaceBranchKind::Timer => ("timer", None),
        };
        RaceChoiceBranch {
            kind: kind.to_owned(),
            id: self.id.clone(),
            function,
            args: None,
        }
    }
}

impl Context {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        task_id: impl Into<String>,
        task_version: i32,
        attempt: u32,
        cache: Arc<EffectsCache>,
        sequencer: Arc<ChildIdSequencer>,
        registry: Arc<Registry>,
        transport: Arc<Transport>,
        deps: Arc<DependencyMap>,
    ) -> Self {
        let task_id = task_id.into();
        let cancellation = RunCancellation::new(
            task_id.clone(),
            "",
            task_version,
            transport.clone(),
            DEFAULT_CLEANUP_TIMEOUT,
        );
        Self {
            lease: TaskLease::new(task_id.clone(), task_version),
            run_id: task_id.clone(),
            task_id,
            attempt,
            retry_attempt_scope: RetryAttemptScope::WorkerLocal,
            cache,
            sequencer,
            registry,
            transport,
            deps,
            replay: None,
            effect_tracker: EffectTracker::default(),
            worker_target: None,
            heartbeat: None,
            operational: None,
            cancellation,
        }
    }

    /// Address children that need a worker to the group at `target`, such as
    /// `nats://workers.my-group`.
    pub fn with_worker_target(mut self, target: Option<String>) -> Self {
        self.worker_target = target;
        self
    }

    pub(crate) fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = run_id.into();
        self
    }

    fn with_lease(mut self, lease: TaskLease) -> Self {
        self.lease = lease;
        self
    }

    pub(crate) fn with_heartbeat(mut self, heartbeat: Option<Arc<Heartbeat>>) -> Self {
        self.heartbeat = heartbeat;
        self
    }

    pub(crate) fn with_cancellation(mut self, cancellation: RunCancellation) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub(crate) fn with_effect_tracker(mut self, effect_tracker: EffectTracker) -> Self {
        self.effect_tracker = effect_tracker;
        self
    }

    pub(crate) fn with_operational_events(
        mut self,
        operational: Option<Arc<AttemptEvents>>,
    ) -> Self {
        self.operational = operational;
        self
    }

    pub(crate) fn with_retry_attempt_scope(mut self, scope: RetryAttemptScope) -> Self {
        self.retry_attempt_scope = scope;
        self
    }

    fn note_replayed_step(&self) {
        with_attempt(&self.operational, AttemptEvents::record_replayed_step);
    }

    #[cfg(feature = "payload-protection")]
    fn codec(&self) -> &Arc<PayloadCodec> {
        self.transport.codec()
    }

    fn decode_stored_value(
        &self,
        value: &Value,
        promise_id: &str,
        field: &str,
        rejected: bool,
    ) -> Result<Value> {
        #[cfg(feature = "payload-protection")]
        {
            let field = match field {
                "param" => Field::Param,
                "signal" => Field::Signal,
                _ => Field::Value,
            };
            let outcome = match field {
                Field::Value => Some(if rejected {
                    Outcome::Rejected
                } else {
                    Outcome::Resolved
                }),
                _ => None,
            };
            self.codec()
                .decode_to_clear(value, promise_id, field, outcome, None)
        }
        #[cfg(not(feature = "payload-protection"))]
        {
            let _ = (promise_id, field, rejected);
            Ok(value.clone())
        }
    }

    fn rejection_message(&self, value: &Value, promise_id: &str) -> Result<String> {
        #[cfg(feature = "payload-protection")]
        {
            self.codec().decode_rejection_message(value, promise_id)
        }
        #[cfg(not(feature = "payload-protection"))]
        {
            let _ = promise_id;
            Ok(value.data.clone().unwrap_or_else(|| "rejected".to_owned()))
        }
    }

    fn outcome_of(&self, promise: &DurablePromise) -> Result<Value> {
        if promise.is_resolved() {
            #[cfg(feature = "payload-protection")]
            if self.codec().is_protected()
                && promise.tags.get("workflow:timer").map(String::as_str) == Some("true")
            {
                if is_empty_value(&promise.value) {
                    return Ok(Value::default());
                }
                return Err(ClientError::Terminal(
                    "timer promise resolved with an application value".to_owned(),
                ));
            }
            return self.decode_stored_value(&promise.value, &promise.id, "value", false);
        }
        #[cfg(feature = "payload-protection")]
        if self.codec().is_protected() {
            if is_lifecycle_settlement(&promise.state, &promise.value) {
                return Err(ClientError::Rejected(
                    "child promise rejected: None".to_owned(),
                ));
            }
            return Err(self
                .codec()
                .decode_rejection_error(&promise.value, &promise.id)?);
        }
        if is_interrupted(&promise.value) {
            Err(ClientError::Interrupted {
                child_id: promise.id.clone(),
            })
        } else {
            Err(ClientError::Rejected(
                self.rejection_message(&promise.value, &promise.id)?,
            ))
        }
    }

    fn child_arguments(&self, _promise: &DurablePromise, fallback: &[Value]) -> Result<Vec<Value>> {
        #[cfg(feature = "payload-protection")]
        if self.codec().is_protected() {
            let clear = self.codec().decode_to_clear(
                &_promise.param,
                &_promise.id,
                Field::Param,
                None,
                None,
            )?;
            let values = codec::decode::<Vec<Value>>(&clear)?.unwrap_or_default();
            return self.codec().normalize_argument_values(values, &_promise.id);
        }
        Ok(fallback.to_vec())
    }

    async fn cache_outcome(&self, settled: DurablePromise) -> Result<Value> {
        // Another attempt may have settled the child before our request arrived.
        let outcome = self.outcome_of(&settled);
        self.cache.insert(settled).await;
        outcome
    }

    fn child_args_digest(&self, args: &[Value]) -> Result<ArgsDigest> {
        #[cfg(feature = "payload-protection")]
        {
            let logical = serde_json::to_value(args)?;
            Ok(ArgsDigest::from_string(self.codec().fingerprint(&logical)?))
        }
        #[cfg(not(feature = "payload-protection"))]
        {
            ArgsDigest::of(args)
        }
    }

    fn verify_child_args(
        &self,
        stored: &DurablePromise,
        args: &[Value],
        found: &ArgsDigest,
    ) -> Result<()> {
        #[cfg(not(feature = "payload-protection"))]
        let _ = args;
        #[cfg(feature = "payload-protection")]
        {
            if self.codec().is_protected() {
                let logical = serde_json::to_value(args)?;
                let Some(recorded) = stored.tags.get(crate::durable::ARGS_TAG) else {
                    return Err(ClientError::UnsupportedEnvelope {
                        reason: "forbidden_clear_metadata".to_owned(),
                        alias: None,
                        origin: self.transport.origin().to_owned(),
                        field: Some("param".to_owned()),
                        promise_id: Some(Box::new(stored.id.clone())),
                    });
                };
                if self.codec().verify_fingerprint(recorded, &logical)? {
                    return Ok(());
                }
                return Err(ClientError::Nondeterminism {
                    child_id: stored.id.clone(),
                    expected: ChildIdentity::Arguments(ArgsDigest::from_string(recorded.clone())),
                    found: ChildIdentity::Arguments(found.clone()),
                });
            }
        }
        ArgsDigest::verify(stored, found)
    }

    async fn suspend_on(&self, awaited: &str) -> Result<bool> {
        self.suspend_on_many(&[awaited.to_owned()]).await
    }

    async fn suspend_on_many(&self, awaited: &[String]) -> Result<bool> {
        let result = DurableEngine::new(self.transport.clone())
            .suspend_task(&self.lease.task_id, self.lease.version, awaited)
            .await;
        if let Err(ClientError::LeaseLost(lease)) = &result {
            self.cancellation.discover_late().await;
            if let Some(heartbeat) = &self.heartbeat {
                // The heartbeat record holds the attempt's own sequence, which
                // is the one the worker reads when the handler returns.
                heartbeat
                    .mark_ownership_lost(&lease.task_id, lease.version, None)
                    .await;
            }
        }
        match &result {
            Ok(true) => with_attempt(&self.operational, |events| {
                events.note_suspend_started(tokio::time::Instant::now());
            }),
            Ok(false) => {}
            Err(_) => {}
        }
        result.map_err(|error| match error {
            error if error.is_ambiguous_reply() => error,
            ClientError::ServerError { code, .. } if (400..500).contains(&code) => {
                ClientError::SuspendRefused {
                    lease: self.lease.clone(),
                    status: code,
                }
            }
            other => other,
        })
    }

    fn child_target(&self, fn_name: &str, inline: bool) -> Option<String> {
        if inline {
            return None;
        }
        Some(
            self.worker_target
                .clone()
                .unwrap_or_else(|| fn_name.to_owned()),
        )
    }

    pub(crate) fn for_replay(
        task_id: &str,
        cache: Arc<EffectsCache>,
        sequencer: Arc<ChildIdSequencer>,
        transport: Arc<Transport>,
        deps: Arc<DependencyMap>,
        sink: Arc<ReplaySink>,
    ) -> Self {
        let mut ctx = Self::new(
            task_id,
            0,
            0,
            cache,
            sequencer,
            Arc::new(Registry::new()),
            transport,
            deps,
        );
        ctx.replay = Some(sink);
        ctx
    }

    /// Alias for `new` - used from the worker where the registry is already `Arc<Registry>`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_registry(
        task_id: impl Into<String>,
        task_version: i32,
        attempt: u32,
        cache: Arc<EffectsCache>,
        sequencer: Arc<ChildIdSequencer>,
        registry: Arc<Registry>,
        transport: Arc<Transport>,
        deps: Arc<DependencyMap>,
    ) -> Self {
        Self::new(
            task_id,
            task_version,
            attempt,
            cache,
            sequencer,
            registry,
            transport,
            deps,
        )
    }

    /// The task ID / correlation ID of the current execution.
    pub fn corr_id(&self) -> &str {
        &self.task_id
    }

    /// The configured origin that scopes this execution.
    pub fn origin(&self) -> &str {
        self.transport.origin()
    }

    /// The root workflow run this execution belongs to.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Whether this execution has observed cancellation.
    ///
    /// The flag is read-only. The next durable context operation fails with
    /// [`ClientError::RunCanceled`] instead of writing to the engine.
    pub fn is_canceled(&self) -> bool {
        self.cancellation.is_canceled()
    }

    /// A cheap cloneable cancellation signal for this execution.
    pub fn cancellation(&self) -> RunCancellation {
        self.cancellation.clone()
    }

    /// Wait until this execution observes cancellation.
    pub async fn cancelled(&self) {
        self.cancellation.cancelled().await;
    }

    /// Register the one cleanup hook for this execution.
    ///
    /// The hook starts when cancellation is observed, is bounded by the
    /// worker's cleanup timeout, and runs at most once. Its return value can
    /// carry effect evidence. Registering a second hook returns
    /// [`ClientError::CleanupHookAlreadyRegistered`].
    pub fn on_cleanup<F, Fut, R>(&self, hook: F) -> Result<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = R> + Send + 'static,
        R: CleanupHookResult + Send + 'static,
    {
        self.cancellation.register_cleanup(hook)
    }

    /// An opaque provider key for the currently executing child.
    ///
    /// Call this inside a child function registered for the external effect.
    /// The key is stable across retries and worker replacements. In a root
    /// workflow body it identifies the root run itself, so side effects that
    /// need a distinct key belong in a child function.
    pub fn provider_key(&self) -> ProviderKey {
        ProviderKey::from_parts(self.origin(), &self.run_id, &self.task_id)
    }

    /// The provider key for `step_id` in this execution's origin and run.
    ///
    /// Use this to reconcile an interrupted child: pass the `child_id` from
    /// [`ClientError::Interrupted`] and query the provider with the same key
    /// the child used before deciding whether to charge again.
    pub fn provider_key_for_step(&self, step_id: impl Into<String>) -> ProviderKey {
        ProviderKey::from_parts(self.origin(), &self.run_id, step_id)
    }

    /// Application failures charged to this task before the current execution.
    ///
    /// `0` on the first execution. With run-wide accounting it comes from the
    /// engine-retained count and a replacement continues it. With the
    /// worker-local fallback a replacement starts at `0`. Transport failures,
    /// lease loss, suspension and replay divergence do not change it. This is
    /// telemetry, not a safe input to control flow.
    ///
    /// [`Context::attempt`] is a documented alias for this accessor.
    pub fn retry_attempt(&self) -> u32 {
        self.attempt
    }

    /// Where the application retry budget for this execution is accounted.
    pub fn retry_attempt_scope(&self) -> RetryAttemptScope {
        self.retry_attempt_scope
    }

    /// Alias for [`Context::retry_attempt`].
    ///
    /// Kept for API compatibility. Both names read the same worker-local
    /// application failure count, so neither is safe to branch on.
    pub fn attempt(&self) -> u32 {
        self.retry_attempt()
    }

    /// Retrieve a typed dependency previously registered via
    /// `Client::insert_dependency`.
    pub fn get_dependency<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.deps.get::<T>()
    }

    // ─── ctx.step ─────────────────────────────────────────────────────────────

    /// Schedule and durably await a named child function.
    ///
    /// - The identity of the call must match the stored child, otherwise
    ///   `ClientError::Nondeterminism` is returned and the worker releases the
    ///   task.
    /// - If the child is already settled (cached from a previous run), the
    ///   cached value is returned immediately without re-executing.
    /// - If the child is locally registered, it is executed inline and the
    ///   result is settled on the server. A locally registered function that
    ///   is not idempotent and was left pending by a previous attempt is not
    ///   run again. The call returns `ClientError::Interrupted` if interruption
    ///   wins the race to settle the child, or the outcome already recorded.
    /// - Otherwise the parent task is suspended; the server will re-deliver an
    ///   `execute` message once the child settles.
    ///
    /// On suspension this function returns
    /// `Err(ClientError::NetworkError(ContextSuspended))`. The worker
    /// propagates this without treating it as a retry-able error.
    pub async fn step(&self, fn_name: &str, args: Vec<Value>) -> Result<Value> {
        self.call(CallKind::Step, fn_name, args, None, &ParamHeaders::new())
            .await
    }

    /// Like [`Context::step`], with `headers` on the param of the child.
    ///
    /// The child and its headers are created by one `promise.create`. If the
    /// child already exists with other values for these headers, the call
    /// fails with `ClientError::Transient` and the task is released.
    pub async fn step_with(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        headers: &ParamHeaders,
    ) -> Result<Value> {
        self.call(CallKind::Step, fn_name, args, None, headers)
            .await
    }

    /// Like [`Context::step`], with explicit child options.
    pub async fn step_with_options(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        options: ChildOptions,
    ) -> Result<Value> {
        let (version, headers) = options.into_parts()?;
        self.call(CallKind::Step, fn_name, args, version.as_deref(), &headers)
            .await
    }

    /// Like [`Context::step`], for one deployment version.
    pub async fn step_with_version(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        version: impl Into<String>,
    ) -> Result<Value> {
        self.step_with_options(fn_name, args, ChildOptions::new().version(version))
            .await
    }

    /// The child ID the next call will claim, and the stored child there, if
    /// the journal has one. Claims nothing.
    pub async fn peek_next(&self) -> NextChild {
        let id = format!("{}/{}", self.task_id, self.sequencer.position().await);
        let stored = self.cache.get(&id).await;
        NextChild { id, stored }
    }

    /// Check a candidate argument encoding without claiming a child. Protected
    /// fingerprints use the key recorded with the child, even after rotation.
    pub fn matches_args_digest(&self, recorded: &ArgsDigest, args: &[Value]) -> Result<bool> {
        #[cfg(feature = "payload-protection")]
        if self.codec().is_protected() {
            return self
                .codec()
                .verify_fingerprint(recorded.as_str(), &serde_json::to_value(args)?);
        }
        Ok(recorded == &ArgsDigest::of(args)?)
    }

    /// Restore the newest completed checkpoint before issuing any journal calls.
    /// The caller owns the state schema and must skip exactly the represented
    /// prefix. Read-only replay always starts at the beginning to audit it.
    pub async fn restore_checkpoint<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        self.ensure_active()?;
        if self.sequencer.position().await != 0 {
            return Err(ClientError::Terminal(
                "restore must precede journal calls".into(),
            ));
        }
        if self.replay.is_some() {
            return Ok(None);
        }
        let Some((seq, promise)) = self.cache.latest_checkpoint(&self.task_id).await else {
            self.ensure_running()?;
            return Ok(None);
        };
        let value = self.checkpoint_value(&promise)?;
        let decoded = codec::decode::<T>(&value)?
            .ok_or_else(|| ClientError::Terminal("empty checkpoint state".into()))?;
        self.sequencer.restore_position(seq + 1).await?;
        self.cache.restored();
        self.note_replayed_step();
        Ok(Some(decoded))
    }

    /// Persist non-null application state after all represented work is durable.
    /// Do not issue concurrent calls while establishing a checkpoint.
    pub async fn checkpoint<T: Serialize>(&self, state: &T) -> Result<()> {
        self.checkpoint_with_headers(state, &ParamHeaders::new())
            .await
    }

    /// Like [`Context::checkpoint`], carrying the host's buffered param headers.
    pub async fn checkpoint_with_headers<T: Serialize>(
        &self,
        state: &T,
        headers: &ParamHeaders,
    ) -> Result<()> {
        self.ensure_running()?;
        let encoded = codec::encode(state)?;
        if encoded.data.as_deref().unwrap_or_default().is_empty() {
            return Err(ClientError::Terminal("empty checkpoint state".into()));
        }
        let result = self.write_checkpoint(encoded, headers).await;
        self.note_abort(result)
    }

    fn verify_checkpoint(&self, promise: &DurablePromise, state: &Value) -> Result<()> {
        ChildIdentity::verify(
            promise,
            &ChildIdentity::Function(CHECKPOINT_FUNCTION.to_owned()),
        )?;
        let tag = |key: &str| promise.tags.get(key).map(String::as_str);
        if tag("workflow:fn") != Some(CHECKPOINT_FUNCTION)
            || tag("workflow:parent") != Some(self.task_id.as_str())
            || tag("workflow:branch") != Some(self.task_id.as_str())
            || tag(crate::durable::ARGS_TAG).is_none()
            || tag("workflow:target").is_some()
        {
            return Err(ClientError::Terminal("invalid checkpoint marker".into()));
        }
        let args = std::slice::from_ref(state);
        self.verify_child_args(promise, args, &self.child_args_digest(args)?)
    }

    fn checkpoint_value(&self, promise: &DurablePromise) -> Result<Value> {
        let value = self.outcome_of(promise)?;
        self.verify_checkpoint(promise, &value)?;
        Ok(value)
    }

    async fn write_checkpoint(&self, state: Value, headers: &ParamHeaders) -> Result<()> {
        let args = std::slice::from_ref(&state);
        let digest = self.child_args_digest(args)?;
        let (seq, id) = self.sequencer.claim(&self.task_id).await;
        let stored = self.cache.get(&id).await;
        let marker = if let Some(sink) = &self.replay {
            self.replay_lookup(
                sink,
                seq,
                CallKind::Step,
                Some(CHECKPOINT_FUNCTION),
                &id,
                &ChildIdentity::Function(CHECKPOINT_FUNCTION.to_owned()),
                Some(args),
                stored,
            )
            .await?
        } else if let Some(marker) = stored {
            marker
        } else {
            self.effect_tracker.mark();
            DurableEngine::new(self.transport.clone())
                .create_child_promise_for_run_with_version(
                    &self.run_id,
                    &id,
                    &self.task_id,
                    CHECKPOINT_FUNCTION,
                    None,
                    headers.apply(codec::encode(&args)?),
                    &digest,
                    None,
                )
                .await?
        };
        self.verify_checkpoint(&marker, &state)?;
        headers.verify(&marker)?;
        if marker.is_settled() {
            self.note_replayed_step();
            self.checkpoint_value(&marker)?;
            return Ok(());
        }
        self.effect_tracker.mark();
        let settled = PromiseClient::new(self.transport.clone())
            .resolve(&id, state)
            .await?;
        self.checkpoint_value(&settled)?;
        self.cache.insert(settled).await;
        Ok(())
    }

    async fn call(
        &self,
        kind: CallKind,
        fn_name: &str,
        args: Vec<Value>,
        version: Option<&str>,
        headers: &ParamHeaders,
    ) -> Result<Value> {
        let result = self.call_inner(kind, fn_name, args, version, headers).await;
        self.note_abort(result)
    }

    async fn call_inner(
        &self,
        kind: CallKind,
        fn_name: &str,
        args: Vec<Value>,
        version: Option<&str>,
        headers: &ParamHeaders,
    ) -> Result<Value> {
        self.ensure_running()?;
        let (seq, child_id) = self.sequencer.claim(&self.task_id).await;
        let found = ChildIdentity::Function(fn_name.to_owned());
        let digest = self.child_args_digest(&args)?;
        let stored = self.cache.get(&child_id).await;

        if let Some(sink) = &self.replay {
            let p = self
                .replay_lookup(
                    sink,
                    seq,
                    kind,
                    Some(fn_name),
                    &child_id,
                    &found,
                    Some(&args),
                    stored,
                )
                .await?;
            return self.outcome_of(&p);
        }

        if let Some(p) = &stored {
            ChildIdentity::verify(p, &found)?;
            self.verify_child_args(p, &args, &digest)?;
            if p.is_settled() {
                self.note_replayed_step();
                return self.outcome_of(p);
            }
        }

        self.effect_tracker.mark();
        let promises = PromiseClient::new(self.transport.clone());
        let was_open = stored.is_some();
        if was_open
            && self.registry.get_versioned(fn_name, version).is_some()
            && !self.registry.is_idempotent_versioned(fn_name, version)
        {
            let settled = promises.reject(&child_id, interrupted_value()).await?;
            return self.cache_outcome(settled).await;
        }

        let engine = DurableEngine::new(self.transport.clone());

        // Encode args as the child promise param.
        let param = headers.apply(if args.is_empty() {
            Value::default()
        } else {
            codec::encode(&args)?
        });

        let inline = self.registry.get_versioned(fn_name, version).is_some();
        let target = self.child_target(fn_name, inline);
        let child_promise = engine
            .create_child_promise_for_run_with_version(
                &self.run_id,
                &child_id,
                &self.task_id,
                fn_name,
                version,
                param.clone(),
                &digest,
                target.as_deref(),
            )
            .await?;
        ChildIdentity::verify(&child_promise, &found)?;
        self.verify_child_args(&child_promise, &args, &digest)?;
        headers.verify(&child_promise)?;

        // If the promise was already settled by the time we created it, return.
        if child_promise.is_settled() {
            return self.outcome_of(&child_promise);
        }

        // Check if the function is registered locally.
        if let Some(f) = self
            .registry
            .get_versioned(fn_name, version)
            .filter(|_| inline)
        {
            // Execute inline.
            let child_cache = Arc::new(EffectsCache::new());
            let child_sequencer = Arc::new(ChildIdSequencer::new());
            if was_open {
                engine.load_cache(&child_id, &child_cache).await?;
            }
            let child_ctx = Context::new(
                child_id.clone(),
                0,
                0,
                child_cache.clone(),
                child_sequencer.clone(),
                self.registry.clone(),
                self.transport.clone(),
                self.deps.clone(),
            )
            .with_worker_target(self.worker_target.clone())
            .with_lease(self.lease.clone())
            .with_heartbeat(self.heartbeat.clone())
            .with_run_id(self.run_id.clone())
            .with_operational_events(self.operational.clone());
            let child_args = self.child_arguments(&child_promise, &args)?;
            let result = f(child_ctx, child_args).await;
            let result =
                ensure_journal_consumed(result, &child_id, &child_cache, &child_sequencer).await;

            // Settle the child promise.
            match result {
                Ok(val) => {
                    let settled = promises.resolve(&child_id, val).await?;
                    return self.cache_outcome(settled).await;
                }
                Err(e) => {
                    if e.settles_child() {
                        let err_val = Value {
                            headers: None,
                            data: Some(e.to_string()),
                        };
                        promises.reject(&child_id, err_val).await?;
                    }
                    return Err(e);
                }
            }
        }

        // Remote function: suspend the parent task.
        let suspended = self.suspend_on(&child_id).await?;

        if suspended {
            Err(ClientError::NetworkError(anyhow::anyhow!(
                "task suspended waiting for child"
            )))
        } else {
            // Server says resume immediately (child already settled).
            // This can happen in a race; re-check via get.
            let p = promises.get(&child_id).await?;
            self.cache.insert(p.clone()).await;
            self.outcome_of(&p)
        }
    }

    /// Deprecated alias for `step`. Kept for one release cycle.
    #[deprecated(note = "use ctx.step(name, args) instead")]
    pub async fn run(&self, fn_name: &str, args: Vec<Value>) -> Result<Value> {
        self.step(fn_name, args).await
    }

    /// Deprecated alias for `step_with_options`.
    #[deprecated(note = "use ctx.step_with_options(name, args, options) instead")]
    pub async fn run_with_options(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        options: ChildOptions,
    ) -> Result<Value> {
        self.step_with_options(fn_name, args, options).await
    }

    // ─── ctx.rpc ──────────────────────────────────────────────────────────────

    /// Schedule a remote procedure call to a function on another worker group.
    ///
    /// Behaves identically to `step` except the target address is a remote group
    /// (not locally registered). Always suspends the parent if not cached.
    pub async fn rpc(&self, fn_name: &str, args: Vec<Value>) -> Result<Value> {
        // rpc is structurally identical to step; the routing difference
        // (local vs. remote) is handled by whether fn_name is in the registry.
        self.call(CallKind::Rpc, fn_name, args, None, &ParamHeaders::new())
            .await
    }

    /// Like [`Context::rpc`], with `headers` on the param of the child.
    pub async fn rpc_with(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        headers: &ParamHeaders,
    ) -> Result<Value> {
        self.call(CallKind::Rpc, fn_name, args, None, headers).await
    }

    /// Like [`Context::rpc`], with explicit child options.
    pub async fn rpc_with_options(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        options: ChildOptions,
    ) -> Result<Value> {
        let (version, headers) = options.into_parts()?;
        self.call(CallKind::Rpc, fn_name, args, version.as_deref(), &headers)
            .await
    }

    /// Like [`Context::rpc`], for one deployment version.
    pub async fn rpc_with_version(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        version: impl Into<String>,
    ) -> Result<Value> {
        self.rpc_with_options(fn_name, args, ChildOptions::new().version(version))
            .await
    }

    // ─── ctx.sleep ────────────────────────────────────────────────────────────

    /// Durable sleep that survives process restarts.
    ///
    /// Creates a timer promise with `workflow:timer=true` and a `timeoutAt` set
    /// to `now + duration`. The server resolves the promise automatically when
    /// the timer fires. The parent task is suspended until then.
    pub async fn sleep(&self, duration: Duration) -> Result<()> {
        self.sleep_with(duration, &ParamHeaders::new()).await
    }

    /// Like [`Context::sleep`], with `headers` on the param of the timer.
    pub async fn sleep_with(&self, duration: Duration, headers: &ParamHeaders) -> Result<()> {
        let result = self.sleep_inner(duration, headers).await;
        self.note_abort(result)
    }

    async fn sleep_inner(&self, duration: Duration, headers: &ParamHeaders) -> Result<()> {
        self.ensure_running()?;
        let (seq, child_id) = self.sequencer.claim(&self.task_id).await;
        let found = ChildIdentity::Timer;
        let stored = self.cache.get(&child_id).await;

        if let Some(sink) = &self.replay {
            let p = self
                .replay_lookup(
                    sink,
                    seq,
                    CallKind::Sleep,
                    None,
                    &child_id,
                    &found,
                    None,
                    stored,
                )
                .await?;
            return self.outcome_of(&p).map(|_| ());
        }

        // Replay: already settled.
        if let Some(p) = &stored {
            ChildIdentity::verify(p, &found)?;
            if p.is_settled() {
                self.note_replayed_step();
                return self.outcome_of(p).map(|_| ());
            }
        }

        self.effect_tracker.mark();
        // Create a timer promise.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let timeout_at = now_ms + duration.as_millis() as i64;

        let mut tags = std::collections::HashMap::new();
        tags.insert("workflow:timer".to_owned(), "true".to_owned());
        tags.insert("workflow:branch".to_owned(), self.task_id.clone());
        tags.insert("workflow:parent".to_owned(), self.task_id.clone());

        let opts = CreateOptions::new(&child_id, timeout_at)
            .param(headers.apply(Value::default()))
            .tags(tags);
        let promises = PromiseClient::new(self.transport.clone());
        let (child_promise, _handle) = promises.create(opts).await?;
        ChildIdentity::verify(&child_promise, &found)?;
        headers.verify(&child_promise)?;

        if child_promise.is_settled() {
            return self.outcome_of(&child_promise).map(|_| ());
        }

        // Suspend waiting for the timer.
        let suspended = self.suspend_on(&child_id).await?;

        if suspended {
            Err(ClientError::NetworkError(anyhow::anyhow!(
                "task suspended waiting for sleep timer"
            )))
        } else {
            let promise = promises.get(&child_id).await?;
            self.outcome_of(&promise).map(|_| ())
        }
    }

    // ─── ctx.flush ────────────────────────────────────────────────────────────

    /// Journal `headers` on a child of their own that settles immediately.
    ///
    /// The child claims a sequence number with the reserved identity
    /// `durable-nats:flush`. A runtime that batches values into the headers of
    /// the next child uses it when the batch is full and no other child is due.
    pub async fn flush(&self, headers: &ParamHeaders) -> Result<()> {
        let result = self.flush_inner(headers).await;
        self.note_abort(result)
    }

    async fn flush_inner(&self, headers: &ParamHeaders) -> Result<()> {
        self.ensure_running()?;
        let (seq, child_id) = self.sequencer.claim(&self.task_id).await;
        let found = ChildIdentity::Function(FLUSH_FUNCTION.to_owned());
        let stored = self.cache.get(&child_id).await;

        if let Some(sink) = &self.replay {
            let p = self
                .replay_lookup(
                    sink,
                    seq,
                    CallKind::Step,
                    Some(FLUSH_FUNCTION),
                    &child_id,
                    &found,
                    None,
                    stored,
                )
                .await?;
            return self.outcome_of(&p).map(|_| ());
        }

        if let Some(p) = &stored {
            ChildIdentity::verify(p, &found)?;
            if p.is_settled() {
                self.note_replayed_step();
                return self.outcome_of(p).map(|_| ());
            }
        }

        self.effect_tracker.mark();
        let promises = PromiseClient::new(self.transport.clone());
        let mut tags = HashMap::new();
        tags.insert("workflow:fn".to_owned(), FLUSH_FUNCTION.to_owned());
        tags.insert("workflow:branch".to_owned(), self.task_id.clone());
        tags.insert("workflow:parent".to_owned(), self.task_id.clone());
        let (created, _handle) = promises
            .create(
                CreateOptions::new(&child_id, i64::MAX)
                    .param(headers.apply(Value::default()))
                    .tags(tags),
            )
            .await?;
        ChildIdentity::verify(&created, &found)?;
        headers.verify(&created)?;
        if created.is_settled() {
            self.cache.insert(created).await;
            return Ok(());
        }
        let settled = promises.resolve_empty(&child_id).await?;
        self.cache.insert(settled).await;
        Ok(())
    }

    // ─── ctx.detached ─────────────────────────────────────────────────────────

    /// Fire-and-forget child - creates the child promise + task but does NOT
    /// await its result or suspend the parent.
    ///
    /// Returns the child promise ID so callers can monitor it independently.
    pub async fn detached(&self, fn_name: &str, args: Vec<Value>) -> Result<String> {
        self.detached_with(fn_name, args, &ParamHeaders::new())
            .await
    }

    /// Like [`Context::detached`], with `headers` on the param of the child.
    ///
    /// The child and its headers are created by one `promise.create`. If the
    /// child already exists with other values for these headers, the call
    /// fails with `ClientError::Transient` and the task is released.
    pub async fn detached_with(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        headers: &ParamHeaders,
    ) -> Result<String> {
        let result = self.detached_inner(fn_name, args, None, headers).await;
        self.note_abort(result)
    }

    /// Like [`Context::detached`], with explicit child options.
    pub async fn detached_with_options(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        options: ChildOptions,
    ) -> Result<String> {
        let (version, headers) = options.into_parts()?;
        let result = self
            .detached_inner(fn_name, args, version.as_deref(), &headers)
            .await;
        self.note_abort(result)
    }

    /// Like [`Context::detached`], for one deployment version.
    pub async fn detached_with_version(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        version: impl Into<String>,
    ) -> Result<String> {
        self.detached_with_options(fn_name, args, ChildOptions::new().version(version))
            .await
    }

    async fn detached_inner(
        &self,
        fn_name: &str,
        args: Vec<Value>,
        version: Option<&str>,
        headers: &ParamHeaders,
    ) -> Result<String> {
        self.ensure_running()?;
        let (seq, child_id) = self.sequencer.claim(&self.task_id).await;
        let found = ChildIdentity::Function(fn_name.to_owned());
        let digest = self.child_args_digest(&args)?;
        let stored = self.cache.get(&child_id).await;

        if let Some(sink) = &self.replay {
            sink.record(ReplayCall {
                seq,
                child_id: child_id.clone(),
                kind: CallKind::Detached,
                function: Some(fn_name.to_owned()),
                stored: stored_outcome(stored.as_ref()),
            });
            return match stored {
                None => Err(sink.stop(ReplayOutcome::NewEffect { child_id })),
                Some(p) => {
                    self.verify_in_replay(sink, &p, &found, Some(&args))?;
                    Ok(child_id)
                }
            };
        }

        if let Some(p) = &stored {
            ChildIdentity::verify(p, &found)?;
            self.verify_child_args(p, &args, &digest)?;
            self.note_replayed_step();
            return Ok(child_id);
        }

        self.effect_tracker.mark();
        let param = headers.apply(if args.is_empty() {
            Value::default()
        } else {
            codec::encode(&args)?
        });

        let engine = DurableEngine::new(self.transport.clone());
        let target = self.child_target(fn_name, false);
        let created = engine
            .create_detached_child_promise_for_run_with_version(
                &self.run_id,
                &child_id,
                &self.task_id,
                fn_name,
                version,
                param,
                &digest,
                target.as_deref(),
            )
            .await?;
        ChildIdentity::verify(&created, &found)?;
        self.verify_child_args(&created, &args, &digest)?;
        headers.verify(&created)?;

        Ok(child_id)
    }

    // ─── external promises ────────────────────────────────────────────────────

    /// Await an external promise by ID, creating it if it does not exist.
    ///
    /// The promise carries `workflow:external=true`, so the server never
    /// dispatches it and anyone holding the ID can settle it. It claims no
    /// sequence number: the promise store is its journal, and a settled
    /// promise returns the same outcome on every replay. A pending promise
    /// suspends the task, which the server resumes when the promise settles.
    pub async fn external(&self, id: &str) -> Result<Value> {
        self.await_promise(id, true).await
    }

    /// Await a promise that already exists, such as the ID `detached` returned.
    ///
    /// A missing promise is a `ClientError::Terminal`, since waiting for it
    /// could never end. Suspends like [`Context::external`].
    pub async fn await_handle(&self, id: &str) -> Result<Value> {
        self.await_promise(id, false).await
    }

    async fn await_promise(&self, id: &str, create: bool) -> Result<Value> {
        let result = self.await_promise_inner(id, create).await;
        self.note_abort(result)
    }

    async fn replay_wait(
        &self,
        sink: &ReplaySink,
        id: &str,
        external: bool,
    ) -> Result<Option<DurablePromise>> {
        let promise = match PromiseClient::new(self.transport.clone()).get(id).await {
            Ok(promise) => Some(promise),
            Err(ClientError::ServerError { code: 404, .. }) => None,
            Err(error) => return Err(error),
        };
        if external {
            sink.record(ReplayCall {
                seq: self.sequencer.position().await,
                child_id: id.to_owned(),
                kind: CallKind::External,
                function: None,
                stored: stored_outcome(promise.as_ref()),
            });
        }
        Ok(promise)
    }

    async fn await_promise_inner(&self, id: &str, create: bool) -> Result<Value> {
        self.ensure_running()?;
        if id.is_empty() {
            return Err(ClientError::Terminal("promise id must not be empty".into()));
        }
        if let Some(sink) = &self.replay {
            return match self.replay_wait(sink, id, create).await? {
                Some(p) if p.is_settled() => self.outcome_of(&p),
                Some(_) => Err(sink.stop(ReplayOutcome::Frontier {
                    child_id: id.to_owned(),
                })),
                None => Err(sink.stop(ReplayOutcome::NewEffect {
                    child_id: id.to_owned(),
                })),
            };
        }

        self.effect_tracker.mark();
        let promises = PromiseClient::new(self.transport.clone());
        let promise = if create {
            let (promise, _handle) = promises
                .create(CreateOptions::new(id, i64::MAX).tag("workflow:external", "true"))
                .await?;
            if !is_awaitable(&promise) {
                return Err(ClientError::Terminal(format!(
                    "promise {id} exists and is not external"
                )));
            }
            promise
        } else {
            match promises.get(id).await {
                Ok(p) => p,
                Err(ClientError::ServerError { code: 404, .. }) => {
                    return Err(ClientError::Terminal(format!(
                        "promise {id} does not exist"
                    )))
                }
                Err(e) => return Err(e),
            }
        };
        if promise.is_settled() {
            return self.outcome_of(&promise);
        }

        let suspended = self.suspend_on(id).await?;
        if suspended {
            Err(ClientError::NetworkError(anyhow::anyhow!(
                "task suspended waiting for promise"
            )))
        } else {
            let p = promises.get(id).await?;
            self.outcome_of(&p)
        }
    }

    // ─── ctx.signal_bind / ctx.signal_receive ────────────────────────────────

    /// Bind the current task to `generation` of a logical signal inbox.
    ///
    /// The task ID is this execution's lease ID. Bind does not consume a
    /// message, advance a cursor, or assign a sequence. A generation older
    /// than the active one returns a structured `generation_closed` error.
    /// A terminal inbox returns `workflow_finished`.
    pub async fn signal_bind(&self, inbox: &str, generation: u64) -> Result<SignalBindOutcome> {
        self.ensure_running()?;
        let result = SignalClient::new(self.transport.clone())
            .bind(SignalBindOptions::new(
                inbox,
                generation,
                &self.lease.task_id,
            ))
            .await;
        self.note_abort(result)
    }

    /// Receive from a logical signal inbox as the current task.
    ///
    /// The task ID and acquisition version come from this execution's lease.
    /// When `wait` is true and no message is available, the engine suspends
    /// the task and this call returns a suspension error; the next accepted
    /// send for the signal makes the task pending again. Replaying the same
    /// receive after the wake consumes the message. A non-waiting receive
    /// returns `message = None` when the queue is empty.
    ///
    /// Signal calls are live effects: a read-only replay stops at them.
    pub async fn signal_receive(&self, opts: SignalReceiveOptions) -> Result<SignalReceiveOutcome> {
        self.ensure_running()?;
        let opts = opts
            .task_id(self.lease.task_id.clone())
            .version(self.lease.version);
        let result = SignalClient::new(self.transport.clone())
            .receive(opts)
            .await;
        let result = match result {
            Ok(outcome) if outcome.waiting => Err(ClientError::NetworkError(anyhow::anyhow!(
                "task suspended waiting for signal"
            ))),
            other => other,
        };
        self.note_abort(result)
    }

    // ─── ctx.race / timed wait ────────────────────────────────────────────────

    /// Race child calls, external waits, and timers.
    ///
    /// The winner is the branch whose promise the engine settled first, by
    /// the origin's settlement sequence. A rejection counts as a settlement.
    /// The choice is recorded in a child of its own, so replay returns the
    /// same winner even when branches are read in a different order.
    ///
    /// Every child or external branch must be bounded with
    /// [`Race::timeout`] or [`Race::timeout_at`]. A timer is already bounded
    /// by its deadline. Losers keep running; they are not cancelled.
    pub async fn race(&self, race: Race) -> Result<RaceOutcome> {
        let result = self.race_inner(race, false).await;
        self.note_abort(result)
    }

    /// Wait for an external promise, or until `timeout` elapses.
    ///
    /// This is a race between the external wait and a workflow-owned timer.
    /// Approval must settle strictly before the deadline; at the deadline the
    /// timer wins. The losing SDK timer is settled after the choice is
    /// recorded, so its broker registration is purged. The external wait is
    /// never settled by the workflow.
    pub async fn timed_wait(&self, id: &str, timeout: Duration) -> Result<Value> {
        self.timed_wait_until(id, EpochMillis::new(deadline_after(timeout)))
            .await
    }

    /// [`Context::timed_wait`] with an absolute Unix-millisecond deadline.
    pub async fn timed_wait_until(&self, id: &str, deadline: EpochMillis) -> Result<Value> {
        let race = Race::new().external_unbounded(id).timer_until(deadline);
        let result = self.race_inner(race, true).await;
        let result = match result {
            Ok(RaceOutcome {
                branch: 0, value, ..
            }) => value,
            Ok(RaceOutcome {
                branch: 1,
                promise_id,
                ..
            }) => Err(ClientError::PromiseTimedOut { id: promise_id }),
            Ok(RaceOutcome { branch, .. }) => Err(ClientError::Transient(format!(
                "timed wait selected unexpected branch {branch}"
            ))),
            Err(error) => Err(error),
        };
        self.note_abort(result)
    }

    async fn race_inner(&self, race: Race, allow_unbounded_external: bool) -> Result<RaceOutcome> {
        self.ensure_running()?;
        if self.replay.is_some() {
            return self.race_replay(race, allow_unbounded_external).await;
        }

        self.effect_tracker.mark();
        let info = discover_engine(&self.transport).await?;
        require_capability(&info, SETTLEMENT_SEQUENCE_CAPABILITY)?;
        let branches = self.resolve_race_branches(&race, allow_unbounded_external)?;

        let (_choice_seq, choice_id) = self.sequencer.claim(&self.task_id).await;
        let stored_choice = self.cache.get(&choice_id).await;
        let mut existing_choice = None;
        if let Some(promise) = &stored_choice {
            ChildIdentity::verify(promise, &ChildIdentity::Function(RACE_FUNCTION.to_owned()))?;
            if promise.is_settled() {
                existing_choice = Some(self.decode_race_choice(promise)?);
            }
        }

        let promises = PromiseClient::new(self.transport.clone());
        let prepared = self.prepare_race_branches(&branches).await?;
        if stored_choice.is_none() {
            self.create_race_choice(&choice_id, &prepared).await?;
        }
        if let Some(choice) = &existing_choice {
            self.verify_race_choice(
                stored_choice.as_ref().expect("existing choice"),
                choice,
                &prepared,
            )?;
        }

        let winner = match existing_choice {
            Some(choice) => {
                let promise = self.race_branch_promise(&prepared[choice.winner]).await?;
                if !promise.is_settled() {
                    return Err(ClientError::Transient(format!(
                        "race choice names unsettled promise {}",
                        promise.id
                    )));
                }
                RaceOutcome {
                    branch: choice.winner,
                    promise_id: choice.promise_id.clone(),
                    value: self.outcome_of(&promise),
                }
            }
            None => {
                let awaited: Vec<String> =
                    prepared.iter().map(|branch| branch.id.clone()).collect();
                if self.suspend_on_many(&awaited).await? {
                    return Err(ClientError::NetworkError(anyhow::anyhow!(
                        "task suspended waiting for race"
                    )));
                }

                let mut settled = Vec::new();
                for (index, branch) in prepared.iter().enumerate() {
                    let promise = promises.get(&branch.id).await?;
                    if promise.is_settled() {
                        settled.push((index, promise));
                    }
                }
                let (winner_index, winner_promise) = select_race_winner(&settled)?;
                #[cfg(feature = "payload-protection")]
                let descriptors = if self.codec().is_protected() {
                    let alias = self.race_choice_alias(stored_choice.as_ref())?;
                    self.race_descriptors(&prepared, alias.as_ref())?
                } else {
                    prepared
                        .iter()
                        .map(PreparedRaceBranch::choice_branch)
                        .collect()
                };
                #[cfg(not(feature = "payload-protection"))]
                let descriptors: Vec<RaceChoiceBranch> = prepared
                    .iter()
                    .map(PreparedRaceBranch::choice_branch)
                    .collect();
                let choice = RaceChoice {
                    version: RACE_CHOICE_VERSION,
                    winner: winner_index,
                    promise_id: winner_promise.id.clone(),
                    branches: descriptors,
                };
                let encoded = codec::encode(&choice)?;
                let stored = promises.resolve(&choice_id, encoded).await?;
                let recorded = self.decode_race_choice(&stored)?;
                self.verify_race_choice(&stored, &recorded, &prepared)?;

                let promise = self.race_branch_promise(&prepared[recorded.winner]).await?;
                if !promise.is_settled() {
                    return Err(ClientError::Transient(format!(
                        "race choice names unsettled promise {}",
                        promise.id
                    )));
                }
                RaceOutcome {
                    branch: recorded.winner,
                    promise_id: recorded.promise_id.clone(),
                    value: self.outcome_of(&promise),
                }
            }
        };

        // A losing timer belongs to this workflow. Settling it purges the
        // broker registration; an external wait is never settled here.
        for (index, branch) in prepared.iter().enumerate() {
            if index == winner.branch {
                continue;
            }
            if matches!(branch.kind, PreparedRaceBranchKind::Timer) {
                promises.resolve_empty(&branch.id).await?;
            }
        }

        Ok(winner)
    }

    fn resolve_race_branches(
        &self,
        race: &Race,
        allow_unbounded_external: bool,
    ) -> Result<Vec<ResolvedRaceBranch>> {
        if race.branches.is_empty() {
            return Err(ClientError::Terminal(
                "race requires at least one branch".to_owned(),
            ));
        }

        let mut resolved = Vec::with_capacity(race.branches.len());
        for (index, branch) in race.branches.iter().enumerate() {
            let timeout_at = match &branch.kind {
                RaceBranchKind::Timer => match branch.timeout_at {
                    Some(timeout_at) if timeout_at != i64::MAX => timeout_at,
                    _ => {
                        return Err(ClientError::Terminal(format!(
                            "race timer branch {index} has no finite deadline"
                        )))
                    }
                },
                RaceBranchKind::External { .. }
                    if branch.timeout_at.is_none() && allow_unbounded_external =>
                {
                    i64::MAX
                }
                _ => match branch.timeout_at {
                    Some(timeout_at) if timeout_at != i64::MAX => timeout_at,
                    _ => {
                        return Err(ClientError::Terminal(format!(
                            "race branch {index} has no finite timeout"
                        )))
                    }
                },
            };

            let kind = match &branch.kind {
                RaceBranchKind::Child {
                    fn_name,
                    args,
                    rpc,
                    version,
                } => {
                    if let Some(version) = version.as_deref() {
                        validate_function_version(version).map_err(ClientError::Terminal)?;
                    }
                    ResolvedRaceBranchKind::Child {
                        fn_name: fn_name.clone(),
                        args: args.clone(),
                        rpc: *rpc,
                        version: version.clone(),
                    }
                }
                RaceBranchKind::External { id } => {
                    if id.is_empty() {
                        return Err(ClientError::Terminal(
                            "promise id must not be empty".to_owned(),
                        ));
                    }
                    ResolvedRaceBranchKind::External { id: id.clone() }
                }
                RaceBranchKind::Timer => ResolvedRaceBranchKind::Timer,
            };
            resolved.push(ResolvedRaceBranch { kind, timeout_at });
        }
        Ok(resolved)
    }

    async fn create_race_choice(
        &self,
        child_id: &str,
        _prepared: &[PreparedRaceBranch],
    ) -> Result<DurablePromise> {
        let mut tags = HashMap::new();
        tags.insert("workflow:fn".to_owned(), RACE_FUNCTION.to_owned());
        tags.insert("workflow:branch".to_owned(), self.task_id.clone());
        tags.insert("workflow:parent".to_owned(), self.task_id.clone());
        tags.insert(RUN_TAG.to_owned(), self.run_id.clone());
        #[cfg(feature = "payload-protection")]
        if let Some(codec) = self.codec().protected() {
            let descriptors = self.race_descriptors(_prepared, None)?;
            let logical = serde_json::to_value(&descriptors)?;
            tags.insert(
                crate::durable::ARGS_TAG.to_owned(),
                codec.fingerprint(&logical, None)?,
            );
        }
        let promises = PromiseClient::new(self.transport.clone());
        let (promise, _handle) = promises
            .create(CreateOptions::new(child_id, i64::MAX).tags(tags))
            .await?;
        ChildIdentity::verify(&promise, &ChildIdentity::Function(RACE_FUNCTION.to_owned()))?;
        Ok(promise)
    }

    async fn create_race_external(&self, id: &str, timeout_at: i64) -> Result<DurablePromise> {
        let promises = PromiseClient::new(self.transport.clone());
        let (promise, _handle) = promises
            .create(CreateOptions::new(id, timeout_at).tag("workflow:external", "true"))
            .await?;
        if !is_awaitable(&promise) {
            return Err(ClientError::Terminal(format!(
                "promise {id} exists and is not external"
            )));
        }
        Ok(promise)
    }

    async fn prepare_race_branches(
        &self,
        branches: &[ResolvedRaceBranch],
    ) -> Result<Vec<PreparedRaceBranch>> {
        let mut prepared = Vec::with_capacity(branches.len());
        for branch in branches {
            match &branch.kind {
                ResolvedRaceBranchKind::Child {
                    fn_name,
                    args,
                    version,
                    ..
                } => {
                    let (_seq, child_id) = self.sequencer.claim(&self.task_id).await;
                    let found = ChildIdentity::Function(fn_name.clone());
                    let digest = self.child_args_digest(args)?;
                    if let Some(stored) = self.cache.get(&child_id).await {
                        ChildIdentity::verify(&stored, &found)?;
                        self.verify_child_args(&stored, args, &digest)?;
                    }

                    let param = if args.is_empty() {
                        Value::default()
                    } else {
                        codec::encode(args)?
                    };
                    let target = self.child_target(fn_name, false);
                    let promise = DurableEngine::new(self.transport.clone())
                        .create_child_promise_with_timeout_for_run_with_version(
                            &self.run_id,
                            &child_id,
                            &self.task_id,
                            fn_name,
                            version.as_deref(),
                            param,
                            &digest,
                            target.as_deref(),
                            branch.timeout_at,
                        )
                        .await?;
                    ChildIdentity::verify(&promise, &found)?;
                    self.verify_child_args(&promise, args, &digest)?;
                    prepared.push(PreparedRaceBranch {
                        id: child_id,
                        kind: PreparedRaceBranchKind::Child {
                            fn_name: fn_name.clone(),
                        },
                        promise: Some(promise),
                        arguments: Some(args.clone()),
                    });
                }
                ResolvedRaceBranchKind::Timer => {
                    let (_seq, child_id) = self.sequencer.claim(&self.task_id).await;
                    if let Some(stored) = self.cache.get(&child_id).await {
                        ChildIdentity::verify(&stored, &ChildIdentity::Timer)?;
                    }
                    let mut tags = HashMap::new();
                    tags.insert("workflow:timer".to_owned(), "true".to_owned());
                    tags.insert("workflow:branch".to_owned(), self.task_id.clone());
                    tags.insert("workflow:parent".to_owned(), self.task_id.clone());
                    tags.insert(RUN_TAG.to_owned(), self.run_id.clone());
                    let promises = PromiseClient::new(self.transport.clone());
                    let (promise, _handle) = promises
                        .create(CreateOptions::new(&child_id, branch.timeout_at).tags(tags))
                        .await?;
                    ChildIdentity::verify(&promise, &ChildIdentity::Timer)?;
                    prepared.push(PreparedRaceBranch {
                        id: child_id,
                        kind: PreparedRaceBranchKind::Timer,
                        promise: Some(promise),
                        arguments: None,
                    });
                }
                ResolvedRaceBranchKind::External { id } => {
                    let promise = self.create_race_external(id, branch.timeout_at).await?;
                    prepared.push(PreparedRaceBranch {
                        id: id.clone(),
                        kind: PreparedRaceBranchKind::External,
                        promise: Some(promise),
                        arguments: None,
                    });
                }
            }
        }
        Ok(prepared)
    }

    fn decode_race_choice(&self, promise: &DurablePromise) -> Result<RaceChoice> {
        let value = self.outcome_of(promise)?;
        codec::decode::<RaceChoice>(&value)?.ok_or_else(|| {
            ClientError::Transient(format!("race choice {} has no value", promise.id))
        })
    }

    #[cfg_attr(not(feature = "payload-protection"), allow(dead_code))]
    fn race_descriptors(
        &self,
        prepared: &[PreparedRaceBranch],
        #[cfg(feature = "payload-protection")] alias: Option<&KeyAlias>,
    ) -> Result<Vec<RaceChoiceBranch>> {
        #[cfg(not(feature = "payload-protection"))]
        let _ = prepared;
        prepared
            .iter()
            .map(|branch| {
                #[allow(unused_mut)]
                let mut descriptor = branch.choice_branch();
                #[cfg(feature = "payload-protection")]
                if let (Some(codec), Some(arguments)) =
                    (self.codec().protected(), branch.arguments.as_ref())
                {
                    let logical = serde_json::to_value(arguments)?;
                    descriptor.args = Some(codec.fingerprint(&logical, alias)?);
                }
                Ok(descriptor)
            })
            .collect()
    }

    #[cfg(feature = "payload-protection")]
    fn race_choice_alias(
        &self,
        choice_promise: Option<&DurablePromise>,
    ) -> Result<Option<KeyAlias>> {
        #[cfg(feature = "payload-protection")]
        if let Some(codec) = self.codec().protected() {
            if let Some(recorded) =
                choice_promise.and_then(|promise| promise.tags.get(crate::durable::ARGS_TAG))
            {
                return codec.fingerprint_alias(recorded).map(Some);
            }
            return Ok(Some(codec.current_alias().clone()));
        }
        Ok(None)
    }

    fn verify_race_choice(
        &self,
        _choice_promise: &DurablePromise,
        choice: &RaceChoice,
        prepared: &[PreparedRaceBranch],
    ) -> Result<()> {
        #[cfg(feature = "payload-protection")]
        let descriptors = if let Some(codec) = self.codec().protected() {
            let Some(recorded) = _choice_promise.tags.get(crate::durable::ARGS_TAG) else {
                return Err(ClientError::UnsupportedEnvelope {
                    reason: "forbidden_clear_metadata".to_owned(),
                    alias: None,
                    origin: self.transport.origin().to_owned(),
                    field: Some("param".to_owned()),
                    promise_id: Some(Box::new(_choice_promise.id.clone())),
                });
            };
            let alias = codec.fingerprint_alias(recorded)?;
            let descriptors = self.race_descriptors(prepared, Some(&alias))?;
            let logical = serde_json::to_value(&descriptors)?;
            if !codec.verify_fingerprint(recorded, &logical)? {
                return Err(ClientError::Terminal(
                    "nondeterminism: recorded race choice does not match the current branches"
                        .to_owned(),
                ));
            }
            descriptors
        } else {
            prepared
                .iter()
                .map(PreparedRaceBranch::choice_branch)
                .collect()
        };
        #[cfg(not(feature = "payload-protection"))]
        let descriptors: Vec<RaceChoiceBranch> = prepared
            .iter()
            .map(PreparedRaceBranch::choice_branch)
            .collect();

        let matches = choice.version == RACE_CHOICE_VERSION
            && choice.winner < prepared.len()
            && choice.branches.len() == prepared.len()
            && choice.promise_id == prepared[choice.winner].id
            && choice.branches == descriptors;
        if matches {
            Ok(())
        } else {
            Err(ClientError::Terminal(
                "nondeterminism: recorded race choice does not match the current branches"
                    .to_owned(),
            ))
        }
    }

    async fn race_branch_promise(&self, branch: &PreparedRaceBranch) -> Result<DurablePromise> {
        match &branch.promise {
            Some(promise) => Ok(promise.clone()),
            None => {
                PromiseClient::new(self.transport.clone())
                    .get(&branch.id)
                    .await
            }
        }
    }

    async fn race_replay(&self, race: Race, allow_unbounded_external: bool) -> Result<RaceOutcome> {
        let sink = self
            .replay
            .clone()
            .expect("race replay requires a replay sink");
        let branches = self.resolve_race_branches(&race, allow_unbounded_external)?;

        let (choice_seq, choice_id) = self.sequencer.claim(&self.task_id).await;
        let stored_choice = self.cache.get(&choice_id).await;
        sink.record(ReplayCall {
            seq: choice_seq,
            child_id: choice_id.clone(),
            kind: CallKind::Step,
            function: Some(RACE_FUNCTION.to_owned()),
            stored: stored_outcome(stored_choice.as_ref()),
        });
        let Some(choice_promise) = stored_choice else {
            return Err(sink.stop(ReplayOutcome::NewEffect {
                child_id: choice_id,
            }));
        };
        ChildIdentity::verify(
            &choice_promise,
            &ChildIdentity::Function(RACE_FUNCTION.to_owned()),
        )?;
        if choice_promise.is_pending() {
            return Err(sink.stop(ReplayOutcome::Frontier {
                child_id: choice_id,
            }));
        }
        let choice = self.decode_race_choice(&choice_promise)?;

        let mut prepared = Vec::with_capacity(branches.len());
        for (index, branch) in branches.iter().enumerate() {
            match &branch.kind {
                ResolvedRaceBranchKind::Child {
                    fn_name, args, rpc, ..
                } => {
                    let (seq, child_id) = self.sequencer.claim(&self.task_id).await;
                    let stored = self.cache.get(&child_id).await;
                    sink.record(ReplayCall {
                        seq,
                        child_id: child_id.clone(),
                        kind: if *rpc { CallKind::Rpc } else { CallKind::Step },
                        function: Some(fn_name.clone()),
                        stored: stored_outcome(stored.as_ref()),
                    });
                    let Some(promise) = stored else {
                        return Err(sink.stop(ReplayOutcome::NewEffect { child_id }));
                    };
                    ChildIdentity::verify(&promise, &ChildIdentity::Function(fn_name.clone()))?;
                    self.verify_child_args(&promise, args, &self.child_args_digest(args)?)?;
                    prepared.push(PreparedRaceBranch {
                        id: child_id,
                        kind: PreparedRaceBranchKind::Child {
                            fn_name: fn_name.clone(),
                        },
                        promise: Some(promise),
                        arguments: Some(args.clone()),
                    });
                }
                ResolvedRaceBranchKind::Timer => {
                    let (seq, child_id) = self.sequencer.claim(&self.task_id).await;
                    let stored = self.cache.get(&child_id).await;
                    sink.record(ReplayCall {
                        seq,
                        child_id: child_id.clone(),
                        kind: CallKind::Sleep,
                        function: None,
                        stored: stored_outcome(stored.as_ref()),
                    });
                    let Some(promise) = stored else {
                        return Err(sink.stop(ReplayOutcome::NewEffect { child_id }));
                    };
                    ChildIdentity::verify(&promise, &ChildIdentity::Timer)?;
                    prepared.push(PreparedRaceBranch {
                        id: child_id,
                        kind: PreparedRaceBranchKind::Timer,
                        promise: Some(promise),
                        arguments: None,
                    });
                }
                ResolvedRaceBranchKind::External { id } => {
                    let promise = self.replay_wait(&sink, id, true).await?;
                    if promise.is_none() && index == choice.winner {
                        return Err(sink.stop(ReplayOutcome::NewEffect {
                            child_id: id.clone(),
                        }));
                    }
                    prepared.push(PreparedRaceBranch {
                        id: id.clone(),
                        kind: PreparedRaceBranchKind::External,
                        promise,
                        arguments: None,
                    });
                }
            }
        }

        self.verify_race_choice(&choice_promise, &choice, &prepared)?;
        let promise = self.race_branch_promise(&prepared[choice.winner]).await?;
        if !promise.is_settled() {
            return Err(ClientError::Transient(format!(
                "race choice names unsettled promise {}",
                promise.id
            )));
        }
        Ok(RaceOutcome {
            branch: choice.winner,
            promise_id: choice.promise_id.clone(),
            value: self.outcome_of(&promise),
        })
    }

    // ─── ctx.version ──────────────────────────────────────────────────────────

    /// The version of a code change this run should follow.
    ///
    /// `latest` is a positive integer; `0` means the code as it was before the
    /// change existed. A stored decision is always returned as is. Otherwise a
    /// run that already went past this point under old code gets `0`, and a
    /// run reaching it for the first time gets `latest`. The decision is
    /// persisted in the marker `<parent>/version/<change_id>`, which never
    /// consumes a sequence number.
    pub async fn version(&self, change_id: &str, latest: u32) -> Result<u32> {
        let result = self.version_inner(change_id, latest).await;
        self.note_abort(result)
    }

    async fn version_inner(&self, change_id: &str, latest: u32) -> Result<u32> {
        self.ensure_running()?;
        if latest == 0 {
            return Err(anyhow::anyhow!("version: latest must be positive").into());
        }
        if change_id.is_empty() {
            return Err(anyhow::anyhow!("version: change_id must not be empty").into());
        }

        let marker_id = format!("{}/version/{}", self.task_id, change_id);
        let promises = PromiseClient::new(self.transport.clone());
        let existing = match promises.get(&marker_id).await {
            Ok(p) => Some(p),
            Err(ClientError::ServerError { code: 404, .. }) => None,
            Err(e) => return Err(version_transient(&marker_id, e)),
        };

        if let Some(p) = existing.as_ref().filter(|p| p.is_resolved()) {
            return self.stored_version(p);
        }

        let decided = match existing.as_ref().map(|p| {
            self.decode_stored_value(&p.param, &p.id, "param", false)
                .and_then(|value| codec::decode::<u32>(&value))
        }) {
            Some(Ok(Some(v))) => v,
            _ => {
                if self.sequencer.position().await < self.cache.journal_len().await {
                    0
                } else {
                    latest
                }
            }
        };

        if self.replay.is_some() {
            return Ok(decided);
        }

        self.effect_tracker.mark();
        let encoded = codec::encode(&decided)?;
        if existing.is_none() {
            let opts = CreateOptions::new(&marker_id, i64::MAX)
                .param(encoded.clone())
                .tag("workflow:version", change_id);
            let (created, _handle) = promises.create(opts).await.map_err(|error| {
                if let ClientError::ParentCanceled { parent_id } = &error {
                    if parent_id == &self.task_id {
                        self.cancellation.observe();
                    }
                }
                version_transient(&marker_id, error)
            })?;
            if created.is_resolved() {
                return self.stored_version(&created);
            }
        }
        promises
            .resolve(&marker_id, encoded)
            .await
            .map_err(|e| version_transient(&marker_id, e))?;
        Ok(decided)
    }

    // ─── ctx.now / ctx.random / ctx.uuid ──────────────────────────────────────

    /// The current wall-clock time, recorded in the journal.
    ///
    /// The first run stores the value; replay returns the stored value. The
    /// call claims a sequence number like any other, with the reserved
    /// identity `durable-nats:now`.
    pub async fn now(&self) -> Result<EpochMillis> {
        self.recorded(CallKind::Now, NOW_FUNCTION, EpochMillis::now)
            .await
    }

    /// A random float in `[0, 1)`, recorded in the journal.
    ///
    /// The first run stores the value; replay returns the stored value. The
    /// call claims a sequence number like any other, with the reserved
    /// identity `durable-nats:random`.
    pub async fn random(&self) -> Result<UnitInterval> {
        self.recorded(CallKind::Random, RANDOM_FUNCTION, UnitInterval::sample)
            .await
    }

    /// A canonical lowercase RFC 4122 version 4 UUID, recorded in the journal.
    ///
    /// The first run stores the value; replay returns the stored value. The
    /// call claims a sequence number like any other, with the reserved
    /// identity `durable-nats:uuid`.
    pub async fn uuid(&self) -> Result<Uuid> {
        self.recorded(CallKind::Uuid, UUID_FUNCTION, Uuid::sample)
            .await
    }

    async fn recorded<T>(
        &self,
        kind: CallKind,
        name: &str,
        produce: impl FnOnce() -> T,
    ) -> Result<T>
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        let result = self.recorded_inner(kind, name, produce).await;
        self.note_abort(result)
    }

    async fn recorded_inner<T>(
        &self,
        kind: CallKind,
        name: &str,
        produce: impl FnOnce() -> T,
    ) -> Result<T>
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        self.ensure_running()?;
        let (seq, child_id) = self.sequencer.claim(&self.task_id).await;
        let found = ChildIdentity::Function(name.to_owned());
        let stored = self.cache.get(&child_id).await;

        if let Some(sink) = &self.replay {
            let p = self
                .replay_lookup(sink, seq, kind, Some(name), &child_id, &found, None, stored)
                .await?;
            return self.decode_recorded(&p);
        }

        if let Some(p) = &stored {
            ChildIdentity::verify(p, &found)?;
            if p.is_settled() {
                self.note_replayed_step();
                return self.decode_recorded(p);
            }
        }

        self.effect_tracker.mark();
        let value = produce();
        let encoded = codec::encode(&value)?;
        let promises = PromiseClient::new(self.transport.clone());
        let mut tags = HashMap::new();
        tags.insert("workflow:fn".to_owned(), name.to_owned());
        tags.insert("workflow:branch".to_owned(), self.task_id.clone());
        tags.insert("workflow:parent".to_owned(), self.task_id.clone());
        let (created, _handle) = promises
            .create(CreateOptions::new(&child_id, i64::MAX).tags(tags))
            .await?;
        ChildIdentity::verify(&created, &found)?;
        // A racing execution may have retained the value first. The engine's
        // create or settle reply is authoritative for every execution.
        if created.is_settled() {
            self.cache.insert(created.clone()).await;
            return self.decode_recorded(&created);
        }

        let settled = promises.resolve(&child_id, encoded).await?;
        self.cache.insert(settled.clone()).await;
        self.decode_recorded(&settled)
    }

    fn decode_recorded<T: serde::de::DeserializeOwned>(
        &self,
        promise: &DurablePromise,
    ) -> Result<T> {
        let value = self.outcome_of(promise)?;
        codec::decode::<T>(&value)?
            .ok_or_else(|| anyhow::anyhow!("recorded value {} has no data", promise.id).into())
    }

    fn stored_version(&self, marker: &DurablePromise) -> Result<u32> {
        let value = self.decode_stored_value(&marker.value, &marker.id, "value", false)?;
        codec::decode::<u32>(&value)?
            .ok_or_else(|| anyhow::anyhow!("version marker {} has no value", marker.id).into())
    }

    // ─── internals ────────────────────────────────────────────────────────────

    fn note_abort<T>(&self, result: Result<T>) -> Result<T> {
        match &result {
            Err(ClientError::ParentCanceled { parent_id }) if parent_id == &self.task_id => {
                self.cancellation.observe();
            }
            Err(e) if e.is_ambiguous_reply() => self.sequencer.mark_ambiguous(),
            Err(e) if e.is_infrastructure() => self.sequencer.mark_aborted(),
            _ => {}
        }
        result
    }

    fn ensure_running(&self) -> Result<()> {
        self.ensure_active()?;
        if self.cache.requires_restore() {
            return Err(ClientError::Terminal(
                "restore required before journal calls".into(),
            ));
        }
        Ok(())
    }

    fn ensure_active(&self) -> Result<()> {
        match &self.replay {
            Some(sink) if sink.is_stopped() => Err(ClientError::ReplayStopped),
            _ if self.cancellation.is_canceled() => Err(ClientError::RunCanceled {
                id: self.task_id.clone(),
                version: self.lease.version,
            }),
            _ => Ok(()),
        }
    }

    fn verify_in_replay(
        &self,
        sink: &ReplaySink,
        stored: &DurablePromise,
        found: &ChildIdentity,
        args: Option<&[Value]>,
    ) -> Result<()> {
        let result = ChildIdentity::verify(stored, found).and_then(|()| match args {
            Some(args) => {
                let digest = self.child_args_digest(args)?;
                self.verify_child_args(stored, args, &digest)
            }
            None => Ok(()),
        });
        result.inspect_err(|e| {
            if let ClientError::Nondeterminism {
                child_id,
                expected,
                found,
            } = e
            {
                sink.stop(ReplayOutcome::Diverged {
                    child_id: child_id.clone(),
                    expected: expected.clone(),
                    found: found.clone(),
                });
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn replay_lookup(
        &self,
        sink: &ReplaySink,
        seq: u32,
        kind: CallKind,
        function: Option<&str>,
        child_id: &str,
        found: &ChildIdentity,
        args: Option<&[Value]>,
        stored: Option<DurablePromise>,
    ) -> Result<DurablePromise> {
        sink.record(ReplayCall {
            seq,
            child_id: child_id.to_owned(),
            kind,
            function: function.map(str::to_owned),
            stored: stored_outcome(stored.as_ref()),
        });
        let p = match stored {
            Some(p) => p,
            None => {
                return Err(sink.stop(ReplayOutcome::NewEffect {
                    child_id: child_id.to_owned(),
                }))
            }
        };
        self.verify_in_replay(sink, &p, found, args)?;
        if p.is_pending() {
            return Err(sink.stop(ReplayOutcome::Frontier {
                child_id: child_id.to_owned(),
            }));
        }
        Ok(p)
    }
}

fn is_awaitable(promise: &DurablePromise) -> bool {
    let tag = |key: &str| promise.tags.get(key).map(String::as_str);
    tag("workflow:external") == Some("true")
        || tag("workflow:timer") == Some("true")
        || tag("workflow:scope") == Some("global")
        || tag("workflow:target").is_some_and(|t| !t.is_empty())
}

fn select_race_winner(settled: &[(usize, DurablePromise)]) -> Result<(usize, DurablePromise)> {
    let mut best: Option<(u64, usize, DurablePromise)> = None;
    for (index, promise) in settled {
        let seq = promise.settlement_seq.ok_or_else(|| {
            ClientError::Terminal(format!(
                "settled promise {} has no settlement sequence",
                promise.id
            ))
        })?;
        if best
            .as_ref()
            .is_none_or(|(best_seq, best_index, _)| (seq, *index) < (*best_seq, *best_index))
        {
            best = Some((seq, *index, promise.clone()));
        }
    }
    best.map(|(_, index, promise)| (index, promise))
        .ok_or_else(|| ClientError::Transient("race resumed with no settled branch".to_owned()))
}

fn stored_outcome(stored: Option<&DurablePromise>) -> StoredOutcome {
    match stored {
        None => StoredOutcome::Absent,
        Some(p) if p.is_pending() => StoredOutcome::Pending,
        Some(p) if p.is_resolved() => StoredOutcome::Resolved(p.value.clone()),
        Some(p) => StoredOutcome::Rejected(p.value.clone()),
    }
}

fn version_transient(marker_id: &str, error: ClientError) -> ClientError {
    if error.is_ambiguous_reply() {
        return error;
    }
    ClientError::Transient(format!("version marker {marker_id}: {error}"))
}
