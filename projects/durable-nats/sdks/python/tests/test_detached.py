"""Tests for `yield ctx.detached(fn, *args)` (fire-and-forget).

Item 6: Exercises the DetachedEffect:
- Returns a child promise ID.
- Parent completes while the child may still be pending or settled.
- Child promise can be retrieved via `promises.get(child_id)`.
"""

from __future__ import annotations

import asyncio

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from durable_nats_sdk.network import ServerError
from tests.test_local_backend import _run_local

pytestmark = pytest.mark.asyncio


async def test_detached_returns_child_promise_id():
    """yield ctx.detached returns the child promise ID (a string)."""

    async def slow_child(ctx: Context) -> str:
        await asyncio.sleep(0.2)
        return "child-done"

    def parent(ctx: Context):
        child_id = yield ctx.detached(slow_child)
        return child_id

    child_id = await _run_local(parent, task_id="detached-parent-1")
    assert isinstance(child_id, str)
    assert child_id == "detached-parent-1/0"


async def test_detached_parent_completes_before_child():
    """Parent workflow completes and returns while child is still running."""

    child_done = asyncio.Event()

    async def slow_child(ctx: Context) -> str:
        await asyncio.sleep(0.3)
        child_done.set()
        return "slow"

    def parent(ctx: Context):
        child_id = yield ctx.detached(slow_child)
        return child_id

    # Parent should return before child_done is set (child takes 0.3 s)
    child_id = await _run_local(parent, task_id="detached-parent-2")
    assert isinstance(child_id, str)
    assert not child_done.is_set(), "Child should still be running when parent returns"

    # Wait for child to finish
    await asyncio.wait_for(child_done.wait(), timeout=2.0)
    assert child_done.is_set()


async def test_detached_child_promise_retrievable():
    """Child promise created by detached can be retrieved via promises.get."""

    async def background_task(ctx: Context) -> int:
        await asyncio.sleep(0.05)
        return 99

    def parent(ctx: Context):
        child_id = yield ctx.detached(background_task)
        return child_id

    async with Client.local(group="detached-group") as r:
        network = r._network
        from durable_nats_sdk.codec import JsonCodec
        from durable_nats_sdk.durable import CoroutineEngine, _make_envelope
        import time
        import base64
        import json as _json

        task_id = "detached-parent-3"
        codec = JsonCodec()
        now = int(time.time() * 1000)
        param = _json.dumps({"func": "parent", "args": [], "kwargs": {}}, separators=(",", ":")).encode()
        param_b64 = base64.urlsafe_b64encode(param).rstrip(b"=").decode()

        await network.send(_make_envelope("promise.create", {
            "id": task_id, "timeoutAt": now + 3_600_000,
            "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"},
        }))
        resp = await network.send(_make_envelope("task.create", {
            "pid": "p", "ttl": 30_000,
            "action": {"id": task_id, "timeoutAt": now + 3_600_000, "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"}},
        }))
        version = resp.data["task"]["version"]

        registry = {"parent": parent, "background_task": background_task}
        engine = CoroutineEngine(
            network=network, codec=codec, registry=registry,
            task_id=task_id, pid="p",
        )
        child_id = await engine.run(parent, (), {})

        assert child_id == f"{task_id}/0"

        # Child promise must exist in the server (pending or settled)
        child_promise = await r.promises.get(child_id)
        assert child_promise.id == child_id

        # Wait for child to settle
        await asyncio.sleep(0.2)
        child_promise_after = await r.promises.get(child_id)
        assert child_promise_after.is_settled
        value = codec.decode(child_promise_after.value)
        assert value == 99


async def test_detached_child_exception_does_not_affect_parent():
    """An exception in a detached child does not propagate to the parent."""

    async def bad_child(ctx: Context) -> str:
        await asyncio.sleep(0.05)
        raise RuntimeError("child blew up")

    def parent(ctx: Context):
        child_id = yield ctx.detached(bad_child)
        return f"parent-ok:{child_id}"

    result = await _run_local(parent, task_id="detached-bad-child")
    assert result.startswith("parent-ok:")

    # Wait for the background task to attempt to settle as rejected
    await asyncio.sleep(0.2)


async def test_detached_replay_skips_recreation():
    """On replay, a detached child that already exists is not re-created."""
    from durable_nats_sdk.local_network import LocalNetwork
    from durable_nats_sdk.codec import JsonCodec
    from durable_nats_sdk.durable import CoroutineEngine, _make_envelope
    import time
    import base64
    import json as _json

    network = LocalNetwork()
    codec = JsonCodec()
    task_id = "detached-replay"
    now = int(time.time() * 1000)
    param = _json.dumps({"func": "parent", "args": [], "kwargs": {}}, separators=(",", ":")).encode()
    param_b64 = base64.urlsafe_b64encode(param).rstrip(b"=").decode()

    await network.send(_make_envelope("promise.create", {
        "id": task_id, "timeoutAt": now + 3_600_000,
        "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"},
    }))
    resp = await network.send(_make_envelope("task.create", {
        "pid": "p", "ttl": 30_000,
        "action": {"id": task_id, "timeoutAt": now + 3_600_000, "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"}},
    }))
    version = resp.data["task"]["version"]

    create_calls = 0
    original_send = network.send

    async def counting_send(envelope):
        nonlocal create_calls
        if envelope.kind == "promise.create" and envelope.data.get("id", "").endswith("/0"):
            create_calls += 1
        return await original_send(envelope)

    async def child_fn(ctx: Context) -> str:
        return "child"

    def parent(ctx: Context):
        child_id = yield ctx.detached(child_fn)
        return child_id

    registry = {"parent": parent, "child_fn": child_fn}

    # First run - creates the child promise
    network.send = counting_send
    engine1 = CoroutineEngine(
        network=network, codec=codec, registry=registry,
        task_id=task_id, pid="p",
    )
    await engine1.run(parent, (), {})
    calls_after_first_run = create_calls

    # Second run (replay) - child already exists, must not re-create
    network.send = counting_send
    engine2 = CoroutineEngine(
        network=network, codec=codec, registry=registry,
        task_id=task_id, pid="p",
    )
    await engine2.run(parent, (), {})
    calls_after_replay = create_calls

    assert calls_after_first_run == 1, f"Expected 1 create on first run, got {calls_after_first_run}"
    assert calls_after_replay == 1, f"Replay must not re-create the child promise, got {calls_after_replay}"
