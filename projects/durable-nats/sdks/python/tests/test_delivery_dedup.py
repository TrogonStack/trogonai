"""A task message delivered twice must not acquire or run the task twice.

Uses LocalNetwork (no Docker required).
"""

from __future__ import annotations

import asyncio
import json

import pytest

from durable_nats_sdk.context import Context
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.worker import Worker

from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio


class CountingNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.acquires = 0

    async def send(self, envelope):
        if envelope.kind == "task.acquire":
            self.acquires += 1
        return await super().send(envelope)


def _execute(task_id: str, version: int) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


async def test_concurrent_duplicate_delivery_runs_once():
    network = CountingNetwork()
    _make_task(network, "dup-1", "slow", [])
    started = asyncio.Event()
    release = asyncio.Event()
    runs = 0

    async def slow(ctx: Context) -> str:
        nonlocal runs
        runs += 1
        started.set()
        await release.wait()
        return "done"

    worker = Worker(network, "g", "p")
    worker.register("slow", slow)

    first = asyncio.create_task(worker._handle_message(_execute("dup-1", 0)))
    await started.wait()
    await worker._handle_message(_execute("dup-1", 0))
    release.set()
    await first

    assert runs == 1
    assert network.acquires == 1


async def test_higher_version_redelivery_after_finish_still_runs():
    network = CountingNetwork()
    _make_task(network, "dup-2", "quick", [])
    runs = 0

    def quick(ctx: Context) -> str:
        nonlocal runs
        runs += 1
        return "done"

    worker = Worker(network, "g", "p")
    worker.register("quick", quick)

    await worker._handle_message(_execute("dup-2", 0))
    network._promises["dup-2"].update(state="pending", value={})
    network._tasks["dup-2"].update(state="pending", version=1)
    await worker._handle_message(_execute("dup-2", 1))

    assert runs == 2
    assert network.acquires == 2
