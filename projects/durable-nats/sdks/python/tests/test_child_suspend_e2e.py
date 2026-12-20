"""End-to-end tests for remote calls made from nested and detached children.

Requires DURABLE_NATS_E2E=1 to run, a Docker daemon, and the durable-nats
binary at ../../target/debug/durable-nats relative to this project root.

A child is not a task on the server, so suspending under its own id is
refused and the child would wait on the remote call without the server
knowing anything waits on it.
"""

from __future__ import annotations

import asyncio
import time
from contextlib import asynccontextmanager
from typing import AsyncIterator

import pytest

from tests._timeouts import HANG_DEADLINE
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = [pytest.mark.asyncio, pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)]


@asynccontextmanager
async def _client(engine, group: str) -> AsyncIterator:
    from durable_nats_sdk.client import Client

    async with await Client.connect(engine.nats_url, engine.http_url, group=group) as r:
        yield r


@asynccontextmanager
async def _running(worker) -> AsyncIterator[None]:
    start_task = asyncio.create_task(worker.start())
    await asyncio.sleep(0.2)
    try:
        yield
    finally:
        start_task.cancel()
        try:
            await start_task
        except (asyncio.CancelledError, Exception):
            pass


async def _start(r, fn: str) -> str:
    promise_id = f"e2e-{fn}-{int(time.time() * 1000)}"
    await r.promises.create(
        promise_id,
        param={"func": fn, "args": [], "kwargs": {}},
        tags={"workflow:fn": fn, "workflow:target": r.worker_address},
    )
    return promise_id


async def _task_state(r, task_id: str) -> str:
    from durable_nats_sdk.durable import _make_envelope

    resp = await r._network.send(_make_envelope("task.get", {"id": task_id}))
    return resp.data["task"]["state"]


async def _wait_for_task_state(r, task_id: str, state: str, timeout: float) -> str:
    deadline = time.monotonic() + timeout
    current = await _task_state(r, task_id)
    while current != state and time.monotonic() < deadline:
        await asyncio.sleep(0.1)
        current = await _task_state(r, task_id)
    return current


async def test_nested_child_remote_call_suspends_the_root_task(live_engine):
    from durable_nats_sdk.context import Context

    release_remote = asyncio.Event()

    async def remote(ctx: Context) -> int:
        await release_remote.wait()
        return 41

    def nested(ctx: Context):
        return (yield ctx.lfc.run("remote")) + 1

    def root(ctx: Context):
        return (yield ctx.lfi.run("nested"))

    async with _client(live_engine, "e2e-nested-suspend") as r:
        worker = r.worker()
        worker.register("remote", remote)
        worker.register("nested", nested)
        worker.register("root", root)
        async with _running(worker):
            root_id = await _start(r, "root")

            assert await _wait_for_task_state(r, root_id, "suspended", timeout=HANG_DEADLINE) == "suspended"

            release_remote.set()
            result = await asyncio.wait_for(r.promises.handle(root_id, reregister_interval=1.0).result(), timeout=HANG_DEADLINE)
            assert result == 42


async def test_detached_child_remote_call_completes(live_engine):
    from durable_nats_sdk.context import Context

    def remote(ctx: Context) -> int:
        return 7

    def background(ctx: Context):
        return (yield ctx.lfc.run("remote")) * 2

    def root(ctx: Context):
        return (yield ctx.detached("background"))

    async with _client(live_engine, "e2e-detached-suspend") as r:
        worker = r.worker()
        worker.register("remote", remote)
        worker.register("background", background)
        worker.register("root", root)
        async with _running(worker):
            root_id = await _start(r, "root")
            child_id = await asyncio.wait_for(r.promises.handle(root_id, reregister_interval=1.0).result(), timeout=HANG_DEADLINE)

            result = await asyncio.wait_for(r.promises.handle(child_id, reregister_interval=1.0).result(), timeout=HANG_DEADLINE)
            assert result == 14


async def test_function_body_after_a_remote_call_runs_exactly_once(live_engine):
    from durable_nats_sdk.context import Context

    release_remote = asyncio.Event()
    after_call: list[int] = []

    async def remote(ctx: Context) -> int:
        await release_remote.wait()
        return 41

    def root(ctx: Context):
        value = yield ctx.lfc.run("remote")
        after_call.append(value)
        return value + 1

    async with _client(live_engine, "e2e-once-after-suspend") as r:
        worker = r.worker()
        worker.register("remote", remote)
        worker.register("root", root)
        async with _running(worker):
            root_id = await _start(r, "root")

            assert await _wait_for_task_state(r, root_id, "suspended", timeout=HANG_DEADLINE) == "suspended"

            release_remote.set()
            result = await asyncio.wait_for(r.promises.handle(root_id, reregister_interval=1.0).result(), timeout=HANG_DEADLINE)
            await asyncio.sleep(1.0)

            assert result == 42
            assert after_call == [41]
