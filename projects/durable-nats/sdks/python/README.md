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
