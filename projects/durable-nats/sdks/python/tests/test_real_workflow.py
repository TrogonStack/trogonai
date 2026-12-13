from __future__ import annotations

import asyncio
import time

import pytest

from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine

pytestmark = pytest.mark.asyncio

@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_real_workflow_local_network_worker():
    """
    Durable workflow: ctx.lfi.run(step1) + ctx.sleep(1s) + retry using LocalNetwork.

    The local workflow checks replay across suspension and retries:
      - step1(5) = 10
      - sleep(1s) advances through the durable timer promise
      - workflow fails on calls 1 and 2, succeeds on call 3
      - result == 11

    The LocalNetwork path is the same coroutine engine path used by the production
    NATS path. The only difference is the underlying transport.
    """
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.context import Context
    from durable_nats_sdk.retry import ExponentialRetry
    from durable_nats_sdk.network import publish_address

    group = "real-wf-py"

    workflow_calls: list[int] = [0]

    def step1(ctx: Context, x: int) -> int:
        return x * 2

    def workflow(ctx: Context, n: int):
        workflow_calls[0] += 1
        call_number = workflow_calls[0]

        a = yield ctx.lfi.run(step1, n)
        yield ctx.sleep(1.0)

        if call_number < 3:
            raise RuntimeError(f"workflow intentional failure on call {call_number}")
        return a + 1

    async with Client.local(group=group) as r:
        worker = r.worker()
        worker.register("step1", step1)
        worker.register(
            "workflow",
            workflow,
            retry=ExponentialRetry(
                max_attempts=3,
                base_delay_ms=100.0,
                max_delay_ms=5_000.0,
            ),
        )

        start_task = asyncio.create_task(worker.start())
        await asyncio.sleep(0.1)

        try:
            promise_id = f"real-wf-local-{int(time.time() * 1000)}"

            promise = await r.promises.create(
                promise_id,
                param={"func": "workflow", "args": [5], "kwargs": {}},
                tags={
                    "workflow:fn": "workflow",
                    "workflow:target": f"nats://{r.worker_subject}",
                },
            )
            assert promise.is_pending

            handle = r.promises.handle(promise_id, reregister_interval=5.0)

            start_mono = time.monotonic()
            result = await asyncio.wait_for(handle.result(), timeout=30.0)
            elapsed = time.monotonic() - start_mono

            # (5 * 2) + 1 = 11
            assert result == 11, f"expected 11, got {result}"
            assert elapsed >= 0.9, f"elapsed {elapsed:.2f}s is less than 1s"
            assert workflow_calls[0] == 3, f"expected 3 calls, got {workflow_calls[0]}"

        finally:
            start_task.cancel()
            try:
                await start_task
            except (asyncio.CancelledError, Exception):
                pass


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_real_server_promise_create_resolve_handle(live_engine):
    """
    Verify promise CRUD and handle results against the real server.
    """
    from durable_nats_sdk.client import Client

    async with await Client.connect(
        live_engine.nats_url, live_engine.http_url, group="e2e-test"
    ) as r:
        promise_id = f"e2e-local-wf-{int(time.time() * 1000)}"

        promise = await r.promises.create(promise_id, param={"n": 5})
        assert promise.is_pending

        handle = r.promises.handle(promise_id, reregister_interval=5.0)

        resolved = await r.promises.resolve(promise_id, value=42)
        assert resolved.is_resolved

        result = await asyncio.wait_for(handle.result(), timeout=15.0)
        assert result == 42
