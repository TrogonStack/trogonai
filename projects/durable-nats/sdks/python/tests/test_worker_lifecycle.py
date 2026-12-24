from __future__ import annotations

import asyncio
import json

import pytest

from durable_nats_sdk.context import Context
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.worker import Worker, WorkerStopResult

from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio


def _execute(task_id: str, version: int) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


async def test_stop_waits_for_an_active_handler_before_returning():
    network = LocalNetwork()
    _make_task(network, "shutdown-1", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker = Worker(network, "lifecycle", "pid")
    worker.register("slow", slow)
    start_task = asyncio.create_task(worker.start())

    for _ in range(20):
        if "workers.lifecycle" in network._subs:
            break
        await asyncio.sleep(0.005)
    else:
        raise AssertionError("worker did not subscribe")
    await network._subs["workers.lifecycle"][0].push(_execute("shutdown-1", 0))
    await entered.wait()
    stopping = asyncio.create_task(worker.stop())
    await asyncio.sleep(0.02)
    assert not stopping.done()

    release.set()
    assert (await stopping).outcome == "drained"
    await start_task
    assert network._promises["shutdown-1"]["state"] == "resolved"


async def test_stop_returns_unknown_outcome_after_drain_deadline():
    network = LocalNetwork()
    _make_task(network, "shutdown-deadline", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker = Worker(network, "lifecycle-deadline", "pid")
    worker.register("slow", slow)
    start_task = asyncio.create_task(worker.start())
    for _ in range(20):
        if "workers.lifecycle-deadline" in network._subs:
            break
        await asyncio.sleep(0.005)
    else:
        raise AssertionError("worker did not subscribe")
    await network._subs["workers.lifecycle-deadline"][0].push(
        _execute("shutdown-deadline", 0)
    )
    await entered.wait()

    result = await worker.stop(timeout=0.005)
    assert result == WorkerStopResult("deadline", unknown_outcome=True, active_deliveries=1)
    release.set()
    await start_task


async def test_stop_counts_running_handlers_without_admission_waiters():
    network = LocalNetwork()
    for task_id in ("admission-deadline-1", "admission-deadline-2"):
        _make_task(network, task_id, "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()
    started = 0

    async def slow(ctx: Context) -> str:
        nonlocal started
        started += 1
        entered.set()
        await release.wait()
        return "done"

    worker = Worker(network, "lifecycle-admission-deadline", "pid", max_concurrency=1)
    worker.register("slow", slow)
    start_task = asyncio.create_task(worker.start())
    for _ in range(20):
        if "workers.lifecycle-admission-deadline" in network._subs:
            break
        await asyncio.sleep(0.005)
    else:
        raise AssertionError("worker did not subscribe")

    for task_id in ("admission-deadline-1", "admission-deadline-2"):
        await network._subs["workers.lifecycle-admission-deadline"][0].push(_execute(task_id, 0))
    await entered.wait()
    await asyncio.sleep(0.02)
    assert started == 1

    result = await worker.stop(timeout=0.005)
    assert result == WorkerStopResult("deadline", unknown_outcome=True, active_deliveries=1)
    release.set()
    await start_task


async def test_stop_rejects_invalid_deadline():
    worker = Worker(LocalNetwork(), "lifecycle-invalid", "pid")
    with pytest.raises(ValueError, match="finite non-negative"):
        await worker.stop(timeout=float("nan"))


async def test_max_concurrency_limits_active_handlers():
    network = LocalNetwork()
    for index in range(3):
        _make_task(network, f"admission-{index}", "slow", [])
    entered = [asyncio.Event() for _ in range(3)]
    release = [asyncio.Event() for _ in range(3)]
    active = 0
    maximum = 0
    started = 0

    async def slow(ctx: Context) -> int:
        nonlocal active, maximum, started
        index = started
        started += 1
        active += 1
        maximum = max(maximum, active)
        entered[index].set()
        await release[index].wait()
        active -= 1
        return index

    worker = Worker(network, "admission", "pid", max_concurrency=1)
    worker.register("slow", slow)
    start_task = asyncio.create_task(worker.start())
    for _ in range(20):
        if "workers.admission" in network._subs:
            break
        await asyncio.sleep(0.005)
    else:
        raise AssertionError("worker did not subscribe")

    for index in range(3):
        await network._subs["workers.admission"][0].push(_execute(f"admission-{index}", 0))
    await entered[0].wait()
    await asyncio.sleep(0.02)
    assert maximum == 1
    assert started == 1

    release[0].set()
    await entered[1].wait()
    release[1].set()
    await entered[2].wait()
    release[2].set()
    await worker.stop()
    await start_task
