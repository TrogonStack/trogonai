//! Seeded model of workers, broker delivery, and the engine under test.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use durable_nats::journal::{ERROR_HEADER, MARKER_INFLIGHT, TAG_FN, TAG_MARKER};
use durable_nats::protocol::{
    Promise, RawRequest, RequestHead, Task, Value, MAX_TIMESTAMP_MS, TAG_BRANCH, TAG_EXTERNAL,
    TAG_PARENT, TAG_TARGET, TAG_TIMER, TASK_TIMEOUT_TYPE_LEASE, TASK_TIMEOUT_TYPE_RETRY, VERSION,
};
use durable_nats::store::OriginState;
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue, Value as JsonValue};

use super::engine::{Engine, Published, Reply, SimEngine, ORIGIN};
use super::invariants::{
    check_acquire_expired_promise, check_progress, check_task_timeout_state,
    check_task_timeout_transition, check_timer_progress, check_timer_transition, durable_view,
    observe_terminal, PromiseSummary, TerminalMap, TerminalRecord, Violation,
};

pub const ROOT_ID: &str = "root";
pub const UNSAFE_CHILD_ID: &str = "root/unsafe";
pub const TIMER_CHILD_ID: &str = "root/timer";
pub const EXTERNAL_CHILD_ID: &str = "root/external";
pub const TIMER_WAIT_MS: i64 = 30_000;
pub const LEASE_TTL_MS: i64 = 7_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Normal,
    BrokenWorker,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutKind {
    Lease,
    Retry,
}

impl TimeoutKind {
    fn timeout_type(self) -> i32 {
        match self {
            TimeoutKind::Lease => TASK_TIMEOUT_TYPE_LEASE,
            TimeoutKind::Retry => TASK_TIMEOUT_TYPE_RETRY,
        }
    }

    fn name(self) -> &'static str {
        match self {
            TimeoutKind::Lease => "lease",
            TimeoutKind::Retry => "retry",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Workload {
    Sequential { steps: usize },
    TimerWait,
    ExternalWait,
    NonIdempotent,
}

impl Workload {
    pub fn name(&self) -> String {
        match self {
            Workload::Sequential { steps } => format!("sequential_{steps}"),
            Workload::TimerWait => "timer_wait".to_owned(),
            Workload::ExternalWait => "external_wait".to_owned(),
            Workload::NonIdempotent => "non_idempotent".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    Deliver { slot: usize },
    WorkerRequest { worker: usize },
    Crash { worker: usize },
    Replace { slot: usize },
    ReplaceKeepOld { slot: usize },
    Duplicate { worker: usize },
    DropReply { worker: usize },
    AdvanceClock { millis: i64 },
    TimerSweep,
    RecoverySweep,
    SettleExternal,
    Release { worker: usize },
    ZombieRequest { slot: usize },
    ZombieRelease { slot: usize },
    ZombieFence { slot: usize },
    EarlyTimeout { timeout: TimeoutKind },
    DuplicateTimeout { timeout: TimeoutKind },
    StaleTimeout { timeout: TimeoutKind },
    StaleAcquire { worker: usize },
    ForeignHeartbeat { worker: usize },
    OwnerHeartbeat { worker: usize },
    ExpiredPromiseAcquire,
    TimeoutStateProbe,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bounds {
    pub events: usize,
    pub quiesce_rounds: usize,
    pub quiesce_window_ms: i64,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            events: 64,
            quiesce_rounds: 256,
            quiesce_window_ms: 300_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunConfig {
    pub seed: u64,
    pub workload: Workload,
    pub bounds: Bounds,
    pub mode: Mode,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FaultStats {
    pub crashes: u64,
    pub crashes_inflight: u64,
    pub duplicates: u64,
    pub duplicates_inflight: u64,
    pub lost_replies: u64,
    pub lost_replies_inflight: u64,
    pub clock_advances: u64,
    pub clock_advances_inflight: u64,
    pub stale_rejected: u64,
    pub stale_rejected_inflight: u64,
    pub timer_wakes: u64,
    pub recovery_sweeps: u64,
    pub lease_replacements: u64,
    pub client_settles: u64,
    pub releases: u64,
    pub sweeps: u64,
    pub terminal_readbacks: u64,
    pub kept_old_workers: u64,
    pub non_idempotent_zombies: u64,
    pub stale_heartbeats: u64,
    pub stale_fences: u64,
    pub stale_suspends: u64,
    pub stale_releases: u64,
    pub stale_fulfills: u64,
    pub stale_acquires: u64,
    pub foreign_heartbeats: u64,
    pub stale_version_heartbeats: u64,
    pub early_lease_timeouts: u64,
    pub early_retry_timeouts: u64,
    pub duplicate_lease_timeouts: u64,
    pub duplicate_retry_timeouts: u64,
    pub stale_lease_timeouts: u64,
    pub stale_retry_timeouts: u64,
    pub stale_retry_timeouts_acquired: u64,
    pub expired_promise_acquires: u64,
    pub state_mismatched_timeouts: u64,
}

impl FaultStats {
    pub fn merge(&mut self, other: &FaultStats) {
        self.crashes += other.crashes;
        self.crashes_inflight += other.crashes_inflight;
        self.duplicates += other.duplicates;
        self.duplicates_inflight += other.duplicates_inflight;
        self.lost_replies += other.lost_replies;
        self.lost_replies_inflight += other.lost_replies_inflight;
        self.clock_advances += other.clock_advances;
        self.clock_advances_inflight += other.clock_advances_inflight;
        self.stale_rejected += other.stale_rejected;
        self.stale_rejected_inflight += other.stale_rejected_inflight;
        self.timer_wakes += other.timer_wakes;
        self.recovery_sweeps += other.recovery_sweeps;
        self.lease_replacements += other.lease_replacements;
        self.client_settles += other.client_settles;
        self.releases += other.releases;
        self.sweeps += other.sweeps;
        self.terminal_readbacks += other.terminal_readbacks;
        self.kept_old_workers += other.kept_old_workers;
        self.non_idempotent_zombies += other.non_idempotent_zombies;
        self.stale_heartbeats += other.stale_heartbeats;
        self.stale_fences += other.stale_fences;
        self.stale_suspends += other.stale_suspends;
        self.stale_releases += other.stale_releases;
        self.stale_fulfills += other.stale_fulfills;
        self.stale_acquires += other.stale_acquires;
        self.foreign_heartbeats += other.foreign_heartbeats;
        self.stale_version_heartbeats += other.stale_version_heartbeats;
        self.early_lease_timeouts += other.early_lease_timeouts;
        self.early_retry_timeouts += other.early_retry_timeouts;
        self.duplicate_lease_timeouts += other.duplicate_lease_timeouts;
        self.duplicate_retry_timeouts += other.duplicate_retry_timeouts;
        self.stale_lease_timeouts += other.stale_lease_timeouts;
        self.stale_retry_timeouts += other.stale_retry_timeouts;
        self.stale_retry_timeouts_acquired += other.stale_retry_timeouts_acquired;
        self.expired_promise_acquires += other.expired_promise_acquires;
        self.state_mismatched_timeouts += other.state_mismatched_timeouts;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub trace_digest: String,
    pub trace: Vec<String>,
    pub stats: FaultStats,
    pub final_promises: BTreeMap<String, PromiseSummary>,
    pub effect_counts: BTreeMap<String, u64>,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub violation: Violation,
    pub config: Box<RunConfig>,
    pub trace: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecuteDelivery {
    task_id: String,
    version: i32,
}

#[derive(Debug, Clone)]
struct ScheduledTimer {
    subject: String,
    deliver_at: i64,
    kind: String,
    request: RawRequest,
}

fn scheduled_projection(timers: &[ScheduledTimer]) -> Vec<(String, i64, String, String)> {
    timers
        .iter()
        .map(|timer| {
            (
                timer.subject.clone(),
                timer.deliver_at,
                timer.kind.clone(),
                timer.request.data.get().to_owned(),
            )
        })
        .collect()
}

#[derive(Debug, Clone)]
struct TimeoutMeta {
    task_id: String,
    version: i32,
    timeout_type: i32,
    timeout_at: i64,
}

fn timeout_meta(request: &RawRequest) -> Option<TimeoutMeta> {
    if request.kind != "task.timeout" {
        return None;
    }
    let data: JsonValue = serde_json::from_str(request.data.get()).ok()?;
    Some(TimeoutMeta {
        task_id: data.get("id")?.as_str()?.to_owned(),
        version: i32::try_from(data.get("version")?.as_i64()?).ok()?,
        timeout_type: i32::try_from(data.get("type")?.as_i64()?).ok()?,
        timeout_at: data.get("timeoutAt")?.as_i64()?,
    })
}

#[derive(Default)]
struct Broker {
    execute_queue: VecDeque<ExecuteDelivery>,
    scheduled: Vec<ScheduledTimer>,
    last_execute: Option<ExecuteDelivery>,
    delivered_timeouts: Vec<RawRequest>,
}

#[derive(Debug, Clone)]
enum RootPhase {
    Decide,
    CreateChild,
    SuspendChild { child: String },
    Fulfill { state: String, value: Value },
}

#[derive(Debug, Clone)]
struct RootAttempt {
    version: i32,
    phase: RootPhase,
    preload: Vec<Promise>,
}

#[derive(Debug, Clone)]
enum StepPhase {
    Heartbeat,
    RunEffect,
    ProbeMarkers {
        next: usize,
    },
    CreateMarker {
        next: usize,
    },
    Fulfill {
        state: String,
        value: Value,
        marker: Option<String>,
    },
    ResolveMarker {
        marker: String,
    },
}

#[derive(Debug, Clone)]
struct StepAttempt {
    task_id: String,
    version: i32,
    unsafe_effect: bool,
    phase: StepPhase,
}

#[derive(Debug, Clone)]
enum Attempt {
    Root(RootAttempt),
    Step(StepAttempt),
}

impl Attempt {
    fn version(&self) -> i32 {
        match self {
            Attempt::Root(attempt) => attempt.version,
            Attempt::Step(attempt) => attempt.version,
        }
    }
}

struct Worker {
    pid: String,
    alive: bool,
    zombie: bool,
    inbox: VecDeque<ExecuteDelivery>,
    handling: BTreeSet<(String, i32)>,
    active: Option<Attempt>,
    last_attempt: Option<(String, i32)>,
    drop_next_reply: bool,
    readback: Option<String>,
}

impl Worker {
    fn new(pid: String) -> Self {
        Self {
            pid,
            alive: true,
            zombie: false,
            inbox: VecDeque::new(),
            handling: BTreeSet::new(),
            active: None,
            last_attempt: None,
            drop_next_reply: false,
            readback: None,
        }
    }

    fn forget_attempt(&mut self) {
        if let Some(attempt) = &self.active {
            self.last_attempt = Some(match attempt {
                Attempt::Root(root) => (ROOT_ID.to_owned(), root.version),
                Attempt::Step(step) => (step.task_id.clone(), step.version),
            });
        }
        self.active = None;
        self.handling.clear();
    }
}

pub struct Simulator<E: Engine> {
    config: RunConfig,
    engine: E,
    broker: Broker,
    workers: Vec<Worker>,
    active_slots: Vec<usize>,
    retired_by_slot: Vec<Vec<usize>>,
    effect_counts: BTreeMap<String, u64>,
    seen_terminal: TerminalMap,
    stats: FaultStats,
    trace: Vec<String>,
    corr_counter: u64,
}

impl Simulator<SimEngine> {
    pub fn new(config: RunConfig) -> Self {
        Self::with_engine(config, SimEngine::new())
    }
}

impl<E: Engine> Simulator<E> {
    pub fn with_engine(config: RunConfig, engine: E) -> Self {
        let workers = (0..3)
            .map(|slot| Worker::new(format!("w{}-{slot}", config.seed)))
            .collect();
        Self {
            config,
            engine,
            broker: Broker::default(),
            workers,
            active_slots: vec![0, 1, 2],
            retired_by_slot: vec![Vec::new(), Vec::new(), Vec::new()],
            effect_counts: BTreeMap::new(),
            seen_terminal: TerminalMap::new(),
            stats: FaultStats::default(),
            trace: Vec::new(),
            corr_counter: 0,
        }
    }

    pub async fn run(mut self) -> Result<RunReport, Failure> {
        if let Err(violation) = self.create_root().await {
            return Err(self.failure(violation));
        }
        let events = self.config.events.clone();
        for (index, event) in events.iter().enumerate() {
            self.trace
                .push(format!("event {index} {}", event_name(event)));
            if let Err(violation) = self.apply_event(event).await {
                return Err(self.failure(violation));
            }
        }
        if let Err(violation) = self.quiesce().await {
            return Err(self.failure(violation));
        }
        if let Err(violation) = self.final_checks().await {
            return Err(self.failure(violation));
        }
        self.trace.push(format!(
            "final {}",
            trace_digest(&[durable_view(&self.engine.state())])
        ));
        self.trace.push(format!(
            "effects {}",
            serde_json::to_string(&self.effect_counts).unwrap_or_default()
        ));
        Ok(self.report())
    }

    fn report(&self) -> RunReport {
        let trace_digest = trace_digest(&self.trace);
        let state = self.engine.state();
        let final_promises = state
            .promises
            .values()
            .map(|promise| (promise.id.clone(), PromiseSummary::from_stored(promise)))
            .collect();
        RunReport {
            trace_digest,
            trace: self.trace.clone(),
            stats: self.stats.clone(),
            final_promises,
            effect_counts: self.effect_counts.clone(),
        }
    }

    fn failure(&self, violation: Violation) -> Failure {
        Failure {
            violation,
            config: Box::new(self.config.clone()),
            trace: self.trace.clone(),
        }
    }

    fn next_corr(&mut self) -> String {
        self.corr_counter += 1;
        format!("sim-{}-{}", self.config.seed, self.corr_counter)
    }

    fn request(&mut self, kind: &str, data: JsonValue) -> RawRequest {
        let corr_id = self.next_corr();
        RawRequest {
            kind: kind.to_owned(),
            head: RequestHead {
                corr_id,
                version: VERSION.to_owned(),
                origin: ORIGIN.to_owned(),
                debug_time: None,
            },
            data: RawValue::from_string(data.to_string()).expect("request data is valid JSON"),
        }
    }

    async fn create_root(&mut self) -> Result<(), Violation> {
        let tags = json!({
            TAG_TARGET: "nats://workers.sim",
            TAG_BRANCH: ROOT_ID,
            TAG_FN: "root",
        });
        let request = self.request(
            "promise.create",
            json!({
                "id": ROOT_ID,
                "timeoutAt": MAX_TIMESTAMP_MS,
                "param": {"data": self.config.workload.name()},
                "tags": tags,
            }),
        );
        let reply = self
            .call_engine(&request, "client create root", false)
            .await?;
        if reply.status() != 200 {
            return Err(Violation::new(
                "setup",
                format!("root create returned {}", reply.status()),
            ));
        }
        Ok(())
    }
    async fn timer_sweep(&mut self) -> Result<bool, Violation> {
        self.stats.sweeps += 1;
        let now = self.engine.now();
        let mut due: Vec<ScheduledTimer> = Vec::new();
        let mut pending = Vec::new();
        for timer in self.broker.scheduled.drain(..) {
            if timer.deliver_at <= now {
                due.push(timer);
            } else {
                pending.push(timer);
            }
        }
        self.broker.scheduled = pending;
        due.sort_by(|left, right| {
            (
                left.deliver_at,
                &left.subject,
                &left.kind,
                left.request.data.get(),
            )
                .cmp(&(
                    right.deliver_at,
                    &right.subject,
                    &right.kind,
                    right.request.data.get(),
                ))
        });
        let delivered = !due.is_empty();
        for timer in due {
            self.stats.timer_wakes += 1;
            self.deliver_timeout(timer, "timer wake").await?;
        }
        let sweep = self.request("promise.get", json!({"id": "__simulation_sweep__"}));
        self.call_engine(&sweep, "timer sweep", false).await?;
        Ok(delivered)
    }

    async fn deliver_timeout(
        &mut self,
        timer: ScheduledTimer,
        context: &str,
    ) -> Result<(), Violation> {
        if timeout_meta(&timer.request).is_some() {
            self.broker.delivered_timeouts.push(timer.request.clone());
        }
        self.call_engine(&timer.request, context, false).await?;
        Ok(())
    }

    fn record_timeout_request(&mut self, request: &RawRequest) {
        if timeout_meta(request).is_some() {
            self.broker.delivered_timeouts.push(request.clone());
        }
    }

    async fn quiesce(&mut self) -> Result<(), Violation> {
        if !self
            .active_slots
            .iter()
            .any(|index| self.workers[*index].alive)
        {
            let healthy = self.workers.len();
            self.workers
                .push(Worker::new(format!("w{}-healthy", self.config.seed)));
            self.active_slots.fill(healthy);
        } else {
            let healthy = self
                .active_slots
                .iter()
                .copied()
                .find(|index| self.workers[*index].alive)
                .unwrap();
            self.active_slots.fill(healthy);
        }
        let healthy = self.active_slots[0];
        let window_end = self
            .engine
            .now()
            .saturating_add(self.config.bounds.quiesce_window_ms);
        for _ in 0..self.config.bounds.quiesce_rounds {
            let mut progressed = false;
            while let Some(delivery) = self.broker.execute_queue.pop_front() {
                self.workers[healthy].inbox.push_back(delivery);
                progressed = true;
            }
            loop {
                let did_work = self.worker_step(healthy).await?;
                if !did_work {
                    break;
                }
                progressed = true;
            }
            if self.timer_sweep().await? {
                progressed = true;
            }
            self.engine.recover_outbox().await;
            self.trace.extend(self.engine.drain_trace());
            self.ingest_published();
            let now = self.engine.now();
            let next_timer = self
                .broker
                .scheduled
                .iter()
                .filter(|timer| timer.deliver_at > now)
                .map(|timer| timer.deliver_at)
                .min();
            if let Some(next) = next_timer {
                let relevant = next <= now.saturating_add(durable_nats::constants::MAX_TTL_MS);
                if relevant && next <= window_end {
                    let in_flight = self.in_flight();
                    self.engine.advance_clock(next - now);
                    self.stats.clock_advances += 1;
                    if in_flight {
                        self.stats.clock_advances_inflight += 1;
                    }
                    continue;
                }
            }
            if !progressed {
                break;
            }
        }
        while let Some(delivery) = self.broker.execute_queue.pop_front() {
            self.workers[healthy].inbox.push_back(delivery);
        }
        for _ in 0..self.config.bounds.quiesce_rounds {
            if !self.worker_step(healthy).await? {
                break;
            }
        }
        self.timer_sweep().await?;
        self.engine.recover_outbox().await;
        self.trace.extend(self.engine.drain_trace());
        self.ingest_published();
        Ok(())
    }

    async fn final_checks(&mut self) -> Result<(), Violation> {
        let state = self.engine.state();
        check_timer_progress(&state, self.engine.now())?;
        check_progress(&state, self.engine.now(), ROOT_ID)?;
        if self
            .effect_counts
            .get(UNSAFE_CHILD_ID)
            .is_some_and(|count| *count > 1)
        {
            return Err(Violation::new(
                "effect_invocations",
                format!(
                    "non-idempotent effect {UNSAFE_CHILD_ID} ran {} times",
                    self.effect_counts[UNSAFE_CHILD_ID]
                ),
            ));
        }
        self.check_terminal_readback().await?;
        self.check_read_paths().await?;
        Ok(())
    }

    /// Every terminal promise must keep returning its first settlement.
    async fn check_terminal_readback(&mut self) -> Result<(), Violation> {
        let state = self.engine.state();
        let mut ids: Vec<String> = state
            .promises
            .values()
            .filter(|promise| promise.is_settled())
            .map(|promise| promise.id.clone())
            .collect();
        ids.sort();
        for id in ids {
            let record = TerminalRecord::of(&state.promises[&id]);
            let before = durable_view(&self.engine.state());
            let request = self.request(
                "promise.settle",
                json!({
                    "id": id,
                    "state": "resolved",
                    "value": {"data": "conflicting-settlement"},
                }),
            );
            let reply = self
                .call_engine(&request, "terminal settlement readback", false)
                .await?;
            self.stats.terminal_readbacks += 1;
            if reply.status() != 200 {
                return Err(Violation::new(
                    "terminal_readback",
                    format!("settle readback for {id} returned {}", reply.status()),
                ));
            }
            let promise: Promise = serde_json::from_value(reply.body["data"]["promise"].clone())
                .map_err(|error| {
                    Violation::new(
                        "terminal_readback",
                        format!("settle readback for {id}: {error}"),
                    )
                })?;
            if !record.matches(&promise) {
                return Err(Violation::new(
                    "terminal_readback",
                    format!(
                        "settle readback for {id} returned {} instead of {}",
                        promise.state, record.state
                    ),
                ));
            }
            if durable_view(&self.engine.state()) != before {
                return Err(Violation::new(
                    "terminal_readback",
                    format!("settle readback for {id} changed durable state"),
                ));
            }
        }
        Ok(())
    }

    async fn check_read_paths(&mut self) -> Result<(), Violation> {
        let state = self.engine.state();
        let mut promise_ids: Vec<String> = state.promises.keys().cloned().collect();
        promise_ids.sort();
        for id in &promise_ids {
            let request = self.request("promise.get", json!({"id": id}));
            let reply = self
                .call_engine(&request, "read promise.get", false)
                .await?;
            if reply.status() != 200 {
                return Err(Violation::new(
                    "read_paths",
                    format!("promise.get {id} returned {}", reply.status()),
                ));
            }
            let promise: Promise = serde_json::from_value(reply.body["data"]["promise"].clone())
                .map_err(|error| {
                    Violation::new("read_paths", format!("promise.get {id}: {error}"))
                })?;
            let direct = &state.promises[id];
            if promise.state != direct.state
                || serde_json::to_value(&promise.value).unwrap_or(JsonValue::Null)
                    != serde_json::to_value(&direct.value).unwrap_or(JsonValue::Null)
            {
                return Err(Violation::new(
                    "read_paths",
                    format!("promise.get {id} disagrees with durable state"),
                ));
            }
        }

        let request = self.request("promise.search", json!({"limit": 1000}));
        let reply = self
            .call_engine(&request, "read promise.search", false)
            .await?;
        let listed: Vec<Promise> =
            serde_json::from_value(reply.body["data"]["promises"].clone()).unwrap_or_default();
        if listed.len() != state.promises.len() {
            return Err(Violation::new(
                "read_paths",
                format!(
                    "promise.search returned {} promises, durable state has {}",
                    listed.len(),
                    state.promises.len()
                ),
            ));
        }
        for promise in listed {
            let direct = &state.promises[&promise.id];
            if promise.state != direct.state {
                return Err(Violation::new(
                    "read_paths",
                    format!("promise.search disagrees for {}", promise.id),
                ));
            }
        }

        let mut task_ids: Vec<String> = state.tasks.keys().cloned().collect();
        task_ids.sort();
        for id in &task_ids {
            let request = self.request("task.get", json!({"id": id}));
            let reply = self.call_engine(&request, "read task.get", false).await?;
            if reply.status() != 200 {
                return Err(Violation::new(
                    "read_paths",
                    format!("task.get {id} returned {}", reply.status()),
                ));
            }
            let task: Task = serde_json::from_value(reply.body["data"]["task"].clone())
                .map_err(|error| Violation::new("read_paths", format!("task.get {id}: {error}")))?;
            let direct = &state.tasks[id];
            let promise_live = state.promises.get(id).is_some_and(|promise| {
                promise.is_pending() && promise.timeout_at > self.engine.now()
            });
            let expected_state = if promise_live {
                direct.state.as_str()
            } else {
                "fulfilled"
            };
            if task.state != expected_state || task.version != direct.version {
                return Err(Violation::new(
                    "read_paths",
                    format!("task.get {id} disagrees with durable state"),
                ));
            }
        }

        let request = self.request("task.search", json!({"limit": 1000}));
        let reply = self
            .call_engine(&request, "read task.search", false)
            .await?;
        let listed: Vec<Task> =
            serde_json::from_value(reply.body["data"]["tasks"].clone()).unwrap_or_default();
        if listed.len() != state.tasks.len() {
            return Err(Violation::new(
                "read_paths",
                format!(
                    "task.search returned {} tasks, durable state has {}",
                    listed.len(),
                    state.tasks.len()
                ),
            ));
        }
        for task in listed {
            let direct = &state.tasks[&task.id];
            if task.state != direct.state || task.version != direct.version {
                return Err(Violation::new(
                    "read_paths",
                    format!("task.search disagrees for {}", task.id),
                ));
            }
        }

        let request = self.request("run.inspect", json!({"id": ROOT_ID}));
        let reply = self
            .call_engine(&request, "read run.inspect", false)
            .await?;
        if reply.status() != 200 {
            return Err(Violation::new(
                "read_paths",
                format!("run.inspect returned {}", reply.status()),
            ));
        }
        let inspected_state = reply.body["data"]["root"]["state"]
            .as_str()
            .unwrap_or_default();
        if inspected_state != state.promises[ROOT_ID].state {
            return Err(Violation::new(
                "read_paths",
                format!(
                    "run.inspect reports root {inspected_state}, durable state has {}",
                    state.promises[ROOT_ID].state
                ),
            ));
        }

        let request = self.request("schedule.search", json!({"limit": 1000}));
        let reply = self
            .call_engine(&request, "read schedule.search", false)
            .await?;
        let listed: Vec<JsonValue> =
            serde_json::from_value(reply.body["data"]["schedules"].clone()).unwrap_or_default();
        if !listed.is_empty() {
            return Err(Violation::new(
                "read_paths",
                "schedule.search returned schedules in a workload that creates none",
            ));
        }
        Ok(())
    }
    async fn call_engine(
        &mut self,
        request: &RawRequest,
        context: &str,
        worker_request: bool,
    ) -> Result<Reply, Violation> {
        let before = self.engine.state();
        let now = self.engine.now();
        let execute_before = self.broker.execute_queue.clone();
        let scheduled_before = scheduled_projection(&self.broker.scheduled);
        let stale = if worker_request {
            self.stale_attempt(request, &before)
        } else {
            None
        };
        if let Some((task_id, version, _)) = &stale {
            self.count_stale_operation(request, &before, task_id, *version);
        }
        let due_promises = before
            .promises
            .values()
            .any(|promise| promise.is_pending() && promise.timeout_at <= now);
        let reply = self.engine.call(request).await;
        self.trace.extend(self.engine.drain_trace());
        let reply =
            reply.map_err(|error| Violation::new("engine_error", format!("{context}: {error}")))?;
        let after = self.engine.state();
        self.ingest_published();
        let broker_changed = execute_before != self.broker.execute_queue
            || scheduled_before != scheduled_projection(&self.broker.scheduled);
        check_task_timeout_state(&before, request, now, broker_changed)?;
        check_task_timeout_transition(&before, &after, request, now)?;
        check_acquire_expired_promise(&before, &after, request, reply.status(), now)?;
        check_timer_transition(&before, &after, now)?;
        observe_terminal(&after, &mut self.seen_terminal)?;
        if let Some((task_id, version, expects_conflict)) = stale {
            let reply_status = reply.status();
            if expects_conflict && reply_status != 409 {
                return Err(Violation::new(
                    "stale_fence",
                    format!(
                        "{} on {task_id} at version {version} returned {reply_status}, expected 409",
                        request.kind
                    ),
                ));
            }
            if !due_promises && durable_view(&before) != durable_view(&after) {
                return Err(Violation::new(
                    "stale_fence",
                    format!(
                        "stale {} on {task_id} at version {version} changed durable state",
                        request.kind
                    ),
                ));
            }
            if expects_conflict {
                self.stats.stale_rejected += 1;
                let in_flight = before.tasks.get(&task_id).is_some_and(|task| {
                    task.state == "acquired"
                        && before
                            .promises
                            .get(&task_id)
                            .is_some_and(|promise| promise.is_pending())
                });
                if in_flight {
                    self.stats.stale_rejected_inflight += 1;
                }
            }
        }
        self.trace.push(format!(
            "{context}|{}|{}|{}",
            request.kind,
            reply.status(),
            reply
                .body
                .get("data")
                .and_then(|data| data.get("task"))
                .and_then(|task| task.get("version"))
                .and_then(JsonValue::as_i64)
                .map(|version| format!("v{version}"))
                .unwrap_or_default()
        ));
        Ok(reply)
    }

    fn count_stale_operation(
        &mut self,
        request: &RawRequest,
        state: &OriginState,
        task_id: &str,
        version: i32,
    ) {
        let Some(task) = state.tasks.get(task_id) else {
            return;
        };
        let acquired_newer = task.state == "acquired" && task.version != version;
        match request.kind.as_str() {
            "task.heartbeat" => {
                let data: JsonValue = serde_json::from_str(request.data.get()).unwrap_or_default();
                let pid = data
                    .get("pid")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();
                if task.state == "acquired"
                    && (task.version != version || task.pid.as_deref() != Some(pid))
                {
                    self.stats.stale_heartbeats += 1;
                }
            }
            "task.fence" if acquired_newer => self.stats.stale_fences += 1,
            "task.suspend" if acquired_newer => self.stats.stale_suspends += 1,
            "task.release" if acquired_newer => self.stats.stale_releases += 1,
            "task.fulfill" if acquired_newer => self.stats.stale_fulfills += 1,
            "task.acquire" if task.state == "pending" && task.version != version => {
                self.stats.stale_acquires += 1;
            }
            _ => {}
        }
    }

    /// Detects a worker request that no longer matches the durable owner.
    /// The boolean is true when the engine must reject it with a conflict.
    fn stale_attempt(
        &self,
        request: &RawRequest,
        state: &OriginState,
    ) -> Option<(String, i32, bool)> {
        let data: JsonValue = serde_json::from_str(request.data.get()).ok()?;
        if request.kind == "task.heartbeat" {
            let pid = data.get("pid")?.as_str()?;
            let item = data.get("tasks")?.as_array()?.first()?;
            let id = item.get("id")?.as_str()?.to_owned();
            let version = i32::try_from(item.get("version")?.as_i64()?).ok()?;
            let task = state.tasks.get(&id)?;
            let stale = task.version != version
                || task.state != "acquired"
                || task.pid.as_deref() != Some(pid);
            return stale.then_some((id, version, false));
        }
        if !matches!(
            request.kind.as_str(),
            "task.acquire" | "task.release" | "task.suspend" | "task.fulfill" | "task.fence"
        ) {
            return None;
        }
        let id = data.get("id")?.as_str()?.to_owned();
        let version = i32::try_from(data.get("version")?.as_i64()?).ok()?;
        let task = state.tasks.get(&id)?;
        let stale = if request.kind == "task.acquire" {
            task.version != version || task.state != "pending"
        } else {
            task.version != version || task.state != "acquired"
        };
        stale.then_some((id, version, true))
    }

    fn ingest_published(&mut self) {
        for published in self.engine.drain_published() {
            match published {
                Published::Message(message) => {
                    let Ok(value): Result<JsonValue, _> =
                        serde_json::from_str(message.message.get())
                    else {
                        continue;
                    };
                    if value.get("kind").and_then(JsonValue::as_str) != Some("execute") {
                        continue;
                    }
                    let Some(task_id) = value
                        .get("data")
                        .and_then(|data| data.get("task"))
                        .and_then(|task| task.get("id"))
                        .and_then(JsonValue::as_str)
                    else {
                        continue;
                    };
                    let Some(version) = value
                        .get("data")
                        .and_then(|data| data.get("task"))
                        .and_then(|task| task.get("version"))
                        .and_then(JsonValue::as_i64)
                    else {
                        continue;
                    };
                    let delivery = ExecuteDelivery {
                        task_id: task_id.to_owned(),
                        version: version as i32,
                    };
                    self.broker.last_execute = Some(delivery.clone());
                    self.broker.execute_queue.push_back(delivery);
                }
                Published::Timeout(timeout) => match timeout.op.as_str() {
                    "publish" => {
                        let Some(raw) = timeout.message else {
                            continue;
                        };
                        let Ok(value): Result<JsonValue, _> = serde_json::from_str(raw.get())
                        else {
                            continue;
                        };
                        let Some(kind) = value.get("kind").and_then(JsonValue::as_str) else {
                            continue;
                        };
                        let Some(data) = value.get("data") else {
                            continue;
                        };
                        let Some(timeout_at) = data.get("timeoutAt").and_then(JsonValue::as_i64)
                        else {
                            continue;
                        };
                        let now = self.engine.now();
                        if timeout_at > now.saturating_add(durable_nats::constants::MAX_TTL_MS) {
                            continue;
                        }
                        let Some(head_value) = value.get("head") else {
                            continue;
                        };
                        let Ok(head) = serde_json::from_value(head_value.clone()) else {
                            continue;
                        };
                        let Ok(data_raw) = RawValue::from_string(data.to_string()) else {
                            continue;
                        };
                        let deliver_at = timeout_at
                            .div_euclid(1_000)
                            .saturating_mul(1_000)
                            .saturating_add(i64::from(timeout_at.rem_euclid(1_000) > 0) * 1_000);
                        self.broker.scheduled.push(ScheduledTimer {
                            subject: timeout.subject,
                            deliver_at,
                            kind: kind.to_owned(),
                            request: RawRequest {
                                kind: kind.to_owned(),
                                head,
                                data: data_raw,
                            },
                        });
                    }
                    "purge" => {
                        self.broker
                            .scheduled
                            .retain(|timer| timer.subject != timeout.subject);
                    }
                    _ => {}
                },
            }
        }
    }

    fn in_flight(&self) -> bool {
        let state = self.engine.state();
        state.tasks.values().any(|task| {
            matches!(task.state.as_str(), "pending" | "acquired")
                && state
                    .promises
                    .get(&task.id)
                    .is_some_and(|promise| promise.is_pending())
        })
    }

    fn task_in_flight(&self, task_id: &str) -> bool {
        let state = self.engine.state();
        state.tasks.get(task_id).is_some_and(|task| {
            matches!(task.state.as_str(), "pending" | "acquired")
                && state
                    .promises
                    .get(task_id)
                    .is_some_and(|promise| promise.is_pending())
        })
    }

    async fn apply_event(&mut self, event: &Event) -> Result<(), Violation> {
        match event {
            Event::Deliver { slot } => {
                let Some(worker) = self.active_slots.get(*slot).copied() else {
                    return Ok(());
                };
                if let Some(delivery) = self.broker.execute_queue.pop_front() {
                    self.workers[worker].inbox.push_back(delivery);
                }
            }
            Event::WorkerRequest { worker } => {
                self.worker_step(*worker).await?;
            }
            Event::Crash { worker } => {
                let Some(worker) = self.workers.get_mut(*worker) else {
                    return Ok(());
                };
                if !worker.alive {
                    return Ok(());
                }
                let in_flight = worker.active.is_some();
                self.stats.crashes += 1;
                if in_flight {
                    self.stats.crashes_inflight += 1;
                }
                worker.alive = false;
                worker.forget_attempt();
                worker.inbox.clear();
                worker.drop_next_reply = false;
                worker.readback = None;
            }
            Event::Replace { slot } => {
                self.replace_worker(*slot).await?;
            }
            Event::ReplaceKeepOld { slot } => {
                self.replace_worker_inner(*slot, true).await?;
            }
            Event::Duplicate { worker } => {
                let Some(delivery) = self.broker.last_execute.clone() else {
                    return Ok(());
                };
                self.stats.duplicates += 1;
                if self.task_in_flight(&delivery.task_id) {
                    self.stats.duplicates_inflight += 1;
                }
                if let Some(worker) = self.workers.get_mut(*worker) {
                    if worker.alive {
                        worker.inbox.push_back(delivery);
                    }
                }
            }
            Event::DropReply { worker } => {
                if let Some(worker) = self.workers.get_mut(*worker) {
                    if worker.alive {
                        worker.drop_next_reply = true;
                    }
                }
            }
            Event::AdvanceClock { millis } => {
                let in_flight = self.in_flight();
                self.engine.advance_clock(*millis);
                self.stats.clock_advances += 1;
                if in_flight {
                    self.stats.clock_advances_inflight += 1;
                }
            }
            Event::TimerSweep => {
                self.timer_sweep().await?;
            }
            Event::RecoverySweep => {
                self.stats.recovery_sweeps += 1;
                self.engine.recover_outbox().await;
                self.trace.extend(self.engine.drain_trace());
                self.ingest_published();
            }
            Event::SettleExternal => {
                let state = self.engine.state();
                let pending = state
                    .promises
                    .get(EXTERNAL_CHILD_ID)
                    .is_some_and(|promise| promise.is_pending());
                if pending {
                    let request = self.request(
                        "promise.settle",
                        json!({
                            "id": EXTERNAL_CHILD_ID,
                            "state": "resolved",
                            "value": {"data": "external-settled"},
                        }),
                    );
                    self.stats.client_settles += 1;
                    self.call_engine(&request, "client settle external", false)
                        .await?;
                }
            }
            Event::Release { worker } => {
                let Some(worker_ref) = self.workers.get(*worker) else {
                    return Ok(());
                };
                if !worker_ref.alive {
                    return Ok(());
                }
                let Some(attempt) = worker_ref.active.clone() else {
                    return Ok(());
                };
                let task_id = match &attempt {
                    Attempt::Root(_) => ROOT_ID.to_owned(),
                    Attempt::Step(step) => step.task_id.clone(),
                };
                let request = self.request(
                    "task.release",
                    json!({"id": task_id, "version": attempt.version()}),
                );
                self.stats.releases += 1;
                let reply = self.worker_call(*worker, request, Some(task_id)).await?;
                if reply.is_some() {
                    if let Some(worker_ref) = self.workers.get_mut(*worker) {
                        worker_ref.forget_attempt();
                    }
                }
            }
            Event::ZombieRequest { slot } => {
                self.zombie_step(*slot).await?;
            }
            Event::ZombieRelease { slot } => {
                self.zombie_release(*slot).await?;
            }
            Event::ZombieFence { slot } => {
                self.zombie_fence(*slot).await?;
            }
            Event::EarlyTimeout { timeout } => {
                self.early_timeout(*timeout).await?;
            }
            Event::DuplicateTimeout { timeout } => {
                self.duplicate_timeout(*timeout).await?;
            }
            Event::StaleTimeout { timeout } => {
                self.stale_timeout(*timeout).await?;
            }
            Event::StaleAcquire { worker } => {
                self.stale_acquire(*worker).await?;
            }
            Event::ForeignHeartbeat { worker } => {
                self.foreign_heartbeat(*worker).await?;
            }
            Event::OwnerHeartbeat { worker } => {
                self.owner_heartbeat(*worker).await?;
            }
            Event::ExpiredPromiseAcquire => {
                self.expired_promise_acquire().await?;
            }
            Event::TimeoutStateProbe => {
                self.timeout_state_probe().await?;
            }
        }
        Ok(())
    }

    async fn replace_worker(&mut self, slot: usize) -> Result<(), Violation> {
        self.replace_worker_inner(slot, false).await
    }

    async fn replace_worker_inner(&mut self, slot: usize, keep_old: bool) -> Result<(), Violation> {
        if slot >= self.active_slots.len() {
            return Ok(());
        }
        let old_index = self.active_slots[slot];
        if old_index >= self.workers.len() {
            return Ok(());
        }
        let new_index = self.workers.len();
        let old_pid = self.workers[old_index].pid.clone();
        let old_was_live =
            self.workers[old_index].alive && self.workers[old_index].active.is_some();
        self.workers
            .push(Worker::new(format!("w{}-r{new_index}", self.config.seed)));
        self.active_slots[slot] = new_index;

        if keep_old {
            if old_was_live {
                self.workers[old_index].zombie = true;
                self.retired_by_slot[slot].push(old_index);
                self.stats.kept_old_workers += 1;
                if self.config.workload == Workload::NonIdempotent {
                    self.stats.non_idempotent_zombies += 1;
                }
            }
        } else {
            // A replacement is a new process. Stop the old one before taking
            // over whatever lease it still holds in durable state.
            self.workers[old_index].alive = false;
            self.workers[old_index].forget_attempt();
            self.workers[old_index].inbox.clear();
        }

        let state = self.engine.state();
        let owned = state
            .tasks
            .values()
            .find(|task| task.state == "acquired" && task.pid.as_deref() == Some(old_pid.as_str()))
            .cloned();
        let Some(task) = owned else {
            self.trace.push(format!("replace slot {slot}"));
            return Ok(());
        };
        let Some(deadline) = task.timeout_at else {
            return Ok(());
        };
        let now = self.engine.now();
        if deadline > now {
            let in_flight = self.in_flight();
            self.engine.advance_clock(deadline - now);
            self.stats.clock_advances += 1;
            if in_flight {
                self.stats.clock_advances_inflight += 1;
            }
        }
        let wake = self.request(
            "task.timeout",
            json!({
                "id": task.id,
                "version": task.version,
                "type": TASK_TIMEOUT_TYPE_LEASE,
                "timeoutAt": deadline,
            }),
        );
        self.stats.timer_wakes += 1;
        self.record_timeout_request(&wake);
        self.call_engine(&wake, "lease replacement wake", false)
            .await?;
        self.stats.lease_replacements += 1;

        self.workers[new_index].inbox.push_back(ExecuteDelivery {
            task_id: task.id.clone(),
            version: task.version,
        });
        self.worker_step(new_index).await?;
        if keep_old && old_was_live {
            self.zombie_step(slot).await?;
        }
        self.trace.push(format!("replace slot {slot}"));
        Ok(())
    }

    async fn zombie_step(&mut self, slot: usize) -> Result<bool, Violation> {
        let Some(worker_index) = self
            .retired_by_slot
            .get(slot)
            .and_then(|workers| workers.last())
            .copied()
        else {
            return Ok(false);
        };
        let Some(worker) = self.workers.get(worker_index) else {
            return Ok(false);
        };
        if !worker.alive || !worker.zombie {
            return Ok(false);
        }
        if worker.active.is_none() && worker.readback.is_none() {
            return Ok(false);
        }
        self.worker_step(worker_index).await
    }

    async fn zombie_release(&mut self, slot: usize) -> Result<(), Violation> {
        let Some(worker_index) = self
            .retired_by_slot
            .get(slot)
            .and_then(|workers| workers.last())
            .copied()
        else {
            return Ok(());
        };
        let Some(worker) = self.workers.get(worker_index) else {
            return Ok(());
        };
        if !worker.alive || !worker.zombie {
            return Ok(());
        }
        let (task_id, version) = match &worker.active {
            Some(Attempt::Root(root)) => (ROOT_ID.to_owned(), root.version),
            Some(Attempt::Step(step)) => (step.task_id.clone(), step.version),
            None => match &worker.last_attempt {
                Some(attempt) => attempt.clone(),
                None => return Ok(()),
            },
        };
        let request = self.request("task.release", json!({"id": task_id, "version": version}));
        self.stats.releases += 1;
        let reply = self
            .worker_call(worker_index, request, Some(task_id))
            .await?;
        if reply.is_some() {
            if let Some(worker) = self.workers.get_mut(worker_index) {
                worker.forget_attempt();
            }
        }
        Ok(())
    }

    async fn zombie_fence(&mut self, slot: usize) -> Result<(), Violation> {
        let Some(worker_index) = self
            .retired_by_slot
            .get(slot)
            .and_then(|workers| workers.last())
            .copied()
        else {
            return Ok(());
        };
        let Some(worker) = self.workers.get(worker_index) else {
            return Ok(());
        };
        if !worker.alive || !worker.zombie {
            return Ok(());
        }
        let (task_id, version) = match &worker.active {
            Some(Attempt::Root(root)) => (ROOT_ID.to_owned(), root.version),
            Some(Attempt::Step(step)) => (step.task_id.clone(), step.version),
            None => match &worker.last_attempt {
                Some(attempt) => attempt.clone(),
                None => return Ok(()),
            },
        };
        let action_id = self
            .engine
            .state()
            .promises
            .keys()
            .find(|id| **id != task_id)
            .cloned()
            .unwrap_or_else(|| format!("{task_id}/zombie-fence"));
        let action = json!({
            "kind": "promise.settle",
            "head": {"corrId": "zombie-fence", "version": VERSION},
            "data": {
                "id": action_id,
                "state": "resolved",
                "value": {"data": "zombie-fence"},
            },
        });
        let request = self.request(
            "task.fence",
            json!({
                "id": task_id,
                "version": version,
                "action": action,
            }),
        );
        self.worker_call(worker_index, request, Some(task_id))
            .await?;
        Ok(())
    }

    async fn early_timeout(&mut self, kind: TimeoutKind) -> Result<(), Violation> {
        let now = self.engine.now();
        let index = self
            .broker
            .scheduled
            .iter()
            .enumerate()
            .filter(|(_, timer)| timer.deliver_at > now)
            .filter(|(_, timer)| {
                timeout_meta(&timer.request)
                    .is_some_and(|meta| meta.timeout_type == kind.timeout_type())
            })
            .min_by_key(|(_, timer)| (timer.deliver_at, timer.subject.clone()))
            .map(|(index, _)| index);
        let Some(index) = index else {
            return Ok(());
        };
        let timer = self.broker.scheduled.remove(index);
        match kind {
            TimeoutKind::Lease => self.stats.early_lease_timeouts += 1,
            TimeoutKind::Retry => self.stats.early_retry_timeouts += 1,
        }
        self.deliver_timeout(timer, "early task timeout").await?;
        Ok(())
    }

    async fn duplicate_timeout(&mut self, kind: TimeoutKind) -> Result<(), Violation> {
        let request = self
            .broker
            .delivered_timeouts
            .iter()
            .rev()
            .find(|request| {
                timeout_meta(request).is_some_and(|meta| meta.timeout_type == kind.timeout_type())
            })
            .cloned();
        let Some(request) = request else {
            return Ok(());
        };
        match kind {
            TimeoutKind::Lease => self.stats.duplicate_lease_timeouts += 1,
            TimeoutKind::Retry => self.stats.duplicate_retry_timeouts += 1,
        }
        self.broker.delivered_timeouts.push(request.clone());
        self.call_engine(&request, "duplicate task timeout", false)
            .await?;
        Ok(())
    }

    async fn stale_timeout(&mut self, kind: TimeoutKind) -> Result<(), Violation> {
        let state = self.engine.state();
        let index = self.broker.delivered_timeouts.iter().rposition(|request| {
            let Some(meta) = timeout_meta(request) else {
                return false;
            };
            if meta.timeout_type != kind.timeout_type() {
                return false;
            }
            let Some(task) = state.tasks.get(&meta.task_id) else {
                return false;
            };
            match kind {
                TimeoutKind::Lease => task.state == "acquired" && task.version != meta.version,
                TimeoutKind::Retry => {
                    (task.state == "pending"
                        && (task.version != meta.version
                            || task.timeout_at != Some(meta.timeout_at)))
                        || (task.state == "acquired" && task.version != meta.version)
                }
            }
        });
        let Some(index) = index else {
            return Ok(());
        };
        let request = self.broker.delivered_timeouts[index].clone();
        match kind {
            TimeoutKind::Lease => self.stats.stale_lease_timeouts += 1,
            TimeoutKind::Retry => self.stats.stale_retry_timeouts += 1,
        }
        if kind == TimeoutKind::Retry {
            let acquired_newer = timeout_meta(&request)
                .and_then(|meta| {
                    state
                        .tasks
                        .get(&meta.task_id)
                        .map(|task| task.state == "acquired" && task.version != meta.version)
                })
                .unwrap_or(false);
            if acquired_newer {
                self.stats.stale_retry_timeouts_acquired += 1;
            }
        }
        self.broker.delivered_timeouts.push(request.clone());
        self.call_engine(&request, "stale task timeout", false)
            .await?;
        Ok(())
    }

    async fn stale_acquire(&mut self, worker_index: usize) -> Result<(), Violation> {
        let state = self.engine.state();
        let Some(task) = state
            .tasks
            .values()
            .filter(|task| task.state == "pending")
            .min_by_key(|task| task.id.clone())
            .cloned()
        else {
            return Ok(());
        };
        let version = if task.version == 0 {
            1
        } else {
            task.version - 1
        };
        let pid = self
            .workers
            .get(worker_index)
            .map(|worker| worker.pid.clone())
            .unwrap_or_else(|| format!("w{}-stale", self.config.seed));
        let request = self.request(
            "task.acquire",
            json!({
                "id": task.id,
                "version": version,
                "pid": pid,
                "ttl": LEASE_TTL_MS,
            }),
        );
        self.call_engine(&request, "stale execute redelivery", true)
            .await?;
        Ok(())
    }

    async fn foreign_heartbeat(&mut self, worker_index: usize) -> Result<(), Violation> {
        let state = self.engine.state();
        let now = self.engine.now();
        if state
            .promises
            .values()
            .any(|promise| promise.is_pending() && promise.timeout_at <= now)
        {
            return Ok(());
        }
        let pid = self
            .workers
            .get(worker_index)
            .map(|worker| worker.pid.clone())
            .unwrap_or_else(|| format!("w{}-foreign", self.config.seed));
        let Some(task) = state
            .tasks
            .values()
            .filter(|task| task.state == "acquired" && task.pid.as_deref() != Some(pid.as_str()))
            .min_by_key(|task| task.id.clone())
            .cloned()
        else {
            return Ok(());
        };
        let request = self.request(
            "task.heartbeat",
            json!({
                "pid": pid,
                "tasks": [{"id": task.id, "version": task.version}],
            }),
        );
        self.stats.foreign_heartbeats += 1;
        self.call_engine(&request, "foreign heartbeat", true)
            .await?;
        Ok(())
    }

    async fn owner_heartbeat(&mut self, _worker_index: usize) -> Result<(), Violation> {
        let state = self.engine.state();
        let now = self.engine.now();
        if state
            .promises
            .values()
            .any(|promise| promise.is_pending() && promise.timeout_at <= now)
        {
            return Ok(());
        }
        let Some(task) = state
            .tasks
            .values()
            .filter(|task| task.state == "acquired" && task.pid.is_some())
            .min_by_key(|task| task.id.clone())
            .cloned()
        else {
            return Ok(());
        };
        let version = if task.version == 0 {
            1
        } else {
            task.version - 1
        };
        let request = self.request(
            "task.heartbeat",
            json!({
                "pid": task.pid.clone().unwrap_or_default(),
                "tasks": [{"id": task.id, "version": version}],
            }),
        );
        self.stats.stale_version_heartbeats += 1;
        self.call_engine(&request, "stale version heartbeat", true)
            .await?;
        Ok(())
    }

    async fn expired_promise_acquire(&mut self) -> Result<(), Violation> {
        let id = "root/expired_acquire_probe";
        let now = self.engine.now();
        let create = self.request(
            "task.create",
            json!({
                "pid": "expired-probe-worker",
                "ttl": LEASE_TTL_MS,
                "action": {
                    "kind": "promise.create",
                    "head": {"corrId": "expired-probe-create", "version": VERSION},
                    "data": {
                        "id": id,
                        "timeoutAt": now.saturating_add(1_000),
                        "param": {},
                        "tags": {
                            TAG_TARGET: "nats://workers.sim",
                            TAG_BRANCH: ROOT_ID,
                            TAG_PARENT: ROOT_ID,
                            TAG_FN: "step",
                        },
                    },
                },
            }),
        );
        let reply = self
            .call_engine(&create, "expired promise acquire setup", false)
            .await?;
        if reply.status() != 200 {
            return Err(Violation::new(
                "setup",
                format!("expired promise probe create returned {}", reply.status()),
            ));
        }
        let task: Task = serde_json::from_value(reply.body["data"]["task"].clone())
            .map_err(|error| Violation::new("decode", format!("probe task: {error}")))?;
        let release = self.request("task.release", json!({"id": id, "version": task.version}));
        let reply = self
            .call_engine(&release, "expired promise release", false)
            .await?;
        if reply.status() != 200 {
            return Err(Violation::new(
                "setup",
                format!("expired promise probe release returned {}", reply.status()),
            ));
        }
        let promise_deadline = now.saturating_add(1_000);
        let advance = promise_deadline.saturating_sub(self.engine.now());
        if advance > 0 {
            let in_flight = self.in_flight();
            self.engine.advance_clock(advance);
            self.stats.clock_advances += 1;
            if in_flight {
                self.stats.clock_advances_inflight += 1;
            }
        }
        let state = self.engine.state();
        let Some(pending) = state.tasks.get(id) else {
            return Err(Violation::new(
                "setup",
                "expired promise probe task missing",
            ));
        };
        let Some(promise) = state.promises.get(id) else {
            return Err(Violation::new(
                "setup",
                "expired promise probe promise missing",
            ));
        };
        if pending.state != "pending"
            || pending.version != task.version
            || !promise.is_pending()
            || promise.timeout_at > self.engine.now()
        {
            return Err(Violation::new(
                "setup",
                "expired promise probe did not reach the required ordering",
            ));
        }
        self.stats.expired_promise_acquires += 1;
        let acquire = self.request(
            "task.acquire",
            json!({
                "id": id,
                "version": task.version,
                "pid": "expired-probe-worker",
                "ttl": LEASE_TTL_MS,
            }),
        );
        self.call_engine(&acquire, "expired promise acquire", true)
            .await?;
        Ok(())
    }

    async fn timeout_state_probe(&mut self) -> Result<(), Violation> {
        let id = "root/timeout_state_probe";
        let retry_ttl = self.engine.state().retry_ttl;
        let create = self.request(
            "task.create",
            json!({
                "pid": "timeout-state-probe-worker",
                "ttl": retry_ttl,
                "action": {
                    "kind": "promise.create",
                    "head": {"corrId": "timeout-state-create", "version": VERSION},
                    "data": {
                        "id": id,
                        "timeoutAt": MAX_TIMESTAMP_MS,
                        "param": {},
                        "tags": {
                            TAG_TARGET: "nats://workers.sim",
                            TAG_BRANCH: ROOT_ID,
                            TAG_PARENT: ROOT_ID,
                            TAG_FN: "step",
                        },
                    },
                },
            }),
        );
        let reply = self
            .call_engine(&create, "timeout state probe setup", false)
            .await?;
        if reply.status() != 200 {
            return Err(Violation::new(
                "setup",
                format!("timeout state probe create returned {}", reply.status()),
            ));
        }
        let task: Task = serde_json::from_value(reply.body["data"]["task"].clone())
            .map_err(|error| Violation::new("decode", format!("probe task: {error}")))?;
        let deadline = self
            .engine
            .state()
            .tasks
            .get(id)
            .and_then(|stored| stored.timeout_at)
            .ok_or_else(|| Violation::new("setup", "timeout state probe has no lease deadline"))?;
        let early = self.request(
            "task.timeout",
            json!({
                "id": id,
                "version": task.version,
                "type": TASK_TIMEOUT_TYPE_LEASE,
                "timeoutAt": deadline,
            }),
        );
        self.record_timeout_request(&early);
        self.call_engine(&early, "timeout state probe early lease", false)
            .await?;

        let release = self.request("task.release", json!({"id": id, "version": task.version}));
        let reply = self
            .call_engine(&release, "timeout state probe release", false)
            .await?;
        if reply.status() != 200 {
            return Err(Violation::new(
                "setup",
                format!("timeout state probe release returned {}", reply.status()),
            ));
        }
        let state = self.engine.state();
        let Some(pending) = state.tasks.get(id) else {
            return Err(Violation::new("setup", "timeout state probe task missing"));
        };
        if pending.state != "pending"
            || pending.version != task.version
            || pending.timeout_at != Some(deadline)
        {
            return Err(Violation::new(
                "setup",
                "timeout state probe did not preserve version and deadline",
            ));
        }
        self.stats.state_mismatched_timeouts += 1;
        self.stats.stale_lease_timeouts += 1;
        self.call_engine(&early, "state-mismatched lease timeout", false)
            .await?;
        Ok(())
    }

    async fn worker_step(&mut self, worker_index: usize) -> Result<bool, Violation> {
        let Some(worker) = self.workers.get(worker_index) else {
            return Ok(false);
        };
        if !worker.alive {
            return Ok(false);
        }
        if worker.readback.is_some() {
            let task_id = worker.readback.clone().unwrap();
            let request = self.request("task.get", json!({"id": task_id}));
            let drop = self.workers[worker_index].drop_next_reply;
            self.workers[worker_index].drop_next_reply = false;
            let in_flight = self.in_flight();
            if drop {
                self.stats.lost_replies += 1;
                if in_flight {
                    self.stats.lost_replies_inflight += 1;
                }
                self.trace
                    .push(format!("worker {worker_index} lost readback"));
            } else {
                self.call_engine(&request, "worker readback", true).await?;
            }
            self.workers[worker_index].readback = None;
            self.workers[worker_index].forget_attempt();
            return Ok(true);
        }
        if self.workers[worker_index].active.is_none() {
            let Some(delivery) = self.workers[worker_index].inbox.pop_front() else {
                return Ok(false);
            };
            let key = (delivery.task_id.clone(), delivery.version);
            if self.workers[worker_index].handling.contains(&key) {
                self.trace.push(format!(
                    "worker {worker_index} dropped duplicate {}:{} ",
                    key.0, key.1
                ));
                return Ok(true);
            }
            self.workers[worker_index].handling.insert(key);
            self.acquire(worker_index, delivery).await?;
            return Ok(true);
        }

        let mut attempt = self.workers[worker_index].active.take().unwrap();
        let result = match &mut attempt {
            Attempt::Root(root) => self.root_step(worker_index, root).await,
            Attempt::Step(step) => self.step_attempt(worker_index, step).await,
        };
        if result.is_err() {
            self.workers[worker_index].active = Some(attempt);
            return result.map(|_| true);
        }
        let completed = self.workers[worker_index].handling.is_empty()
            || self.workers[worker_index].readback.is_some();
        if !completed {
            self.workers[worker_index].active = Some(attempt);
        }
        result.map(|_| true)
    }

    async fn acquire(
        &mut self,
        worker_index: usize,
        delivery: ExecuteDelivery,
    ) -> Result<(), Violation> {
        let pid = self.workers[worker_index].pid.clone();
        let request = self.request(
            "task.acquire",
            json!({
                "id": delivery.task_id,
                "version": delivery.version,
                "pid": pid,
                "ttl": LEASE_TTL_MS,
            }),
        );
        let reply = self
            .worker_call(worker_index, request, Some(delivery.task_id.clone()))
            .await?;
        let Some(reply) = reply else {
            return Ok(());
        };
        if reply.status() != 200 {
            self.workers[worker_index]
                .handling
                .remove(&(delivery.task_id, delivery.version));
            return Ok(());
        }
        let task: Task = serde_json::from_value(reply.body["data"]["task"].clone())
            .map_err(|error| Violation::new("decode", format!("acquire task: {error}")))?;
        let preload: Vec<Promise> =
            serde_json::from_value(reply.body["data"]["preload"].clone()).unwrap_or_default();
        let attempt = if task.id == ROOT_ID {
            Attempt::Root(RootAttempt {
                version: task.version,
                phase: RootPhase::Decide,
                preload,
            })
        } else {
            let unsafe_effect = task.id == UNSAFE_CHILD_ID;
            Attempt::Step(StepAttempt {
                task_id: task.id,
                version: task.version,
                unsafe_effect,
                phase: if unsafe_effect {
                    StepPhase::ProbeMarkers { next: 0 }
                } else {
                    StepPhase::Heartbeat
                },
            })
        };
        self.workers[worker_index].active = Some(attempt);
        Ok(())
    }

    async fn worker_call(
        &mut self,
        worker_index: usize,
        request: RawRequest,
        task_id: Option<String>,
    ) -> Result<Option<Reply>, Violation> {
        let drop = self.workers[worker_index].drop_next_reply;
        self.workers[worker_index].drop_next_reply = false;
        let in_flight = self.in_flight();
        if drop {
            self.stats.lost_replies += 1;
            if in_flight {
                self.stats.lost_replies_inflight += 1;
            }
            self.trace.push(format!(
                "worker {worker_index} lost reply to {}",
                request.kind
            ));
            self.call_engine(&request, "worker request (reply lost)", true)
                .await?;
            if let Some(worker) = self.workers.get_mut(worker_index) {
                worker.forget_attempt();
                worker.readback = task_id;
            }
            return Ok(None);
        }
        self.call_engine(&request, "worker request", true)
            .await
            .map(Some)
    }

    async fn root_step(
        &mut self,
        worker_index: usize,
        attempt: &mut RootAttempt,
    ) -> Result<(), Violation> {
        match attempt.phase.clone() {
            RootPhase::Decide => {
                if let Workload::Sequential { steps } = self.config.workload {
                    let mut next = None;
                    for index in 0..steps {
                        let id = format!("{ROOT_ID}/{index}");
                        match attempt.preload.iter().find(|promise| promise.id == id) {
                            None => {
                                next = Some(RootPhase::CreateChild);
                                break;
                            }
                            Some(promise) if promise.is_pending() => {
                                next = Some(RootPhase::SuspendChild { child: id });
                                break;
                            }
                            Some(promise) if promise.state != "resolved" => {
                                next = Some(RootPhase::Fulfill {
                                    state: "rejected".to_owned(),
                                    value: promise.value.clone(),
                                });
                                break;
                            }
                            Some(_) => {}
                        }
                    }
                    attempt.phase = next.unwrap_or(RootPhase::Fulfill {
                        state: "resolved".to_owned(),
                        value: Value {
                            headers: None,
                            data: Some("root-complete".to_owned()),
                        },
                    });
                    return Ok(());
                }
                let child = self.workload_child();
                let existing = attempt.preload.iter().find(|promise| promise.id == child);
                match existing {
                    None => {
                        attempt.phase = RootPhase::CreateChild;
                    }
                    Some(promise) if promise.is_pending() => {
                        attempt.phase = RootPhase::SuspendChild { child };
                    }
                    Some(promise) if promise.state == "resolved" => {
                        attempt.phase = RootPhase::Fulfill {
                            state: "resolved".to_owned(),
                            value: Value {
                                headers: None,
                                data: Some("root-complete".to_owned()),
                            },
                        };
                    }
                    Some(promise) => {
                        attempt.phase = RootPhase::Fulfill {
                            state: "rejected".to_owned(),
                            value: promise.value.clone(),
                        };
                    }
                }
            }
            RootPhase::CreateChild => {
                let child = self.workload_child();
                let action = self.child_create_action(&child);
                let request = self.request(
                    "task.fence",
                    json!({
                        "id": ROOT_ID,
                        "version": attempt.version,
                        "action": action,
                    }),
                );
                let reply = self
                    .worker_call(worker_index, request, Some(ROOT_ID.to_owned()))
                    .await?;
                match reply.as_ref().map(Reply::status) {
                    Some(200) => {
                        attempt.phase = RootPhase::SuspendChild { child };
                    }
                    Some(_) => {
                        if let Some(worker) = self.workers.get_mut(worker_index) {
                            worker.forget_attempt();
                        }
                    }
                    None => {}
                }
            }
            RootPhase::SuspendChild { child } => {
                let action = json!({
                    "kind": "promise.register_callback",
                    "head": {"corrId": "suspend-action", "version": VERSION},
                    "data": {"awaiter": ROOT_ID, "awaited": child},
                });
                let request = self.request(
                    "task.suspend",
                    json!({
                        "id": ROOT_ID,
                        "version": attempt.version,
                        "actions": [action],
                    }),
                );
                let reply = self
                    .worker_call(worker_index, request, Some(ROOT_ID.to_owned()))
                    .await?;
                match reply.as_ref().map(Reply::status) {
                    Some(200) => {
                        if let Some(worker) = self.workers.get_mut(worker_index) {
                            worker.forget_attempt();
                        }
                    }
                    Some(300) => {
                        if let Some(reply) = reply {
                            attempt.preload =
                                serde_json::from_value(reply.body["data"]["preload"].clone())
                                    .unwrap_or_default();
                        }
                        attempt.phase = RootPhase::Decide;
                    }
                    _ => {
                        if let Some(worker) = self.workers.get_mut(worker_index) {
                            worker.forget_attempt();
                        }
                    }
                }
            }
            RootPhase::Fulfill { state, value } => {
                let action = json!({
                    "kind": "promise.settle",
                    "head": {"corrId": "fulfill-action", "version": VERSION},
                    "data": {"id": ROOT_ID, "state": state, "value": value},
                });
                let request = self.request(
                    "task.fulfill",
                    json!({
                        "id": ROOT_ID,
                        "version": attempt.version,
                        "action": action,
                    }),
                );
                let reply = self
                    .worker_call(worker_index, request, Some(ROOT_ID.to_owned()))
                    .await?;
                if reply.is_some() {
                    if let Some(worker) = self.workers.get_mut(worker_index) {
                        worker.forget_attempt();
                    }
                }
            }
        }
        Ok(())
    }

    fn workload_child(&self) -> String {
        match self.config.workload {
            Workload::Sequential { steps } => {
                let state = self.engine.state();
                for index in 0..steps {
                    let id = format!("{ROOT_ID}/{index}");
                    if !state.promises.contains_key(&id) {
                        return id;
                    }
                }
                format!("{ROOT_ID}/0")
            }
            Workload::TimerWait => TIMER_CHILD_ID.to_owned(),
            Workload::ExternalWait => EXTERNAL_CHILD_ID.to_owned(),
            Workload::NonIdempotent => UNSAFE_CHILD_ID.to_owned(),
        }
    }

    fn child_create_action(&self, child: &str) -> JsonValue {
        let (tags, timeout_at) = match self.config.workload {
            Workload::Sequential { .. } => (
                json!({
                    TAG_TARGET: "nats://workers.sim",
                    TAG_BRANCH: ROOT_ID,
                    TAG_PARENT: ROOT_ID,
                    TAG_FN: "step",
                }),
                MAX_TIMESTAMP_MS,
            ),
            Workload::TimerWait => (
                json!({
                    TAG_TIMER: "true",
                    TAG_BRANCH: ROOT_ID,
                    TAG_PARENT: ROOT_ID,
                }),
                self.engine.now().saturating_add(TIMER_WAIT_MS),
            ),
            Workload::ExternalWait => (
                json!({
                    TAG_EXTERNAL: "true",
                    TAG_BRANCH: ROOT_ID,
                    TAG_PARENT: ROOT_ID,
                }),
                MAX_TIMESTAMP_MS,
            ),
            Workload::NonIdempotent => (
                json!({
                    TAG_TARGET: "nats://workers.sim",
                    TAG_BRANCH: ROOT_ID,
                    TAG_PARENT: ROOT_ID,
                    TAG_FN: "unsafe",
                }),
                MAX_TIMESTAMP_MS,
            ),
        };
        json!({
            "kind": "promise.create",
            "head": {"corrId": "child-action", "version": VERSION},
            "data": {
                "id": child,
                "timeoutAt": timeout_at,
                "param": {"data": child},
                "tags": tags,
            },
        })
    }

    async fn step_attempt(
        &mut self,
        worker_index: usize,
        attempt: &mut StepAttempt,
    ) -> Result<(), Violation> {
        match attempt.phase.clone() {
            StepPhase::Heartbeat => {
                let request = self.request(
                    "task.heartbeat",
                    json!({
                        "pid": self.workers[worker_index].pid,
                        "tasks": [{"id": attempt.task_id, "version": attempt.version}],
                    }),
                );
                let reply = self
                    .worker_call(worker_index, request, Some(attempt.task_id.clone()))
                    .await?;
                if reply.is_some() {
                    attempt.phase = if attempt.unsafe_effect {
                        StepPhase::ProbeMarkers { next: 0 }
                    } else {
                        StepPhase::RunEffect
                    };
                }
            }
            StepPhase::RunEffect => {
                *self
                    .effect_counts
                    .entry(attempt.task_id.clone())
                    .or_insert(0) += 1;
                self.trace.push(format!(
                    "effect {} {}",
                    attempt.task_id, self.effect_counts[&attempt.task_id]
                ));
                attempt.phase = StepPhase::Fulfill {
                    state: "resolved".to_owned(),
                    value: Value {
                        headers: None,
                        data: Some(format!("{}-done", attempt.task_id)),
                    },
                    marker: None,
                };
            }
            StepPhase::ProbeMarkers { next } => {
                let marker = marker_id(next);
                let request = self.request("promise.get", json!({"id": marker}));
                let reply = self
                    .worker_call(worker_index, request, Some(attempt.task_id.clone()))
                    .await?;
                let Some(reply) = reply else {
                    return Ok(());
                };
                if reply.status() == 404 {
                    attempt.phase = StepPhase::CreateMarker { next };
                } else if reply.status() == 200 {
                    let promise: Promise =
                        serde_json::from_value(reply.body["data"]["promise"].clone()).map_err(
                            |error| Violation::new("decode", format!("marker promise: {error}")),
                        )?;
                    if promise.is_pending() {
                        if self.config.mode == Mode::BrokenWorker {
                            attempt.phase = StepPhase::Fulfill {
                                state: "resolved".to_owned(),
                                value: Value {
                                    headers: None,
                                    data: Some("broken-replay".to_owned()),
                                },
                                marker: Some(marker),
                            };
                            *self
                                .effect_counts
                                .entry(attempt.task_id.clone())
                                .or_insert(0) += 1;
                            self.trace.push(format!(
                                "effect {} {}",
                                attempt.task_id, self.effect_counts[&attempt.task_id]
                            ));
                        } else {
                            attempt.phase = StepPhase::Fulfill {
                                state: "rejected".to_owned(),
                                value: Value {
                                    headers: Some(HashMap::from([(
                                        ERROR_HEADER.to_owned(),
                                        "interrupted".to_owned(),
                                    )])),
                                    data: Some("interrupted".to_owned()),
                                },
                                marker: Some(marker),
                            };
                        }
                    } else {
                        attempt.phase = StepPhase::ProbeMarkers { next: next + 1 };
                    }
                }
            }
            StepPhase::CreateMarker { next } => {
                let marker = marker_id(next);
                let request = self.request(
                    "promise.create",
                    json!({
                        "id": marker,
                        "timeoutAt": MAX_TIMESTAMP_MS,
                        "param": {},
                        "tags": {TAG_MARKER: MARKER_INFLIGHT},
                    }),
                );
                let reply = self
                    .worker_call(worker_index, request, Some(attempt.task_id.clone()))
                    .await?;
                match reply.as_ref().map(Reply::status) {
                    Some(200) => {
                        attempt.phase = StepPhase::Fulfill {
                            state: "resolved".to_owned(),
                            value: Value {
                                headers: None,
                                data: Some(format!("{}-done", attempt.task_id)),
                            },
                            marker: Some(marker),
                        };
                        *self
                            .effect_counts
                            .entry(attempt.task_id.clone())
                            .or_insert(0) += 1;
                        self.trace.push(format!(
                            "effect {} {}",
                            attempt.task_id, self.effect_counts[&attempt.task_id]
                        ));
                    }
                    Some(_) => {
                        if let Some(worker) = self.workers.get_mut(worker_index) {
                            worker.forget_attempt();
                        }
                    }
                    None => {}
                }
            }
            StepPhase::Fulfill {
                state,
                value,
                marker,
            } => {
                let action = json!({
                    "kind": "promise.settle",
                    "head": {"corrId": "fulfill-action", "version": VERSION},
                    "data": {"id": attempt.task_id, "state": state, "value": value},
                });
                let request = self.request(
                    "task.fulfill",
                    json!({
                        "id": attempt.task_id,
                        "version": attempt.version,
                        "action": action,
                    }),
                );
                let reply = self
                    .worker_call(worker_index, request, Some(attempt.task_id.clone()))
                    .await?;
                match reply.as_ref().map(Reply::status) {
                    Some(200) => {
                        if let Some(marker) = marker {
                            attempt.phase = StepPhase::ResolveMarker { marker };
                        } else if let Some(worker) = self.workers.get_mut(worker_index) {
                            worker.forget_attempt();
                        }
                    }
                    Some(_) => {
                        if let Some(worker) = self.workers.get_mut(worker_index) {
                            worker.forget_attempt();
                        }
                    }
                    None => {}
                }
            }
            StepPhase::ResolveMarker { marker } => {
                let request = self.request(
                    "promise.settle",
                    json!({
                        "id": marker,
                        "state": "resolved",
                        "value": {"data": "marker-closed"},
                    }),
                );
                let reply = self
                    .worker_call(worker_index, request, Some(attempt.task_id.clone()))
                    .await?;
                if reply.is_some() {
                    if let Some(worker) = self.workers.get_mut(worker_index) {
                        worker.forget_attempt();
                    }
                }
            }
        }
        Ok(())
    }
}

fn marker_id(index: usize) -> String {
    format!("{UNSAFE_CHILD_ID}/inflight/{index}")
}

fn event_name(event: &Event) -> String {
    match event {
        Event::Deliver { slot } => format!("deliver slot={slot}"),
        Event::WorkerRequest { worker } => format!("worker_request worker={worker}"),
        Event::Crash { worker } => format!("crash worker={worker}"),
        Event::Replace { slot } => format!("replace slot={slot}"),
        Event::ReplaceKeepOld { slot } => format!("replace_keep_old slot={slot}"),
        Event::Duplicate { worker } => format!("duplicate worker={worker}"),
        Event::DropReply { worker } => format!("drop_reply worker={worker}"),
        Event::AdvanceClock { millis } => format!("advance_clock millis={millis}"),
        Event::TimerSweep => "timer_sweep".to_owned(),
        Event::RecoverySweep => "recovery_sweep".to_owned(),
        Event::SettleExternal => "settle_external".to_owned(),
        Event::Release { worker } => format!("release worker={worker}"),
        Event::ZombieRequest { slot } => format!("zombie_request slot={slot}"),
        Event::ZombieRelease { slot } => format!("zombie_release slot={slot}"),
        Event::ZombieFence { slot } => format!("zombie_fence slot={slot}"),
        Event::EarlyTimeout { timeout } => format!("early_timeout kind={}", timeout.name()),
        Event::DuplicateTimeout { timeout } => {
            format!("duplicate_timeout kind={}", timeout.name())
        }
        Event::StaleTimeout { timeout } => format!("stale_timeout kind={}", timeout.name()),
        Event::StaleAcquire { worker } => format!("stale_acquire worker={worker}"),
        Event::ForeignHeartbeat { worker } => format!("foreign_heartbeat worker={worker}"),
        Event::OwnerHeartbeat { worker } => format!("owner_heartbeat worker={worker}"),
        Event::ExpiredPromiseAcquire => "expired_promise_acquire".to_owned(),
        Event::TimeoutStateProbe => "timeout_state_probe".to_owned(),
    }
}

pub fn trace_digest(trace: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for line in trace {
        hasher.update(line.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}
