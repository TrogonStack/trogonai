"""Tests for retry policy.

A function that raises twice then returns should see 3 total attempts, each
one a separate delivery since a release re-queues the task.
Uses LocalNetwork (no Docker required).
"""

from __future__ import annotations

import asyncio
import json
import time

from typing import Any

import httpx
import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope, _promise_get
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import ServerError, worker_address, worker_subject
from durable_nats_sdk.retry import ExponentialRetry, FailedAttempts, NeverRetry
from durable_nats_sdk.worker import Worker
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


def _make_task(
    network: LocalNetwork, task_id: str, func_name: str, args: list, tags: dict[str, str] | None = None
) -> None:
    """Synchronously create a promise + task in the local network's state directly."""
    codec = JsonCodec()
    param = codec.encode({"func": func_name, "args": args, "kwargs": {}})
    now = int(time.time() * 1000)
    network._promises[task_id] = {
        "id": task_id,
        "state": "pending",
        "param": {"data": param.data},
        "value": {},
        "tags": tags or {},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }
    network._tasks[task_id] = {
        "id": task_id,
        "state": "pending",
        "version": 0,
        "resumes": [],
        "ttl": 30_000,
        "pid": None,
    }


async def _send_execute(worker_subject: str, task_id: str, version: int, network: LocalNetwork) -> None:
    """Push an execute message directly to the worker's subscription queue."""
    msg = json.dumps({
        "kind": "execute",
        "head": {"serverUrl": ""},
        "data": {"task": {"id": task_id, "version": version}},
    }).encode()
    subs = network._subs.get(worker_subject, [])
    for sub in subs:
        await sub.push(msg)


class TestRetryPolicy:
    async def test_never_retry_no_retries(self):
        policy = NeverRetry()
        assert policy.next(1) is None
        assert policy.next(100) is None

    async def test_exponential_retry_schedule(self):
        policy = ExponentialRetry(max_attempts=3, base_delay_ms=100, jitter=False)
        assert policy.next(1) == pytest.approx(0.1, abs=0.01)
        assert policy.next(2) == pytest.approx(0.2, abs=0.01)
        assert policy.next(3) is None  # max_attempts exhausted

    async def test_function_retried_twice_then_succeeds(self):
        """Function raises on attempts 1 and 2, succeeds on attempt 3."""
        network = LocalNetwork()
        pid = "test-pid-retry"
        group = "retry-test"
        task_id = "retry-task-1"

        # Set up the task directly in the network state
        _make_task(network, task_id, "flaky_fn", [], tags={"workflow:target": worker_address(group)})

        call_count = 0

        def flaky_fn(ctx: Context) -> str:
            nonlocal call_count
            call_count += 1
            if call_count < 3:
                raise RuntimeError(f"attempt {call_count} failed")
            return "success"

        worker = Worker(network=network, group=group, pid=pid)
        # Use a very short delay for tests
        policy = ExponentialRetry(max_attempts=3, base_delay_ms=10, max_delay_ms=50, jitter=False)
        worker.register("flaky_fn", flaky_fn, retry=policy)

        await _run_until_settled(network, worker, group, task_id)

        assert call_count == 3

        # Verify promise is resolved
        env = _make_envelope("promise.get", {"id": task_id})
        resp = await network.send(env)
        assert resp.data["promise"]["state"] == "resolved"
        codec = JsonCodec()
        from durable_nats_sdk.wire import Value
        value = codec.decode(Value.model_validate(resp.data["promise"]["value"]))
        assert value == "success"

    async def test_function_exhausts_retries_rejects_promise(self):
        """Function always raises - promise ends up rejected."""
        network = LocalNetwork()
        group = "retry-exhaust"
        pid = "test-pid-exhaust"
        task_id = "exhaust-task"

        _make_task(network, task_id, "always_fail", [], tags={"workflow:target": worker_address(group)})

        call_count = 0

        def always_fail(ctx: Context) -> str:
            nonlocal call_count
            call_count += 1
            raise RuntimeError("always fails")

        worker = Worker(network=network, group=group, pid=pid)
        policy = ExponentialRetry(max_attempts=2, base_delay_ms=5, jitter=False)
        worker.register("always_fail", always_fail, retry=policy)

        await _run_until_settled(network, worker, group, task_id)

        assert call_count == 2  # 1 initial + 1 retry

        env = _make_envelope("promise.get", {"id": task_id})
        resp = await network.send(env)
        assert resp.data["promise"]["state"] == "rejected"

    async def test_default_never_retry(self):
        """Without explicit retry policy, function fails immediately on first error."""
        network = LocalNetwork()
        group = "no-retry"
        pid = "test-pid-noretry"
        task_id = "no-retry-task"

        _make_task(network, task_id, "fail_once", [])

        call_count = 0

        def fail_once(ctx: Context) -> str:
            nonlocal call_count
            call_count += 1
            raise RuntimeError("fail")

        worker = Worker(network=network, group=group, pid=pid)
        worker.register("fail_once", fail_once)  # no retry policy

        await worker._execute_task(task_id, 0)

        assert call_count == 1  # no retries

        env = _make_envelope("promise.get", {"id": task_id})
        resp = await network.send(env)
        assert resp.data["promise"]["state"] == "rejected"


async def _run_until_settled(network: LocalNetwork, worker: Worker, group: str, task_id: str) -> None:
    start_task = asyncio.create_task(worker.start())
    try:
        await asyncio.sleep(0.05)
        await _send_execute(worker_subject(group), task_id, 0, network)
        async with asyncio.timeout(HANG_DEADLINE):
            while (await _promise_get(network, task_id)).is_pending:
                await asyncio.sleep(0.01)
    finally:
        start_task.cancel()
        try:
            await start_task
        except asyncio.CancelledError:
            pass


class FaultyNetwork(LocalNetwork):
    def __init__(self, kind: str, error: Exception) -> None:
        super().__init__()
        self.kind = kind
        self.error = error
        self.armed = True
        self.sent: list[tuple[str, float]] = []

    async def send(self, envelope: Any):
        self.sent.append((envelope.kind, time.monotonic()))
        if self.armed and envelope.kind == self.kind:
            raise self.error
        return await super().send(envelope)


class TestAttemptsAcrossDeliveries:
    async def test_one_delivery_runs_one_attempt_and_the_next_continues_the_count(self):
        network = FaultyNetwork("none", RuntimeError())
        _make_task(network, "t", "always_fail", [])
        calls = []

        def always_fail(ctx: Context) -> None:
            calls.append(1)
            raise RuntimeError("boom")

        worker = Worker(network, "g", "p")
        worker.register("always_fail", always_fail, retry=ExponentialRetry(max_attempts=3, base_delay_ms=1))

        await worker._execute_task("t", 0)
        assert len(calls) == 1
        assert network._tasks["t"]["state"] == "pending"

        await worker._execute_task("t", network._tasks["t"]["version"])
        assert len(calls) == 2
        assert network._tasks["t"]["state"] == "pending"

        await worker._execute_task("t", network._tasks["t"]["version"])
        assert len(calls) == 3
        assert (await _promise_get(network, "t")).is_rejected
        assert len(worker._failed_attempts) == 0

    async def test_waits_the_backoff_before_releasing(self):
        network = FaultyNetwork("none", RuntimeError())
        _make_task(network, "t", "fail", [])
        failed_at: list[float] = []

        def fail(ctx: Context) -> None:
            failed_at.append(time.monotonic())
            raise RuntimeError("boom")

        worker = Worker(network, "g", "p")
        worker.register("fail", fail, retry=ExponentialRetry(max_attempts=2, base_delay_ms=200, jitter=False))

        await worker._execute_task("t", 0)

        released_at = [at for kind, at in network.sent if kind == "task.release"]
        assert len(released_at) == 1
        assert released_at[0] - failed_at[0] >= 0.2


class TestFailedAttemptsBound:
    async def test_evicts_the_least_recently_failed_task_past_capacity(self):
        attempts = FailedAttempts(capacity=2)

        attempts.record_failure("a")
        attempts.record_failure("b")
        attempts.record_failure("a")
        attempts.record_failure("c")

        assert "b" not in attempts
        assert attempts.record_failure("a") == 3
        assert len(attempts) == 2

    @staticmethod
    def _failing_worker(network: LocalNetwork) -> Worker:
        def fail(ctx: Context) -> None:
            raise RuntimeError("boom")

        worker = Worker(network, "g", "p")
        worker.register("fail", fail, retry=ExponentialRetry(max_attempts=5, base_delay_ms=1))
        return worker

    async def test_refused_release_forgets_the_task(self):
        network = FaultyNetwork("task.release", ServerError(409, "task.release", {}))
        _make_task(network, "t", "fail", [])
        worker = self._failing_worker(network)

        await worker._execute_task("t", 0)

        assert "t" not in worker._failed_attempts

    async def test_lease_lost_on_acquire_forgets_the_task(self):
        network = FaultyNetwork("task.acquire", ServerError(409, "task.acquire", {}))
        _make_task(network, "t-lease-lost", "fail", [])
        worker = self._failing_worker(network)
        worker._failed_attempts.record_failure("t-lease-lost")

        await worker._execute_task("t-lease-lost", 0)

        assert "t-lease-lost" not in worker._failed_attempts

    async def test_task_gone_on_acquire_forgets_the_task(self):
        network = FaultyNetwork("task.acquire", ServerError(404, "task.acquire", {}))
        network.armed = False
        _make_task(network, "t", "fail", [])
        worker = self._failing_worker(network)
        await worker._execute_task("t", 0)
        assert "t" in worker._failed_attempts

        network.armed = True
        await worker._execute_task("t", network._tasks["t"]["version"])

        assert "t" not in worker._failed_attempts


class TestFulfillFailure:
    @pytest.mark.parametrize(
        "error",
        [httpx.ConnectError("refused"), httpx.ReadTimeout("slow"), ServerError(503, "task.fulfill", {})],
    )
    async def test_success_is_released_not_rerun_or_rejected(self, error):
        network = FaultyNetwork("task.fulfill", error)
        _make_task(network, "t", "ok", [])
        calls = []

        def ok(ctx: Context) -> str:
            calls.append(1)
            return "done"

        worker = Worker(network, "g", "p")
        worker.register("ok", ok)

        await worker._execute_task("t", 0)

        assert len(calls) == 1
        assert (await _promise_get(network, "t")).is_pending
        assert network._tasks["t"]["state"] == "pending"
        assert len(worker._failed_attempts) == 0

        network.armed = False
        await worker._execute_task("t", network._tasks["t"]["version"])
        assert (await _promise_get(network, "t")).is_resolved


class TestEffectErrorClassification:
    @pytest.mark.parametrize("error", [httpx.ConnectError("refused"), httpx.ReadTimeout("slow")])
    async def test_http_transport_failure_releases_without_consuming_a_retry(self, error):
        network = FaultyNetwork("promise.create", error)
        _make_task(network, "t", "wf", [])

        def wf(ctx: Context):
            yield ctx.sleep(0)
            return "done"

        worker = Worker(network, "g", "p")
        worker.register("wf", wf)

        await worker._execute_task("t", 0)

        assert (await _promise_get(network, "t")).is_pending
        assert network._tasks["t"]["state"] == "pending"
        assert len(worker._failed_attempts) == 0

    async def test_client_error_status_is_a_function_failure(self):
        network = FaultyNetwork("promise.create", ServerError(422, "promise.create", {}))
        _make_task(network, "t", "wf", [])

        def wf(ctx: Context):
            yield ctx.sleep(0)
            return "done"

        worker = Worker(network, "g", "p")
        worker.register("wf", wf)

        await worker._execute_task("t", 0)

        assert (await _promise_get(network, "t")).is_rejected


class TestSuspendFailure:
    @staticmethod
    def _worker(network: LocalNetwork) -> Worker:
        def child(ctx: Context) -> int:
            return 1

        def wf(ctx: Context):
            return (yield ctx.lfc.run("child"))

        worker = Worker(network, "g", "p")
        worker.register("wf", wf)
        worker.register("child", child)
        return worker

    async def test_refused_suspend_stops_without_polling_or_releasing(self):
        network = FaultyNetwork("task.suspend", ServerError(409, "task.suspend", {}))
        _make_task(network, "t", "wf", [])

        await asyncio.wait_for(self._worker(network)._execute_task("t", 0), timeout=HANG_DEADLINE)

        assert (await _promise_get(network, "t")).is_pending
        assert network._tasks["t"]["state"] == "acquired"
        assert "task.release" not in [kind for kind, _ in network.sent]

    @staticmethod
    def _nested_worker(network: LocalNetwork) -> Worker:
        def child(ctx: Context) -> int:
            return 1

        def nested(ctx: Context):
            return (yield ctx.lfc.run("child"))

        def wf(ctx: Context):
            return (yield ctx.lfi.run("nested"))

        worker = Worker(network, "g", "p")
        worker.register("wf", wf)
        worker.register("nested", nested)
        worker.register("child", child)
        return worker

    async def test_nested_child_suspends_the_held_task(self):
        network = FaultyNetwork("task.suspend", ServerError(409, "task.suspend", {}))
        _make_task(network, "t", "wf", [])
        suspended: list[dict] = []
        send = network.send

        async def record(envelope):
            if envelope.kind == "task.suspend":
                suspended.append(envelope.data)
            return await send(envelope)

        network.send = record

        await asyncio.wait_for(self._nested_worker(network)._execute_task("t", 0), timeout=HANG_DEADLINE)

        assert [(s["id"], s["actions"][0]["data"]) for s in suspended] == [
            ("t", {"awaiter": "t", "awaited": "t/0/0"})
        ]

    async def test_refused_suspend_in_nested_child_stops_without_polling_or_releasing(self):
        network = FaultyNetwork("task.suspend", ServerError(409, "task.suspend", {}))
        _make_task(network, "t", "wf", [])

        await asyncio.wait_for(self._nested_worker(network)._execute_task("t", 0), timeout=HANG_DEADLINE)

        assert (await _promise_get(network, "t")).is_pending
        assert (await _promise_get(network, "t/0")).is_pending
        assert network._tasks["t"]["state"] == "acquired"
        assert "task.release" not in [kind for kind, _ in network.sent]

    async def test_server_fault_on_suspend_in_nested_child_releases(self):
        network = FaultyNetwork("task.suspend", ServerError(503, "task.suspend", {}))
        _make_task(network, "t", "wf", [])
        worker = self._nested_worker(network)

        await asyncio.wait_for(worker._execute_task("t", 0), timeout=HANG_DEADLINE)

        assert network._tasks["t"]["state"] == "pending"
        assert len(worker._failed_attempts) == 0

    async def test_detached_child_awaits_a_remote_call_without_suspending(self):
        network = FaultyNetwork("task.suspend", ServerError(404, "task.suspend", {}))
        group = "detached-remote"
        _make_task(network, "t", "wf", [], tags={"workflow:target": worker_address(group)})

        def child(ctx: Context) -> int:
            return 7

        def background(ctx: Context):
            return (yield ctx.lfc.run("child")) * 2

        def wf(ctx: Context):
            return (yield ctx.detached("background"))

        worker = Worker(network, group, "p")
        worker.register("wf", wf)
        worker.register("background", background)
        worker.register("child", child)

        start_task = asyncio.create_task(worker.start())
        try:
            await asyncio.sleep(0.05)
            await _send_execute(worker_subject(group), "t", 0, network)
            async with asyncio.timeout(HANG_DEADLINE):
                while (await _promise_get(network, "t")).is_pending:
                    await asyncio.sleep(0.01)
                while (await _promise_get(network, "t/0")).is_pending:
                    await asyncio.sleep(0.01)
        finally:
            start_task.cancel()
            try:
                await start_task
            except asyncio.CancelledError:
                pass

        assert JsonCodec().decode((await _promise_get(network, "t/0")).value) == 14
        assert "task.suspend" not in [kind for kind, _ in network.sent]

    async def test_server_fault_on_suspend_releases(self):
        network = FaultyNetwork("task.suspend", ServerError(503, "task.suspend", {}))
        _make_task(network, "t", "wf", [])
        worker = self._worker(network)

        await asyncio.wait_for(worker._execute_task("t", 0), timeout=HANG_DEADLINE)

        assert (await _promise_get(network, "t")).is_pending
        assert network._tasks["t"]["state"] == "pending"
        assert len(worker._failed_attempts) == 0
