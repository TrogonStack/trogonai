from __future__ import annotations

import asyncio
import json
import logging
from typing import Any

import pytest

import durable_nats_sdk.worker as worker_module
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.worker import Worker, WorkerStopResult

from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio

# Waits here only guard against a hang, so the deadline is generous enough for
# a loaded host. It is not a performance bound.
_HANG_DEADLINE = 30.0


def _execute(task_id: str, version: int) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


async def _wait_until(predicate, timeout: float = _HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0)

    await asyncio.wait_for(poll(), timeout)


async def _start_worker(
    network: LocalNetwork,
    group: str,
    register,
    *,
    max_concurrency: int | None = None,
) -> tuple[Worker, asyncio.Task[None]]:
    worker = Worker(network, group, "worker-1", max_concurrency=max_concurrency)
    register(worker)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network._subs.get(f"workers.{group}")))
    return worker, start_task


async def _push(
    network: LocalNetwork, group: str, task_id: str, version: int = 0
) -> None:
    sub = network._subs[f"workers.{group}"][0]
    await sub.push(_execute(task_id, version))


class _GatedUnsubscribeNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.unsubscribe_started = asyncio.Event()
        self.finish_unsubscribe = asyncio.Event()

    async def subscribe(self, subject: str, queue_group: str | None = None):
        sub = await super().subscribe(subject, queue_group)
        original_unsubscribe = sub.unsubscribe

        async def gated_unsubscribe() -> None:
            self.unsubscribe_started.set()
            await self.finish_unsubscribe.wait()
            await original_unsubscribe()

        sub.unsubscribe = gated_unsubscribe
        return sub


class _GatedSubscribeNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.subscribe_started = asyncio.Event()
        self.finish_subscribe = asyncio.Event()
        self.last_subscription: Any = None

    async def subscribe(self, subject: str, queue_group: str | None = None):
        self.subscribe_started.set()
        await self.finish_subscribe.wait()
        self.last_subscription = await super().subscribe(subject, queue_group)
        return self.last_subscription


class _ObservedAdmission:
    def __init__(self, limit: int) -> None:
        self._semaphore = asyncio.Semaphore(limit)
        self.waiter_started = asyncio.Event()

    async def __aenter__(self):
        if self._semaphore.locked():
            self.waiter_started.set()
        await self._semaphore.acquire()
        return self

    async def __aexit__(self, *exc_info: Any) -> None:
        self._semaphore.release()


class _HeartbeatNetwork(LocalNetwork):
    def __init__(self, *, fail_heartbeat: bool) -> None:
        super().__init__()
        self.fail_heartbeat = fail_heartbeat
        self.heartbeat_started = asyncio.Event()
        self.heartbeat_cancel_seen = asyncio.Event()
        self.finish_heartbeat = asyncio.Event()
        self.heartbeat_finished = asyncio.Event()
        self.fulfilled = asyncio.Event()
        self.events: list[str] = []

    def _expire_due_leases_nolock(self, now: int) -> None:
        # The held heartbeat never renews the short lease these tests use, so
        # on a slow machine the lease would lapse before the fulfill. The tests
        # are about stop waiting for that heartbeat, not about lease expiry.
        return None

    async def send(self, envelope):
        if envelope.kind == "task.heartbeat":
            self.heartbeat_started.set()
            try:
                await self.finish_heartbeat.wait()
            except asyncio.CancelledError:
                self.heartbeat_cancel_seen.set()
                await self.finish_heartbeat.wait()
            if self.fail_heartbeat:
                self.heartbeat_finished.set()
                self.events.append("heartbeat-finished")
                raise TimeoutError("heartbeat response lost")
            response = await super().send(envelope)
            self.heartbeat_finished.set()
            self.events.append("heartbeat-finished")
            return response

        response = await super().send(envelope)
        if envelope.kind == "task.fulfill":
            self.fulfilled.set()
            self.events.append("fulfilled")
        return response


async def test_delivery_admitted_before_stop_is_settled_before_stop_succeeds():
    network = LocalNetwork()
    _make_task(network, "shutdown-admitted", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker, start_task = await _start_worker(
        network, "shutdown-admitted", lambda worker: worker.register("slow", slow)
    )
    await _push(network, "shutdown-admitted", "shutdown-admitted")
    await asyncio.wait_for(entered.wait(), _HANG_DEADLINE)

    stopping = asyncio.create_task(worker.stop())
    await _wait_until(lambda: not worker._running)
    assert not stopping.done()

    release.set()
    assert await asyncio.wait_for(stopping, _HANG_DEADLINE) == WorkerStopResult("drained")
    await asyncio.wait_for(start_task, _HANG_DEADLINE)
    assert network._promises["shutdown-admitted"]["state"] == "resolved"


async def test_delivery_arriving_after_stop_starts_is_left_unacquired():
    network = _GatedUnsubscribeNetwork()
    _make_task(network, "shutdown-after-stop", "tracked", [])
    runs: list[str] = []

    def tracked(ctx: Context) -> str:
        runs.append(ctx.corr_id)
        return "done"

    worker, start_task = await _start_worker(
        network,
        "shutdown-after-stop",
        lambda worker: worker.register("tracked", tracked),
    )
    stopping = asyncio.create_task(worker.stop())
    await asyncio.wait_for(network.unsubscribe_started.wait(), _HANG_DEADLINE)

    await _push(network, "shutdown-after-stop", "shutdown-after-stop")
    network.finish_unsubscribe.set()

    assert await asyncio.wait_for(stopping, _HANG_DEADLINE) == WorkerStopResult("drained")
    await asyncio.wait_for(start_task, _HANG_DEADLINE)
    assert runs == []
    assert network._tasks["shutdown-after-stop"]["state"] == "pending"

    acquired = await network.send(
        _make_envelope(
            "task.acquire",
            {
                "id": "shutdown-after-stop",
                "version": 0,
                "pid": "another-worker",
                "ttl": 30_000,
            },
        )
    )
    assert acquired.data["task"]["pid"] == "another-worker"


async def test_stop_cancels_the_delivery_waiting_for_an_admission_slot():
    network = LocalNetwork()
    _make_task(network, "shutdown-active", "slow", [])
    _make_task(network, "shutdown-queued", "slow", [])
    active_entered = asyncio.Event()
    release_active = asyncio.Event()
    started: list[str] = []

    async def slow(ctx: Context) -> str:
        started.append(ctx.corr_id)
        if ctx.corr_id == "shutdown-active":
            active_entered.set()
            await release_active.wait()
        return "done"

    worker, start_task = await _start_worker(
        network,
        "shutdown-queued",
        lambda worker: worker.register("slow", slow),
        max_concurrency=1,
    )
    admission = _ObservedAdmission(1)
    worker._admission = admission

    await _push(network, "shutdown-queued", "shutdown-active")
    await asyncio.wait_for(active_entered.wait(), _HANG_DEADLINE)
    await _push(network, "shutdown-queued", "shutdown-queued")
    await asyncio.wait_for(admission.waiter_started.wait(), _HANG_DEADLINE)

    stopping = asyncio.create_task(worker.stop())
    await _wait_until(lambda: not worker._running)
    release_active.set()

    assert await asyncio.wait_for(stopping, _HANG_DEADLINE) == WorkerStopResult("drained")
    await asyncio.wait_for(start_task, _HANG_DEADLINE)
    assert started == ["shutdown-active"]
    assert network._tasks["shutdown-queued"]["state"] == "pending"

    acquired = await network.send(
        _make_envelope(
            "task.acquire",
            {
                "id": "shutdown-queued",
                "version": 0,
                "pid": "another-worker",
                "ttl": 30_000,
            },
        )
    )
    assert acquired.data["task"]["pid"] == "another-worker"


async def test_stop_waits_for_an_admitted_handler_and_settles_its_result():
    network = LocalNetwork()
    _make_task(network, "shutdown-drain", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker, start_task = await _start_worker(
        network, "shutdown-drain", lambda worker: worker.register("slow", slow)
    )
    await _push(network, "shutdown-drain", "shutdown-drain")
    await asyncio.wait_for(entered.wait(), _HANG_DEADLINE)

    stopping = asyncio.create_task(worker.stop())
    await _wait_until(lambda: not worker._running)
    assert not stopping.done()
    release.set()

    assert await asyncio.wait_for(stopping, _HANG_DEADLINE) == WorkerStopResult("drained")
    await asyncio.wait_for(start_task, _HANG_DEADLINE)
    assert network._promises["shutdown-drain"]["state"] == "resolved"


async def test_stop_deadline_reports_the_active_handler_as_unknown():
    network = LocalNetwork()
    _make_task(network, "shutdown-deadline", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker, start_task = await _start_worker(
        network, "shutdown-deadline", lambda worker: worker.register("slow", slow)
    )
    await _push(network, "shutdown-deadline", "shutdown-deadline")
    await asyncio.wait_for(entered.wait(), _HANG_DEADLINE)

    result = await worker.stop(timeout=0)
    assert result == WorkerStopResult(
        "deadline", unknown_outcome=True, active_deliveries=1
    )
    assert network._promises["shutdown-deadline"]["state"] == "pending"

    release.set()
    await asyncio.wait_for(start_task, _HANG_DEADLINE)
    assert network._promises["shutdown-deadline"]["state"] == "resolved"


@pytest.mark.parametrize("fail_heartbeat", [False, True])
async def test_delayed_heartbeat_finishes_before_stop_reports_success(
    monkeypatch, caplog, fail_heartbeat: bool
):
    monkeypatch.setattr(worker_module, "_TASK_TTL_MS", 20)
    network = _HeartbeatNetwork(fail_heartbeat=fail_heartbeat)
    _make_task(network, "shutdown-heartbeat", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker, start_task = await _start_worker(
        network, "shutdown-heartbeat", lambda worker: worker.register("slow", slow)
    )
    await _push(network, "shutdown-heartbeat", "shutdown-heartbeat")
    await asyncio.wait_for(entered.wait(), _HANG_DEADLINE)
    await asyncio.wait_for(network.heartbeat_started.wait(), _HANG_DEADLINE)

    stopping = asyncio.create_task(worker.stop())
    await _wait_until(lambda: not worker._running)
    release.set()
    await asyncio.wait_for(network.fulfilled.wait(), _HANG_DEADLINE)
    await asyncio.wait_for(network.heartbeat_cancel_seen.wait(), _HANG_DEADLINE)
    assert not stopping.done()

    caplog.set_level(logging.DEBUG)
    loop = asyncio.get_running_loop()
    loop_errors: list[dict[str, Any]] = []
    previous_handler = loop.get_exception_handler()
    loop.set_exception_handler(lambda _loop, context: loop_errors.append(context))
    try:
        network.finish_heartbeat.set()
        assert await asyncio.wait_for(stopping, _HANG_DEADLINE) == WorkerStopResult("drained")
    finally:
        loop.set_exception_handler(previous_handler)
    await asyncio.wait_for(start_task, _HANG_DEADLINE)
    network.events.append("stop-returned")

    assert network.heartbeat_finished.is_set()
    assert network.events[-2:] == ["heartbeat-finished", "stop-returned"]
    assert loop_errors == []
    heartbeat_failures = [
        record
        for record in caplog.records
        if record.levelno >= logging.WARNING
        and "heartbeat" in record.getMessage().lower()
    ]
    assert heartbeat_failures == []


async def test_late_delivery_from_the_old_subscription_cannot_reach_the_handler():
    network = LocalNetwork()
    _make_task(network, "shutdown-late", "tracked", [])
    runs: list[str] = []

    def tracked(ctx: Context) -> str:
        runs.append(ctx.corr_id)
        return "done"

    worker, start_task = await _start_worker(
        network, "shutdown-late", lambda worker: worker.register("tracked", tracked)
    )
    old_sub = network._subs["workers.shutdown-late"][0]

    assert await worker.stop() == WorkerStopResult("drained")
    await asyncio.wait_for(start_task, _HANG_DEADLINE)

    old_sub._queue.put_nowait(_execute("shutdown-late", 0))
    for _ in range(5):
        await asyncio.sleep(0)
    await worker._run_admitted(_execute("shutdown-late", 0))

    assert runs == []
    assert network._tasks["shutdown-late"]["state"] == "pending"


async def test_stop_during_subscribe_does_not_resume_intake():
    network = _GatedSubscribeNetwork()
    _make_task(network, "shutdown-subscribing", "tracked", [])
    runs: list[str] = []

    def tracked(ctx: Context) -> str:
        runs.append(ctx.corr_id)
        return "done"

    worker = Worker(network, "shutdown-subscribing", "worker-1")
    worker.register("tracked", tracked)
    start_task = asyncio.create_task(worker.start())
    await asyncio.wait_for(network.subscribe_started.wait(), _HANG_DEADLINE)

    assert await worker.stop() == WorkerStopResult("drained")
    network.finish_subscribe.set()
    await asyncio.wait_for(start_task, _HANG_DEADLINE)

    assert network.last_subscription is not None
    await network.last_subscription.push(_execute("shutdown-subscribing", 0))
    for _ in range(5):
        await asyncio.sleep(0)
    assert runs == []
    assert not worker._running
    assert network._tasks["shutdown-subscribing"]["state"] == "pending"
