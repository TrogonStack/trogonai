"""A killed worker's task is taken over after its broker lease expires.

Requires DURABLE_NATS_E2E=1, Docker, and the durable-nats binary, matching the
other live worker tests.
"""

from __future__ import annotations

import asyncio
import os
import signal
import subprocess
import sys
import time

import pytest

from tests._timeouts import HANG_DEADLINE
from tests.test_child_suspend_e2e import _client, _E2E_ENABLED, _SKIP_MSG, _start

pytestmark = [pytest.mark.asyncio, pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)]

_CHILD_WORKER = r"""
import asyncio
import sys

import durable_nats_sdk.worker as worker_module
from durable_nats_sdk.client import Client


async def main() -> None:
    mode, nats_url, http_url, group, pid = sys.argv[1:6]
    worker_module._TASK_TTL_MS = 1_000
    async with await Client.connect(nats_url, http_url, group=group, pid=pid) as client:
        worker = client.worker()

        async def takeover(ctx):
            if mode == "block":
                print("HANDLER_STARTED", flush=True)
                await asyncio.Event().wait()
            return 42

        worker.register("takeover", takeover)
        network = client._network
        original_subscribe = network.subscribe

        async def subscribe(subject, queue_group=None):
            subscription = await original_subscribe(subject, queue_group)
            print("READY", flush=True)
            return subscription

        network.subscribe = subscribe
        await worker.start()


asyncio.run(main())
"""


class _ChildWorker:
    def __init__(self, process: subprocess.Popen[str]) -> None:
        self.process = process

    async def read_line(self, timeout: float = HANG_DEADLINE) -> str:
        assert self.process.stdout is not None
        line = await asyncio.wait_for(
            asyncio.to_thread(self.process.stdout.readline), timeout
        )
        if line:
            return line.strip()
        assert self.process.stderr is not None
        stderr = await asyncio.to_thread(self.process.stderr.read)
        raise AssertionError(f"worker exited before reporting readiness: {stderr}")

    async def kill(self) -> None:
        if self.process.poll() is None:
            try:
                os.killpg(os.getpgid(self.process.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        await asyncio.to_thread(self.process.wait)


def _spawn_worker(
    nats_url: str, http_url: str, group: str, pid: str, mode: str
) -> _ChildWorker:
    process = subprocess.Popen(
        [sys.executable, "-c", _CHILD_WORKER, mode, nats_url, http_url, group, pid],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    return _ChildWorker(process)


async def test_sigkill_worker_is_replaced_after_its_lease_expires(live_engine):
    group = f"e2e-worker-takeover-{time.time_ns()}"
    async with _client(live_engine, group) as client:
        first = _spawn_worker(
            client._network._inner._nats_url,
            client._network._http_url,
            group,
            "worker-first",
            "block",
        )
        second: _ChildWorker | None = None
        try:
            assert await first.read_line() == "READY"
            task_id = await _start(client, "takeover")
            assert await first.read_line() == "HANDLER_STARTED"

            second = _spawn_worker(
                client._network._inner._nats_url,
                client._network._http_url,
                group,
                "worker-second",
                "complete",
            )
            assert await second.read_line() == "READY"
            await first.kill()

            handle = client.promises.handle(task_id, reregister_interval=1.0)
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == 42
        finally:
            await first.kill()
            if second is not None:
                await second.kill()
