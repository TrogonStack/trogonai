# Testing

## `Client.local()`: no Docker required

`Client.local()` returns a `Client` instance backed by `LocalNetwork`: a
fully in-process implementation of the server state machine. It handles
promises, tasks, schedules, callbacks, and push-based unblock, all in asyncio
memory. You do not need a running NATS server or Docker daemon.

Use it for all unit and integration tests that do not explicitly test the NATS
transport layer.

## pytest + pytest-asyncio setup

Install the test dependencies:

```bash
uv add --dev pytest pytest-asyncio
```

Configure `asyncio_mode = "auto"` in `pyproject.toml` so every async test
function is automatically awaited:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
testpaths = ["tests"]
```

With `asyncio_mode = "auto"` you do not need `@pytest.mark.asyncio` on each
test, though adding `pytestmark = pytest.mark.asyncio` at the module level is
also valid.

## Pattern 1: register, start, verify result

```python
import asyncio
import pytest
from durable_nats_sdk import Client, Context


def add(ctx: Context, a: int, b: int) -> int:
    return a + b


async def test_add_returns_sum() -> None:
    async with Client.local(group="test") as client:
        worker = client.worker()
        worker.register("add", add)

        wt = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)

        handle = await client.workflows.start("add-1", "add", [3, 4])
        result = await handle.result()
        assert result == 7

        wt.cancel()
```

## Pattern 2: verify side effects via `client.promises.get`

After the handle resolves you can inspect the raw promise to check state,
tags, or the encoded value:

```python
from durable_nats_sdk import Client, Context


def idempotent_create(ctx: Context, key: str) -> str:
    return f"created:{key}"


async def test_promise_is_resolved_after_execution() -> None:
    async with Client.local(group="side-effects") as client:
        worker = client.worker()
        worker.register("idempotent_create", idempotent_create)

        import asyncio
        wt = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)

        handle = await client.workflows.start("key-abc", "idempotent_create", ["abc"])
        await handle.result()

        # Verify the underlying promise state
        promise = await client.promises.get("key-abc")
        assert promise.is_resolved
        assert promise.is_settled
        assert not promise.is_pending

        wt.cancel()
```

## Pattern 3: dependency injection with test doubles

Register test doubles before calling `client.worker()` or call
`worker.with_dependency` directly:

```python
import asyncio
import pytest
from durable_nats_sdk import Client, Context


class FakeEmailService:
    def __init__(self) -> None:
        self.sent: list[str] = []

    def send(self, to: str, body: str) -> None:
        self.sent.append(to)


def notify(ctx: Context, user_email: str) -> str:
    svc: FakeEmailService = ctx.get_dependency("email")
    svc.send(user_email, "Hello!")
    return "sent"


async def test_notify_uses_email_service() -> None:
    fake_email = FakeEmailService()

    async with Client.local(group="notify-test") as client:
        client.with_dependency("email", fake_email)

        worker = client.worker()
        worker.register("notify", notify)

        wt = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)

        handle = await client.workflows.start("notify-1", "notify", ["recipient-42"])
        result = await handle.result()

        assert result == "sent"
        assert "recipient-42" in fake_email.sent

        wt.cancel()
```

## Pattern 4: testing generator workflows with replay

To test replay directly, pre-settle a child promise before running the
generator. The engine checks `promise.get` for each child before executing it,
so a pre-settled child is replayed instantly.

```python
import asyncio
import time
import pytest
from durable_nats_sdk import Client, Context
from durable_nats_sdk.durable import CoroutineEngine, _make_envelope
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.codec import JsonCodec


async def test_sleep_is_skipped_on_replay() -> None:
    network = LocalNetwork()
    codec = JsonCodec()
    task_id = "sleep-replay-test"

    now = int(time.time() * 1000)

    # Create parent promise
    await network.send(_make_envelope("promise.create", {
        "id": task_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {},
    }))

    def workflow(ctx: Context):
        yield ctx.sleep(60.0)   # would take 60 s without replay
        return "done"

    # Pre-settle the sleep child promise to simulate it already happened
    child_id = f"{task_id}/0"
    network._promises[child_id] = {
        "id": child_id,
        "state": "resolved",
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
        "settledAt": now,
    }

    engine = CoroutineEngine(
        network=network,
        codec=codec,
        registry={"workflow": workflow},
        task_id=task_id,
        task_version=1,
        pid="test-pid",
    )

    start = time.monotonic()
    result = await engine.run(workflow, (), {})
    elapsed = time.monotonic() - start

    assert result == "done"
    assert elapsed < 1.0, f"replay should skip the sleep, got {elapsed:.2f}s"
```

## Pattern 5: testing rejected promises

```python
import asyncio
import pytest
from durable_nats_sdk import Client, Context


def always_fails(ctx: Context) -> None:
    raise ValueError("deliberate failure")


async def test_rejected_promise_raises_value_error() -> None:
    async with Client.local(group="failure-test") as client:
        worker = client.worker()
        worker.register("always_fails", always_fails)

        wt = asyncio.create_task(worker.start())
        await asyncio.sleep(0.05)

        handle = await client.workflows.start("fail-1", "always_fails", [])
        with pytest.raises(ValueError, match="promise rejected"):
            await handle.result()

        wt.cancel()
```

## Replaying a stored run

To check that patched workflow code still matches an execution that already
ran, use the replay debugger; see [debugging.md](debugging.md).

## Running the tests

```bash
# All in-process tests (no Docker):
uv run pytest

# End-to-end tests (requires Docker + durable-nats binary):
DURABLE_NATS_E2E=1 uv run pytest tests/test_round_trip.py

# Search paging and replay_pending over Connect-RPC against a real server:
DURABLE_NATS_E2E=1 uv run --extra dev python -m pytest tests/test_live_search.py

# Worker replacement with a fresh worker-local retry budget:
DURABLE_NATS_E2E=1 uv run --extra dev python -m pytest tests/test_retry_replacement_e2e.py
```

The retry live tests look for `target/debug/durable-nats` by default. Set
`DURABLE_NATS_E2E_BINARY` to use an engine binary built outside the checkout.
All live tests use the shared harness in `tests/live_harness.py`; see
[Live tests](live-tests.md) for profiles, isolation, required mode, and
cleanup ownership.
