"""Live request-path outage against a real engine process.

The engine HTTP listener is stopped while the broker and the worker's
delivery subscription stay up. The worker keeps its process, bounds probe
traffic, logs one start line and one recovery summary, then serves new work.
"""

from __future__ import annotations

import asyncio
import json
import logging
import time
from typing import Any

import pytest

import durable_nats_sdk.worker as worker_module
from durable_nats_sdk import Client, WorkerReadinessState
from durable_nats_sdk.context import Context
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


async def _wait_for_state(
    worker,
    state: WorkerReadinessState,
    timeout: float = 60.0,
) -> None:
    async def poll() -> None:
        while True:
            if (await worker.readiness()).state is state:
                return
            await asyncio.sleep(0.05)

    await asyncio.wait_for(poll(), timeout)


def _messages(caplog: pytest.LogCaptureFixture, text: str) -> list[str]:
    return [
        record.getMessage()
        for record in caplog.records
        if text in record.getMessage()
    ]


async def test_live_request_outage_is_bounded_and_recovers(
    live_engine,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.2)
    monkeypatch.setattr(worker_module, "_READINESS_PROBE_TIMEOUT_SECS", 0.5)

    def work(ctx: Context, value: int) -> int:
        return value * 2

    client = await Client.connect(
        live_engine.nats_url,
        live_engine.http_url,
        group="e2e-outage",
        request_timeout=1.0,
    )
    network = client._network
    requests: list[tuple[str, float]] = []
    original_send = network.send

    async def recording_send(envelope: Any) -> Any:
        requests.append((envelope.kind, time.monotonic()))
        return await original_send(envelope)

    network.send = recording_send
    worker = client.worker()
    worker.register("work", work)
    start_task = asyncio.create_task(worker.start())
    harness = live_engine._harness
    engine_stopped = False
    try:
        await _wait_for_state(worker, WorkerReadinessState.HEALTHY)
        caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")

        harness._stop_engine()
        engine_stopped = True
        requests.clear()
        caplog.clear()

        started = time.monotonic()
        while time.monotonic() - started < 2.5:
            await worker.readiness()
            await asyncio.sleep(0.1)

        probes = [at for kind, at in requests if kind == "engine.info"]
        spacings = [b - a for a, b in zip(probes, probes[1:])]
        assert len(probes) <= 13
        assert all(spacing >= 0.18 for spacing in spacings)
        assert len(_messages(caplog, "request transport unavailable")) == 1
        assert not _messages(caplog, "heartbeat failed")
        assert not _messages(caplog, "delivery transport unavailable")

        harness._start_engine(live_engine.binary, live_engine.nats_url)
        engine_stopped = False
        live_engine.http_url = f"http://{harness._record['http_addr']}"
        network._http_url = live_engine.http_url

        await _wait_for_state(worker, WorkerReadinessState.HEALTHY)
        summary = _messages(caplog, "request transport restored")
        assert len(summary) == 1
        assert "duration_ms=" in summary[0]
        assert "failures=engine.info:" in summary[0]
        assert worker._request_outage is None

        print(
            "OUTAGE_LIVE_MEASURE "
            + json.dumps(
                {
                    "probes": len(probes),
                    "spacings": spacings,
                    "summary": summary[0],
                },
                sort_keys=True,
            )
        )

        handle = await client.workflows.start(
            f"e2e-outage-{time.time_ns()}", "work", [21]
        )
        assert await asyncio.wait_for(handle.result(timeout=30.0), 35.0) == 42
        assert not start_task.done()
    finally:
        if engine_stopped:
            harness._start_engine(live_engine.binary, live_engine.nats_url)
            live_engine.http_url = f"http://{harness._record['http_addr']}"
        if not start_task.done():
            start_task.cancel()
            await asyncio.gather(start_task, return_exceptions=True)
        await client.close()
