# Client reference

The `Client` class is the entry point for all client operations.

## Creating a `Client` instance

### `Client.connect(nats_url, http_url, group, pid, request_timeout)`: networked

```python
from durable_nats_sdk import Client

client = await Client.connect(
    "nats://127.0.0.1:4222",   # NATS URL: work delivery and debug.* fallback
    "http://127.0.0.1:8080",   # HTTP URL: all requests via Connect-RPC
    group="my-worker",          # worker group name; becomes the publish subject
    pid=None,                   # auto-generated UUID when None
    request_timeout=30.0,       # elapsed-time budget for each HTTP request
    body_limit=4194304,         # encoded HTTP body ceiling before sending
)
```

`connect` requires both URLs. Requests (promise CRUD, schedule operations)
travel over HTTP via Connect-RPC. Work delivery (execute/unblock subscriptions)
and `debug.*` fallback requests travel over NATS.

`connect` is an async classmethod. The returned instance supports the async
context manager protocol, so the pattern `async with await Client.connect(...) as client`
is valid and will call `client.close()` on exit. `body_limit` defaults to the
engine's 4 MiB HTTP body limit and is checked before a request is sent.

The `group` string selects the NATS request subject through `publish_subject`.
Ordinary groups use unpadded URL-safe base64; groups longer than 1,024 UTF-8
bytes use a bounded digest token while the envelope retains the full group.
All workers and
clients sharing the same `group` string operate on the same logical stream of
messages.

### `Client.local(group, pid)`: in-process

```python
async with Client.local(group="test", pid=None) as client:
    ...
```

`local` is a regular classmethod (not a coroutine). It returns a `Client`
instance backed by `LocalNetwork`: a fully in-process implementation of the
server state machine. No NATS connection is created. Suitable for unit tests
and local development.

## Context manager

Both `connect` and `local` support `async with`:

```python
async with Client.local(group="demo") as client:
    # client.close() is called on exit
    ...
```

Call `client.close()` explicitly if you do not use a context manager.

## Dependency injection

```python
client = Client.local(group="demo")
client.with_dependency("db", my_db_client)
client.with_dependency("cache", redis_client)
```

`with_dependency(key, value)` returns `self` for chaining. Dependencies are
available inside worker functions via `ctx.get_dependency(key)`.

## Properties

| Property | Type | Description |
|----------|------|-------------|
| `client.workflows` | `Workflows` | Namespace for workflow operations |
| `client.promises` | `Promises` | Low-level promise namespace (advanced) |
| `client.schedules` | `Schedules` | Namespace for schedule operations |
| `client.signals` | `Signals` | Durable signal inbox operations |
| `client.waits` | `Waits` | One-time external wait settlement |
| `client.worker_subject` | `str` | The NATS subject workers subscribe to |
| `client.worker_address` | `str` | The `nats://` URL form of the worker subject |

## Workflow operations: `client.workflows`

### `start(id, fn_name, args)`

Start a workflow instance and return a `Handle`.

```python
from durable_nats_sdk import Client

async with Client.local(group="demo") as client:
    handle = await client.workflows.start(
        id="my-workflow-1",     # unique instance ID
        fn_name="my_fn",        # registered function name
        args=[arg1, arg2],      # positional arguments (optional, defaults to [])
    )
    result = await handle.result()
```

`start` creates a durable promise tagged with the routing metadata needed for
the server to dispatch an `execute` message to a registered worker.

### `get(id)`

Fetch the current state of a workflow instance.

```python
from durable_nats_sdk import DurablePromise

promise: DurablePromise = await client.workflows.get("my-workflow-1")
print(promise.state)      # "pending", "resolved", or "rejected"
print(promise.is_pending)
print(promise.is_settled)
```

## `Handle`: awaiting a workflow result

`Handle` wraps a promise ID and provides a single method:

### `handle.result(timeout=None)`

```python
result = await handle.result()
result = await handle.result(timeout=5.0)  # end-to-end wait deadline
```

Returns the decoded workflow result on resolution. Raises
`EffectInterruptedError` when a non-idempotent effect may have run without a
recorded outcome. Its `child_id` holds the promise ID, and this result-time
error can also be caught as `ValueError`. Other workflow rejections raise
`ValueError` with the decoded rejection reason.

``timeout`` is one end-to-end deadline for the whole wait, across listener
registration and every poll. It is not a per-request timeout. When it expires,
`ResultWaitTimeoutError` is raised with ``promise_id``, ``timeout``, and
``first_error``. The durable run is left untouched and may still settle, so a
later `result()` can return its value. ``None`` keeps the wait open until the
run settles or the caller cancels.

**Execution strategy:**

`result()` runs two coroutines concurrently and returns as soon as either
settles the promise:

1. **Push listener (best-effort fast path):** subscribe to an inbox subject and
   send `promise.register_listener`. If the registration response or a
   subsequent `unblock` message carries an already-settled promise, return
   immediately. A background loop re-sends `promise.register_listener` every
   `reregister_interval` seconds (default 60) to guard against dropped
   subscriptions. Malformed unblock messages are silently ignored. If subscribe
   raises, this path parks and the poll wins.
2. **Polling loop (authoritative backstop):** poll `promise.get` with
   exponential backoff (0.5 s initial, 8 s maximum, factor 2.0). This path
   always runs concurrently so a lost fire-and-forget unblock can never hang
   the caller. With a deadline, transient transport failures are retried
   until that deadline.

The winner cancels the loser. Listener addresses are stable for one client and
promise, so repeated waits do not accumulate engine listeners.

```python
async with Client.local(group="demo") as client:
    worker = client.worker()
    worker.register("double", lambda ctx, x: x * 2)
    wt = asyncio.create_task(worker.start())
    await asyncio.sleep(0.05)

    handle = await client.workflows.start("double-1", "double", [21])
    result = await handle.result()
    print(result)  # 42

    wt.cancel()
```

## One-time external waits: `client.waits`

Settle a wait that a workflow is blocked on, or create the settlement before
the workflow starts. The first settlement wins.

```python
await client.waits.resolve("order-42/approval", {"approved": True})
await client.waits.reject("order-42/approval", {"reason": "too late"})
```

`resolve` and `reject` create the external promise when it does not exist yet.
They return the stored promise. A repeat returns the original outcome, so a
conflicting later decision cannot overwrite the first one. `settle` is an alias
for `resolve`, and `get(wait_id)` fetches the underlying promise.

## Advanced: low-level promise operations: `client.promises`

The `promises` namespace gives direct access to the wire-level primitive. Use it
when you need full control over promise lifecycle beyond what `client.workflows`
provides.

### `create(id, param, tags, timeout_ms)`

```python
from durable_nats_sdk import Client, DurablePromise

async with Client.local(group="demo") as client:
    promise: DurablePromise = await client.promises.create(
        id="my-promise-1",
        param={"key": "value"},      # any JSON-serialisable object
        tags={"env": "prod"},        # optional string dict
        timeout_ms=3_600_000,        # default: 24 hours
    )
    assert promise.is_pending
```

Creating a promise that already exists is idempotent: the server returns the
existing promise unchanged.

To dispatch a function to a worker, include the routing tags:

```python
promise = await client.promises.create(
    id="task-1",
    param={"func": "my_fn", "args": [1, 2], "kwargs": {}},
    tags={
        "workflow:target": client.worker_address,
        "workflow:fn": "my_fn",
    },
)
```

`workflow:target` must be a `nats://` URL whose path is the worker subject. The
`client.worker_address` property provides the correct value for the group.

### `get(id)`

```python
promise: DurablePromise = await client.promises.get("my-promise-1")
```

Raises `ServerError(status=404, ...)` if the promise does not exist.

`promise.settlement_seq` is `None` while the promise is pending. After
settlement it is the origin-scoped settlement order. Compare it only with
values from the same origin. A record settled before the field existed keeps
it absent.

### `resolve(id, value)` / `reject(id, reason)`

```python
promise: DurablePromise = await client.promises.resolve("my-promise-1", value={"result": 42})
promise: DurablePromise = await client.promises.reject("my-promise-1", reason="something failed")
```

### `handle(promise_id, reregister_interval)`: no network call

```python
handle = client.promises.handle("my-promise-1")
# or with a shorter re-registration interval (useful in tests):
handle = client.promises.handle("my-promise-1", reregister_interval=5.0)
```

Returns a `Handle` immediately without making any network call.

### `register_callback(awaited_id, awaiter_id)`

```python
await client.promises.register_callback(
    awaited_id="child-promise",
    awaiter_id="parent-task",
)
```

Registers a callback: when `awaited_id` settles, the server sends an `execute`
message to the registered target of `awaiter_id`.

## Schedule operations: `client.schedules`

### `create(id, cron, promise_id, ...)`

```python
from durable_nats_sdk import Schedule

schedule: Schedule = await client.schedules.create(
    id="hourly-job",
    cron="0 * * * *",                       # 5-field Unix cron
    promise_id="hourly-{{.timestamp}}",      # {{.id}} and {{.timestamp}} supported
    promise_timeout_ms=3_600_000,            # default: 24 hours
    promise_param={"action": "sync"},        # optional
    promise_tags={"env": "prod"},            # optional
)
```

Creating a schedule with an ID that already exists is idempotent.

### `get(id)` / `delete(id)`

```python
schedule: Schedule = await client.schedules.get("hourly-job")
await client.schedules.delete("hourly-job")
```

## Signal inbox: `client.signals`

Send, receive, bind, read receipts, and close a durable signal inbox. The
same API works over NATS and Connect; `Client.local()` reports the operations
as unsupported. See [signals.md](signals.md) for the complete guide.

```python
sent = await client.signals.send(
    inbox="order-42",
    signal="approval",
    message_id="approval-7",
    payload={"approved": True},
)
received = await client.signals.receive(
    inbox="order-42", signal="approval", generation=1, cursor=0
)
```

## `client.close()`

```python
await client.close()
```

Drains the underlying NATS connection (for `NatsNetwork`). A no-op for
`LocalNetwork`. Called automatically when using `async with`.

For measured SDK-side resource release after result waits and client close,
see [Resource bounds for finished runs](resource-bounds.md).
