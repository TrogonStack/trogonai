# API reference

All public items are importable from the top-level `durable_nats_sdk` package.
The replay safety items live in their own modules, listed below.
See [signals.md](signals.md) for the durable signal inbox guide.

```python
from durable_nats_sdk import (
    Client,
    Context,
    DurableObject,
    ObjectCommandConflictError,
    ObjectContentionError,
    ObjectContext,
    ObjectHandle,
    ObjectTurnBusyError,
    ObjectTurnLostError,
    ObjectViewContext,
    EXTERNAL_WAIT_TIMEOUT_AT,
    ExternalWaitId,
    Encryptor,
    JsonCodec,
    ExponentialRetry,
    NeverRetry,
    PayloadTooLargeError,
    RaceBranchTimeoutError,
    RaceRejectedError,
    RaceResult,
    RaceSettlementOrderError,
    RetryPolicy,
    TimedWaitResult,
    Envelope,
    Head,
    DurablePromise,
    ResponseHead,
    Schedule,
    Tags,
    Task,
    Value,
    Waits,
)
```

---

## `durable_nats_sdk.client`

### `class Client`

Main entry point for the SDK. Holds a `Network`, a group name, a PID, and
namespaces for workflow, promise, and schedule operations.

**Classmethods**

| Signature | Description |
|-----------|-------------|
| `async classmethod connect(nats_url: str, http_url: str, group="default", pid=None, request_timeout=30.0, body_limit=4194304) -> Client` | Connect to a durable-nats server. Requests go over HTTP (Connect-RPC) with one elapsed-time budget per request; work delivery and debug.* fallback go over NATS. `body_limit` is the encoded HTTP body ceiling checked before sending. |
| `classmethod local(group="default", pid=None) -> Client` | Return a `Client` instance backed by the in-process `LocalNetwork`. |

**Attributes**

| Attribute | Type | Description |
|-----------|------|-------------|
| `workflows` | `Workflows` | Workflow namespace (start, get). |
| `promises` | `Promises` | Low-level promise CRUD namespace. |
| `schedules` | `Schedules` | Schedule CRUD namespace. |
| `signals` | `Signals` | Durable signal inbox namespace (send, receive, bind, receipt, close). |
| `cancellations` | `Cancellations` | Durable run cancellation namespace (cancel, get, reconcile). |
| `waits` | `Waits` | One-time external wait namespace (resolve, reject, get). |
| `worker_subject` | `str` | The NATS subject workers subscribe to. |
| `worker_address` | `str` | The `nats://` URL form; use as `workflow:target` tag value. |

**Methods**

| Signature | Description |
|-----------|-------------|
| `with_dependency(key: str, value: Any) -> Client` | Register a dependency; returns `self`. |
| `actor(name: str) -> ActorClient` | Submit, inspect and cancel invocations for one object name. |
| `actor_worker(name: str, initial_state, *, lease_ms=30_000) -> ActorWorker` | Create a pull worker in the same origin. |
| `object(definition: DurableObject, key: str) -> ObjectHandle` | Bind keyed application state to this client's origin. |
| `worker() -> Worker` | Create a `Worker` bound to this instance. |
| `async close() -> None` | Drain the network connection. |
| `async __aenter__() -> Client` | Enter async context manager. |
| `async __aexit__(*_) -> None` | Call `close()`. |

---

### `class Workflows`

Namespace for workflow operations. Accessed as `client.workflows`.

| Signature | Description |
|-----------|-------------|
| `async start(id: str, fn_name: str, args: list[Any] \| None = None, *, version: str \| None = None) -> Handle` | Start a workflow instance. Creates the durable promise with routing tags and returns a `Handle`. `version` writes `workflow:fn-version`; omitting it starts a legacy run. `name@version` is equivalent call-site sugar. |
| `async get(id: str) -> DurablePromise` | Fetch the current state of a workflow instance. |

---

### `class Promises`

Low-level namespace for promise operations. Accessed as `client.promises`.

| Signature | Description |
|-----------|-------------|
| `async create(id: str, param: Any = None, tags: dict[str, str] \| None = None, timeout_ms: int \| None = None) -> DurablePromise` | Create a durable promise. Idempotent. Default timeout: 24 hours. |
| `async get(id: str) -> DurablePromise` | Fetch a promise by ID. Raises `ServerError(404)` if not found. |
| `async resolve(id: str, value: Any = None) -> DurablePromise` | Resolve a promise. |
| `async reject(id: str, reason: Any = None) -> DurablePromise` | Reject a promise. |
| `async register_callback(awaited_id: str, awaiter_id: str) -> None` | Register a callback: when `awaited_id` settles, deliver an execute push to `awaiter_id`'s target. |
| `handle(promise_id: str, reregister_interval: float = 60.0) -> Handle` | Return a `Handle` without making a network call. |

---

### `class Waits`

Namespace for one-time external waits. Accessed as `client.waits`. Settlement
creates the external promise when missing and is first-write-wins.

| Signature | Description |
|-----------|-------------|
| `async get(wait_id: str) -> DurablePromise` | Fetch the promise backing an external wait. |
| `async resolve(wait_id: str, value: Any = None, *, timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT) -> DurablePromise` | Resolve a wait with a value. |
| `async settle(wait_id: str, value: Any = None, *, timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT) -> DurablePromise` | Alias for `resolve`. |
| `async reject(wait_id: str, reason: Any = None, *, timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT) -> DurablePromise` | Reject a wait with a reason. |

A wait ID must be a non-empty string. `timeout_at` is epoch milliseconds and
must be a safe integer. If the ID belongs to an ordinary promise, all
`client.waits` methods raise `NotExternalError`. Use `client.promises.get`
to read an ordinary promise. Settlement creates a wait only when the engine
confirms the ID is missing. An unrecognized 404 raises `UnknownReplyError`
without creating or settling a promise.

---

## `durable_nats_sdk.objects`

`DurableObject(name, initial_state, handlers={}, views={}, exclusive_handlers={})`
defines a family of keyed objects. A handler takes an `ObjectContext` with
`key` and mutable `state`. A view gets an `ObjectViewContext` with a detached
snapshot. Either method may also accept an input. Omitting input and passing
`None` give a command different identities.

| ObjectHandle method | Behavior |
| --- | --- |
| `await view(method, [value])` | Run a synchronous view on the latest committed state or the initial state. |
| `await call(method, [value], *, command_id=None)` | Invoke a synchronous method from `handlers` optimistically. Stale versions cause reevaluation. |
| `await call_exclusive(method, [value], *, command_id=None, lease_ms=30_000, wait_timeout=60.0)` | Wait up to `wait_timeout` seconds in engine enqueue order for the key. Invoke a method from `handlers` or `exclusive_handlers` once under the lease. Only the latter mapping accepts coroutine functions. Requires `object.turn.fifo.v1`. |

On both mutation paths a command ID retains the original result. Reusing an
ID for a different input or method raises `ObjectCommandConflictError`.
Repeated version conflicts raise `ObjectContentionError`. An optimistic
write while a turn is held or queued raises `ObjectTurnBusyError`. Acquisition
timeout raises `TimeoutError`. An expired queue entry, failed renewal or rejected
ownership token raises `ObjectTurnLostError`. See the [exclusive actor turn example](../README.md#run-exclusive-actor-turns)
for lease limits and cancellation behavior.

---

## `durable_nats_sdk.actors`

[Durable actor invocations](../README.md#submit-a-durable-actor-invocation)
require `object.invoke.v1`. For a native NATS network use
`ActorClient(network, name)` and `ActorWorker(network, name, initial_state)`.
Child waits, ordered steering and inspection also require `object.coordination.v1`.
Protected payloads use the configured origin keyring for actor inputs, state,
checkpoints, messages and results. Retained actor values remain readable after
key rotation when the prior key is kept read-only.

| Operation | Behavior |
| --- | --- |
| `await actor.submit(key, method, value, *, invocation_id, max_attempts=3)` | Persist work and return its current `ActorInvocation`. The attempt limit counts the first claim and ranges from 1 to 100. |
| `await actor.get(key, invocation_id)` | Read the retained invocation. An unknown ID raises `ServerError` with status 404. |
| `await actor.inspect(key, *, after_sequence=0, limit=50)` | Return an `ActorInspection` page of retained metadata in submission order, including pending instruction and lease expiration counts. Pass `next_sequence` as `after_sequence` until it is `None`. The limit ranges from 1 to 100. |
| `await actor.steer(key, invocation_id, instruction, *, instruction_id=None)` | Supply a stable ID for ordered delivery. Retrying an ID requires the same encoded payload. Without an ID, replace the value exposed as `ctx.steering` on the next claim. |
| `await ctx.steer(instruction, *, instruction_id=None)` | Send an instruction to the current invocation under its lease. |
| `await ctx.read_steering()` | Return new `ActorInstruction` values in sequence order for this lease. A checkpoint or successful completion acknowledges the read prefix. |
| `await ctx.call_actor(*, target_name, target_key, method, input, child_invocation_id)` | Submit a child in this origin. Repeat the same call on re-entry to recover its invocation. |
| `await ctx.wait_for_child(child)` | Accept an `ActorAddress` or `ActorInvocation`. Return the terminal child, including failure or cancellation, or release the lease until the child settles. |
| `await actor.cancel(key, invocation_id)` | Cancel queued, running or suspended work. Prior checkpoints survive. Terminal records stay unchanged. |
| `await ctx.suspend(wait_id)` | Release the worker lease and keep the invocation at the head of its queue. Use a distinct ID for each wait. |
| `await actor.suspend(key, invocation_id, wait_id)` | Suspend queued work before a worker claims it. |
| `await actor.resume(key, invocation_id, *, wait_id, value=...)` | Resume the wait named in the original approval request. The next worker sees the optional value as `ctx.resume_value`. A stale or repeated ID raises `ServerError` with status 409. |
| `worker.register(method, handler)` | Register a synchronous or async function accepting `(ctx, value)`. The worker only claims a compatible head of a key's FIFO queue. |
| `await worker.run_once()` | Run at most one attempt. Return its updated invocation or `None` when idle. |
| `await worker.run(*, poll_interval=0.05)` | Poll until cancelled. The delay between idle polls is in seconds. |
| `await ctx.checkpoint(progress)` | Save current state and progress in one commit. Await each checkpoint before issuing another. |

An invocation ID is scoped to the origin, object name and key. Repeat a
submission with the same ID, method, input and attempt limit to
recover after a lost reply. Changing those parameters raises
`ActorInvocationConflictError`. The default input codec writes compact
UTF-8 JSON with sorted keys and unpadded base64url. Retries from another
language must preserve the encoded bytes, including numeric forms such as
`1` and `1.0`. Protected submissions and messages compare authenticated
logical inputs on conflict, including after key rotation.

An `ActorInvocation` includes `name`, `key`, `invocation_id`, `method`, `input`,
`sequence`, `attempt`, `max_attempts`, `checkpoint_index`, `progress`, `status`
and `result`. Status starts as `queued` and changes to `running` on claim.
A suspended invocation exposes either a `wait_id` for manual resume or a
`child` address for automatic wake-up. Both continue the same attempt.
If the worker loses its lease before a checkpoint, its replacement receives
the resume value again. Work ends as `succeeded`,
`failed` or `cancelled`. Only `succeeded` carries a
result, which may be `None`. Sequences start at one per key.

An `ActorContext` exposes mutable `state`, `key`, `invocation_id`, `attempt`,
`checkpoint_index` and `progress`. The first claim starts attempt one with
checkpoint index zero. A successful return commits final state and result
together. A handler exception or lease expiry requeues the same invocation at
the front until it reaches its attempt limit. Raise `ActorTerminalError` to
fail immediately. The worker renews its lease every third of the lease
duration (1,000 to 300,000 ms). A rejected ownership token raises
`ObjectTurnLostError`. Cancelling the worker task stops renewal. Use
`actor.cancel` to retire the invocation itself.

---

## `durable_nats_sdk.signals`

Durable signal inbox operations. Accessed as `client.signals`. See
[signals.md](signals.md) for identity, replay, retention, and error semantics.

| Signature | Description |
|-----------|-------------|
| `async send(options: SignalSendOptions \| str \| None = None, signal: str \| None = None, message_id: str \| None = None, *, inbox: str \| None = None, payload: Any = ..., timeout_at: int \| None = None, generation: int \| None = None, inbox_capacity: int \| None = None, signal_capacity: int \| None = None) -> SignalSendResult` | Append a message. The same identity and payload returns the original receipt with `duplicate=True`. |
| `async receive(options: SignalReceiveOptions \| str \| None = None, signal: str \| None = None, *, inbox: str \| None = None, task_id: str \| None = None, version: int \| None = None, generation: int \| None = None, cursor: int \| None = None, wait: bool = False) -> SignalReceiveResult` | Consume a signal message. The `(generation, signal, cursor)` assignment is replay-stable. |
| `async bind(options: SignalBindOptions \| str \| None = None, generation: int \| None = None, task_id: str \| None = None, *, inbox: str \| None = None) -> SignalBindResult` | Activate or confirm the generation bound to a task. |
| `async receipt(options: SignalReceiptOptions \| str \| None = None, signal: str \| None = None, message_id: str \| None = None, *, inbox: str \| None = None) -> SignalReceiptResult` | Read the retained dedupe receipt. |
| `async close(options: SignalCloseOptions \| str \| None = None, *, inbox: str \| None = None) -> SignalCloseResult` | Mark the inbox terminal and compact payloads. |

Each method accepts an options dataclass or keyword arguments. The result
types are `SignalSendResult`, `SignalReceiveResult`, `SignalBindResult`,
`SignalReceiptResult`, and `SignalCloseResult`. `SignalClient` and
`SignalNamespace` are aliases for `Signals`.

---

### `class Handle`

Wraps a promise ID. Provides a single async method to wait for settlement.

**Constructor**

```python
Handle(promise_id: str, promises: Promises, reregister_interval: float = 60.0)
```

Returned by `client.workflows.start(...)` or `client.promises.handle(...)`.
Not normally constructed directly.

**Attributes**

| Attribute | Type | Description |
|-----------|------|-------------|
| `id` | `str` | The promise ID. |

**Methods**

| Signature | Description |
|-----------|-------------|
| `async result(timeout: float \| None = None) -> Any` | Wait for the promise to settle. `timeout` is one end-to-end deadline across listener and poll retries. Raises `ResultWaitTimeoutError` when it expires, and `ValueError` on rejection. |

The `result()` method attempts, in order:

1. Fast-path `promise.get`: if already settled, return immediately.
2. Push path: subscribe to an inbox, register listener, await `unblock` push.
   Re-registers every `reregister_interval` seconds in the background.
3. Polling fallback: if push subscribe fails, poll `promise.get` with
   exponential backoff (0.5 s initial, factor 2, cap 8 s). With a deadline,
   transient transport failures are retried until that deadline.

The listener address is stable for one client and promise. A deadline leaves
the durable run untouched; a later wait can return its value.

---

## `durable_nats_sdk.worker`

### `class Worker`

Durable task executor. Created via `client.worker()`.

**Methods**

| Signature | Description |
|-----------|-------------|
| `register(name: str, fn: Callable, retry: RetryPolicy \| None = None, version: str \| None = None, idempotent: bool = True) -> None` | Register a legacy function when `version` is omitted, or one deployment version of it. With `idempotent=False`, an attempt that started without a recorded outcome raises `EffectInterruptedError` in the caller instead of being run again. |
| `with_dependency(key: str, value: Any) -> None` | Register a dependency. |
| `async start() -> None` | Subscribe and process execute messages until cancelled. |
| `retry_attempt(task_id: str) -> int` | Application failures charged to `task_id` in this worker process. Worker-local telemetry; resets on replacement. |

The function `fn` must accept `(ctx: Context, *args, **kwargs)` and may be
plain sync, async, or a generator.

**Wire dispatch:**

When the server delivers `execute`, the worker reads the `func` field from the
decoded promise param and the deployment version from the
`workflow:fn-version` promise tag. A versioned tag selects the exact
registration; an untagged run uses the legacy registration. A previous-release
param may carry `name@1` or a plain name; both still resolve on a worker that
registers the legacy name. Unknown versions reject the promise.

---

## `durable_nats_sdk.context`

### `class Context`

Execution context injected into every registered function.

**Attributes**

| Attribute | Type | Description |
|-----------|------|-------------|
| `corr_id` | `str` | Promise ID of the current task. |
| `attempt` | `int` | Legacy 0-indexed attempt field. Always `0` in the Python SDK. |
| `retry_attempt` | `int` | Worker-local application retry index. `0` on the first execution in this worker; increments after each charged application failure. Telemetry only; resets on replacement. |
| `lfi` | `_LfiNamespace` | Namespace for LFI effects. |
| `lfc` | `_LfcNamespace` | Namespace for LFC effects. |

**Methods**

| Signature | Description |
|-----------|-------------|
| `step(fn: str \| Callable, *args, **kwargs) -> LfiEffect` | Durable child call. Yield the returned effect. Preferred over `lfi.run`. |
| `lfi.run(fn: str \| Callable, *args, **kwargs) -> LfiEffect` | Local child invocation. Yield the returned effect. |
| `lfc.run(fn: str, *args, **kwargs) -> LfcEffect` | Remote child invocation (RPC). Yield the returned effect. |
| `sleep(duration: float) -> SleepEffect` | Durable sleep in seconds. Yield the returned effect. |
| `external(id: str, *, timeout_at: int = EXTERNAL_WAIT_TIMEOUT_AT) -> ExternalWaitEffect` | Wait for a one-time external value by ID. Does not consume a sequence number. Raises `NotExternalError` when the ID already belongs to an ordinary promise. |
| `race(*branches: LfiEffect \| LfcEffect \| SleepEffect \| ExternalWaitEffect) -> RaceEffect` | Wait for the branch the engine settled first. Yield the returned effect to get a `RaceResult`, or `RaceRejectedError` when the winning branch was rejected. Claims one sequence number for the choice child. |
| `wait_for(awaited: LfiEffect \| LfcEffect \| ExternalWaitEffect, timeout: float) -> RaceEffect` | Race the awaited child or external wait against a workflow-owned timer. Yield the returned effect to get a `TimedWaitResult`. |
| `detached(fn: str \| Callable, *args, **kwargs) -> DetachedEffect` | Fire-and-forget child. Yield to get child ID. |
| `version(change_id: str, latest: int) -> VersionEffect` | Decide which version of a code change the run follows. Yield the returned effect to get an `int`; `0` is the code before the change. Does not consume a sequence number. Raises `ValueError` when `change_id` is empty or `latest` is not a positive integer. |
| `now() -> NowEffect` | Recorded wall-clock time. Yield the returned effect to get integer milliseconds since the Unix epoch. Claims a sequence number; replay returns the stored value. |
| `random() -> RandomEffect` | Recorded random number. Yield the returned effect to get a float in `[0, 1)`. Claims a sequence number; replay returns the stored value. |
| `uuid() -> UuidEffect` | Recorded UUID. Yield the returned effect to get an RFC 4122 version 4 UUID string. Claims a sequence number; replay returns the stored value. |
| `get_dependency(key: str) -> Any` | Retrieve an injected dependency. Raises `KeyError` if absent. |

---

## `durable_nats_sdk.effects`

Effect objects yielded by generator coroutines. These are dataclasses; they
carry the information the coroutine engine needs to dispatch the operation.
You never construct them directly; use the `ctx.*` methods.

### `LfiEffect`

```python
@dataclass
class LfiEffect:
    child_id: str
    fn: str | Callable[..., Any]
    args: tuple[Any, ...] = ()
    kwargs: dict[str, Any] = {}
```

Returned by `ctx.step(...)` and `ctx.lfi.run(...)`. The engine runs the child
inline in the same process.

### `LfcEffect`

```python
@dataclass
class LfcEffect:
    child_id: str
    fn: str
    args: tuple[Any, ...] = ()
    kwargs: dict[str, Any] = {}
```

Returned by `ctx.lfc.run(...)`. The engine dispatches to a remote worker.

### `SleepEffect`

```python
@dataclass
class SleepEffect:
    child_id: str
    duration: float
```

Returned by `ctx.sleep(...)`. Duration is in seconds.

### `DetachedEffect`

```python
@dataclass
class DetachedEffect:
    child_id: str
    fn: str | Callable[..., Any]
    args: tuple[Any, ...] = ()
    kwargs: dict[str, Any] = {}
```

Returned by `ctx.detached(...)`. The parent receives `child_id` immediately.

### `ExternalWaitEffect`

```python
@dataclass
class ExternalWaitEffect:
    wait_id: ExternalWaitId
    timeout_at: int
```

Returned by `ctx.external(...)`. The engine creates or reads the external
promise and suspends until it settles. The promise store is the journal, so
the effect has no sequence number. An existing non-external promise raises
`NotExternalError`.

### `RaceEffect`

```python
@dataclass(frozen=True)
class RaceEffect:
    choice_id: str
    branches: tuple[LfiEffect | LfcEffect | SleepEffect | ExternalWaitEffect, ...]
    timed_wait: bool = False
    timer_index: int | None = None
    allow_unbounded_external: bool = False
```

Returned by `ctx.race(...)` and `ctx.wait_for(...)`. The engine creates every
child-producing branch at its fixed sequence position, records the winning
branch in the choice child at `choice_id`, and returns the recorded winner on
replay. `timed_wait` is true for `ctx.wait_for`, and `timer_index` identifies
the workflow-owned timer branch.

### `VersionEffect`

```python
VersionEffect(marker_id: str, change_id: str, latest: int, position: int)
```

Returned by `ctx.version`. `marker_id` is `<parent>/version/<change_id>` and
`position` is the sequence number the next child call would claim.

### `NowEffect`, `RandomEffect`, and `UuidEffect`

```python
NowEffect(child_id: str)
RandomEffect(child_id: str)
UuidEffect(child_id: str)
```

Returned by `ctx.now`, `ctx.random`, and `ctx.uuid`. The engine creates and
resolves the child promise inline, tagged `workflow:fn` with the reserved name
`durable-nats:now`, `durable-nats:random`, or `durable-nats:uuid`, and returns
the stored value on replay. `UuidEffect` resolves to a string generated by
`uuid.uuid4()` on the first attempt and recorded at `<parent>/<seq>`. Swapping
one for a different call at the same position raises `NondeterminismError`.
Registering a function whose name starts with `durable-nats:` raises
`ValueError`.

### `Effect` (type alias)

```python
Effect = LfiEffect | LfcEffect | SleepEffect | DetachedEffect | VersionEffect | NowEffect | RandomEffect | UuidEffect | ExternalWaitEffect | RaceEffect | SignalBindEffect | SignalReceiveEffect
```

---

## `durable_nats_sdk.errors`

### `class RaceBranchTimeoutError(ValueError)`

A race branch has no finite bound. `ctx.race` raises it for an external wait
with the default far-future timeout, an infinite sleep, or a pending external
promise whose stored timeout is far-future.

### `class NotExternalError(ValueError)`

The ID passed to `ctx.external` or `client.waits` already belongs to an
ordinary promise. The exception's `wait_id` identifies the conflicting ID.
It is a `ValueError` for compatibility and is also
exported as `ExternalWaitNotExternalError`.

### `class RaceRejectedError(Exception)`

```python
RaceRejectedError(
    *,
    index: int,
    promise_id: str,
    reason: object,
    state: str,
    settlement_seq: int,
)
```

The branch that settled first was rejected. `reason` is the decoded rejection
value. Replay raises the same error for the recorded winner.

### `class RaceSettlementOrderError(Exception)`

A settled branch has no `settlement_seq`, so the engine cannot order it. The
race stops rather than falling back to observation order.

### `class NondeterminismError(Exception)`

```python
NondeterminismError(
    child_id: str,
    expected: CallIdentity | str,
    found: CallIdentity | str,
    kind: DivergenceKind = DivergenceKind.IDENTITY,
)
```

A call did not match the child stored under its ID, its arguments differ from the stored digest, or the function returned with stored children unconsumed (`kind` tells which). Not a failure of the
function: the worker releases the task and never settles the promise.

### `class EffectInterruptedError(Exception)`

```python
EffectInterruptedError(child_id: str)
```

A function registered with `idempotent=False` started and left no recorded
outcome. Raised in the caller for a rejected child whose value carries the
header `workflow:error` equal to `interrupted`. Named to avoid shadowing the
builtin `InterruptedError`.

### `class StoreUnavailableError(Exception)`

The journal or a version marker could not be read or written. Transient: the
worker releases the task without consuming the retry policy.

### `class AttemptAbortedError(StoreUnavailableError)`

A call failed with a `ServerError`, `ConnectionError`, `TimeoutError`, or a
`nats.errors.Error`. Raised in place of the function's own outcome, including a
return value or another error after the function caught the failure, so the
worker releases the task without settling it or consuming the retry policy.
Other `OSError`s, such as `FileNotFoundError`, are function failures.

---

## `durable_nats_sdk.journal`

### `class CallIdentity`

Frozen dataclass naming the call that created a child.

| Member | Description |
|--------|-------------|
| `CallIdentity.function(name: str)` | Identity of a `step`, `lfc`, or `detached` call. |
| `CallIdentity.timer()` | Identity of a `sleep`. |
| `CallIdentity.from_tags(tags) -> CallIdentity \| None` | Identity stored on a child; `None` when it has no identity tags. |
| `is_timer: bool` | True for the timer identity. |

`str()` renders `fn:<name>` or `timer`.

### `class DivergenceKind`

`StrEnum` of `identity`, `args`, `unconsumed`, and `choice`: what a
`NondeterminismError` or `Diverged` outcome reports. `args_digest(canonical:
bytes) -> str` returns the lowercase hex SHA-256 stored in the `workflow:args`
tag.

### `class Journal`

The children of a durable function found on the server, settled or pending.
`len(journal)` is the journal length and `journal.get(child_id)` returns a
`DurablePromise` or `None`.

---

## `durable_nats_sdk.race`

### `class RaceResult`

```python
@dataclass(frozen=True)
class RaceResult:
    index: int
    promise_id: str
    value: Any
    settlement_seq: int
    state: str
```

The resolved branch that won a race. `index` is the branch position in the
`ctx.race(...)` call and `settlement_seq` is the engine's origin-scoped
settlement order.

### `class TimedWaitResult`

```python
@dataclass(frozen=True)
class TimedWaitResult:
    value: Any
    timed_out: bool
    index: int
    promise_id: str
    settlement_seq: int
    state: str
```

The outcome of `ctx.wait_for(...)`. `timed_out` is true when the
workflow-owned timer won; otherwise `value` is the awaited branch's resolved
value.

## `durable_nats_sdk.replay`

### `async replay(network, registry, root_id) -> ReplayReport`

```python
async def replay(
    network: Network,
    registry: Mapping[str, Callable[..., Any]],
    root_id: str,
) -> ReplayReport
```

Re-run the stored execution rooted at `root_id` with the code in `registry`,
writing nothing. Raises `LookupError` when the root promise does not exist or
no function in `registry` matches it. See [debugging.md](debugging.md).

### `async replay_pending(network, registry, function, page_size=100, limit=None) -> PendingReplaySummary`

Replay every pending root run of `function` against `registry`, listing runs
with `promise.search`. See
[debugging.md](debugging.md#check-pending-runs-before-deploying).

---

## `durable_nats_sdk.report`

Frozen dataclasses describing a replay.

| Type | Fields |
|------|--------|
| `ReplayReport` | `root_id: str`, `calls: tuple[ReplayedCall, ...]`, `outcome: ReplayOutcome` |
| `ReplayedCall` | `seq: int`, `child_id: str`, `kind: CallKind`, `fn: str \| None`, `outcome: StoredOutcome` |
| `StoredOutcome` | `state: OutcomeState`, `value: Any` |
| `Completed` | `value: Any`, `matches_stored: bool \| None` |
| `Failed` | `error: str`, `matches_stored: bool \| None` |
| `Diverged` | `child_id: str`, `expected: CallIdentity \| str`, `found: CallIdentity \| str`, `kind: DivergenceKind` |
| `NewEffect` | `child_id: str`, `kind: CallKind`, `fn: str \| None` |
| `Frontier` | `child_id: str` |

`PendingReplaySummary` has `function: str`, `reports: tuple[ReplayReport, ...]`,
`counts: dict[str, int]` (outcome type name to number of runs),
`truncated: bool`, `inventory_uncertain: bool`, and `safe_to_deploy: bool`. A
truncated, zero-limit, or observably unstable scan is never safe to deploy.
The server's revision-bound `promise.search` inventory token is carried across
pages. Missing or inconsistent token metadata makes the summary uncertain and
unsafe. The status aggregate has no equivalent token yet.

`ReplayOutcome` is the union of `Completed`, `Failed`, `Diverged`,
`NewEffect`, `Frontier`, and `Corrupt`. `CallKind` is a `StrEnum` of `step`,
`rpc`, `detached`, `sleep`, `external`, `race`, `now`, `random`, and `uuid`;
`OutcomeState` of `resolved`, `rejected`, and `pending`. External waits use
their own `external` kind rather than the `sleep` kind.

---

## `durable_nats_sdk.retry`

### `class RetryPolicy` (Protocol)

```python
class RetryPolicy(Protocol):
    def next(self, attempt: int) -> float | None: ...
```

`next(attempt)` returns the delay in seconds before `attempt` (1-indexed), or
`None` to stop retrying. Any class implementing this protocol can be passed to
`worker.register`.

The worker passes the number of application failures already charged in this
worker process: `1` after the first failure, `2` after the second, and so on.
Transport failures, lease loss, suspension, and replay divergence do not call
`next`. The counter is worker-local and bounded; it is not durable and is
forgotten on success or terminal settlement. A replacement worker starts
with a fresh budget. See [retries.md](retries.md).

### `class ExponentialRetry`

```python
ExponentialRetry(
    max_attempts: int = 3,
    base_delay_ms: float = 100.0,
    max_delay_ms: float = 10_000.0,
    multiplier: float = 2.0,
    jitter: bool = True,
)
```

Exponential backoff. Delay before attempt `N`:
`min(base_delay_ms * multiplier^(N-1), max_delay_ms)` ms,
optionally with uniform jitter in `[0, delay]`.

`next(attempt)` returns `None` when `attempt >= max_attempts`.

`max_attempts` is the total number of executions in one worker process,
including the initial execution. When the budget is exhausted the worker
settles the promise as `rejected` with the last exception text. The budget is
not run-wide: a replacement worker gets its own full budget.

### `class NeverRetry`

```python
NeverRetry()
```

Always returns `None` from `next(attempt)`. No retries. This is the default
when no `retry` is passed to `worker.register`.

---

## `durable_nats_sdk.schedules`

### `class Schedules`

Namespace for schedule CRUD. Accessed as `client.schedules`.

| Signature | Description |
|-----------|-------------|
| `async create(id: str, cron: str, promise_id: str, promise_timeout_ms: int \| None = None, promise_param: Any = None, promise_tags: dict[str, str] \| None = None) -> Schedule` | Create a recurring schedule. Idempotent. |
| `async get(id: str) -> Schedule` | Retrieve a schedule. Raises `ServerError(404)` if not found. |
| `async delete(id: str) -> None` | Delete a schedule. Raises `ServerError(404)` if not found. |

---

## `durable_nats_sdk.codec`

### `class Encryptor` (ABC)

```python
class Encryptor(ABC):
    def encrypt(self, data: bytes) -> bytes: ...
    def decrypt(self, data: bytes) -> bytes: ...
```

Abstract base for pluggable at-rest encryption of promise payloads. Implement
both methods and pass an instance to `JsonCodec`.

### `class JsonCodec`

```python
JsonCodec(encryptor: Encryptor | None = None)
```

Default codec. Encode path: `json.dumps` -> UTF-8 bytes -> (optional encrypt)
-> base64-url-nopad -> `Value.data`. Decode path reverses this.

| Method | Signature | Description |
|--------|-----------|-------------|
| `encode` | `encode(value: Any) -> Value` | Encode a Python value into a wire `Value`. |
| `decode` | `decode(v: Value) -> Any` | Decode a wire `Value` into a Python value. |

---

## `durable_nats_sdk.network`

### `class Network` (ABC)

Abstract transport. Two implementations are provided:

| Class | Description |
|-------|-------------|
| `NatsNetwork` | NATS-backed; uses `nats-py`. |
| `LocalNetwork` | Fully in-process; no NATS required. |

### `class ServerError(Exception)`

```python
ServerError(status: int, kind: str, data: dict[str, Any])
```

Raised by `Network.send` when the server returns `status >= 400`.

| Attribute | Type | Description |
|-----------|------|-------------|
| `status` | `int` | HTTP-equivalent status code (e.g. 404, 409). |
| `kind` | `str` | Message kind that caused the error. |
| `data` | `dict` | Response data dict. |

### `class PayloadTooLargeError(ServerError)`

```python
PayloadTooLargeError(
    operation: str,
    *,
    size: int | None,
    limit: int,
    limit_kind: "transport" | "state",
    status: int = 400,
)
```

Raised when an encoded request exceeds the broker or HTTP body limit, or when
the engine's state budget refuses a mutation. `size` is the observed byte
count when available; the HTTP body-limit reply does not expose it. `limit` is
the ceiling and `limit_kind` says which ceiling was hit. `code` is
`payload_too_large`. The error is not retryable and never carries the
rejected value.

### `class UnknownReplyError(ServerError)`

Raised when the reply is outside the engine contract this SDK revision
recognizes: an unknown NATS status, an unknown Connect error code, or a
non-JSON error body. `code` holds the Connect error code when one was present.
The mutation outcome is ambiguous, so the worker stops the attempt instead of
releasing or settling the task.

### `class MalformedReplyError(ConnectionError)`

Raised when a reply body cannot be parsed. `retryable` is false for a
truncated or malformed body. A NATS no-responders status reply keeps
`retryable` true because the request did not reach the engine.

Signal refusals keep the engine status and `data.code` on both transports.
Use `signal_error_code(error)` or `signal_error_code_from_message(message)`
to read them. `SignalErrorCode` values are `conflict`,
`workflow_finished`, `generation_closed`, `expired`, and `inbox_full`.
See [signals.md](signals.md#errors).

### Helper functions

| Function | Signature | Description |
|----------|-----------|-------------|
| `publish_subject` | `publish_subject(origin: str) -> str` | NATS subject for a given group name. |
| `publish_address` | `publish_address(origin: str) -> str` | `nats://` URL form of the subject. |
| `new_corr_id` | `new_corr_id() -> str` | Generate a 32-hex-char correlation ID. |

## Error decisions

The shared decision table is
[error-decisions.md](../../../docs/error-decisions.md), with the machine-readable
fixture in [decisions.json](../../../conformance/errors/decisions.json). It
defines what a caller may safely do after each engine reply. The Python tests
in `tests/test_error_decisions.py` replay every fixture entry through the real
transport and worker paths.

| Decision | What a Python caller sees | What to do |
|----------|---------------------------|------------|
| `correct_request` | `ServerError` with status 400, 401, 403, 422, or 501, or a signal refusal with `data.code` `expired` or `generation_closed` | Change the request before sending it again. Do not retry the same bytes. |
| `retry_same_identity` | `ServerError` with status 500 or 503, a signal refusal with status 429 and `data.code inbox_full`, `httpx.ConnectError` or another `httpx.TransportError`, or a retryable `MalformedReplyError` such as NATS no-responders | Retry the same request identity. Do not create a new logical operation. |
| `reconcile` | `ServerError` with status 404 or 409, `SuspendRefusedError`, `UnknownReplyError`, `TimeoutError`, or a non-retryable `MalformedReplyError` | Read the promise, task, or schedule first. The mutation may have committed. |
| `park` | `json.JSONDecodeError` or `binascii.Error` while decoding a stored value | Stop this item and keep the worker alive. Fix the input, codec, or key material before replaying it. |
| `stop` | No fixture row requires it | Make an application-level fatal decision. |

`TimeoutError` covers both the NATS wait and the Connect request deadline. The
client does not retry it. A worker releases the task for lease recovery, which
is not permission to repeat an external effect.

### Known disagreements

These are current SDK behaviors that differ from the table. They are asserted
as strict expected failures in the test suite.

- Every engine 4xx uses `ServerError`. There is no distinct malformed-input,
  quota, not-found, or lease-conflict type, so a caller must inspect `status`
  to tell `correct_request` from `reconcile`.
- A NATS no-responders reply is surfaced as `MalformedReplyError` rather than
  an unavailable-engine error. Its `retryable` flag is true, so the retry
  decision still holds.
- A `task.heartbeat` 200 is treated as success. The reply cannot prove that a
  particular lease was renewed, so read the task state, version, and pid.
- Corrupt task input is settled as `rejected` by the worker instead of being
  parked for an operator. The task and promise become terminal.

Unknown HTTP Connect codes no longer collapse to status 500. They raise
`UnknownReplyError` with the HTTP status and the unknown `code`, and the worker
stops the attempt without releasing or settling it.

---

## `durable_nats_sdk.wire`

Pydantic models mirroring the JSON-over-NATS wire protocol.

### `class Value`

```python
class Value(BaseModel):
    headers: dict[str, str] | None = None
    data: str | None = None          # base64-url-nopad encoded payload
```

Carries encoded promise param or value. `None` fields are omitted in
serialisation.

### `class Head`

```python
class Head(BaseModel):
    corr_id: str       # alias: "corrId"
    version: str       # default VERSION = "2026-04-01"
    origin: str        # alias: "workflow:origin"; omitted when empty
    debug_time: int | None  # alias: "workflow:debug_time"; omitted when None
```

Request envelope header. `debug_time` overrides the engine's dispatch clock
for deterministic timeout tests; normal requests leave it unset.

### `class ResponseHead`

```python
class ResponseHead(BaseModel):
    corr_id: str       # alias: "corrId"
    status: int
    version: str
```

Response envelope header.

### `class Envelope`

```python
class Envelope(BaseModel):
    kind: str
    head: Head
    data: dict[str, Any]

    def to_bytes(self) -> bytes: ...   # JSON-serialise to bytes
```

Top-level request envelope sent to the server.

### `class DurablePromise`

```python
class DurablePromise(BaseModel):
    id: str
    state: str                         # "pending" | "resolved" | "rejected"
    param: Value
    value: Value
    tags: dict[str, str]
    timeout_at: int                    # alias: "timeoutAt"; epoch-ms
    created_at: int                    # alias: "createdAt"; epoch-ms
    settled_at: int | None             # alias: "settledAt"; epoch-ms or None
    settlement_seq: int | None         # alias: "settlementSeq"; origin-scoped

    @property
    def is_pending(self) -> bool: ...
    @property
    def is_settled(self) -> bool: ...
    @property
    def is_resolved(self) -> bool: ...
    @property
    def is_rejected(self) -> bool: ...
```

`settlement_seq` is absent while the promise is pending and while a
pre-change settled record remains without a number. The first settlement in
an origin gets 1, and later settlements in that origin get the next integer.
Due timeouts are numbered in `(timeoutAt, id)` order, and a promise created
already expired receives a number. Numbers from different origins are not
comparable and must not be used as a cross-origin ordering.

### `class Schedule`

```python
class Schedule(BaseModel):
    id: str
    cron: str
    promise_id: str                    # alias: "promiseId"
    promise_timeout: int               # alias: "promiseTimeout"; epoch-ms duration
    promise_param: Value               # alias: "promiseParam"
    promise_tags: dict[str, str]       # alias: "promiseTags"
    created_at: int                    # alias: "createdAt"
    next_run_at: int                   # alias: "nextRunAt"
    last_run_at: int | None            # alias: "lastRunAt"
```

### `class Task`

```python
class Task(BaseModel):
    id: str
    state: str       # "pending" | "acquired" | "fulfilled" | "suspended" | "released"
    version: int
    resumes: list[str]
    ttl: int | None
    pid: str | None
    attempt: int | None                # engine acquisition count or None
```

`attempt` is absent until the first acquisition, which sets it to 1. Release
or lease expiry ends the attempt without changing it, and the next
acquisition increments it. Suspend/resume and halt/continue keep it. A task
created already fulfilled has no attempt. The engine exposes the count on
the task record and acquire response for telemetry only. It is not exposed
on `Context`; never use it to choose workflow steps, arguments, or return
values.

### `Tags`

```python
Tags = dict[str, str]
```

Type alias for promise and schedule tag dictionaries.

### `VERSION`

```python
VERSION: str = "2026-04-01"
```

Wire protocol version string included in every request envelope.

---

## `durable_nats_sdk.lint`

Static determinism lint built on the stdlib `ast` module. See
[workflows.md](workflows.md#linting-for-nondeterminism).

```bash
python -m durable_nats_sdk.lint [--strict] <path> [<path> ...]
```

| Function | Description |
|----------|-------------|
| `lint_source(source: str, path: str = "<string>") -> list[Finding]` | Lint source text. Raises `SyntaxError` when it does not parse. |
| `lint_paths(paths: Sequence[str \| Path]) -> tuple[list[Finding], list[str]]` | Lint files and directories (recursing into `*.py`). Returns findings and per-file read or parse errors. |
| `main(argv: Sequence[str] \| None = None) -> int` | The CLI. Returns `0`, or `1` with `--strict` when anything is reported. |

`Finding` is a frozen dataclass with `path`, `line`, `col` (1-based),
`function`, `call`, `kind` and `replacement`; `str(finding)` renders
`path:line:col: message`.
