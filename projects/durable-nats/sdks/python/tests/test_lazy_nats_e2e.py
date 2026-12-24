"""E2E tests for lazy NATS connection.

Requires DURABLE_NATS_E2E=1, a Docker daemon, and the durable-nats binary.

Verifies that a client with a real http_url but an unreachable nats_url
can still complete all promise operations via HTTP polling alone, and that
worker.start() surfaces a clear NATS connection error.
"""

from __future__ import annotations

import asyncio
import time
import warnings

import pytest

from tests._timeouts import HANG_DEADLINE
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = pytest.mark.asyncio

_BOGUS_NATS_URL = "nats://127.0.0.1:1"


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_bogus_nats_url_promise_operations_succeed_via_http(live_engine):
    """With a real http_url but bogus nats_url, promise create/get/settle and
    handle.result() all succeed via HTTP polling without any error."""
    from durable_nats_sdk.client import Client

    async with await Client.connect(
        _BOGUS_NATS_URL, live_engine.http_url, group="lazy-nats-e2e"
    ) as client:
        promise_id = f"lazy-nats-e2e-{int(time.time() * 1000)}"

        promise = await client.promises.create(promise_id, param={"x": 7})
        assert promise.id == promise_id
        assert promise.is_pending

        fetched = await client.promises.get(promise_id)
        assert fetched.id == promise_id

        handle = client.promises.handle(promise_id, reregister_interval=2.0)

        resolved = await client.promises.resolve(promise_id, value={"result": 42})
        assert resolved.is_resolved

        with warnings.catch_warnings():
            warnings.simplefilter("error")
            result = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)

        assert result == {"result": 42}


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_bogus_nats_url_worker_start_raises_connection_error(live_engine):
    """With a bogus nats_url, worker.start() raises ConnectionError mentioning NATS."""
    from durable_nats_sdk.client import Client

    async with await Client.connect(
        _BOGUS_NATS_URL, live_engine.http_url, group="lazy-nats-worker"
    ) as client:
        worker = client.worker()
        worker.register("noop", lambda ctx: None)

        with pytest.raises(ConnectionError) as exc_info:
            await worker.start()

        assert "nats" in str(exc_info.value).lower() or "127.0.0.1:1" in str(exc_info.value)
