# Getting started

## Installation

Install from a local checkout. From your application directory, run:

```sh
uv add --editable /path/to/durable-execution/sdks/python
```

## Server

The SDK connects to the durable-nats server using two URLs: a NATS URL for
work delivery (execute/unblock subscriptions) and an HTTP URL for all requests
via Connect-RPC. Run the server with `durable-nats connect-serve --nats-url
<nats_url> --http-addr <host:port>`. Refer to the root `README.md` for build
and startup instructions. For local development and unit tests you can skip the
server entirely by using `Client.local()`; see the next section.

## First example: local backend (no server required)

`Client.local()` spins up a fully in-process backend that mirrors the server
state machine. It is the fastest way to try the SDK and the recommended
approach for unit tests.

```python
import asyncio
from durable_nats_sdk import Client, Context, ExponentialRetry


def step(ctx: Context, x: int) -> int:
    return x * 2


def workflow(ctx: Context, n: int):
    """Generator workflow: yield effects, collect results."""
    a = yield ctx.lfi.run(step, n)
    yield ctx.sleep(0.1)
    return a + 1


async def main() -> None:
    async with Client.local(group="demo") as client:
        worker = client.worker()
        worker.register("step", step)
        worker.register(
            "workflow",
            workflow,
            retry=ExponentialRetry(max_attempts=3, base_delay_ms=100.0),
        )

        worker_task = asyncio.create_task(worker.start())
        # Give the worker time to subscribe before starting the workflow
        await asyncio.sleep(0.05)

        handle = await client.workflows.start("wf-1", "workflow", [5])
        result = await handle.result()
        print(result)  # 11  (5*2 + 1)

        worker_task.cancel()


asyncio.run(main())
```

### What is happening

1. `Client.local(group="demo")` creates a `Client` instance backed by
   `LocalNetwork`. No network is involved.
2. `client.worker()` creates a `Worker` that shares the same `LocalNetwork`.
3. `worker.register(...)` records the function under a name and an optional
   retry policy.
4. `worker.start()` subscribes to the group's subject and processes `execute`
   messages in the background.
5. `client.workflows.start(id, fn_name, args)` creates a durable promise with
   the routing tags that cause `LocalNetwork` to dispatch an `execute` message
   to the worker automatically, and returns a `Handle`.
6. `handle.result()` waits (push-first, polling fallback) until the promise
   settles.

## Networked example

When you have a running durable-nats server, swap `Client.local()` for
`Client.connect()`. The rest of the API is identical.

`Client.connect` requires both a NATS URL and an HTTP URL. Requests travel over
HTTP via Connect-RPC; work delivery (execute/unblock subscriptions) and
`debug.*` fallback requests travel over NATS.

```python
import asyncio
import uuid
from durable_nats_sdk import Client, Context


def add(ctx: Context, a: int, b: int) -> int:
    return a + b


async def main() -> None:
    async with await Client.connect(
        "nats://127.0.0.1:4222",
        "http://127.0.0.1:8080",
        group="my-worker",
    ) as client:
        worker = client.worker()
        worker.register("add", add)

        worker_task = asyncio.create_task(worker.start())
        await asyncio.sleep(0.1)

        handle = await client.workflows.start(f"add-{uuid.uuid4().hex}", "add", [3, 4])
        result = await handle.result()
        print(result)  # 7

        worker_task.cancel()


asyncio.run(main())
```

> Note: `Client.connect()` is a coroutine. In an `async with` statement you
> must write `async with await Client.connect(...)` or assign it first:
> `client = await Client.connect(...)`.

## Next steps

| Topic | Guide |
|-------|-------|
| Promise CRUD, `Handle`, schedules | [client.md](client.md) |
| Worker, context, heartbeat, retry | [worker.md](worker.md) |
| Retry counters, transport recovery, replacement | [retries.md](retries.md) |
| Deterministic replay, recorded UUIDs, lint | [determinism.md](determinism.md) |
| Generator workflows, LFI/LFC, sleep, detached | [workflows.md](workflows.md) |
| Unit testing with `LocalNetwork` | [testing.md](testing.md) |
| Full API reference | [api.md](api.md) |
| Worker operational events | [operational-events.md](operational-events.md) |
