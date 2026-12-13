"""Live readiness and reconnect contract against NATS and the engine.

Requires DURABLE_NATS_E2E=1, a Docker daemon, and the durable-nats binary.
The harness broker is stopped and restarted with the same JetStream store
while a worker is running. Readiness must move from healthy to degraded and
back to healthy, and a workflow must finish on the same worker afterwards.
"""

from __future__ import annotations

import asyncio
import time

import pytest

from durable_nats_sdk import WorkerReadinessState, WorkerTransport
from tests.live_harness import (
    _E2E_ENABLED,
    _SKIP_MSG,
    _wait_for_tcp,
    live_engine,
)

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


async def _wait_for_state(
    worker,
    state: WorkerReadinessState,
    transport: WorkerTransport | None = None,
    timeout: float = 60.0,
):
    async def poll():
        while True:
            readiness = await worker.readiness()
            if readiness.state is state and (
                transport is None or readiness.transport is transport
            ):
                return readiness
            await asyncio.sleep(0.1)

    return await asyncio.wait_for(poll(), timeout)


async def test_worker_recovers_after_nats_restart(live_engine) -> None:
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.context import Context

    def work(ctx: Context, value: int) -> int:
        return value * 2

    async with await Client.connect(
        live_engine.nats_url, live_engine.http_url, group="e2e-readiness"
    ) as client:
        worker = client.worker()
        worker.register("work", work)
        start_task = asyncio.create_task(worker.start())
        try:
            await _wait_for_state(worker, WorkerReadinessState.HEALTHY)

            live_engine.stop_broker()
            await _wait_for_state(
                worker,
                WorkerReadinessState.DEGRADED,
                WorkerTransport.DELIVERY,
                timeout=30.0,
            )

            live_engine.start_broker()
            await _wait_for_tcp(
                "127.0.0.1", live_engine.nats_port, timeout=15.0
            )
            await _wait_for_state(
                worker, WorkerReadinessState.HEALTHY, timeout=60.0
            )

            handle = await client.workflows.start(
                f"e2e-readiness-{int(time.time() * 1000)}",
                "work",
                [21],
            )
            assert await asyncio.wait_for(handle.result(), 60.0) == 42
        finally:
            if not start_task.done():
                start_task.cancel()
                try:
                    await start_task
                except (asyncio.CancelledError, Exception):
                    pass
