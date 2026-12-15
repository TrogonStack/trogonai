"""Live SDK resource bounds for a finished suspend/resume workload."""

from __future__ import annotations

import asyncio
import json
import time
from dataclasses import asdict
from typing import Any

import pytest

from durable_nats_sdk._testing import (
    network_resources,
    process_resources,
    worker_resources,
)
from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from tests.live_harness import (
    _E2E_ENABLED,
    _SKIP_MSG,
)
from tests.live_harness import (
    live_engine as _live_engine_fixture,
)

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]

live_engine = _live_engine_fixture


def _snapshot(network: Any, worker: Any) -> dict[str, Any]:
    return {
        "process": asdict(process_resources()),
        "network": asdict(network_resources(network)),
        "worker": asdict(worker_resources(worker)),
    }


async def _wait_until(predicate: Any, timeout: float = 30.0) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.01)

    await asyncio.wait_for(poll(), timeout)


async def _quiesce(client: Client, worker: Any, baseline: dict[str, Any]) -> None:
    def settled() -> bool:
        current = _snapshot(client._network, worker)
        return (
            current["process"]["pending_tasks"] == baseline["process"]["pending_tasks"]
            and current["process"]["heartbeat_loops"] == 0
            and current["network"]["subscriptions"]
            == baseline["network"]["subscriptions"]
            and current["network"]["connection_listeners"]
            == baseline["network"]["connection_listeners"]
            and current["worker"]["active_tasks"] == 0
            and current["worker"]["queued_tasks"] == 0
            and current["worker"]["held_deliveries"] == 0
            and current["worker"]["running_handlers"] == 0
            and current["worker"]["unsubscribe_tasks"] == 0
        )

    await _wait_until(settled)


async def test_live_suspend_resume_returns_sdk_resources_to_start(
    live_engine,
) -> None:
    def remote(ctx: Context, value: int) -> int:
        return value + 1

    def root(ctx: Context, value: int) -> int:
        child = yield ctx.lfc.run("remote", value)
        return child * 2

    client = await Client.connect(
        live_engine.nats_url,
        live_engine.http_url,
        group="e2e-resource-bounds",
        request_timeout=5.0,
    )
    worker = client.worker()
    worker.register("remote", remote)
    worker.register("root", root)
    start_task = asyncio.create_task(worker.start())
    try:
        await _wait_until(lambda: worker_resources(worker).subscription_live == 1)
        baseline = _snapshot(client._network, worker)
        run_id = f"e2e-resource-bounds-{time.time_ns()}"
        measured: dict[str, Any] = {}
        for index in range(8):
            handle = await client.workflows.start(f"{run_id}-{index}", "root", [index])
            assert await handle.result(timeout=30.0) == (index + 1) * 2
            if index + 1 in (4, 8):
                await _quiesce(client, worker, baseline)
                after = _snapshot(client._network, worker)
                measured[str(index + 1)] = after
                assert after == baseline
        print(
            "RESOURCE_LIVE_MEASURE "
            + json.dumps({"baseline": baseline, "after": measured}, sort_keys=True)
        )
    finally:
        await worker.stop()
        await start_task
        await client.close()
