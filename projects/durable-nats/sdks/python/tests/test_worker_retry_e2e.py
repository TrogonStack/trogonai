"""End-to-end retry policy test against the real server.

Requires DURABLE_NATS_E2E=1 and the durable-nats binary. Set
DURABLE_NATS_LIVE_NATS_URL (or the legacy DURABLE_PYTHON_E2E_NATS_URL) to use
an existing broker instead of a disposable container. Set
DURABLE_NATS_E2E_BINARY to use an engine binary outside the checkout.

A release re-queues the task right away, so the attempt count has to survive
the redelivery for the policy to ever stop retrying.
"""

from __future__ import annotations

import asyncio
import time

import pytest

from tests._timeouts import HANG_DEADLINE
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = pytest.mark.asyncio


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_always_failing_function_is_rejected_after_max_attempts(live_engine):
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.context import Context
    from durable_nats_sdk.retry import ExponentialRetry

    calls: list[float] = []

    def always_fails(ctx: Context) -> None:
        calls.append(time.monotonic())
        raise RuntimeError("always fails")

    async with await Client.connect(
        live_engine.nats_url, live_engine.http_url, group="e2e-retry"
    ) as r:
        worker = r.worker()
        worker.register(
            "always_fails",
            always_fails,
            retry=ExponentialRetry(max_attempts=3, base_delay_ms=300, jitter=False),
        )
        start_task = asyncio.create_task(worker.start())
        await asyncio.sleep(0.2)

        try:
            promise_id = f"e2e-retry-{int(time.time() * 1000)}"
            await r.promises.create(
                promise_id,
                param={"func": "always_fails", "args": [], "kwargs": {}},
                tags={"workflow:fn": "always_fails", "workflow:target": r.worker_address},
            )
            handle = r.promises.handle(promise_id, reregister_interval=1.0)

            with pytest.raises(ValueError, match="promise rejected"):
                await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)

            await asyncio.sleep(0.5)
            assert len(calls) == 3
            assert calls[1] - calls[0] >= 0.3
            assert calls[2] - calls[1] >= 0.6
        finally:
            start_task.cancel()
            try:
                await start_task
            except (asyncio.CancelledError, Exception):
                pass
