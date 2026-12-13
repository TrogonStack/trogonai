"""Tests for the `yield ctx.sleep(duration)` durable sleep effect.

All tests use LocalNetwork (no Docker required).
"""

from __future__ import annotations

import asyncio
import time

import pytest

from durable_nats_sdk.context import Context
from tests.test_local_backend import _run_local

pytestmark = pytest.mark.asyncio


async def test_sleep_resumes_after_duration():
    """A generator that sleeps resumes after approximately the given duration."""

    def sleepy(ctx: Context):
        yield ctx.sleep(0.2)
        return "woke up"

    start = time.monotonic()
    result = await _run_local(sleepy, task_id="sleep-resume")
    elapsed = time.monotonic() - start

    assert result == "woke up"
    assert elapsed >= 0.18, f"Expected >= 0.18s sleep, got {elapsed:.3f}s"


async def test_sleep_followed_by_work():
    """Sleep then perform more work in the same workflow."""

    def _add(ctx: Context, a: int, b: int) -> int:
        return a + b

    def workflow(ctx: Context, x: int):
        yield ctx.sleep(0.1)
        result = yield ctx.lfi.run(_add, x, 10)
        return result

    result = await _run_local(workflow, (5,), task_id="sleep-then-work")
    assert result == 15


async def test_sleep_is_idempotent_on_replay():
    """After sleep promise is settled, replay skips the actual sleep."""
    from durable_nats_sdk.local_network import LocalNetwork
    from durable_nats_sdk.codec import JsonCodec
    from durable_nats_sdk.durable import CoroutineEngine, _make_envelope

    network = LocalNetwork()
    codec = JsonCodec()
    task_id = "sleep-replay"

    import time as _time, base64, json as _json
    now = int(_time.time() * 1000)
    param = _json.dumps({"func": "sleepy", "args": [], "kwargs": {}}, separators=(",", ":")).encode()
    param_b64 = base64.urlsafe_b64encode(param).rstrip(b"=").decode()

    await network.send(_make_envelope("promise.create", {"id": task_id, "timeoutAt": now + 1_000_000, "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"}}))
    resp = await network.send(_make_envelope("task.create", {"pid": "p", "ttl": 30_000, "action": {"id": task_id, "timeoutAt": now + 1_000_000, "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"}}}))
    version = resp.data["task"]["version"]

    def sleepy(ctx: Context):
        yield ctx.sleep(10.0)  # Would take 10s if not replayed
        return "done"

    registry = {"sleepy": sleepy}

    # Pre-settle the sleep child promise (simulating that it was already done)
    child_id = f"{task_id}/0"
    child_now = int(_time.time() * 1000)
    network._promises[child_id] = {
        "id": child_id,
        "state": "resolved",
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": child_now + 1_000_000,
        "createdAt": child_now,
        "settledAt": child_now,
    }

    engine = CoroutineEngine(
        network=network,
        codec=codec,
        registry=registry,
        task_id=task_id,
        pid="p",
    )

    start = time.monotonic()
    result = await engine.run(sleepy, (), {})
    elapsed = time.monotonic() - start

    assert result == "done"
    # With replay, elapsed should be well under 1 second (not 10s)
    assert elapsed < 1.0, f"Replay should skip the sleep, got {elapsed:.3f}s"


async def test_zero_sleep():
    """Zero-duration sleep completes immediately."""

    def workflow(ctx: Context):
        yield ctx.sleep(0.0)
        return "instant"

    start = time.monotonic()
    result = await _run_local(workflow, task_id="zero-sleep")
    elapsed = time.monotonic() - start

    assert result == "instant"
    assert elapsed < 0.5  # Should be nearly instant
