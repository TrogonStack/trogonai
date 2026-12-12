"""Tests for the LocalNetwork in-process backend.

These tests run entirely in-process without Docker or NATS.
They exercise:
  - Promise create / get / settle
  - Worker register + run + result via the local backend
  - Dependency injection via ctx.get_dependency
"""

from __future__ import annotations

import asyncio
import time

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.codec import JsonCodec


pytestmark = pytest.mark.asyncio


async def _run_local(fn, args=(), kwargs=None, *, task_id="test-task", dependencies=None):
    """Helper: run `fn` through the CoroutineEngine on a LocalNetwork.

    Creates the promise (with param), drives the engine, settles the promise,
    and returns the decoded result.
    """
    if kwargs is None:
        kwargs = {}
    network = LocalNetwork()
    codec = JsonCodec()

    # Create the root promise
    import json, base64
    param_raw = json.dumps({"func": getattr(fn, "__name__", "fn"), "args": list(args), "kwargs": kwargs}, separators=(",", ":")).encode()
    param_b64 = base64.urlsafe_b64encode(param_raw).rstrip(b"=").decode()

    from durable_nats_sdk.wire import Value, PromiseCreateData
    import time as _time
    now = int(_time.time() * 1000)
    from durable_nats_sdk.durable import _make_envelope
    env = _make_envelope("promise.create", {
        "id": task_id,
        "timeoutAt": now + 3_600_000,
        "param": {"data": param_b64},
        "tags": {"workflow:target": "workers.test-group"},
    })
    await network.send(env)

    # Create a task record
    env2 = _make_envelope("task.create", {
        "pid": "test-pid",
        "ttl": 30_000,
        "action": {
            "id": task_id,
            "timeoutAt": now + 3_600_000,
            "param": {"data": param_b64},
            "tags": {"workflow:target": "workers.test-group"},
        },
    })
    task_response = await network.send(env2)
    version = task_response.data.get("task", {}).get("version", 1)

    registry = {getattr(fn, "__name__", "fn"): fn}
    engine = CoroutineEngine(
        network=network,
        codec=codec,
        registry=registry,
        task_id=task_id,
        pid="test-pid",
        dependencies=dependencies or {},
    )
    result = await engine.run(fn, args, kwargs)
    return result


class TestLocalBackendPromises:
    async def test_promise_create_and_get(self):
        network = LocalNetwork()
        codec = JsonCodec()

        from durable_nats_sdk.durable import _make_envelope
        import time as _time
        now = int(_time.time() * 1000)

        env = _make_envelope("promise.create", {
            "id": "test-1",
            "timeoutAt": now + 3_600_000,
            "param": {},
            "tags": {},
        })
        resp = await network.send(env)
        assert resp.head.status == 200
        assert resp.data["promise"]["id"] == "test-1"
        assert resp.data["promise"]["state"] == "pending"

        env2 = _make_envelope("promise.get", {"id": "test-1"})
        resp2 = await network.send(env2)
        assert resp2.head.status == 200
        assert resp2.data["promise"]["id"] == "test-1"

    async def test_promise_create_idempotent(self):
        network = LocalNetwork()
        from durable_nats_sdk.durable import _make_envelope
        import time as _time
        now = int(_time.time() * 1000)

        data = {"id": "idem-1", "timeoutAt": now + 3_600_000, "param": {}, "tags": {}}
        resp1 = await network.send(_make_envelope("promise.create", data))
        resp2 = await network.send(_make_envelope("promise.create", data))
        assert resp1.head.status == 200
        assert resp2.head.status == 200

    async def test_promise_get_not_found(self):
        network = LocalNetwork()
        from durable_nats_sdk.durable import _make_envelope
        from durable_nats_sdk.network import ServerError
        with pytest.raises(ServerError) as exc_info:
            await network.send(_make_envelope("promise.get", {"id": "does-not-exist"}))
        assert exc_info.value.status == 404

    async def test_promise_settle_resolve(self):
        network = LocalNetwork()
        from durable_nats_sdk.durable import _make_envelope
        import time as _time
        now = int(_time.time() * 1000)

        await network.send(_make_envelope("promise.create", {"id": "settle-1", "timeoutAt": now + 1_000, "param": {}, "tags": {}}))
        resp = await network.send(_make_envelope("promise.settle", {"id": "settle-1", "state": "resolved", "value": {"data": "dGVzdA"}}))
        assert resp.head.status == 200
        assert resp.data["promise"]["state"] == "resolved"

    async def test_promise_settle_idempotent(self):
        network = LocalNetwork()
        from durable_nats_sdk.durable import _make_envelope
        import time as _time
        now = int(_time.time() * 1000)

        await network.send(_make_envelope("promise.create", {"id": "settle-idem", "timeoutAt": now + 1_000, "param": {}, "tags": {}}))
        r1 = await network.send(_make_envelope("promise.settle", {"id": "settle-idem", "state": "resolved", "value": {}}))
        r2 = await network.send(_make_envelope("promise.settle", {"id": "settle-idem", "state": "resolved", "value": {}}))
        assert r1.head.status == 200
        assert r2.head.status == 200


class TestLocalBackendRun:
    async def test_plain_function_runs_and_returns(self):
        def add(ctx: Context, a: int, b: int) -> int:
            return a + b

        result = await _run_local(add, (3, 4))
        assert result == 7

    async def test_async_function_runs_and_returns(self):
        async def greet(ctx: Context, name: str) -> str:
            return f"hello {name}"

        result = await _run_local(greet, ("world",))
        assert result == "hello world"

    async def test_generator_simple(self):
        def add(ctx: Context, a: int, b: int) -> int:
            return a + b

        def workflow(ctx: Context, x: int):
            result = yield ctx.lfi.run(add, x, 1)
            return result * 2

        result = await _run_local(workflow, (5,))
        assert result == 12  # (5+1)*2

    async def test_generator_chained(self):
        def inc(ctx: Context, n: int) -> int:
            return n + 1

        def workflow(ctx: Context, x: int):
            a = yield ctx.lfi.run(inc, x)
            b = yield ctx.lfi.run(inc, a)
            return b

        result = await _run_local(workflow, (10,))
        assert result == 12  # 10+1+1

    async def test_dependency_injection(self):
        def fn(ctx: Context) -> str:
            db = ctx.get_dependency("db")
            return db.query()

        class FakeDb:
            def query(self) -> str:
                return "db-result"

        result = await _run_local(fn, dependencies={"db": FakeDb()})
        assert result == "db-result"

    async def test_client_local_factory(self):
        async with Client.local(group="test-local") as r:
            await r.promises.create("local-p1", param={"hello": "world"})
            p = await r.promises.get("local-p1")
            assert p.is_pending
            await r.promises.resolve("local-p1", value=42)
            p2 = await r.promises.get("local-p1")
            assert p2.is_resolved
