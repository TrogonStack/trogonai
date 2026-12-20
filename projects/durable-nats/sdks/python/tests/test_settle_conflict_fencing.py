"""A recognized 409 on a task mutation fences the previous owner.

The engine answers 409 when a task mutation no longer matches the task's
acquired state and version, for example after an execution limit released the
task to a replacement worker. The SDK must stop acting as the owner: no more
heartbeats, no retry, no second handler run, and no settlement outcome. An
unrecognized reply is not a 409 even when its status is 409.
"""

from __future__ import annotations

import asyncio
import logging
from typing import Any

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.durable import CoroutineEngine, TaskLease, _settle_promise
from durable_nats_sdk.errors import SuspendRefusedError
from durable_nats_sdk.network import ServerError, UnknownReplyError
from durable_nats_sdk.retry import ExponentialRetry
from durable_nats_sdk.wire import PromiseSettleData
from durable_nats_sdk.worker import Worker, _heartbeat_loop
from tests._timeouts import HANG_DEADLINE
from tests.test_retry import FaultyNetwork, _make_task

pytestmark = pytest.mark.asyncio

_FENCING_MESSAGE = "worker: task settlement refused, ownership lost task_id=t"


def _kinds(network: FaultyNetwork) -> list[str]:
    return [kind for kind, _ in network.sent]


def _records(caplog: pytest.LogCaptureFixture, text: str) -> list[logging.LogRecord]:
    return [record for record in caplog.records if text in record.getMessage()]


async def test_acquire_conflict_does_not_run_the_handler() -> None:
    network = FaultyNetwork("task.acquire", ServerError(409, "task.acquire", "conflict"))
    _make_task(network, "t", "fn", [])
    calls: list[int] = []
    worker = Worker(network, "g", "p")
    worker.register("fn", lambda ctx: calls.append(1) or "done")
    worker._failed_attempts.record_failure("t")

    await worker._execute_task("t", 0)

    assert calls == []
    assert _kinds(network) == ["task.acquire"]
    assert "t" not in worker._failed_attempts


async def test_unknown_acquire_409_is_not_reported_as_already_acquired(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = FaultyNetwork(
        "task.acquire",
        UnknownReplyError(409, "task.acquire", "future", code="future_code"),
    )
    _make_task(network, "t", "fn", [])
    worker = Worker(network, "g", "p")
    worker.register("fn", lambda ctx: "done")
    worker._failed_attempts.record_failure("t")

    with caplog.at_level(logging.DEBUG, logger="durable_nats_sdk.worker"):
        await worker._execute_task("t", 0)

    assert _kinds(network) == ["task.acquire"]
    assert not _records(caplog, "already acquired")
    assert _records(caplog, "unrecognized reply")
    # The reply says nothing about the task, so the charged failures stay.
    assert "t" in worker._failed_attempts


async def test_fulfill_conflict_stops_without_retry_or_failure_report(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = FaultyNetwork("task.fulfill", ServerError(409, "task.fulfill", "conflict"))
    _make_task(network, "t", "fn", [])
    calls: list[int] = []
    worker = Worker(network, "g", "p")
    worker.register("fn", lambda ctx: calls.append(1) or "done")
    worker._failed_attempts.record_failure("t")

    with caplog.at_level(logging.DEBUG, logger="durable_nats_sdk.worker"):
        await worker._execute_task("t", 0)

    assert calls == [1]
    assert _kinds(network).count("task.fulfill") == 1
    assert "task.release" not in _kinds(network)
    assert network._promises["t"]["state"] == "pending"
    assert "t" not in worker._failed_attempts
    fencing = _records(caplog, "ownership lost")
    assert [record.getMessage() for record in fencing] == [_FENCING_MESSAGE]
    assert fencing[0].levelno == logging.WARNING
    assert not _records(caplog, "state=resolved")
    assert not [
        record
        for record in caplog.records
        if record.levelno >= logging.ERROR and "409" in record.getMessage()
    ]


async def test_settlement_is_sent_exactly_once() -> None:
    network = FaultyNetwork("task.fulfill", ServerError(409, "task.fulfill", "conflict"))
    _make_task(network, "t", "fn", [])
    worker = Worker(network, "g", "p")
    worker.register("fn", lambda ctx: "done")

    await worker._execute_task("t", 0)

    assert _kinds(network).count("task.fulfill") == 1
    assert "task.release" not in _kinds(network)


async def test_reject_conflict_leaves_the_promise_pending(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = FaultyNetwork("task.fulfill", ServerError(409, "task.fulfill", "conflict"))
    _make_task(network, "t", "fn", [])
    calls: list[int] = []

    def fail(ctx: Any) -> None:
        calls.append(1)
        raise RuntimeError("boom")

    worker = Worker(network, "g", "p")
    worker.register("fn", fail)

    with caplog.at_level(logging.DEBUG, logger="durable_nats_sdk.worker"):
        await worker._execute_task("t", 0)

    assert calls == [1]
    assert _kinds(network).count("task.fulfill") == 1
    assert "task.release" not in _kinds(network)
    assert network._promises["t"]["state"] == "pending"
    fencing = _records(caplog, "ownership lost")
    assert [record.getMessage() for record in fencing] == [_FENCING_MESSAGE]
    assert not [
        record
        for record in caplog.records
        if record.levelno >= logging.ERROR and "409" in record.getMessage()
    ]


async def test_release_conflict_is_sent_once_and_forgets_the_attempt() -> None:
    network = FaultyNetwork("task.release", ServerError(409, "task.release", "conflict"))
    _make_task(network, "t", "fn", [])
    calls: list[int] = []

    def fail(ctx: Any) -> None:
        calls.append(1)
        raise RuntimeError("boom")

    worker = Worker(network, "g", "p")
    worker.register(
        "fn",
        fail,
        retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False),
    )
    worker._failed_attempts.record_failure("t")

    await worker._execute_task("t", 0)

    assert calls == [1]
    assert _kinds(network).count("task.release") == 1
    assert "task.fulfill" not in _kinds(network)
    assert network._promises["t"]["state"] == "pending"
    assert "t" not in worker._failed_attempts


async def test_suspend_conflict_stops_without_release_or_fulfill() -> None:
    network = FaultyNetwork("task.suspend", ServerError(409, "task.suspend", "conflict"))
    _make_task(network, "t", "wf", [])

    def child(ctx: Any) -> int:
        return 1

    def wf(ctx: Any) -> Any:
        return (yield ctx.lfc.run("child"))

    worker = Worker(network, "g", "p")
    worker.register("wf", wf)
    worker.register("child", child)

    await asyncio.wait_for(worker._execute_task("t", 0), timeout=HANG_DEADLINE)

    assert _kinds(network).count("task.suspend") == 1
    assert "task.release" not in _kinds(network)
    assert "task.fulfill" not in _kinds(network)
    assert network._promises["t"]["state"] == "pending"
    assert network._tasks["t"]["state"] == "acquired"


async def test_release_conflict_reports_lost_ownership(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = FaultyNetwork("task.release", ServerError(409, "task.release", "conflict"))
    worker = Worker(network, "g", "p")
    ownership_lost = asyncio.Event()

    with caplog.at_level(logging.DEBUG, logger="durable_nats_sdk.worker"):
        await worker._release_task("t", 1, ownership_lost=ownership_lost)

    assert ownership_lost.is_set()
    assert [record.getMessage() for record in _records(caplog, "ownership lost")] == [
        "worker: task release refused, ownership lost task_id=t"
    ]
    assert not _records(caplog, "task.release failed")


async def _suspend_ownership_event(error: ServerError) -> asyncio.Event:
    network = FaultyNetwork("task.suspend", error)
    _make_task(network, "t", "wf", [])

    def child(ctx: Any) -> int:
        return 1

    def wf(ctx: Any) -> Any:
        return (yield ctx.lfc.run("child"))

    worker = Worker(network, "g", "p")
    worker.register("wf", wf)
    worker.register("child", child)
    seen: list[asyncio.Event] = []
    run_attempt = worker._execute_attempt

    async def capture(*args: Any, **kwargs: Any) -> None:
        seen.append(kwargs["ownership_lost"])
        await run_attempt(*args, **kwargs)

    worker._execute_attempt = capture  # type: ignore[method-assign]
    await asyncio.wait_for(worker._execute_task("t", 0), timeout=HANG_DEADLINE)

    assert _kinds(network).count("task.suspend") == 1
    assert "task.release" not in _kinds(network)
    assert "task.fulfill" not in _kinds(network)
    return seen[0]


async def test_suspend_conflict_marks_ownership_lost() -> None:
    event = await _suspend_ownership_event(
        ServerError(409, "task.suspend", "conflict")
    )

    assert event.is_set()


async def test_unknown_suspend_409_does_not_mark_ownership_lost() -> None:
    event = await _suspend_ownership_event(
        UnknownReplyError(409, "task.suspend", "future", code="future_code")
    )

    assert not event.is_set()


async def test_unknown_suspend_409_is_not_treated_as_a_known_conflict() -> None:
    network = FaultyNetwork(
        "task.suspend",
        UnknownReplyError(409, "task.suspend", "future", code="future_code"),
    )
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id="t",
        pid="p",
        lease=TaskLease("t", 1),
    )

    with pytest.raises(UnknownReplyError):
        await engine._suspend_on("child")

    with pytest.raises(SuspendRefusedError):
        await CoroutineEngine(
            network=FaultyNetwork(
                "task.suspend", ServerError(409, "task.suspend", "conflict")
            ),
            codec=JsonCodec(),
            registry={},
            task_id="t",
            pid="p",
            lease=TaskLease("t", 1),
        )._suspend_on("child")


async def test_heartbeat_conflict_stops_the_loop(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = FaultyNetwork("task.heartbeat", ServerError(409, "task.heartbeat", "conflict"))

    with caplog.at_level(logging.DEBUG, logger="durable_nats_sdk.worker"):
        heartbeat = asyncio.create_task(
            _heartbeat_loop(network, "p", "t", 1, ttl_ms=20)
        )
        await asyncio.wait_for(heartbeat, timeout=HANG_DEADLINE)

    assert _kinds(network).count("task.heartbeat") == 1
    fencing = _records(caplog, "ownership lost")
    assert [record.getMessage() for record in fencing] == [
        "worker: heartbeat refused, ownership lost task_id=t"
    ]
    assert fencing[0].levelno == logging.WARNING


async def test_unknown_409_is_not_treated_as_fencing(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = FaultyNetwork(
        "task.fulfill",
        UnknownReplyError(409, "task.fulfill", "future", code="future_code"),
    )
    _make_task(network, "t", "fn", [])
    calls: list[int] = []
    worker = Worker(network, "g", "p")
    worker.register("fn", lambda ctx: calls.append(1) or "done")

    with caplog.at_level(logging.DEBUG, logger="durable_nats_sdk.worker"):
        await worker._execute_task("t", 0)

    assert calls == [1]
    assert _kinds(network).count("task.fulfill") == 1
    assert "task.release" not in _kinds(network)
    assert network._promises["t"]["state"] == "pending"
    assert not _records(caplog, "ownership lost")
    assert _records(caplog, "unrecognized reply")


async def test_promise_settlement_409_stays_idempotent_success() -> None:
    network = FaultyNetwork("promise.settle", ServerError(409, "promise.settle", "conflict"))

    retained = await _settle_promise(network, JsonCodec(), "p", "resolved", None)

    assert retained is None
    assert _kinds(network) == ["promise.settle"]


async def test_settlement_conflict_stops_the_heartbeat_loop() -> None:
    network = FaultyNetwork("task.fulfill", ServerError(409, "task.fulfill", "conflict"))
    _make_task(network, "t", "fn", [])
    worker = Worker(network, "g", "p")
    ownership_lost = asyncio.Event()
    heartbeat = asyncio.create_task(
        _heartbeat_loop(
            network,
            "p",
            "t",
            1,
            ttl_ms=20,
            ownership_lost=ownership_lost,
        )
    )
    await asyncio.sleep(0.025)
    assert not heartbeat.done()

    settled = await worker._fulfill(
        "t",
        1,
        PromiseSettleData(id="t", state="resolved"),
        ownership_lost=ownership_lost,
    )

    assert settled is False
    await asyncio.sleep(0.05)
    assert heartbeat.done()
    sent = _kinds(network).count("task.heartbeat")
    await asyncio.sleep(0.05)
    assert _kinds(network).count("task.heartbeat") == sent
    heartbeat.cancel()
    try:
        await heartbeat
    except asyncio.CancelledError:
        pass
