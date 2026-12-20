"""End-to-end test for ConnectNetwork HTTP transport.

Requires DURABLE_NATS_E2E=1, a Docker daemon, and the durable-nats binary.
The live harness starts NATS and the `connect-serve` subcommand, which exposes
both NATS and Connect-RPC HTTP transports, then exercises promise CRUD via
http_url.
"""

from __future__ import annotations

import asyncio
import time

import pytest

from tests._timeouts import HANG_DEADLINE
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = pytest.mark.asyncio


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_connect_rpc_promise_create_resolve_handle(live_engine):
    """Full round-trip via Connect-RPC HTTP: create promise, resolve it, await handle."""
    from durable_nats_sdk.client import Client

    async with await Client.connect(
        live_engine.nats_url, live_engine.http_url, group="e2e-connect"
    ) as r:
        promise_id = f"connect-e2e-{int(time.time() * 1000)}"

        promise = await r.promises.create(promise_id, param={"hello": "connect"})
        assert promise.id == promise_id
        assert promise.is_pending

        handle = r.promises.handle(promise_id, reregister_interval=5.0)

        resolved = await r.promises.resolve(promise_id, value={"result": 99})
        assert resolved.is_resolved

        result = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        assert result == {"result": 99}
