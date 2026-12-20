"""LFC (local-first call) cross-worker dispatch.

Exercises `ctx.lfc.run(...)` using `LocalNetwork`. The same in-process worker
handles both alpha-fn and beta-fn: alpha suspends on beta via `task.suspend`,
beta is dispatched and settles, alpha resumes and returns. This proves the
LFC code path end-to-end without requiring two separate processes (which the
real cross-process case adds via NATS routing only; the durable runtime
behavior is identical).
"""

from __future__ import annotations

import asyncio
import uuid

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


async def test_lfc_run_dispatches_to_registered_function() -> None:
    r = Client.local(group="lfc-local")
    worker = r.worker()

    def beta_fn(_ctx: Context, x: int) -> int:
        return x * 2

    def alpha_fn(ctx: Context, x: int):
        result = yield ctx.lfc.run("beta-fn", x + 1)
        return result

    worker.register("alpha-fn", alpha_fn)
    worker.register("beta-fn", beta_fn)

    start_task = asyncio.create_task(worker.start())
    await asyncio.sleep(0.1)

    try:
        from durable_nats_sdk.network import worker_address

        promise_id = f"lfc-{uuid.uuid4().hex}"
        worker_target = worker_address("lfc-local")
        param = {"func": "alpha-fn", "args": [5], "kwargs": {}}
        promise = await r.promises.create(
            promise_id,
            param=param,
            tags={"workflow:fn": "alpha-fn", "workflow:target": worker_target},
        )
        assert promise.is_pending

        handle = r.promises.handle(promise_id)
        result = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)

        # alpha-fn(5) calls beta-fn(5+1=6), beta-fn returns 6*2=12
        assert result == 12
    finally:
        start_task.cancel()
        try:
            await start_task
        except asyncio.CancelledError:
            pass
        await r.close()
