"""A replacement worker continues the run-wide application retry budget.

Requires DURABLE_NATS_E2E=1, Docker, and the durable-nats binary, matching the
other live worker tests. Set DURABLE_NATS_E2E_BINARY to use an engine binary
outside the checkout.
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
from tests.test_child_suspend_e2e import (
    _E2E_ENABLED,
    _SKIP_MSG,
    _client,
    _start,
)

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]

_CHILD_WORKER = r"""
import asyncio
import sys

import durable_nats_sdk.worker as worker_module
from durable_nats_sdk.client import Client
from durable_nats_sdk.retry import ExponentialRetry


async def main() -> None:
    mode, nats_url, http_url, group, pid = sys.argv[1:6]
    worker_module._TASK_TTL_MS = 1_000
    async with await Client.connect(nats_url, http_url, group=group, pid=pid) as client:
        worker = client.worker()

        async def flaky(ctx):
            print(
                f"ATTEMPT legacy={ctx.attempt} retry={ctx.retry_attempt}",
                flush=True,
            )
            if mode == "victim":
                if ctx.retry_attempt < 2:
                    raise RuntimeError("application failure")
                print("BLOCKED", flush=True)
                await asyncio.Event().wait()
            elif mode == "gate":
                raise RuntimeError("application failure")
            elif mode == "block":
                print("BLOCKED", flush=True)
                await asyncio.Event().wait()
            elif mode == "fail_always":
                raise RuntimeError("application failure")
            elif mode == "continue":
                return "done"
            elif ctx.retry_attempt < 2:
                raise RuntimeError("application failure")
            return "done"

        worker.register(
            "flaky",
            flaky,
            retry=ExponentialRetry(
                max_attempts=3,
                base_delay_ms=100,
                jitter=False,
            ),
        )
        network = client._network
        original_subscribe = network.subscribe
        original_send = network.send

        async def send(envelope):
            response = await original_send(envelope)
            if (
                mode == "gate"
                and envelope.kind == "task.release"
                and envelope.data.get("retry") is not None
            ):
                print("CHARGED", flush=True)
                await asyncio.Event().wait()
            return response

        network.send = send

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
        raise AssertionError(f"worker exited before reporting: {stderr}")

    async def kill(self) -> None:
        if self.process.poll() is None:
            try:
                os.killpg(os.getpgid(self.process.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        await asyncio.to_thread(self.process.wait)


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


async def test_replacement_worker_continues_the_retained_retry_count(live_engine):
    group = f"e2e-retry-replacement-{time.time_ns()}"
    async with _client(live_engine, group) as client:
        nats_url = client._network._inner._nats_url
        http_url = client._network._http_url
        first = _spawn_worker(nats_url, http_url, group, "worker-first", "victim")
        second: _ChildWorker | None = None
        try:
            assert await first.read_line() == "READY"
            task_id = await _start(client, "flaky")

            assert await first.read_line() == "ATTEMPT legacy=0 retry=0"
            assert await first.read_line() == "ATTEMPT legacy=0 retry=1"
            assert await first.read_line() == "ATTEMPT legacy=0 retry=2"
            assert await first.read_line() == "BLOCKED"

            second = _spawn_worker(
                nats_url,
                http_url,
                group,
                "worker-second",
                "complete",
            )
            assert await second.read_line() == "READY"
            await first.kill()

            # The replacement continues the retained count. The third
            # execution is the last one allowed by max_attempts=3.
            assert await second.read_line() == "ATTEMPT legacy=0 retry=2"

            handle = client.promises.handle(task_id, reregister_interval=1.0)
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "done"
        finally:
            await first.kill()
            if second is not None:
                await second.kill()


async def test_replacement_exhausts_at_policy_maximum_total_executions(
    live_engine,
):
    group = f"e2e-retry-exhaust-{time.time_ns()}"
    async with _client(live_engine, group) as client:
        nats_url = client._network._inner._nats_url
        http_url = client._network._http_url
        first = _spawn_worker(nats_url, http_url, group, "worker-gate", "gate")
        second: _ChildWorker | None = None
        try:
            assert await first.read_line() == "READY"
            task_id = await _start(client, "flaky")

            assert await first.read_line() == "ATTEMPT legacy=0 retry=0"
            assert await first.read_line() == "CHARGED"
            await first.kill()

            second = _spawn_worker(
                nats_url,
                http_url,
                group,
                "worker-exhaust",
                "fail_always",
            )
            assert await second.read_line() == "READY"

            # One execution in the first worker, two in the replacement:
            # exactly max_attempts total, then the SDK rejects the run.
            assert await second.read_line(timeout=HANG_DEADLINE) == "ATTEMPT legacy=0 retry=1"
            assert await second.read_line() == "ATTEMPT legacy=0 retry=2"

            handle = client.promises.handle(task_id, reregister_interval=1.0)
            with pytest.raises(ValueError, match="promise rejected"):
                await asyncio.wait_for(handle.result(), HANG_DEADLINE)
        finally:
            await first.kill()
            if second is not None:
                await second.kill()


async def test_lease_loss_does_not_consume_retry_budget(live_engine):
    group = f"e2e-retry-lease-loss-{time.time_ns()}"
    async with _client(live_engine, group) as client:
        nats_url = client._network._inner._nats_url
        http_url = client._network._http_url
        first = _spawn_worker(nats_url, http_url, group, "worker-gate", "gate")
        second: _ChildWorker | None = None
        third: _ChildWorker | None = None
        try:
            assert await first.read_line() == "READY"
            task_id = await _start(client, "flaky")
            assert await first.read_line() == "ATTEMPT legacy=0 retry=0"
            assert await first.read_line() == "CHARGED"
            await first.kill()

            second = _spawn_worker(
                nats_url,
                http_url,
                group,
                "worker-lease-victim",
                "block",
            )
            assert await second.read_line() == "READY"
            assert await second.read_line(timeout=HANG_DEADLINE) == "ATTEMPT legacy=0 retry=1"
            assert await second.read_line() == "BLOCKED"
            await second.kill()

            # The lease expires without charging the retained count.
            await asyncio.sleep(1.5)
            third = _spawn_worker(
                nats_url,
                http_url,
                group,
                "worker-after-lease",
                "continue",
            )
            assert await third.read_line() == "READY"
            assert await third.read_line(timeout=HANG_DEADLINE) == "ATTEMPT legacy=0 retry=1"

            handle = client.promises.handle(task_id, reregister_interval=1.0)
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "done"
        finally:
            await first.kill()
            if second is not None:
                await second.kill()
            if third is not None:
                await third.kill()
