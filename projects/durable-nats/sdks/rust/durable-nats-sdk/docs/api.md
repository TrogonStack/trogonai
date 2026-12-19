# API Reference

All public items from `durable-nats-sdk`, grouped by module. Items not listed here are not part of the public surface.

---

## `Client` (`client` module)

Re-exported at the crate root as `durable_nats_sdk::Client`.

### Constructors

```rust
pub async fn Client::connect(config: ClientConfig) -> Result<Self>
```
Connect to a NATS server and return a ready `Client` instance. All SDK requests go over Connect-RPC HTTP (`config.http_url`); work delivery stays on NATS (`config.url`).

```rust
pub fn Client::local() -> Self
```
Return an in-process `Client` backed by `LocalNetwork`. No NATS connection required. Suitable for unit tests. Does not support `start()`.

### Sub-clients

```rust
pub fn Client::workflows(&self) -> WorkflowClient<'_>
```
Return the workflow sub-client (primary API for starting and querying workflows).

```rust
pub fn Client::promises(&self) -> PromiseClient
```
Return a promise sub-client (low-level escape hatch). Cheap: shares the underlying transport.

```rust
pub fn Client::schedules(&self) -> ScheduleClient
```
Return a schedule sub-client. Cheap: shares the underlying transport.

```rust
pub fn Client::signals(&self) -> SignalClient
```
Return the durable signal inbox sub-client. Cheap: shares the underlying
transport. See [Signal inbox](signals.md).

```rust
pub fn Client::retry_attempt(&self, task_id: &str) -> u32
pub fn Client::retry_accounting_mode(&self) -> RetryAttemptScope
```
Read the application failure count for `task_id`. `0` on the first execution.
With run-wide accounting a replacement continues the retained count;
otherwise the count is worker-local and a replacement starts at `0`.
`retry_accounting_mode()` reports `run-wide` or `worker-local`.

### Registration

```rust
pub fn Client::register<F, Fut>(&mut self, name: impl Into<String>, f: F)
```
Register a named durable function with the default retry policy (`RetryPolicy::default_policy()`). `F: Fn(Context, Vec<Value>) -> Fut + Send + Sync + 'static`, `Fut: Future<Output = Result<Value>> + Send + 'static`.

```rust
pub fn Client::register_with_policy<F, Fut>(
    &mut self,
    name: impl Into<String>,
    f: F,
    policy: RetryPolicy,
)
```
Register a named durable function with an explicit retry policy.

```rust
pub fn Client::register_with_options<F, Fut>(
    &mut self,
    name: impl Into<String>,
    f: F,
    options: RegistrationOptions,
)
```
Register a named durable function with explicit [`RegistrationOptions`](#registrationoptions-worker-module), for example to declare it not idempotent. `register` and `register_with_policy` keep working and register idempotent functions.

Every registration method panics when `name` starts with `durable-nats:`. That prefix is reserved for the SDK's recorded helpers (`ctx.now()`, `ctx.random()`, `ctx.uuid()`), and a user function with such a name would collide with their identities.

### Replay

```rust
pub async fn Client::replay(&self, root_id: &str) -> Result<ReplayReport>
```
Replay the execution rooted at `root_id` with the registered code, without writing anything. See [docs/debugging.md](debugging.md).

### Dependency injection

```rust
pub fn Client::insert_dependency<T: Send + Sync + 'static>(&mut self, value: T)
```
Store a typed value that registered functions can retrieve via `ctx.get_dependency::<T>()`. Must be called before `start()`.

### Engine discovery and worker requirements

```rust
pub async fn Client::engine_info(&self) -> Result<EngineInfo>
pub async fn Client::discover_engine(&self) -> Result<EngineInfo>
```
Return the discovery contract of the responding engine instance. See
[`engine`](#engine-module).

```rust
pub fn Client::required_capabilities<I, S>(self, capabilities: I) -> Self
pub fn Client::optional_capabilities<I, S>(self, capabilities: I) -> Self
pub fn Client::with_engine_requirements(self, requirements: EngineRequirements) -> Self
pub fn Client::engine_requirements(&self) -> &EngineRequirements
```
Configure worker admission. Empty requirements perform no startup probe.

### Worker loop

```rust
pub fn Client::max_concurrency(self, max: usize) -> anyhow::Result<Self>
```
Configure a per-process active-handler bound. Deliveries beyond the bound stay
queued in the SDK until a handler finishes. The bound does not extend the
server lease of queued work, so size it with the task TTL and handler duration.

```rust
pub async fn Client::start(&self) -> Result<()>
```
Start the worker loop. Consumes `self`. Subscribes to `workers.<group>` on NATS and dispatches incoming execute messages to registered functions. Blocks until the NATS subscription closes.

```rust
pub async fn Client::start_until<F>(&self, shutdown: F) -> Result<()>
where
    F: Future<Output = ()> + Send,
```
Start the worker loop until `shutdown` resolves, then join active handlers before returning. A caller-imposed forced-exit deadline can leave a task outcome uncertain.

```rust
pub async fn Client::start_until_with_deadline<F>(
    self,
    shutdown: F,
    deadline: Option<std::time::Duration>,
) -> Result<WorkerStopResult>
where
    F: Future<Output = ()> + Send,
```
Use the deadline-aware entry point when the process must bound draining. It
returns `WorkerStopResult::Drained` when every handler joins, or
`WorkerStopResult::Deadline { active_handlers }` when the remaining handlers
are aborted and their effects are unknown. Reconcile those tasks through their
durable identity before retrying any non-idempotent effect.

---

## `engine` module

```rust
pub const ENGINE_INFO_KIND: &str = "engine.info";
pub const ENGINE_INFO_CAPABILITY: &str = "engine.info.v1";
pub const ENGINE_INFO_SCOPE: &str = "responding_instance";
pub const SETTLEMENT_SEQUENCE_CAPABILITY: &str = "promise.settlement_sequence.v1";

pub const RUST_CLIENT_REQUIRED_CAPABILITIES: &[&str];
pub const RUST_CLIENT_OPTIONAL_CAPABILITIES: &[&str];
pub const RUST_WORKER_REQUIRED_CAPABILITIES: &[&str];
pub const RUST_WORKER_OPTIONAL_CAPABILITIES: &[&str];

pub struct EngineInfo {
    pub protocol_version: String,
    pub engine_version: String,
    pub instance_id: String,
    pub capabilities: BTreeSet<String>,
    pub scope: String,
}

impl EngineInfo {
    pub fn supports(&self, capability: &str) -> bool;
    pub fn is_responding_instance(&self) -> bool;
    pub fn missing_capabilities<'a>(
        &self,
        capabilities: impl IntoIterator<Item = &'a str>,
    ) -> BTreeSet<String>;
}

pub struct EngineRequirements {
    // private required and optional sets
}

impl EngineRequirements {
    pub fn new() -> Self;
    pub fn required<I, S>(self, capabilities: I) -> Self;
    pub fn optional<I, S>(self, capabilities: I) -> Self;
    pub fn required_capabilities(&self) -> &BTreeSet<String>;
    pub fn optional_capabilities(&self) -> &BTreeSet<String>;
    pub fn is_empty(&self) -> bool;
    pub fn has_required(&self) -> bool;
    pub fn missing_required(&self, info: &EngineInfo) -> BTreeSet<String>;
    pub fn missing_optional(&self, info: &EngineInfo) -> BTreeSet<String>;
}

pub async fn discover_engine(transport: &Transport) -> Result<EngineInfo>;
pub async fn discover(transport: &Transport) -> Result<EngineInfo>;
```

`EngineInfo` describes only the responding process. The Rust client and worker
both have empty required sets and optional `engine.info.v1`. Discovery is not
performed unless a caller configures worker requirements or calls
`engine_info()`.

## `EngineIncompatible` and `EngineUnavailable` (`error` module)

```rust
ClientError::EngineIncompatible {
    message: String,
    status: Option<i32>,
    missing_capabilities: BTreeSet<String>,
    engine_info: Option<Box<EngineInfo>>,
}

ClientError::EngineUnavailable {
    message: String,
    status: Option<i32>,
    cause: Option<Box<ClientError>>,
}
```

`EngineIncompatible` reports a legacy engine, invalid discovery data, or a
missing required capability. `EngineUnavailable` reports transient status or
transport failures and is retryable. `ClientError::engine_discovery_cause()`
returns the original failure, `missing_capabilities()` returns the missing
set, and `engine_info()` returns the response that established an
incompatibility. Authentication and authorization failures remain
`ClientError::ServerError`.

---

## `WorkflowClient` (`client` module)

Namespace sub-client returned by `Client::workflows()`. The primary API for workflow operations.

```rust
pub async fn WorkflowClient::start<T: Serialize + ?Sized>(
    &self,
    id: &str,
    fn_name: &str,
    args: &T,
) -> Result<Handle>
```
Start a workflow instance (idempotent - returns an existing instance handle if `id` already exists). Creates a promise tagged with `workflow:target` and `workflow:fn` and returns a `Handle` for awaiting the result.

```rust
pub async fn WorkflowClient::get(&self, id: &str) -> Result<DurablePromise>
```
Fetch the current state of a workflow instance by ID. Returns `ClientError::ServerError { code: 404, .. }` when not found.

---

## `ClientConfig` (`client` module)

Configuration for `Client::connect`.

```rust
use std::time::Duration;

pub struct ClientConfig {
    pub url: String,      // NATS server URL (e.g. "nats://127.0.0.1:4222")
    pub http_url: String, // Connect-RPC HTTP base URL (e.g. "http://127.0.0.1:8080")
    pub group: String,    // Worker group name (default: "default")
    pub pid: String,      // Process ID for heartbeats (default: random 8-byte hex)
    pub ttl: i64,         // Task lease TTL in ms (default: 30_000)
    pub request_timeout: Duration, // Connect-RPC elapsed-time budget (default: 30 s)
    pub required_capabilities: BTreeSet<String>, // worker admission requirements
    pub optional_capabilities: BTreeSet<String>, // worker optional capabilities
}
```

Builder methods (all return `Self`):

```rust
pub fn ClientConfig::new(url: impl Into<String>, http_url: impl Into<String>) -> Self
pub fn ClientConfig::group(self, group: impl Into<String>) -> Self
pub fn ClientConfig::pid(self, pid: impl Into<String>) -> Self
pub fn ClientConfig::ttl(self, ttl: i64) -> Self
pub fn ClientConfig::request_timeout(self, timeout: Duration) -> Self
pub fn ClientConfig::required_capabilities<I, S>(self, capabilities: I) -> Self
pub fn ClientConfig::optional_capabilities<I, S>(self, capabilities: I) -> Self
pub fn ClientConfig::engine_requirements(self, requirements: EngineRequirements) -> Self
```

The Connect-RPC request budget covers response headers and the response body.
An expired request returns `ClientError::RequestTimeout`. A mutation may have
committed before that response timeout, so callers must reconcile its durable
identity before retrying.

Worker capability fields are empty by default. When either is non-empty, the
worker performs discovery before it connects or subscribes to its delivery
subject. Required capabilities must be present; optional capabilities only
produce a warning when absent.

---

## `PromiseClient` (`promises` module)

```rust
pub struct PromiseClient { /* ... */ }
impl Clone for PromiseClient { /* ... */ }
```

### Methods

```rust
pub async fn PromiseClient::create(&self, opts: CreateOptions) -> Result<(DurablePromise, Handle)>
```
Create a promise (idempotent - returns existing if already created). Returns the promise record and a handle for awaiting the result.

```rust
pub async fn PromiseClient::get(&self, id: &str) -> Result<DurablePromise>
```
Fetch a promise by ID. Returns `ClientError::ServerError { code: 404, .. }` when not found.

```rust
pub async fn PromiseClient::resolve(&self, id: &str, value: Value) -> Result<DurablePromise>
```
Resolve a promise with `value`. Idempotent if already resolved.

```rust
pub async fn PromiseClient::reject(&self, id: &str, value: Value) -> Result<DurablePromise>
```
Reject a promise with `value`. Idempotent if already rejected.

---

## `CreateOptions` (`promises` module)

```rust
pub struct CreateOptions {
    pub id: String,
    pub timeout_at: i64,
    pub param: Value,
    pub tags: Tags,
}
```

```rust
pub fn CreateOptions::new(id: impl Into<String>, timeout_at: i64) -> Self
pub fn CreateOptions::param(self, param: Value) -> Self
pub fn CreateOptions::tag(self, key: impl Into<String>, value: impl Into<String>) -> Self
pub fn CreateOptions::tags(self, tags: HashMap<String, String>) -> Self
```

---

## `Handle` (`promises` module)

A handle that waits until the underlying promise settles using a hybrid push-and-poll strategy.

```rust
pub async fn Handle::await_result(self) -> Result<Value>
```
Polls for the settled result while setting up a best-effort push listener. Poll intervals back off from 100 ms to 5 seconds. The five-minute `ClientError::AwaitTimeout` budget covers both paths, including listener registration and reads already in progress. A registration that already committed can remain until settlement. The result reports `PromiseTimedOut { id }` for a workflow that reached its deadline, `Interrupted { child_id }` for an effect with an unknown outcome, and `Rejected(msg)` for ordinary and canceled rejections.

---

## `DurablePromise` (`wire` module)

```rust
pub struct DurablePromise {
    pub id: String,
    pub state: String,       // "pending" | "resolved" | "rejected" | "rejected_timedout"
    pub param: Value,        // input payload
    pub value: Value,        // settled value
    pub tags: HashMap<String, String>,
    pub timeout_at: i64,     // Unix ms
    pub created_at: i64,     // Unix ms
    pub settled_at: Option<i64>, // Unix ms; None while pending
    pub settlement_seq: Option<u64>, // per-origin settlement order; None while pending
}
```

`settlement_seq` is absent while the promise is pending and on a record that
settled before the engine assigned sequences. The first settlement in one
origin gets 1 and each later settlement gets the next integer. Numbers from
different origins are not ordered against each other. Timeouts in one batch
are numbered in `(timeoutAt, id)` order, and a promise created already expired
receives a number. `records_without_the_optional_fields_keep_them_absent`,
`local_settlement_sequence_follows_settlement_order`,
`local_settlement_sequence_is_scoped_to_one_origin`,
`local_timeouts_assign_sequences_by_timeout_then_id`,
`local_immediately_expired_create_gets_a_sequence`, and
`transport_record_vectors_preserve_both_fields_on_both_transports` pin these
rules.

Helper methods:

```rust
pub fn DurablePromise::is_pending(&self) -> bool
pub fn DurablePromise::is_settled(&self) -> bool
pub fn DurablePromise::is_resolved(&self) -> bool
pub fn DurablePromise::is_rejected(&self) -> bool  // true for "rejected" or "rejected_canceled"
```

---

## `Task` (`wire` module)

```rust
pub struct Task {
    pub id: String,
    pub state: String,
    pub version: i32,
    pub resumes: Vec<String>,
    pub ttl: Option<i64>,
    pub pid: Option<String>,
    pub attempt: Option<u64>, // engine acquisition count; None until first acquired
    pub attempt_count: Option<u64>, // application failures charged run-wide
    pub policy_id: Option<RetryPolicyId>,
    pub failure_class: Option<RetryFailureClass>,
    pub next_retry_at: Option<i64>,
}
```

`attempt` is absent until a worker first acquires the task, then it is 1. A
release or lease expiry ends the attempt without changing the number, and the
next acquisition increments it, including a re-acquisition through
`task.create`. Suspend/resume and duplicate acquisitions keep the same number.
A task created already fulfilled has no attempt. The field is present on the
task record and in the acquire response. `local_first_acquisition_starts_attempt_one`,
`local_release_then_acquire_starts_the_next_attempt`,
`local_lease_expiry_then_acquire_starts_the_next_attempt`,
`local_task_create_reacquire_after_release_starts_the_next_attempt`,
`local_suspend_resume_keeps_the_same_attempt`,
`local_duplicate_acquire_and_repeated_create_do_not_advance_attempt`, and
`local_task_create_already_fulfilled_has_no_attempt` pin these rules.

Use `attempt` for telemetry only. Do not drive workflow branching with it; see
[Retry, recovery, and replacement](retries.md#safe-telemetry-and-branching).
The four retry-envelope fields are absent until the first retry decision.
They are exposed on the task record and acquire reply, and are pinned by
`task_retry_record_vectors_match_the_rust_reader` and
`local_retry_envelope_is_exposed_and_mismatch_is_typed`.

---

## `ScheduleClient` (`schedules` module)

```rust
pub struct ScheduleClient { /* ... */ }
impl Clone for ScheduleClient { /* ... */ }
```

```rust
pub async fn ScheduleClient::create(&self, opts: ScheduleCreateOptions) -> Result<Schedule>
```
Create a cron schedule (idempotent). Spawns a background cron task in `LocalNetwork`.

```rust
pub async fn ScheduleClient::get(&self, id: &str) -> Result<Schedule>
```
Fetch a schedule by ID.

```rust
pub async fn ScheduleClient::delete(&self, id: &str) -> Result<()>
```
Delete a schedule. Aborts the cron task in `LocalNetwork`.

---

## `ScheduleCreateOptions` (`schedules` module)

```rust
pub struct ScheduleCreateOptions {
    pub id: String,
    pub cron: String,
    pub promise_id: String,       // template; {ts} → tick Unix ms
    pub promise_timeout: i64,
    pub promise_param: Value,
    pub promise_tags: Tags,
}
```

```rust
pub fn ScheduleCreateOptions::new(
    id: impl Into<String>,
    cron: impl Into<String>,
    promise_id: impl Into<String>,
    promise_timeout: i64,
) -> Self
pub fn ScheduleCreateOptions::promise_param(self, param: Value) -> Self
pub fn ScheduleCreateOptions::promise_tag(self, key: impl Into<String>, value: impl Into<String>) -> Self
```

---

## `Schedule` (`schedules` module)

```rust
pub struct Schedule {
    pub id: String,
    pub cron: String,
    pub promise_id: String,
    pub promise_timeout: i64,
    pub promise_param: Value,
    pub promise_tags: HashMap<String, String>,
    pub created_at: i64,
    pub next_run_at: i64,
    pub last_run_at: Option<i64>,
}
```

---

## `SignalClient` (`signals` module)

```rust
pub struct SignalClient { /* ... */ }
impl Clone for SignalClient { /* ... */ }
```

```rust
pub async fn SignalClient::send(&self, opts: SignalSendOptions) -> Result<SignalSendOutcome>
pub async fn SignalClient::receive(&self, opts: SignalReceiveOptions) -> Result<SignalReceiveOutcome>
pub async fn SignalClient::bind(&self, opts: SignalBindOptions) -> Result<SignalBindOutcome>
pub async fn SignalClient::receipt(&self, inbox: &str, signal: &str, message_id: &str) -> Result<SignalReceiptLookup>
pub async fn SignalClient::close(&self, inbox: &str) -> Result<SignalCloseOutcome>
```

Send, consume, bind, read receipts, and close a logical signal inbox. The
method arguments are builder options:

```rust
pub fn SignalSendOptions::new(inbox: impl Into<String>, signal: impl Into<String>, message_id: impl Into<String>) -> Self
pub fn SignalSendOptions::payload(self, payload: Value) -> Self
pub fn SignalSendOptions::timeout_at(self, timeout_at: i64) -> Self
pub fn SignalSendOptions::generation(self, generation: u64) -> Self
pub fn SignalSendOptions::inbox_capacity(self, capacity: u64) -> Self
pub fn SignalSendOptions::signal_capacity(self, capacity: u64) -> Self

pub fn SignalReceiveOptions::new(inbox: impl Into<String>, signal: impl Into<String>) -> Self
pub fn SignalReceiveOptions::task_id(self, task_id: impl Into<String>) -> Self
pub fn SignalReceiveOptions::version(self, version: i32) -> Self
pub fn SignalReceiveOptions::generation(self, generation: u64) -> Self
pub fn SignalReceiveOptions::cursor(self, cursor: u64) -> Self
pub fn SignalReceiveOptions::wait(self, wait: bool) -> Self

pub fn SignalBindOptions::new(inbox: impl Into<String>, generation: u64, task_id: impl Into<String>) -> Self
```

Outcomes expose `SignalReceipt`, `SignalDelivery`, `SignalSendOutcome`,
`SignalReceiveOutcome`, `SignalBindOutcome`, `SignalReceiptLookup`, and
`SignalCloseOutcome`. Structured refusals are
`ClientError::ServerReply`; read `data_code()` and `server_reply_data()`.

`SIGNAL_INBOX_CAPABILITY` is `signal.inbox.v1`. The error code constants are
`SIGNAL_CONFLICT_CODE`, `SIGNAL_WORKFLOW_FINISHED_CODE`,
`SIGNAL_GENERATION_CLOSED_CODE`, `SIGNAL_EXPIRED_CODE`, and
`SIGNAL_INBOX_FULL_CODE`.

---

## `Context` (`context` module)

Execution context passed to every registered function. `Clone`-cheap.

```rust
pub fn Context::corr_id(&self) -> &str
```
The task/promise ID of the currently executing function (the "correlation ID").

```rust
pub fn Context::origin(&self) -> &str
pub fn Context::run_id(&self) -> &str
```
The configured origin and root workflow run that scope this execution.

```rust
pub fn Context::provider_key(&self) -> ProviderKey
pub fn Context::provider_key_for_step(&self, step_id: impl Into<String>) -> ProviderKey
```
Return an opaque provider idempotency key for the executing child, or for a
specific child ID. Use the latter with the `child_id` from
`ClientError::Interrupted` to reconcile a provider effect before deciding
whether to charge again. See [Provider operation keys](workflows.md#provider-operation-keys).

```rust
pub fn Context::retry_attempt(&self) -> u32
pub fn Context::attempt(&self) -> u32
pub fn Context::retry_attempt_scope(&self) -> RetryAttemptScope
```
`retry_attempt()` is the documented name and `attempt()` is a documented
alias. Both read the same application failure count before the current
execution. `retry_attempt_scope()` labels it `run-wide` or `worker-local`.
The count is not safe for control flow.
See [Retry, recovery, and replacement](retries.md).

```rust
pub fn Context::get_dependency<T: Send + Sync + 'static>(&self) -> Option<&T>
```
Retrieve a typed dependency injected via `Client::insert_dependency`.

```rust
pub async fn Context::step(&self, fn_name: &str, args: Vec<Value>) -> Result<Value>
```
Schedule and durably await a named child function. Returns a cached value on replay. Suspends the parent if the child is remote. Returns `ClientError::Nondeterminism` when the call does not match the stored child (identity or arguments) and `ClientError::Interrupted` when a non-idempotent function was left open by a previous attempt. See [docs/workflows.md](workflows.md).

```rust
pub async fn Context::rpc(&self, fn_name: &str, args: Vec<Value>) -> Result<Value>
```
Identical to `step`. Provided as a semantic marker for cross-service calls.

```rust
pub async fn Context::sleep(&self, duration: Duration) -> Result<()>
```
Durable sleep. Creates a timer promise; suspends the parent until the server resolves it. Replayed from cache on resume.

```rust
pub async fn Context::race(&self, race: Race) -> Result<RaceOutcome>
```
Start every branch in `race` at a fixed journal position, then wait for the
branch the engine settles first. The choice is recorded in a choice child, so
replay returns the same branch. `RaceOutcome::value` is the winning branch's
typed outcome; a rejection can win. Requires
`SETTLEMENT_SEQUENCE_CAPABILITY` and a finite timeout on every child or
external branch. See [Racing branches and timed waits](workflows.md#racing-branches-and-timed-waits).

```rust
pub async fn Context::timed_wait(&self, id: &str, timeout: Duration) -> Result<Value>
pub async fn Context::timed_wait_until(&self, id: &str, deadline: EpochMillis) -> Result<Value>
```
Race an external wait against a workflow-owned timer. Returns the external
value when it settles strictly before the deadline, and
`ClientError::PromiseTimedOut` when the timer wins. The losing SDK timer is
settled after the choice; the external wait is not settled by the workflow.

```rust
pub async fn Context::signal_bind(&self, inbox: &str, generation: u64) -> Result<SignalBindOutcome>
pub async fn Context::signal_receive(&self, opts: SignalReceiveOptions) -> Result<SignalReceiveOutcome>
```
Bind the current task to a signal generation, or receive from a logical
inbox with the current lease's task ID and version. A waiting receive
suspends the task and returns a suspension error until a send arrives.
See [Signal inbox](signals.md#workflow-api).

```rust
pub async fn Context::detached(&self, fn_name: &str, args: Vec<Value>) -> Result<String>
```

```rust
pub async fn Context::detached(&self, fn_name: &str, args: Vec<Value>) -> Result<String>
```
Fire-and-forget child. Creates a child promise + task but does not await or suspend. Returns the child promise ID.

```rust
pub async fn Context::version(&self, change_id: &str, latest: u32) -> Result<u32>
```
The version of a code change this run should follow. `latest` must be positive; `0` means the code before the change. Stores its decision in the marker `<parent>/version/<change_id>` and never consumes a sequence number. See [docs/workflows.md](workflows.md).

```rust
pub async fn Context::now(&self) -> Result<EpochMillis>
```
The current wall-clock time, recorded in the journal. The first run stores the value; replay returns the stored value. The call claims a sequence number like any other and is journaled as a child promise with the reserved identity `durable-nats:now`, created and resolved inline by the calling worker. Swapping it for another call at the same position returns `ClientError::Nondeterminism`. See [docs/workflows.md](workflows.md#recorded-time-randomness-and-uuids).

```rust
pub async fn Context::random(&self) -> Result<UnitInterval>
```
A random float in `[0, 1)`, recorded the same way under the identity `durable-nats:random`.

```rust
pub async fn Context::uuid(&self) -> Result<Uuid>
```
A canonical lowercase RFC 4122 version 4 UUID string, recorded the same way under the identity `durable-nats:uuid`. See the [determinism guide](determinism.md) for ambient UUID reads and replay diagnosis.

---

## `Race` and `RaceOutcome` (`context` module)

```rust
pub struct Race { /* private */ }

impl Race {
    pub fn new() -> Self;
    pub fn step(self, fn_name: impl Into<String>, args: Vec<Value>) -> Self;
    pub fn rpc(self, fn_name: impl Into<String>, args: Vec<Value>) -> Self;
    pub fn external(self, id: impl Into<String>) -> Self;
    pub fn timer(self, after: Duration) -> Self;
    pub fn timer_until(self, deadline: EpochMillis) -> Self;
    pub fn timeout(self, timeout: Duration) -> Self;
    pub fn timeout_at(self, deadline: EpochMillis) -> Self;
}

pub struct RaceOutcome {
    pub branch: usize,
    pub promise_id: String,
    pub value: Result<Value>,
}
```

`Race` is an ordered builder. `timeout` and `timeout_at` bound the branch just
added. A child branch is a durable child call, an external branch awaits an
external promise ID, and a timer branch is a workflow-owned timer. The choice
child records `branch`, `promise_id`, and every branch's fixed position.
`Race` and `RaceOutcome` are re-exported at the crate root.

---

## `ProviderKey` (`provider` module)

```rust
pub struct ProviderKey { /* origin, run, executing step, opaque token */ }

pub fn ProviderKey::from_parts(
    origin: impl Into<String>,
    run_id: impl Into<String>,
    step_id: impl Into<String>,
) -> Self

pub fn ProviderKey::origin(&self) -> &str
pub fn ProviderKey::run_id(&self) -> &str
pub fn ProviderKey::step_id(&self) -> &str
pub fn ProviderKey::as_str(&self) -> &str
```

`ProviderKey` is re-exported at the crate root. Its token is `dn1_` followed by
64 lowercase hexadecimal characters. It is derived from the configured origin,
the root workflow run ID, and the executing child ID, so it is stable across
retries and worker replacements and different for different logical effects
and origins. The child ID layout is unchanged.

New child promises also carry `workflow:run` with the root run ID. The SDK uses
it to recover the actual run for nested and remote children; older children
without it fall back to `workflow:branch`. The tag does not alter any stored
or on-wire IDs.

Prefer `Context::provider_key` inside the child performing the effect. Use
`ProviderKey::from_parts` only when the caller already holds all three durable
identities, for example in an offline reconciliation tool.

---

## Recorded value types (`recorded` module)

```rust
pub struct EpochMillis(/* i64 */);   // milliseconds since the Unix epoch
pub struct UnitInterval(/* f64 */);  // a float in [0, 1)
pub struct Uuid(/* String */);       // canonical lowercase version 4 UUID

pub const RESERVED_PREFIX: &str = "durable-nats:";
pub const NOW_FUNCTION: &str = "durable-nats:now";
pub const RANDOM_FUNCTION: &str = "durable-nats:random";
pub const UUID_FUNCTION: &str = "durable-nats:uuid";
```

`EpochMillis` offers `new(i64)`, `now()` and `as_i64()`. `UnitInterval` offers `new(f64) -> Option<Self>` (rejects values outside `[0, 1)`), `sample()` and `as_f64()`. Both convert into their primitive with `From` and encode as a plain JSON number.

`Uuid` offers `new(String) -> Option<Self>`, `sample()` and `as_str()`. `new` accepts only canonical lowercase version 4 UUIDs. `Uuid` converts into `String`, implements `Display`, and encodes as a JSON string. The value types and function-name constants are re-exported at the crate root.

See the [determinism guide](determinism.md) for safe usage and the replay race rule.

---

## `Worker` (`worker` module)

```rust
pub fn Worker::new(
    config: WorkerConfig,
    registry: Registry,
    transport: Arc<Transport>,
    deps: Arc<DependencyMap>,
) -> Self

pub struct WorkerConfig {
    pub nats_url: String,
    pub group: String,
    pub pid: String,
    pub ttl: i64,
    pub required_capabilities: BTreeSet<String>,
    pub optional_capabilities: BTreeSet<String>,
}

pub fn WorkerConfig::new(
    nats_url: impl Into<String>,
    group: impl Into<String>,
    pid: impl Into<String>,
    ttl: i64,
) -> Self
pub fn WorkerConfig::required_capabilities<I, S>(self, capabilities: I) -> Self
pub fn WorkerConfig::optional_capabilities<I, S>(self, capabilities: I) -> Self
pub fn WorkerConfig::engine_requirements(self, requirements: EngineRequirements) -> Self

pub fn Worker::with_engine_requirements(self, requirements: EngineRequirements) -> Self
pub fn Worker::with_required_capabilities<I, S>(self, capabilities: I) -> Self
pub fn Worker::with_optional_capabilities<I, S>(self, capabilities: I) -> Self
pub fn Worker::engine_info(&self) -> Option<EngineInfo>
pub fn Worker::missing_optional_capabilities(&self) -> BTreeSet<String>
pub fn Worker::retry_attempt(&self, task_id: &str) -> u32
pub fn Worker::retry_accounting_mode(&self) -> RetryAttemptScope
pub async fn Worker::admit(&self) -> Result<()>
pub async fn Worker::start(&self) -> Result<()>
pub async fn Worker::start_until<F>(&self, shutdown: F) -> Result<()>
pub async fn Worker::start_until_with_deadline<F>(
    &self,
    shutdown: F,
    deadline: Option<Duration>,
) -> Result<WorkerStopResult>
```

`admit` is the admission boundary. Empty requirements return without a
discovery request. Configured requirements are checked before the NATS
connection and subscription. Missing optional capabilities are reported
through `missing_optional_capabilities()` and do not block. Transport and
permission failures are returned. `admit` can be called again after a
transient failure on the same worker.

---

## `RegistrationOptions` (`worker` module)

```rust
pub struct RegistrationOptions { /* retry policy, idempotency */ }

pub fn RegistrationOptions::new() -> Self                           // default retry policy, idempotent
pub fn RegistrationOptions::retry_policy(self, policy: RetryPolicy) -> Self
pub fn RegistrationOptions::idempotent(self, idempotent: bool) -> Self
pub fn RegistrationOptions::not_idempotent(self) -> Self            // same as idempotent(false)

pub fn Registry::register_with_options<F, Fut>(&mut self, name: impl Into<String>, f: F, options: RegistrationOptions)
pub fn Registry::is_idempotent(&self, name: &str) -> bool
pub fn Registry::retry_attempt(&self, task_id: &str) -> u32
```

---

## `process_task` (`worker` module)

```rust
pub async fn process_task(
    registry: Arc<Registry>,
    transport: Arc<Transport>,
    task_id: &str,
    version: i32,
    pid: &str,
    ttl: i64,
    deps: Arc<DependencyMap>,
) -> Result<()>
```
Run one delivered task to its next state (fulfilled, suspended, or released) exactly as the worker loop does. Useful for driving a task deterministically against a `LocalNetwork`.

---

## `replay_pending` (`replay` module)

```rust
pub async fn replay_pending(
    transport: Arc<Transport>,
    registry: &Registry,
    function: &str,
    options: PendingOptions,        // page_size: Option<u32>, limit: Option<usize>
) -> Result<PendingReport>

pub struct PendingReport {
    pub function: String,
    pub runs: Vec<ReplayReport>,
    pub counts: OutcomeCounts,      // completed, failed, diverged, new_effect, frontier
    pub truncated: bool,             // limit stopped inventory enumeration
    pub inventory_uncertain: bool,   // observable page instability
}
// PendingReport::safe_to_deploy(): complete, consistent scan with no divergence or new effect
```
Also `Client::replay_pending(function, options)` and `PromiseClient::search(SearchOptions) -> SearchPage`. See [docs/debugging.md](debugging.md#check-pending-runs-before-deploying).

## `replay` (`replay` module)

```rust
pub async fn replay(
    transport: Arc<Transport>,
    registry: &Registry,
    root_id: &str,
) -> Result<ReplayReport>

pub struct ReplayReport {
    pub root_id: String,
    pub function: String,
    pub calls: Vec<ReplayCall>,
    pub outcome: ReplayOutcome,
}

pub struct ReplayCall {
    pub seq: u32,
    pub child_id: String,
    pub kind: CallKind,              // Step, Rpc, Detached, Sleep, External, Now, Random, Uuid
    pub function: Option<String>,    // None for sleep and external waits
    pub stored: StoredOutcome,       // Resolved(Value), Rejected(Value), Pending, Absent
}

pub enum ReplayOutcome {
    Completed { value: Value, matches_stored: Option<bool> },
    Failed { error: String, matches_stored: Option<bool> },
    Diverged { child_id: String, expected: ChildIdentity, found: ChildIdentity },
    NewEffect { child_id: String },
    Frontier { child_id: String },
}
```
See [docs/debugging.md](debugging.md).

---

## `ChildIdentity` (`durable` module)

```rust
pub enum ChildIdentity {
    Function(String),   // step, rpc, detached: workflow:fn, else workflow:target
    Timer,              // sleep: workflow:timer = true
    Unrecognized,       // neither tag present; never checked against a call
    Arguments(ArgsDigest), // only in a Nondeterminism error: the argument digests differ
    Returned,           // only as `found` in a Nondeterminism error: the function returned with stored children left
}
```
Implements `Display`. `ChildIdentity::of(&DurablePromise)` reads the identity stored on a child. `Arguments` and `Returned` are never read from a promise; they only appear in `ClientError::Nondeterminism` and `ReplayOutcome::Diverged` to say which check failed.

## `ArgsDigest` (`durable` module)

Lowercase hex SHA-256 of the canonical JSON of a call's arguments, recorded on the child as the tag `workflow:args` by `step`, `rpc`, and `detached`. `ArgsDigest::of(&[Value])` computes it, `ArgsDigest::stored(&DurablePromise)` reads it, and `as_str()` returns the hex. The JSON object keys are sorted before hashing, and the hash is taken before the codec's base64 and encryption steps, so equal arguments always give the same digest.

`RUN_TAG` is the tag key `workflow:run`, recorded on children created through
`Context` with the root run ID. It is additive and does not participate in
call identity or argument checks. A worker uses it as the root run for
provider keys. For a retained child without this tag, the worker follows
`workflow:parent` when present and otherwise follows `workflow:branch`.
A TypeScript root carries its own branch ID and origin. A TypeScript remote
child carries an explicit parent. A missing ancestor, a cycle, or a chain
that exceeds the lookup limit causes the worker to release the task before
calling the handler.

---

## `RetryPolicy` (`retry` module)

```rust
pub struct RetryPolicy {
    pub max_attempts: u32,    // total executions, including the first
    pub base_delay_ms: u64,   // base delay in ms
    pub max_delay_ms: u64,    // cap on computed delay
    pub multiplier: f64,      // exponential backoff factor
    pub policy_id: Option<String>, // explicit run-wide budget identity
}
```

```rust
pub fn RetryPolicy::default_policy() -> Self
// max_attempts: 3, base_delay_ms: 1_000, max_delay_ms: 30_000, multiplier: 2.0

pub fn RetryPolicy::no_retry() -> Self
// max_attempts: 1, base_delay_ms: 0, max_delay_ms: 0, multiplier: 1.0

pub fn RetryPolicy::should_retry(&self, attempt: u32) -> bool
// Returns true if attempt + 1 < max_attempts.

pub fn RetryPolicy::next_delay(&self, attempt: u32) -> Duration
// min(base * multiplier^attempt, max) + uniform_jitter(0, base)

pub fn RetryPolicy::with_policy_id(self, policy_id: impl Into<String>) -> Self
pub fn RetryPolicy::resolve_policy_id(&self) -> Result<RetryPolicyId, String>
pub fn RetryPolicy::may_execute(&self, charged: FailedAttempts) -> bool
```

`RetryPolicy` implements `Default` (delegates to `default_policy()`).
`max_attempts` is compared with the run-wide retained count when
`task.retry_accounting.v1` is available, and with the worker-local count
otherwise. `resolve_policy_id` returns the explicit id or a stable digest of
the policy configuration. See
[Retry, recovery, and replacement](retries.md) for the delay formula and
replacement semantics.

---

## `Codec` (`codec` module)

### Free functions

```rust
pub fn codec::encode<T: Serialize>(value: &T) -> Result<Value>
```
Encode a serializable value: `T → serde_json → JSON bytes → standard-base64 → Value { data }`. A `null` / unit value encodes to `Value { data: Some("") }`.

```rust
pub fn codec::decode<T: DeserializeOwned>(value: &Value) -> Result<Option<T>>
```
Decode a wire `Value`: `base64 → JSON bytes → T`. Returns `None` when `data` is absent or empty.

### `JsonCodec` struct

Stateful codec with an optional `Encryptor`.

```rust
pub struct JsonCodec { /* ... */ }

pub fn JsonCodec::new() -> Self
// Passthrough encryptor.

pub fn JsonCodec::with_encryptor(self, encryptor: Box<dyn Encryptor>) -> Self
// Replace the encryptor; applied during encode and reversed during decode.

pub fn JsonCodec::encode<T: Serialize>(&self, value: &T) -> Result<Value>
pub fn JsonCodec::decode<T: DeserializeOwned>(&self, value: &Value) -> Result<Option<T>>
```

`JsonCodec` implements `Default` (delegates to `new()`).

---

## `Encryptor` (`codec` module)

```rust
pub trait Encryptor: Send + Sync {
    fn encrypt(&self, data: &[u8]) -> Vec<u8>;
    fn decrypt(&self, data: &[u8]) -> Vec<u8>;
}
```

Implement this trait to add at-rest encryption of promise payloads. The default implementation is `PassthroughEncryptor` (no-op).

```rust
pub struct PassthroughEncryptor;
impl Encryptor for PassthroughEncryptor { /* encrypt/decrypt are identity */ }
```

---

## `LocalNetwork` (`local_network` module)

Re-exported as `durable_nats_sdk::network::LocalNetwork`.

```rust
pub fn LocalNetwork::new() -> Self
// In-process network with the real system clock.

pub fn LocalNetwork::with_clock(clock: Arc<dyn Clock>) -> Self
// In-process network with a custom clock (e.g. MockClock for testing).
```

`LocalNetwork` implements the `Network` trait (`send`, `subscribe`, `new_inbox`).

---

## `Clock` (`local_network` module)

```rust
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn sleep_until_ms(&self, until_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}
```

### `SystemClock`

```rust
pub struct SystemClock;
impl Clock for SystemClock { /* uses tokio::time */ }
```

### `MockClock`

```rust
pub struct MockClock { /* ... */ }

pub fn MockClock::new(start_ms: i64) -> (MockClock, MockClockHandle)
impl Clock for MockClock { /* controllable time */ }
```

### `MockClockHandle`

```rust
pub struct MockClockHandle { /* ... */ }

pub fn MockClockHandle::advance_to_ms(&self, new_ms: i64)
// Advance time and wake any sleeping cron tasks.

pub fn MockClockHandle::now_ms(&self) -> i64
// Read the current mock time.
```

---

## `NatsNetwork` (`network` module)

```rust
pub struct NatsNetwork { /* ... */ }

pub async fn NatsNetwork::connect(nats_url: &str, origin: impl Into<String>) -> Result<Self>
pub fn NatsNetwork::subject(&self) -> String
pub fn NatsNetwork::origin(&self) -> &str
pub fn publish_subject(origin: &str) -> String
pub fn worker_subject(group: &str) -> String
```

Implements the `Network` trait. Used internally by `Client::connect`; you do not need to construct it directly.

Subject helpers retain ordinary names and use bounded digest tokens for long
origins or groups. See [Origin and worker routing](../../../../docs/routing.md).

---

## `Handle` - see `PromiseClient` above

---

## `ClientError` (`error` module)

Re-exported at the crate root as `durable_nats_sdk::ClientError`.

```rust
pub enum ClientError {
    ServerError { code: i32, message: String },  // 4xx/5xx from the server
    PayloadTooLarge {                           // transport or state payload limit
        operation: String,
        observed: Option<usize>,
        limit: usize,
        kind: PayloadLimitKind,
        status: i32,
    },
    NetworkError(anyhow::Error),                  // transport or protocol failure
    CodecError(serde_json::Error),                // JSON encode/decode failure
    Base64Error(base64::DecodeError),             // base64 decode failure
    Rejected(String),                             // promise rejected; carries the error message
    PromiseTimedOut { id: String },               // promise reached its own deadline
    NotFound { id: String },                      // promise not found (unused by most APIs; use ServerError{404})
    AwaitTimeout,                                 // Handle::await_result timed out after 5 minutes
    ConnectionError(String),                      // NATS connection failure
    Nondeterminism { child_id: String, expected: ChildIdentity, found: ChildIdentity }, // call does not match the stored child, or the function returned with stored children left
    Interrupted { child_id: String },             // non-idempotent effect started without a recorded outcome
    Transient(String),                            // journal load or version marker failed; the worker releases the task. A call that failed on the server or network also releases it, even if the function returned afterwards
    ReplayStopped,                                // replay stopped at a call that would write
    EngineUnavailable {                           // transient discovery failure; original cause retained
        message: String,
        status: Option<i32>,
        cause: Option<Box<ClientError>>,
    },
    EngineIncompatible {                          // legacy engine or missing required capability
        message: String,
        status: Option<i32>,
        missing_capabilities: BTreeSet<String>,
        engine_info: Option<Box<EngineInfo>>,
    },
}
```

`pub type Result<T> = std::result::Result<T, ClientError>` - re-exported as `durable_nats_sdk::Result`.

`ClientError::ServerReply` carries a structured non-2xx engine reply.
`server_reply_data()` returns its `data` payload and `data_code()` returns
the engine's string `data.code` when present. Signal refusals use this
variant on both NATS and Connect. New Connect engines attach a typed
`durable_nats.v1.SignalErrorDetail`; older engines are still handled through
the legacy formatted message fallback, so `expired` and
`generation_closed` remain distinguishable from a generic conflict.

`ClientError::PayloadTooLarge` carries `operation`, `observed` when the byte
count is known, `limit`, `kind` (`Transport` or `State`), and the engine or
transport `status`. `is_payload_too_large()` identifies it. It is not an
infrastructure error and is not retried. See
[Payload limits](payload-limits.md).

---

## `Value` (`wire` module)

```rust
pub struct Value {
    pub headers: Option<HashMap<String, String>>,
    pub data: Option<String>,  // standard-base64-encoded JSON payload
}
impl Default for Value { /* all None */ }
impl Serialize for Value { /* ... */ }
impl<'de> Deserialize<'de> for Value { /* ... */ }
```

`Value` is the data carrier for promise params, results, and codec operations. Construct via `codec::encode` rather than directly.

---

## `Tags` (`wire` module)

```rust
pub struct Tags(pub HashMap<String, String>);
impl Default for Tags { /* empty map */ }
impl Deref<Target = HashMap<String, String>> for Tags { /* ... */ }
impl DerefMut for Tags { /* ... */ }
```

---

## Wire protocol constants

```rust
pub const wire::VERSION: &str = "2026-04-01";
// Protocol version sent in every request envelope head.

pub fn wire::new_corr_id() -> String
// Generate a UUID-style correlation ID (8-4-4-4-12 lower-hex groups).
```
