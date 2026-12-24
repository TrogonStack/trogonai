"""A worker fenced by the engine execution limit leaves the task to its peer.

Requires DURABLE_NATS_E2E=1, Docker, and the durable-nats binary. The slow
worker keeps running after the engine releases its acquisition, then tries to
settle. The replacement worker's result must be the only committed outcome.
"""

from __future__ import annotations

import asyncio
import os
import signal
import subprocess
import sys
import time
from contextlib import asynccontextmanager
from typing import AsyncIterator

import pytest

from durable_nats_sdk.durable import _make_envelope
from tests._timeouts import HANG_DEADLINE
from tests.test_child_suspend_e2e import _start
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]

_CHILD_WORKER = r"""
import asyncio
import sys

import durable_nats_sdk.worker as worker_module
from durable_nats_sdk.client import Client
from durable_nats_sdk.network import ServerError


async def main() -> None:
    mode, nats_url, http_url, group, pid = sys.argv[1:6]
    worker_module._TASK_TTL_MS = 500
    async with await Client.connect(nats_url, http_url, group=group, pid=pid) as client:
        worker = client.worker()
        handler_started = False

        if mode == "slow":
            async def work(ctx):
                nonlocal handler_started
                handler_started = True
                print("A_HANDLER_START", flush=True)
                await asyncio.sleep(3.0)
                print("A_HANDLER_END", flush=True)
                return "A"
        else:
            async def work(ctx):
                print("B_HANDLER", flush=True)
                return "B"

        worker.register("work", work)
        network = client._network
        original_send = network.send
        conflicted = False

        async def send(envelope):
            nonlocal conflicted
            if mode == "slow" and handler_started and envelope.kind == "task.acquire":
                # Leave the redelivery for the replacement worker. The
                # heartbeat and the late settlement still use the network.
                raise ServerError(409, "task.acquire", "conflict")
            if envelope.kind == "task.heartbeat":
                label = "HEARTBEAT_AFTER_CONFLICT" if conflicted else "HEARTBEAT"
                print(label, flush=True)
            try:
                return await original_send(envelope)
            except Exception as exc:
                if envelope.kind == "task.fulfill" and getattr(exc, "status", None) == 409:
                    conflicted = True
                    print("FULFILL_CONFLICT", flush=True)
                raise

        network.send = send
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
        self.lines: asyncio.Queue[str | None] = asyncio.Queue()
        self._pump = asyncio.create_task(self._read_lines())

    async def _read_lines(self) -> None:
        assert self.process.stdout is not None
        while True:
            line = await asyncio.to_thread(self.process.stdout.readline)
            if not line:
                await self.lines.put(None)
                return
            await self.lines.put(line.strip())

    def _exited(self) -> AssertionError:
        assert self.process.stderr is not None
        stderr = self.process.stderr.read()
        return AssertionError(f"worker exited before reporting: {stderr}")

    async def wait_for(self, expected: str, timeout: float = HANG_DEADLINE) -> list[str]:
        seen: list[str] = []
        async with asyncio.timeout(timeout):
            while True:
                line = await self.lines.get()
                if line is None:
                    raise self._exited()
                seen.append(line)
                if line == expected:
                    return seen

    async def collect_for(self, duration: float) -> list[str]:
        seen: list[str] = []
        loop = asyncio.get_running_loop()
        deadline = loop.time() + duration
        while True:
            remaining = deadline - loop.time()
            if remaining <= 0:
                return seen
            try:
                line = await asyncio.wait_for(self.lines.get(), remaining)
                if line is None:
                    raise self._exited()
                seen.append(line)
            except TimeoutError:
                return seen

    async def kill(self) -> None:
        if self.process.poll() is None:
            try:
                os.killpg(os.getpgid(self.process.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        await asyncio.to_thread(self.process.wait)
        self._pump.cancel()
        try:
            await self._pump
        except asyncio.CancelledError:
            pass


def _spawn_worker(
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    mode: str,
) -> _ChildWorker:
    process = subprocess.Popen(
        [sys.executable, "-c", _CHILD_WORKER, mode, nats_url, http_url, group, pid],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    return _ChildWorker(process)


@asynccontextmanager
async def _limited_client(
    engine_factory,
    group: str,
    limit_ms: int,
) -> AsyncIterator:
    from durable_nats_sdk.client import Client

    engine = engine_factory(
        extra_args=(
            "--retry-ttl",
            "500",
            "--task-execution-limit",
            str(limit_ms),
        )
    )
    async with await Client.connect(
        engine.nats_url,
        engine.http_url,
        group=group,
    ) as client:
        yield client


async def test_late_settlement_is_fenced_and_replacement_result_wins_once(
    live_engine_factory,
) -> None:
    group = f"e2e-settle-fencing-{time.time_ns()}"
    async with _limited_client(live_engine_factory, group, limit_ms=1_200) as client:
        nats_url = client._network._inner._nats_url
        http_url = client._network._http_url
        first = _spawn_worker(nats_url, http_url, group, "worker-first", "slow")
        second: _ChildWorker | None = None
        try:
            await first.wait_for("READY")
            task_id = await _start(client, "work")
            await first.wait_for("A_HANDLER_START")

            second = _spawn_worker(
                nats_url,
                http_url,
                group,
                "worker-second",
                "fast",
            )
            await second.wait_for("READY")

            before_end = await first.wait_for("A_HANDLER_END", timeout=HANG_DEADLINE)
            before_conflict = before_end + await first.wait_for(
                "FULFILL_CONFLICT", timeout=HANG_DEADLINE
            )
            await second.wait_for("B_HANDLER", timeout=HANG_DEADLINE)

            handle = client.promises.handle(task_id, reregister_interval=1.0)
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "B"
            task = (
                await client._network.send(
                    _make_envelope("task.get", {"id": task_id})
                )
            ).data["task"]
            assert task["state"] == "fulfilled"
            assert task["version"] >= 2

            first_after = await first.collect_for(1.0)
            assert "HEARTBEAT" in before_conflict
            assert "A_HANDLER_START" not in first_after
            assert not [
                line for line in first_after if line.startswith("HEARTBEAT")
            ]
            second_after = await second.collect_for(0.5)
            assert "B_HANDLER" not in second_after
        finally:
            await first.kill()
            if second is not None:
                await second.kill()
