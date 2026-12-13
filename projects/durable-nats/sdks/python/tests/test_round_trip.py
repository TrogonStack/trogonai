"""End-to-end round-trip test.

Requires DURABLE_NATS_E2E=1, a Docker daemon, and the durable-nats binary.
The live harness starts NATS and the durable-nats server, then exercises the
full promise lifecycle through the SDK.
"""

from __future__ import annotations

import time

import pytest

from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine

pytestmark = pytest.mark.asyncio


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_promise_create_resolve_handle(live_engine):
    """Full round-trip: create promise, resolve it, await handle."""
    from durable_nats_sdk.client import Client

    async with await Client.connect(
        live_engine.nats_url, live_engine.http_url, group="e2e-test"
    ) as r:
        promise_id = f"e2e-test-{int(time.time() * 1000)}"

        promise = await r.promises.create(promise_id, param={"hello": "world"})
        assert promise.id == promise_id
        assert promise.is_pending

        handle = r.promises.handle(promise_id)

        resolved = await r.promises.resolve(promise_id, value={"result": 42})
        assert resolved.is_resolved

        result = await handle.result()
        assert result == {"result": 42}


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_promise_reject_handle_raises(live_engine):
    """Rejected promise causes Handle.result() to raise ValueError."""
    from durable_nats_sdk.client import Client

    async with await Client.connect(
        live_engine.nats_url, live_engine.http_url, group="e2e-test-reject"
    ) as r:
        promise_id = f"e2e-reject-{int(time.time() * 1000)}"

        await r.promises.create(promise_id)
        handle = r.promises.handle(promise_id)
        await r.promises.reject(promise_id, reason="something went wrong")

        with pytest.raises(ValueError, match="promise rejected"):
            await handle.result()
