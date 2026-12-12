"""Child-process cases used by the live harness tests."""

from __future__ import annotations

import asyncio
import json
import os
import time
from pathlib import Path

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.durable import _make_envelope
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


def _out() -> Path:
    return Path(os.environ["DURABLE_NATS_LIVE_PROBE_OUT"])


async def _ids(client, kind: str, key: str) -> list[str]:
    response = await client._network.send(_make_envelope(kind, {"limit": 1000}))
    return [item["id"] for item in response.data.get(key, [])]


async def test_probe_engine(live_engine) -> None:
    out = os.environ.get("DURABLE_NATS_LIVE_PROBE_OUT")
    if out:
        Path(out).write_text(live_engine.run_id)


async def test_isolation_probe(live_engine) -> None:
    token = os.environ["DURABLE_NATS_LIVE_PROBE_TOKEN"]
    peer = os.environ["DURABLE_NATS_LIVE_PROBE_PEER"]
    async with await Client.connect(
        live_engine.nats_url,
        live_engine.http_url,
        group=f"probe-{token}",
    ) as client:
        await client.promises.create(f"iso-{token}-promise", param={"token": token})
        await client.workflows.start(f"iso-{token}-workflow", "probe_fn", [token])
        await client.schedules.create(
            id=f"iso-{token}-schedule",
            cron="0 0 * * *",
            promise_id=f"iso-{token}-scheduled-{{{{.timestamp}}}}",
            promise_timeout_ms=3_600_000,
        )
        await asyncio.sleep(0.5)

        promises = await _ids(client, "promise.search", "promises")
        tasks = await _ids(client, "task.search", "tasks")
        schedules = await _ids(client, "schedule.search", "schedules")
        all_ids = promises + tasks + schedules

        assert f"iso-{token}-promise" in promises
        assert f"iso-{token}-workflow" in promises
        assert f"iso-{token}-schedule" in schedules
        assert not [item for item in all_ids if peer in item]
        _out().write_text(
            json.dumps(
                {
                    "run_id": live_engine.run_id,
                    "promises": promises,
                    "tasks": tasks,
                    "schedules": schedules,
                }
            )
        )


async def test_fail_after_start(live_engine) -> None:
    _out().write_text(str(live_engine.record_path))
    assert False, "intentional live harness failure"


async def test_hang_after_start(live_engine) -> None:
    _out().write_text(str(live_engine.record_path))
    time.sleep(300)
