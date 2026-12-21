# Worker reference

A `Worker` subscribes to the group's NATS subject, acquires task leases, drives
registered functions to completion, and renews the lease via a heartbeat loop.

## Building a worker

```python
import asyncio
from durable_nats_sdk import Client, Context, ExponentialRetry


def step(ctx: Context, x: int) -> int:
    return x * 2


def workflow(ctx: Context, n: int):
    a = yield ctx.step(step, n)
    return a + 1


async def main() -> None:
    async with Client.local(group="my-group") as client:
        worker = client.worker()
        worker.register("step", step)
        worker.register(
            "workflow",
            workflow,
            retry=ExponentialRetry(max_attempts=3, base_delay_ms=200.0),
        )

        await worker.start()  # blocks until cancelled


asyncio.run(main())
```

## Check engine capabilities before subscribing

Python SDK 0.1.0 can query a connected engine with `await client.engine_info()`.
The response contains the protocol version, engine version, process instance ID
and supported capability names. The initial capability is `engine.info.v1`.
The default client and worker require no capabilities and perform no startup probe.

```python
worker = client.worker(required_capabilities={"engine.info.v1"})
worker.register("order", order)
await worker.start()
```

A required capability must be present before the worker subscribes. An older
engine without discovery or a missing requirement raises
`EngineIncompatibleError`. A timeout, rate limit or temporarily unavailable
engine raises `EngineUnavailableError`. A supervisor can retry `worker.start()`
after the service recovers. Authentication and authorization failures retain
their transport status. Use `optional_capabilities` when the worker can run
with the older behavior.

The response describes one answering process. During a rolling upgrade, two
processes can report different capabilities. A worker checks on startup.
Operators who require a capability across a deployment must verify each
serving instance before routing work that depends on it.

## `client.worker(max_concurrency=None)`

Creates a `Worker` that shares the `Client` instance's network connection,
group name, PID, and registered dependencies. All dependencies registered with
`client.with_dependency(key, value)` before calling `client.worker()` are
available in the worker.

Set `max_concurrency` to a positive integer to bound active handlers in this
worker process. Additional deliveries wait for a concurrency permit. The bound
does not alter server lease timing, so handlers must have enough lease time to
wait and execute. The default is unlimited. During `stop()`, deliveries still
waiting for a permit are cancelled before they acquire a lease, so they remain
eligible for another worker.

## `worker.register(name, fn, version, retry, idempotent)`

```python
worker.register(
    name="my_fn",               # wire name; appears in workflow:fn tag
    fn=my_fn,                   # callable: plain, async, or generator
    version=None,               # None: legacy name; or a token such as "v2"
    retry=None,                 # default: NeverRetry (no retries)
    idempotent=True,            # False: never rerun after an unrecorded outcome
)
```

An omitted `version` registers the legacy name. A version is an opaque token
matching `[A-Za-z0-9_-]{1,64}`; it is validated at registration and rejected
before the worker starts (`test_registration_rejects_an_invalid_version_token`).
Registration after `start()` is an error
(`test_registration_after_start_is_rejected`).

With `idempotent=False` the worker records an in-flight marker before each
run and reports an attempt that crashed mid-run as `EffectInterruptedError`
to the caller instead of running the function again; see
[workflows.md](workflows.md#interrupted-effects).

Names starting with `durable-nats:` are reserved for `ctx.now` and
`ctx.random`; registering one raises `ValueError`.

The function must accept `ctx: Context` as its first positional argument,
followed by any positional and keyword arguments:

```python
def my_fn(ctx: Context, a: int, b: str = "default") -> str:
    ...
```

Three function styles are supported:

| Style | Example | Replay? |
|-------|---------|---------|
| Plain synchronous | `def fn(ctx, x): return x` | No |
| Plain async | `async def fn(ctx, x): return x` | No |
| Generator | `def fn(ctx, x): y = yield ctx.step(...); return y` | Yes |

Only generator functions participate in deterministic replay. See
[workflows.md](workflows.md).

## The `Context` argument

Every registered function receives a `Context` as its first argument.

```python
from durable_nats_sdk import Context

def my_fn(ctx: Context, x: int) -> int:
    # Attributes
    print(ctx.corr_id)     # str: promise ID / correlation ID of the current task
    print(ctx.attempt)     # int: legacy field, always 0 in the Python SDK
    print(ctx.retry_attempt)  # int: worker-local application retry index

    # Dependency injection
    db = ctx.get_dependency("db")   # raises KeyError if not registered

    # Effects (generator functions only: yield the returned object)
    result = yield ctx.step(child_fn, x)               # durable child call (preferred)
    result = yield ctx.lfi.run(child_fn, x)            # same as ctx.step
    result = yield ctx.lfc.run("remote_fn", x)         # remote child call (RPC)
    yield ctx.sleep(2.5)                               # durable sleep (seconds)
    decision = yield ctx.external("order-42/approval") # one-time external value
    child_id: str = yield ctx.detached(bg_fn, x)      # fire-and-forget
```

### `ctx.corr_id`

The promise ID of the currently executing task. Child promise IDs are derived
from this: `f"{ctx.corr_id}/{seq}"` where `seq` increments from 0 per yield.

### `ctx.attempt`

`ctx.attempt` is a legacy 0-indexed attempt field. The Python worker always
passes `0`, so it is not an application retry counter and must not be used to
infer retry behavior. It is kept for API compatibility.

### `ctx.retry_attempt`

`ctx.retry_attempt` is the worker-local application retry index. It is `0` on
the first execution in a worker process and increases after each application
failure charged to the retry policy in that process. Transport failures,
lease loss, suspension, and replay divergence do not increment it.

It is telemetry only. It is not durable: a replacement worker starts at `0`,
so branching workflow code on it can change the replay path. The determinism
linter reports reads of `ctx.retry_attempt` in workflow bodies. See
[retries.md](retries.md) for the full counter inventory and replacement
semantics.

### `ctx.step(fn, *args, **kwargs)`

Returns an `LfiEffect` for yielding. The engine executes `fn` in the same
process and promise tree, with replay if the child promise is already settled.
This is the canonical top-level API for durable child calls.

`ctx.lfi.run(fn, *args, **kwargs)` is an equivalent lower-level form.

### `ctx.lfc.run(fn_name, *args, **kwargs)`

Returns an `LfcEffect` for yielding. The engine creates a child promise with
`workflow:target` set to the current worker's group address, suspends the
parent via `task.suspend`, and waits for the child to settle. The child is
dispatched to any worker that has `fn_name` registered.

### `ctx.sleep(duration)`

Returns a `SleepEffect` for yielding. `duration` is in seconds. On replay the
sleep is skipped (the child promise is already settled). On the first execution
the engine actually sleeps via `asyncio.sleep`.

### `ctx.external(wait_id, timeout_at=EXTERNAL_WAIT_TIMEOUT_AT)`

Returns an `ExternalWaitEffect` for yielding. The effect waits on the promise
at `wait_id`, creating it with `workflow:external=true` when missing. It claims
no sequence number. The first settlement is the replay result; a conflicting
later settlement does not change it. The default deadline is the largest
safe-integer epoch millisecond value, so the wait has no practical timeout.

### `ctx.detached(fn, *args, **kwargs)`

Returns a `DetachedEffect` for yielding. The parent receives the child promise
ID as a `str` and continues immediately; the child runs as a background
asyncio task. Exceptions in the child do not propagate to the parent.

### `ctx.get_dependency(key)`

```python
db = ctx.get_dependency("db")
```

Raises `KeyError` if the key was not registered. Register dependencies with
`client.with_dependency(key, value)` or `worker.with_dependency(key, value)`.

## `worker.with_dependency(key, value)`

```python
worker.with_dependency("redis", redis_client)
```

Registers a dependency after the worker has been created. Available inside
functions via `ctx.get_dependency("redis")`.

## `await worker.start()`

```python
worker_task = asyncio.create_task(worker.start())
```

Subscribes to `workflow.requests.<encoded-group>` with a `queue_group` of
`"workflow-consumers"` so multiple workers in the same group share load.
Processes incoming `execute` messages until the task is cancelled:

```python
worker_task.cancel()
try:
    await worker_task
except asyncio.CancelledError:
    pass
```

## Stop contract

`await worker.stop(timeout=None)` closes intake in three stages:

1. The worker stops accepting deliveries from its subscription and cancels
   deliveries that are still waiting for a `max_concurrency` permit. Cancelled
   deliveries have not acquired a task lease and do not invoke user code, so
   another worker can take them.
2. Deliveries that already hold a concurrency permit are considered admitted.
   The worker waits for each handler to finish, for its result or release to be
   sent, and for its heartbeat task to stop. A delivery admitted just before
   stop is therefore never abandoned halfway through settlement.
3. A successful `WorkerStopResult("drained")` means no active handler or
   heartbeat remains, and a delivery buffered on the old subscription cannot
   reach user code. An application-supplied network stays open. A connection
   opened by `Client.connect` closes when the last worker using it stops.
   See [readiness.md](readiness.md) for connection ownership and the five
   readiness states.

With `timeout=None`, stop waits until all admitted work finishes. Set `timeout`
to a finite non-negative number of seconds for a bounded drain. If that
deadline expires with a handler still running, stop returns
`WorkerStopResult("deadline", unknown_outcome=True, active_deliveries=n)`,
where `n` counts running handlers and excludes cancelled permit waiters. This
is an explicit unknown outcome, not a successful stop: the process still owns
those deliveries, and they may settle later. Reconcile them before discarding
the worker or its network connection. A negative, infinite, or NaN timeout
raises `ValueError`.

For measured process-side resources after a drained stop, see
[Resource bounds for finished runs](resource-bounds.md).

```python
result = await worker.stop(timeout=10.0)
if result.outcome == "drained":
    await client.close()
else:
    # result.active_deliveries handlers may still settle in this process.
    ...
```

## Readiness

`await worker.readiness()` reports `startup`, `healthy`, `degraded`,
`draining`, or `closed`. `degraded` names the unavailable transport.
`closed` carries a bounded reason. See [readiness.md](readiness.md) for the
state definitions, reconnect rule, probe cadence, and connection ownership.

Heartbeats keep an admitted lease owned while its handler drains. Once stop
begins, heartbeat transport failures are logged at debug level because the
lease is already being retired. A heartbeat delayed by the transport delays
successful stop until it finishes; after a `"drained"` result it cannot renew
the lease.

Each execute message is handled in a separate `asyncio.create_task` so the
subscriber loop is never blocked.

## Heartbeat

The worker automatically starts a `_heartbeat_loop` for every acquired task.
The loop sends `task.heartbeat` every `TTL / 2` milliseconds (TTL is the lease
this worker requests, 30 seconds by default, so heartbeats fire every
15 seconds by default) to renew the task lease with the server.
The heartbeat loop is cancelled when the function returns or raises.

If a heartbeat fails the loop logs a warning and continues. It does not abort
the task. A recognized `409` ends the loop because the engine no longer treats
this worker as the owner. Once stop begins, heartbeat failures are logged at
debug level.

## Losing ownership

An engine started with `--task-execution-limit` can end an acquisition before
its lease expires. The task returns to pending and a replacement worker can
acquire it at a new version. The old worker is not notified directly:

- A heartbeat at or past the limit still receives `200` with an empty body.
  The reply does not prove that the lease was renewed.
- A `task.fulfill` from the old owner receives `409`. The worker stops the
  heartbeat for that task version, does not retry the settlement, does not run
  the handler again in the same attempt, and does not report a success or an
  application failure. It logs one warning with the task ID and leaves the
  task to its new owner.
- A `task.release` or `task.suspend` from the old owner is refused the same
  way. The attempt stops without a release, a rejection, or a retry.

The handler may already have run on both workers. The replacement's settlement
is the workflow result, and the old worker's late settlement cannot change it.
A step author must assume that side effects from the fenced attempt may have
happened, so external effects need an idempotency key or a reconciliation path.

## Retry policies

Pass a retry policy to `worker.register` to control how many times a function
is retried on exception.

### `ExponentialRetry`

```python
from durable_nats_sdk import ExponentialRetry

policy = ExponentialRetry(
    max_attempts=3,          # total attempts (initial + retries); default 3
    base_delay_ms=100.0,     # delay before retry 1 in ms; default 100
    max_delay_ms=10_000.0,   # cap on computed delay in ms; default 10 000
    multiplier=2.0,          # backoff multiplier; default 2.0
    jitter=True,             # add uniform jitter in [0, delay]; default True
)
worker.register("my_fn", my_fn, retry=policy)
```

Delay before attempt `N` (1-indexed):
`min(base_delay_ms * multiplier^(N-1), max_delay_ms)` milliseconds,
optionally randomised with uniform jitter.

When `attempt >= max_attempts`, `policy.next(attempt)` returns `None` and the
engine rejects the promise with the last exception message.

### `NeverRetry` (default)

```python
from durable_nats_sdk import NeverRetry

worker.register("my_fn", my_fn)           # default: NeverRetry
worker.register("my_fn", my_fn, retry=NeverRetry())
```

No retries. The promise is rejected on the first exception.

### Retry mechanics

Between retries the worker calls `task.release` to return the lease to the
server before sleeping, then re-acquires it before the next attempt. This
prevents the server from TTL-timing out the task during a long retry delay.

The retry counter is worker-local. It survives redeliveries handled by the
same worker process, but a replacement worker starts with an empty counter
and therefore a full `max_attempts` budget. Transport failures, lease loss,
suspension, and replay divergence release or stop the attempt without
charging the counter. See [retries.md](retries.md) for the counter table and
safe telemetry guidance.

## Versioned function registry

A worker may serve several deployment versions of one function and the legacy
name in the same process, but legacy is registered only when the application
asks for it:

```python
def compute_v1(ctx: Context, x: int) -> int:
    return x + 1

def compute_v2(ctx: Context, x: int) -> int:
    return x * 2

worker.register("compute", compute_legacy)          # legacy name
worker.register("compute", compute_v1, version="v1")
worker.register("compute", compute_v2, version="v2")
```

Start a versioned run by passing the version at the call site:

```python
handle = await client.workflows.start("order-42", "compute", [5], version="v2")
```

The start path writes `workflow:fn` as `compute` and `workflow:fn-version` as
`v2` (`test_versioned_start_writes_function_and_version_tags`). The
`name@version` form is equivalent sugar for the same two tags
(`test_child_name_at_version_sugar_writes_version_tag`). A plain name writes no
version tag and is legacy (`test_versionless_start_keeps_the_previous_wire_shape`).

For each `(function, version)` registration the worker subscribes to
`workers.<group>.<version>` in queue group `<fn>.<version>`. It subscribes to
the legacy `workers.<group>` subject in queue group `workflow-consumers` only
when a legacy registration exists (`test_legacy_and_versioned_subscriptions_share_one_worker`,
`test_version_only_worker_has_no_legacy_subscription`). A version-only worker
therefore never executes an untagged run
(`test_version_only_worker_never_subscribes_legacy`).

Every `task.acquire` from a version-aware worker carries its declaration: one pair per versioned
registration and one pair without a version per legacy registration, up to 256
pairs (`test_declaration_has_one_pair_per_registration`,
`test_versioned_acquire_carries_the_full_declaration`). Exceeding the bound
fails at start (`test_declaration_bound_is_enforced_at_start`). A `409`
`version_mismatch` means the task is not for this worker: the worker leaves it
untouched and does not charge a failure
(`test_version_mismatch_is_not_mine_and_is_not_a_failure`).

A worker with only legacy registrations keeps the legacy wire shape: it sends
no declaration on `task.acquire` and no announce
(`test_legacy_only_worker_acquires_without_a_declaration`,
`test_legacy_only_worker_sends_no_announce`).

A versioned task with no compatible claimant stays pending with an unchanged
lease version and a `parked` record whose reason is `version_unavailable`; this
does not prove capacity is absent. The worker announces its declaration once
its subscriptions are ready, and the engine re-offers matching parked work
immediately. Without that announce, the engine's fixed 30 second backstop
re-offers it (`test_v2_child_parks_and_wakes_on_announce`).

Runs created by the previous release keep their legacy routing. Their params
may carry `name@1` or a plain name, and both resolve on a worker that
registers the legacy name (`test_old_param_formats_resume_on_legacy_registration`,
`test_old_plain_param_resumes_on_version_one_registration`). Requesting a
version that is not registered rejects the promise with
`"function not found: <name>@<version>"` (`test_unknown_version_rejects`).

## Wire format note

When creating a promise that should be dispatched to this worker, the
`workflow:target` tag must be a `nats://` URL with the worker's publish subject
as the path. The `client.worker_address` property provides this value:

```python
await client.promises.create(
    id="my-task",
    param={"func": "compute@2", "args": [5], "kwargs": {}},
    tags={
        "workflow:target": client.worker_address,   # "nats://workflow.requests.<b64>"
        "workflow:fn": "compute@2",
    },
)
```

The worker subscribes to `workflow.requests.<b64url_nopad(group)>` with a
`"workflow-consumers"` queue group, so multiple workers in the same group
share load.
