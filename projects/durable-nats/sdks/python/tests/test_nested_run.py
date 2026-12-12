"""Tests for generator coroutines with chained nested `yield ctx.lfi.run(...)` calls.

All tests use LocalNetwork (no Docker required).
"""

from __future__ import annotations

import pytest

from durable_nats_sdk.context import Context
from tests.test_local_backend import _run_local

pytestmark = pytest.mark.asyncio


def _add(ctx: Context, a: int, b: int) -> int:
    return a + b


def _mul(ctx: Context, a: int, b: int) -> int:
    return a * b


def _inc(ctx: Context, n: int) -> int:
    return n + 1


async def test_single_child_lfi():
    """Single yield with a local child function."""

    def workflow(ctx: Context, x: int):
        result = yield ctx.lfi.run(_add, x, 10)
        return result

    result = await _run_local(workflow, (5,))
    assert result == 15


async def test_two_sequential_children():
    """Two sequential yields, second depends on first result."""

    def workflow(ctx: Context, x: int):
        a = yield ctx.lfi.run(_inc, x)
        b = yield ctx.lfi.run(_inc, a)
        return b

    result = await _run_local(workflow, (0,))
    assert result == 2


async def test_three_sequential_children():
    """Three sequential yields forming a pipeline."""

    def workflow(ctx: Context, x: int):
        a = yield ctx.lfi.run(_add, x, 1)
        b = yield ctx.lfi.run(_mul, a, 3)
        c = yield ctx.lfi.run(_add, b, -1)
        return c

    result = await _run_local(workflow, (2,))
    # ((2+1)*3)-1 = 8
    assert result == 8


async def test_nested_generator_children():
    """A generator workflow calling another generator workflow."""

    def inner(ctx: Context, x: int):
        a = yield ctx.lfi.run(_add, x, 100)
        return a

    def outer(ctx: Context, x: int):
        result = yield ctx.lfi.run(inner, x)
        return result * 2

    result = await _run_local(outer, (5,), task_id="nested-outer")
    assert result == 210  # (5+100)*2


async def test_ctx_run_alias():
    """ctx.run is an alias for ctx.lfi.run."""

    def workflow(ctx: Context, x: int):
        result = yield ctx.run(_add, x, 7)
        return result

    result = await _run_local(workflow, (3,))
    assert result == 10


async def test_child_exception_propagates():
    """Exception in a child raises in the parent generator."""

    def bad_child(ctx: Context) -> int:
        raise ValueError("child failed intentionally")

    def workflow(ctx: Context):
        try:
            _ = yield ctx.lfi.run(bad_child)
            return "no error"
        except ValueError as e:
            return f"caught: {e}"

    result = await _run_local(workflow, task_id="exception-parent")
    assert "caught" in result


async def test_deterministic_child_ids():
    """Child promise IDs must be deterministic based on parent ID + seq."""
    from durable_nats_sdk.local_network import LocalNetwork
    from durable_nats_sdk.codec import JsonCodec
    from durable_nats_sdk.durable import CoroutineEngine, _make_envelope

    network = LocalNetwork()
    codec = JsonCodec()
    task_id = "det-parent"
    import time, base64, json as _json

    now = int(time.time() * 1000)
    param = _json.dumps({"func": "workflow", "args": [1], "kwargs": {}}, separators=(",", ":")).encode()
    param_b64 = base64.urlsafe_b64encode(param).rstrip(b"=").decode()

    await network.send(_make_envelope("promise.create", {"id": task_id, "timeoutAt": now + 1_000_000, "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"}}))
    resp = await network.send(_make_envelope("task.create", {"pid": "p", "ttl": 30_000, "action": {"id": task_id, "timeoutAt": now + 1_000_000, "param": {"data": param_b64}, "tags": {"workflow:target": "workers.test-group"}}}))
    version = resp.data["task"]["version"]

    def workflow(ctx: Context, x: int):
        a = yield ctx.lfi.run(_add, x, 1)
        return a

    registry = {"workflow": workflow, "_add": _add}
    engine = CoroutineEngine(
        network=network,
        codec=codec,
        registry=registry,
        task_id=task_id,
        pid="p",
    )
    result = await engine.run(workflow, (1,), {})

    # After execution, child promise det-parent/0 must exist and be settled
    child_resp = await network.send(_make_envelope("promise.get", {"id": f"{task_id}/0"}))
    assert child_resp.data["promise"]["state"] == "resolved"
    assert result == 2
