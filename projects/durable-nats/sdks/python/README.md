# durable-nats-sdk

Python SDK for the [durable-nats](../../README.md) durable execution server. It lets
you write long-running, crash-recoverable workflows in plain Python asyncio code.
Execution state lives in the server. If a worker crashes mid-run the workflow
resumes from the last settled step on the next execute delivery, with no
manual checkpointing required.

## 30-second hello world

```python
import asyncio
from durable_nats_sdk import Client, Context

def greet(ctx: Context, name: str) -> str:
    return f"Hello, {name}!"

async def main() -> None:
    # LocalNetwork: no NATS server needed for quick experiments and tests
    async with Client.local(group="demo") as client:
        worker = client.worker()
        worker.register("greet", greet)

        # Start the worker subscribe loop in the background
        worker_task = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)  # let the worker subscribe

        # Start a workflow instance and await its result
        handle = await client.workflows.start("hello-1", "greet", ["world"])
        result = await handle.result()
        print(result)   # Hello, world!

        worker_task.cancel()

asyncio.run(main())
```

See the [docs/](docs/) directory for detailed guides on each topic.
[Live tests](docs/live-tests.md) covers the disposable and existing-broker
profiles, isolation rules, required mode, and reproducing one failing test.
[Deterministic workflows](docs/determinism.md) covers recorded UUIDs, unsafe
ambient reads, and nested child workflows.
[Retry, recovery, and replacement](docs/retries.md) separates the application
retry budget from transport recovery and worker replacement.
[Worker readiness and reconnect](docs/readiness.md) defines the five worker
states, connection ownership, option precedence, and shutdown behavior.
[Outage traffic and caller waits](docs/outages.md) records the measured request
bounds, jitter, log lines, recovery behavior, and result-wait deadline.
[Worker operational events](docs/operational-events.md) defines the bounded
event stream, observer isolation, and the wait-latency measurement boundary.
[Resource bounds for finished runs](docs/resource-bounds.md) records the
measured SDK-side subscriptions, tasks, timers, and worker bookkeeping after
suspend/resume cycles, abandoned result waits, worker stop, and client close.
[Local and live parity](docs/local-live-parity.md) records the local capability
flags, controllable clock, payload limit, and recovery cases.
[Durable run cancellation](docs/cancellation.md) covers caller operations,
worker observation, cleanup hooks, reconciliation, and child ownership.
[Durable run compensation](docs/compensation.md) covers engine-visible
compensation plans, action outcomes, operator resolution, and the booking
sample.
[Payload protection](docs/payload-protection.md) covers the `protection`
extra, keyrings, rotation, replay, and typed protection failures.

## Connecting to a server

`Client.connect` requires both a NATS URL (work delivery) and an HTTP URL
(all requests via Connect-RPC). Start the server with `durable-nats
connect-serve --nats-url <nats> --http-addr <host:port>`, then:

```python
client = await Client.connect(
    "nats://127.0.0.1:4222",
    "http://127.0.0.1:8080",
    group="my-worker",
)
```

## Keep application state across workflow runs

A [durable object](../../docs/durable-objects.md) belongs to one origin, name
and key. This example runs locally. Replace `Client.local()` with the
connected client above to persist the account in JetStream. The client group
selects the origin.

```python
import asyncio
from durable_nats_sdk import Client, DurableObject, ObjectContext

def deposit(ctx: ObjectContext[dict[str, int]], amount: int) -> int:
    ctx.state["balance"] += amount
    return ctx.state["balance"]

account = DurableObject(
    name="account",
    initial_state={"balance": 0},
    handlers={"deposit": deposit},
    views={"balance": lambda ctx: ctx.state["balance"]},
)

async def main() -> None:
    async with Client.local() as client:
        alice = client.object(account, "alice")
        assert await alice.call("deposit", 10, command_id="payment-1") == 10
        assert await alice.call("deposit", 5, command_id="payment-2") == 15
        assert await alice.call("deposit", 10, command_id="payment-1") == 10
        assert await alice.view("balance") == 15

asyncio.run(main())
```

For native NATS, bind `ObjectHandle(network, account, "alice")` to a connected
`NatsNetwork`. Views read a fresh committed snapshot. Keep optimistic
handlers synchronous and free of side effects. A version conflict can run a
handler again, up to eight attempts before `ObjectContentionError`. If a
reply is lost, repeat the call
with the same command ID to recover the original result. Changing the method
or input under that ID raises `ObjectCommandConflictError`. Omitting the input
and passing `None` are distinct. Each named command retains a receipt that
counts toward the origin's state limit. Use JSON-compatible values. The
object API rejects clients configured for payload protection.

## Run exclusive actor turns

Use `await alice.call_exclusive("deposit", 10, command_id="payment-1")` to
run the same deposit handler with an engine lease. Register a method under
`exclusive_handlers` to require exclusive execution and allow `await`.
For FIFO ordering across processes, connect each caller to the same origin
on an engine supporting `object.turn.fifo.v1`. The SDK requires this capability
for `call_exclusive` and never falls back to unordered acquisition.

```python
import asyncio
from durable_nats_sdk import Client, DurableObject, ObjectContext

async def append(ctx: ObjectContext[list[str]], text: str) -> int:
    await asyncio.sleep(0.01)
    ctx.state.append(text)
    return len(ctx.state)

chat = DurableObject(
    name="chat",
    initial_state=[],
    exclusive_handlers={"append": append},
    views={"history": lambda ctx: ctx.state},
)

async def main() -> None:
    async with Client.local() as client:
        session = client.object(chat, "alice")
        lengths = await asyncio.gather(
            session.call_exclusive("append", "hello", command_id="m1"),
            session.call_exclusive("append", "hi", command_id="m2"),
        )
        assert sorted(lengths) == [1, 2]
        assert sorted(await session.view("history")) == ["hello", "hi"]

asyncio.run(main())
```

The engine admits exclusive calls in the order it receives their enqueue
requests for one origin, object name and key. Concurrent calls may reach it
in either order. Only the first live waiter can take the next turn, even if
another waiter polls sooner. Each caller reads state after admission.
Other keys can run concurrently. An ordinary `call` can evaluate concurrently,
but its commit raises `ObjectTurnBusyError` while anyone holds or awaits the turn.

`wait_timeout` defaults to 60 seconds and bounds acquisition only. A timeout
raises `TimeoutError`. On timeout or cancellation the SDK tries to leave the
queue immediately. Polling keeps a place alive. An abandoned place expires
within five seconds. If a poll finds that the place expired, the call raises
`ObjectTurnLostError` without running the handler or rejoining the queue.

The SDK renews the lease while your handler awaits work. `lease_ms` defaults
to 30,000 and accepts 1,000 through 300,000. Keep the event loop responsive.
If renewal fails the SDK requests cancellation and raises
`ObjectTurnLostError`. The engine rejects expired owners. Failure and caller
cancellation trigger a best-effort release. A process crash leaves the
lease to expire. A stable command ID recovers a committed result after a lost
reply. Use separate idempotency keys for external effects because a turn
cannot roll those back or prevent a stale process from finishing them.

## Submit a durable actor invocation

Use `submit` when the caller may disconnect before a worker is available.
The engine records the input and queue position before it acknowledges the
request. A worker can then claim the call using its object name and method.
The actor shares state and FIFO ordering with exclusive calls on the same key.

```python
import asyncio
from durable_nats_sdk import ActorContext, Client

async def add(ctx: ActorContext[int], amount: int) -> int:
    if ctx.checkpoint_index == 0:
        ctx.state += amount
        await ctx.checkpoint("added")
    return ctx.state

async def main() -> None:
    async with Client.local() as client:
        counter = client.actor("counter")
        accepted = await counter.submit("alice", "add", 3, invocation_id="order-7")
        assert accepted.status == "queued"

        worker = client.actor_worker("counter", 0)
        worker.register("add", add)
        await worker.run_once()

        done = await counter.get("alice", "order-7")
        assert (done.status, done.result) == ("succeeded", 3)

asyncio.run(main())
```

With `Client.connect`, the submitter and worker can use separate processes
in the same group. With `Client.local`, they must share the same open local
network. Use `await worker.run()` to poll continuously and run multiple
workers for parallel keys.

The [LangGraph order example](examples/langgraph/README.md) shows a worker
resuming a graph from a checkpoint, reconciling a missing receipt and
cancelling a follow-up before the answer arrives.

A checkpoint commits state and progress together while the worker retains the
turn. If the worker disappears after the checkpoint, another worker can claim
the same invocation after lease expiry. The handler starts at the top and uses
`checkpoint_index` and `progress` to skip committed steps. The example skips
the addition on retry. Use a stable provider key and [reconcile external
effects](../../docs/external-effect-recovery.md) if a crash can interrupt the
gap between a provider call and its checkpoint.

### Wait for another actor

A handler can release its worker while a child runs on another key. On
wake-up the handler starts again on the same attempt. Repeat the submission
with a stable child ID to recover the outcome. This handler runs on the
`support` actor and keeps instructions in its checkpoint so a replacement
can finish the reply. It reuses the parent key and reserves the `support/`
prefix for this actor's lookups. Other parent actors need their own prefix
because they can use the same key and invocation ID.

```python
async def reply(ctx, order):
    directions = ctx.progress or []
    for item in await ctx.read_steering():
        directions.append(item.instruction)
    if not ctx.checkpoint_index:
        await ctx.checkpoint(directions)
    child = await ctx.call_actor(
        target_name="orders", target_key=ctx.key, method="lookup",
        input=order, child_invocation_id=f"support/{ctx.invocation_id}",
    )
    outcome = await ctx.wait_for_child(child)
    return {"status": outcome.status, "order": outcome.result, "directions": directions}
```

For a pending invocation, send an instruction with
`await actor.steer("alice", "order-7", "Include tax", instruction_id="tax")`.
Check `(await actor.inspect("alice")).entries` for the current dependency and
pending count. The [actor API](docs/api.md#durable_nats_sdkactors) covers
acknowledgments, retries and cancellation.

## Feature checklist

- **asyncio + generator coroutines + replay**: plain async/sync functions run
  directly; generator functions are driven by the coroutine engine with
  deterministic replay on every re-delivery.
- **Retry policy**: `ExponentialRetry(max_attempts, base_delay_ms, max_delay_ms,
  multiplier, jitter)` and `NeverRetry` (default); pass to `worker.register`.
  The counter is worker-local and resets when a replacement worker takes over.
- **Automatic heartbeat**: workers send `task.heartbeat` every `TTL / 2`
  milliseconds to hold the task lease while execution is in progress.
- **Durable schedules**: `client.schedules.create(id, cron, promise_id, ...)` creates
  recurring promises on a 5-field cron expression.
- **Encryption hook (codec only)**: `JsonCodec` accepts an `Encryptor`, but
  `Client` and `Worker` build their own codec and take no codec argument, so
  values sent through them are stored as plain JSON. Encrypt sensitive fields
  in application code before passing them to a workflow.
- **Push-based unblock + 60-second re-registration**: `Handle.result()` subscribes
  to an inbox and re-sends `promise.register_listener` every 60 seconds (default)
  to guard against dropped subscriptions; falls back to exponential-backoff polling
  if subscribe is unsupported.
- **`LocalNetwork`**: fully in-process backend implementing the same server state
  machine; no Docker required for tests.
- **`register_callback` API**: `client.promises.register_callback(awaited_id,
  awaiter_id)` wires one promise's settlement to re-deliver an execute message to
  another task, without going through `task.suspend`.
- **Deployment function versions**: `worker.register(name, fn, version="v2")`
  and `client.workflows.start(id, name, version="v2")` route a run to the
  matching implementation. A plain name is legacy; a version-only worker does
  not serve legacy runs. A versioned task with no matching worker stays pending
  and parked until a matching worker announces itself.
