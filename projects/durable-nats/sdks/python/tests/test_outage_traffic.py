"""Outage traffic bounds for the Python worker and for callers.

The measurements use an in-process network whose request and delivery
transports can be failed independently. Short, monkeypatched cadences keep
each window small while preserving the production bounds under test.
"""

from __future__ import annotations

import asyncio
import json
import logging
import random
import time
from collections import Counter
from typing import Any

import pytest

import durable_nats_sdk.worker as worker_module
from durable_nats_sdk import Client, ResultWaitTimeoutError
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import MalformedReplyError, ServerError, worker_subject
from durable_nats_sdk.worker import Worker

from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio


class _FakeClock:
    def __init__(self, now: float) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now


def _execute(task_id: str, version: int = 0) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


async def _wait_until(predicate, timeout: float = 3.0) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.002)

    await asyncio.wait_for(poll(), timeout)


async def _wait_for_ready(worker: Worker, timeout: float = 3.0) -> None:
    async def poll() -> None:
        while True:
            readiness = await worker.readiness()
            if readiness.healthy:
                return
            await asyncio.sleep(0.005)

    await asyncio.wait_for(poll(), timeout)


async def _start_worker(
    network: LocalNetwork, group: str, register=None, **kwargs: Any
) -> tuple[Worker, asyncio.Task[None]]:
    worker = Worker(network, group, "outage-worker", **kwargs)
    if register is not None:
        register(worker)
    if not worker._registry:
        worker.register("noop", lambda ctx: None)
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network._subs.get(worker_subject(group))))
    return worker, task


async def _cancel(task: asyncio.Task[Any]) -> None:
    if not task.done():
        task.cancel()
    await asyncio.gather(task, return_exceptions=True)


def _spacings(values: list[float]) -> list[float]:
    return [round(b - a, 4) for a, b in zip(values, values[1:])]


def _pending_tasks() -> int:
    current = asyncio.current_task()
    return len(
        [
            task
            for task in asyncio.all_tasks()
            if task is not current and not task.done()
        ]
    )


def _active_subscriptions(network: LocalNetwork) -> int:
    return sum(
        1
        for subs in network._subs.values()
        for sub in subs
        if not getattr(sub, "_closed", False)
    )


def _active_sub(network: LocalNetwork, group: str) -> Any:
    return next(
        sub
        for sub in network._subs[worker_subject(group)]
        if not getattr(sub, "_closed", False)
    )


def _emit(scenario: str, payload: dict[str, Any]) -> None:
    print(
        "OUTAGE_MEASURE "
        + json.dumps({"scenario": scenario, **payload}, sort_keys=True)
    )


def _messages(caplog: pytest.LogCaptureFixture, text: str) -> list[str]:
    return [record.getMessage() for record in caplog.records if text in record.getMessage()]


def _warning_messages(caplog: pytest.LogCaptureFixture, text: str) -> list[str]:
    return [
        record.getMessage()
        for record in caplog.records
        if record.levelno >= logging.WARNING and text in record.getMessage()
    ]


class RecordingNetwork(LocalNetwork):
    """LocalNetwork with independent request and delivery failures."""

    def __init__(self) -> None:
        super().__init__()
        self.requests: list[tuple[str, str, float]] = []
        self.request_down = False
        self.drop_kinds: set[str] = set()
        self.subscribe_attempts: list[float] = []
        self.fail_subscribe = False
        self._delivery_state = "connected"

    @property
    def delivery_state(self) -> str:
        return self._delivery_state

    def set_delivery_state(self, state: str) -> None:
        self._delivery_state = state
        for callback in tuple(self._connection_listeners):
            callback(state)

    async def send(self, envelope: Any) -> Any:
        task_id = ""
        if isinstance(envelope.data, dict):
            task_id = str(envelope.data.get("id", ""))
            tasks = envelope.data.get("tasks")
            if not task_id and isinstance(tasks, list) and tasks:
                task_id = str(tasks[0].get("id", ""))
        self.requests.append((envelope.kind, task_id, time.monotonic()))
        if self.request_down or envelope.kind in self.drop_kinds:
            raise TimeoutError("request transport unavailable")
        return await super().send(envelope)

    async def subscribe(self, subject: str, queue_group: str | None = None):
        self.subscribe_attempts.append(time.monotonic())
        if self.fail_subscribe:
            raise ConnectionError("delivery transport unavailable")
        return await super().subscribe(subject, queue_group)

    def counts(self) -> Counter[str]:
        return Counter(kind for kind, _task_id, _at in self.requests)

    def times(self, kind: str, task_id: str | None = None) -> list[float]:
        return [
            at
            for k, recorded_id, at in self.requests
            if k == kind and (task_id is None or recorded_id == task_id)
        ]


class NotificationDownNetwork(RecordingNetwork):
    """Request transport works; only the push subscription fails."""

    async def subscribe(self, subject: str, queue_group: str | None = None):
        if subject.startswith("_INBOX."):
            raise ConnectionError("notification transport unavailable")
        return await super().subscribe(subject, queue_group)


class ClosedNotificationNetwork(RecordingNetwork):
    """The push subscription opens and then ends immediately."""

    async def subscribe(self, subject: str, queue_group: str | None = None):
        sub = await super().subscribe(subject, queue_group)
        if subject.startswith("_INBOX."):
            sub._closed = True
        return sub


@pytest.mark.parametrize(
    ("error", "reason"),
    [
        (TimeoutError("secret"), "timeout"),
        (ConnectionRefusedError("secret"), "connection_refused"),
        (ConnectionError("secret"), "connection_error"),
        (ServerError(503, "promise.get", {"token": "secret"}), "status_503"),
        (ServerError(500, "promise.get", {"token": "secret"}), "status_5xx"),
        (MalformedReplyError("secret"), "malformed_reply"),
        (RuntimeError("http://user:pass@example.test"), "other"),
    ],
)
async def test_failure_reason_vocabulary(
    error: BaseException, reason: str
) -> None:
    assert worker_module._failure_reason(error) == reason
    assert reason in {
        "timeout",
        "connection_refused",
        "connection_error",
        "disconnected",
        "subscription_ended",
        "status_503",
        "status_5xx",
        "malformed_reply",
        "other",
    }


async def test_next_request_action_vocabulary() -> None:
    assert (
        worker_module._next_request_action("engine.info")
        == "retry on the next readiness check"
    )
    assert (
        worker_module._next_request_action("task.heartbeat")
        == "keep lease renewal on the TTL cadence"
    )
    assert (
        worker_module._next_request_action("task.fulfill")
        == "leave the task for lease expiry and redelivery"
    )
    assert (
        worker_module._next_request_action("promise.get")
        == "retry on the next request"
    )


async def test_startup_disconnect_does_not_log_delivery_outage(
    caplog: pytest.LogCaptureFixture,
) -> None:
    worker = Worker(RecordingNetwork(), "outage-startup-disconnect", "pid")
    caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
    worker._on_connection_state("disconnected")
    assert worker._delivery_lost is True
    assert worker._delivery_outage is None
    assert _messages(caplog, "delivery transport unavailable") == []


async def test_delivery_outage_recovers_on_connection_callback(
    caplog: pytest.LogCaptureFixture,
) -> None:
    worker = Worker(RecordingNetwork(), "outage-connected-callback", "pid")
    worker._has_subscribed_once = True
    worker._subscription_active = True
    worker._resubscribe_attempt = 3
    caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
    worker._on_connection_state("disconnected")
    worker._on_connection_state("connected")
    assert worker._delivery_outage is None
    assert worker._resubscribe_attempt == 0
    summary = _messages(caplog, "delivery transport restored")
    assert len(summary) == 1
    assert "failures=subscribe:3" in summary[0]


async def test_acquire_transport_failure_is_debug_only(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = RecordingNetwork()
    worker, start_task = await _start_worker(network, "outage-acquire")
    try:
        await _wait_for_ready(worker)
        _make_task(network, "acquire-task", "work", [])
        network.drop_kinds = {"task.acquire"}
        caplog.clear()
        caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
        await network._subs[worker_subject("outage-acquire")][0].push(
            _execute("acquire-task")
        )
        await _wait_until(lambda: worker._request_outage is not None)
        await _wait_until(lambda: not worker._active_tasks)
        starts = _messages(caplog, "worker: request transport unavailable")
        assert len(starts) == 1
        assert "operation=task.acquire" in starts[0]
        assert "next=leave the task for lease expiry and redelivery" in starts[0]
        assert not _warning_messages(caplog, "acquire failed task_id=")
        assert _messages(caplog, "acquire failed task_id=acquire-task")
        assert worker.retry_attempt("acquire-task") == 0
    finally:
        await _cancel(start_task)


async def test_promise_get_transport_failure_is_debug_only(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = RecordingNetwork()
    worker, start_task = await _start_worker(network, "outage-promise-get")
    try:
        await _wait_for_ready(worker)
        _make_task(network, "get-task", "work", [])
        network.drop_kinds = {"promise.get", "task.release"}
        caplog.clear()
        caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
        await network._subs[worker_subject("outage-promise-get")][0].push(
            _execute("get-task")
        )
        await _wait_until(lambda: worker._request_outage is not None)
        starts = _messages(caplog, "worker: request transport unavailable")
        assert len(starts) == 1
        assert "operation=promise.get" in starts[0]
        assert not _warning_messages(caplog, "promise.get failed, releasing")
        assert _messages(caplog, "promise.get failed, releasing task task_id=")
        assert worker.retry_attempt("get-task") == 0
    finally:
        network.drop_kinds = set()
        await _cancel(start_task)


async def test_unhandled_transport_failure_is_debug_only(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = RecordingNetwork()
    worker, start_task = await _start_worker(network, "outage-unhandled")

    async def fail(*args: Any, **kwargs: Any) -> None:
        raise TimeoutError("request transport unavailable")

    monkeypatch.setattr(worker, "_execute_task", fail)
    try:
        caplog.clear()
        caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
        await network._subs[worker_subject("outage-unhandled")][0].push(
            _execute("unhandled-task")
        )
        await _wait_until(
            lambda: bool(_messages(caplog, "transport failure executing task_id="))
        )
        await _wait_until(lambda: not worker._active_tasks)
        assert not [
            record
            for record in caplog.records
            if record.levelno >= logging.WARNING
            and "unhandled error executing" in record.getMessage()
        ]
    finally:
        await _cancel(start_task)
async def test_request_outage_probes_are_bounded_and_jittered(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.05)
    state = random.getstate()
    measurements: list[dict[str, Any]] = []
    try:
        for seed in (1, 2, 3):
            random.seed(seed)
            network = RecordingNetwork()
            worker, start_task = await _start_worker(
                network, f"outage-probe-{seed}"
            )
            try:
                await _wait_for_ready(worker)
                network.request_down = True
                network.requests.clear()
                baseline_tasks = _pending_tasks()
                caplog.clear()
                caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
                for _ in range(30):
                    await worker.readiness()
                    await asyncio.sleep(0.01)
                probes = network.times("engine.info")
                spacings = _spacings(probes)
                measurements.append(
                    {
                        "seed": seed,
                        "probes": len(probes),
                        "spacings": spacings,
                        "logs": dict(
                            Counter(
                                record.levelname.lower()
                                for record in caplog.records
                            )
                        ),
                        "outstanding": {
                            "pending_tasks": _pending_tasks() - baseline_tasks,
                            "active_tasks": len(worker._active_tasks),
                            "queued_tasks": len(worker._queued_tasks),
                        },
                    }
                )
                assert len(probes) <= 30
                assert all(spacing >= 0.045 for spacing in spacings)
                assert len(_messages(caplog, "request transport unavailable")) == 1
                assert _pending_tasks() == baseline_tasks
                assert worker._active_tasks == set()
                assert worker._queued_tasks == set()
            finally:
                await _cancel(start_task)
    finally:
        random.setstate(state)

    all_spacings = [
        spacing for measurement in measurements for spacing in measurement["spacings"]
    ]
    assert max(all_spacings) - min(all_spacings) >= 0.005
    _emit("request_down_idle", {"measurements": measurements})


async def test_probe_jitter_spans_its_bounds_across_seeds() -> None:
    state = random.getstate()
    try:
        for seed in (1, 2, 3):
            random.seed(seed)
            delays = [worker_module._probe_delay(0.05) for _ in range(40)]
            assert all(0.05 <= delay <= 0.1 for delay in delays)
            assert max(delays) - min(delays) >= 0.02
    finally:
        random.setstate(state)


async def test_request_outage_start_summary_and_reset(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.0)
    network = RecordingNetwork()
    clock = _FakeClock(time.monotonic())
    worker, start_task = await _start_worker(network, "outage-reset")
    worker._clock = clock
    try:
        await _wait_for_ready(worker)
        caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")

        network.request_down = True
        clock.now += 1.0
        await worker.readiness()
        clock.now += 1.0
        await worker.readiness()
        assert len(_messages(caplog, "request transport unavailable")) == 1

        network.request_down = False
        clock.now += 3.0
        await worker.readiness()
        summary = _messages(caplog, "request transport restored")
        assert len(summary) == 1
        assert "duration_ms=4000" in summary[0]
        assert "failures=engine.info:2" in summary[0]
        assert worker._request_outage is None

        caplog.clear()
        network.request_down = True
        clock.now += 1.0
        await worker.readiness()
        network.request_down = False
        clock.now += 1.0
        await worker.readiness()
        second = _messages(caplog, "request transport restored")
        assert len(second) == 1
        assert "duration_ms=1000" in second[0]
        assert "failures=engine.info:1" in second[0]
        assert len(_messages(caplog, "request transport unavailable")) == 1
    finally:
        await _cancel(start_task)


async def test_successful_probe_marks_request_transport_available() -> None:
    from tests.test_engine_discovery import _Network, _start_until_subscribed

    network = _Network()
    worker = Worker(network, "outage-probe-success", "pid")
    task = await _start_until_subscribed(worker, network)
    try:
        await _wait_until(lambda: worker._subscription_active)
        await _wait_for_ready(worker)
        assert worker._request_available is True
        assert worker._engine_answered is True
    finally:
        await _cancel(task)


async def test_success_without_outage_does_not_log_recovery(
    caplog: pytest.LogCaptureFixture,
) -> None:
    worker = Worker(RecordingNetwork(), "outage-no-recovery", "pid")
    caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
    worker._record_request_success()
    assert _messages(caplog, "request transport restored") == []


async def test_outage_operation_and_reason_vocabularies_are_bounded(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = RecordingNetwork()
    clock = _FakeClock(time.monotonic())
    worker = Worker(network, "outage-vocabulary", "pid")
    worker._clock = clock
    caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")

    for index in range(500):
        worker._record_request_failure(
            TimeoutError("secret-token"), operation=f"custom.{index}"
        )
    assert set(worker._request_outage.failures) == {"other"}
    assert worker._request_outage.failures["other"] == 500

    worker._record_request_failure(
        ServerError(503, "promise.get", {"token": "secret-token"}),
        operation="promise.get",
    )
    worker._record_request_failure(
        RuntimeError("http://user:pass@example.test"), operation="promise.get"
    )
    clock.now += 2.0
    worker._record_request_success()

    messages = _messages(caplog, "request transport")
    assert len(messages) == 2
    assert "reason=timeout" in messages[0]
    assert "duration_ms=2000" in messages[1]
    assert "failures=other:500,promise.get:1" in messages[1]
    assert worker_module._failure_reason(
        ServerError(503, "promise.get", {"token": "secret-token"})
    ) == "status_503"
    assert worker_module._failure_reason(
        RuntimeError("http://user:pass@example.test")
    ) == "other"
    for text in ("secret-token", "user:pass", "example.test", "custom.0"):
        assert all(text not in message for message in messages)


async def _measure_inflight(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    *,
    settle: int,
    step: int,
    window: float,
) -> dict[str, Any]:
    monkeypatch.setattr(worker_module, "_TASK_TTL_MS", 100)
    network = RecordingNetwork()
    gates: dict[str, asyncio.Event] = {}
    for index in range(settle):
        gates[f"settle-{index}"] = asyncio.Event()
    for index in range(step):
        gates[f"step-{index}"] = asyncio.Event()
    entered: list[str] = []

    def register(worker: Worker) -> None:
        for task_id, gate in gates.items():
            if task_id.startswith("settle"):

                async def settle_fn(
                    ctx: Context, gate: asyncio.Event = gate
                ) -> str:
                    entered.append(ctx.corr_id)
                    await gate.wait()
                    return "done"

                worker.register(task_id, settle_fn)
                continue

            async def child(
                ctx: Context, gate: asyncio.Event = gate
            ) -> str:
                entered.append(ctx.corr_id.split("/")[0])
                await gate.wait()
                return "child-done"

            def step_fn(ctx: Context, child: Any = child) -> Any:
                result = yield ctx.lfi.run(child)
                return result

            worker.register(task_id, step_fn)
            worker.register(f"{task_id}-child", child)

    group = f"outage-inflight-{settle}-{step}"
    worker, start_task = await _start_worker(network, group, register)
    clock = _FakeClock(time.monotonic())
    worker._clock = clock
    baseline_tasks = _pending_tasks()
    try:
        await _wait_for_ready(worker)
        for task_id in gates:
            _make_task(network, task_id, task_id, [])
            await network._subs[worker_subject(group)][0].push(_execute(task_id))
        await _wait_until(lambda: len(entered) >= len(gates))

        network.request_down = True
        network.requests.clear()
        caplog.clear()
        caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
        clock.now += 1.0
        await asyncio.sleep(window)
        for gate in gates.values():
            gate.set()
        await _wait_until(lambda: not worker._active_tasks)

        counts = network.counts()
        heartbeat_spacings = {
            task_id: _spacings(network.times("task.heartbeat", task_id))
            for task_id in gates
        }
        logs = Counter(
            record.levelname.lower() for record in caplog.records
        )
        assert counts["task.heartbeat"] >= len(gates)
        for spacings in heartbeat_spacings.values():
            assert spacings
            assert all(spacing >= 0.04 for spacing in spacings)
        for task_id in gates:
            assert worker.retry_attempt(task_id) == 0
        assert logs["warning"] == 1
        assert logs["error"] == 0
        assert worker._held_deliveries == set()
        assert worker._queued_tasks == set()
        assert _pending_tasks() == baseline_tasks

        network.request_down = False
        clock.now += 2.0
        await worker._network.send(
            _make_envelope("promise.get", {"id": next(iter(gates))})
        )
        summary = _messages(caplog, "request transport restored")
        assert len(summary) == 1
        assert "duration_ms=2000" in summary[0]

        _emit(
            f"request_down_inflight_{settle + step}",
            {
                "requests": dict(counts),
                "heartbeat_spacings": heartbeat_spacings,
                "logs": dict(logs),
                "summary": summary[0],
                "outstanding": {
                    "pending_tasks": _pending_tasks(),
                    "held_deliveries": len(worker._held_deliveries),
                },
            },
        )
        return {
            "counts": counts,
            "heartbeat_spacings": heartbeat_spacings,
            "summary": summary[0],
        }
    finally:
        for gate in gates.values():
            gate.set()
        await _cancel(start_task)


async def test_inflight_request_outage_settle(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    result = await _measure_inflight(
        monkeypatch, caplog, settle=1, step=0, window=0.35
    )
    assert result["counts"]["task.fulfill"] == 1
    assert result["counts"]["task.release"] == 1


async def test_inflight_request_outage_step(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    result = await _measure_inflight(
        monkeypatch, caplog, settle=0, step=1, window=0.35
    )
    assert result["counts"]["task.release"] == 1
    assert result["counts"]["task.fulfill"] == 0
    assert result["counts"]["promise.settle"] == 2


async def test_inflight_request_outage_twenty_mixed(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    result = await _measure_inflight(
        monkeypatch, caplog, settle=10, step=10, window=0.35
    )
    assert result["counts"]["task.fulfill"] == 10
    assert result["counts"]["task.release"] == 20
    assert result["counts"]["promise.settle"] == 20


async def test_delivery_outage_backoff_is_bounded_and_jittered(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(worker_module, "_RESUBSCRIBE_DELAY_SECS", 0.05)
    monkeypatch.setattr(worker_module, "_RESUBSCRIBE_MAX_DELAY_SECS", 0.2)
    state = random.getstate()
    measurements: list[dict[str, Any]] = []
    try:
        for seed in (1, 2, 3):
            random.seed(seed)
            network = RecordingNetwork()
            worker, start_task = await _start_worker(
                network, f"outage-delivery-{seed}"
            )
            try:
                await _wait_for_ready(worker)
                network.requests.clear()
                network.fail_subscribe = True
                network.subscribe_attempts.clear()
                baseline_tasks = _pending_tasks()
                caplog.clear()
                caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")
                for sub in network._subs.get(
                    worker_subject(f"outage-delivery-{seed}"), []
                ):
                    sub._closed = True
                await asyncio.sleep(0.55)
                attempts = network.subscribe_attempts
                spacings = _spacings(attempts)
                measurements.append(
                    {
                        "seed": seed,
                        "attempts": len(attempts),
                        "spacings": spacings,
                        "requests": dict(network.counts()),
                        "logs": dict(
                            Counter(
                                record.levelname.lower()
                                for record in caplog.records
                            )
                        ),
                        "outstanding": {
                            "pending_tasks": _pending_tasks() - baseline_tasks,
                            "unsubscribe_tasks": len(
                                worker._unsubscribe_tasks
                            ),
                        },
                    }
                )
                assert 1 <= len(attempts) <= 12
                assert all(spacing >= 0.045 for spacing in spacings)
                assert all(spacing <= 0.3 for spacing in spacings)
                assert network.counts() == Counter()
                assert (
                    len(_messages(caplog, "delivery transport unavailable")) == 1
                )
                assert worker._resubscribe_attempt >= 1
                assert _pending_tasks() == baseline_tasks
                assert worker._unsubscribe_tasks == set()
                assert not [
                    record
                    for record in caplog.records
                    if "worker subscribing" in record.getMessage()
                    and record.levelno >= logging.INFO
                ]

                network.fail_subscribe = False
                await _wait_for_ready(worker, timeout=3.0)
                summary = _messages(caplog, "delivery transport restored")
                assert len(summary) == 1
                assert "failures=subscribe:" in summary[0]
                assert "duration_ms=" in summary[0]
                assert worker._delivery_outage is None
                assert worker._resubscribe_attempt == 0
            finally:
                await _cancel(start_task)
    finally:
        random.setstate(state)

    all_spacings = [
        spacing for measurement in measurements for spacing in measurement["spacings"]
    ]
    assert max(all_spacings) - min(all_spacings) >= 0.01
    _emit("delivery_down", {"measurements": measurements})


async def test_resubscribe_jitter_spans_its_bounds_across_seeds(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(worker_module, "_RESUBSCRIBE_DELAY_SECS", 0.05)
    monkeypatch.setattr(worker_module, "_RESUBSCRIBE_MAX_DELAY_SECS", 0.2)
    worker = Worker(RecordingNetwork(), "outage-resubscribe-jitter", "pid")
    worker._resubscribe_attempt = 1
    state = random.getstate()
    try:
        for seed in (1, 2, 3):
            random.seed(seed)
            delays = [worker._resubscribe_delay() for _ in range(40)]
            assert all(0.05 <= delay <= 0.1 for delay in delays)
            assert max(delays) - min(delays) >= 0.02
        worker._resubscribe_attempt = 20
        assert all(
            0.1 <= worker._resubscribe_delay() <= 0.2 for _ in range(40)
        )
    finally:
        random.setstate(state)


async def test_both_transports_recover_and_worker_serves_new_work(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    monkeypatch.setattr(worker_module, "_RESUBSCRIBE_DELAY_SECS", 0.02)
    monkeypatch.setattr(worker_module, "_RESUBSCRIBE_MAX_DELAY_SECS", 0.1)
    monkeypatch.setattr(worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.0)
    monkeypatch.setattr(worker_module, "_TASK_TTL_MS", 500)
    network = RecordingNetwork()
    clock = _FakeClock(time.monotonic())
    group = "outage-both"
    entered = asyncio.Event()
    release = asyncio.Event()

    def register(worker: Worker) -> None:
        async def hold(ctx: Context) -> str:
            entered.set()
            await release.wait()
            return "held"

        worker.register("hold", hold)
        worker.register("work", lambda ctx, value: value * 2)

    worker, start_task = await _start_worker(network, group, register)
    worker._clock = clock
    baseline_tasks = _pending_tasks()
    try:
        await _wait_for_ready(worker)
        network.requests.clear()
        caplog.clear()
        caplog.set_level(logging.DEBUG, logger="durable_nats_sdk.worker")

        _make_task(network, "held-task", "hold", [])
        await network._subs[worker_subject(group)][0].push(_execute("held-task"))
        await asyncio.wait_for(entered.wait(), 1.0)
        network.requests.clear()
        caplog.clear()

        network.request_down = True
        network.fail_subscribe = True
        for sub in network._subs.get(worker_subject(group), []):
            sub._closed = True
        await asyncio.sleep(0.15)
        await asyncio.sleep(0.15)

        assert len(_messages(caplog, "request transport unavailable")) == 1
        assert len(_messages(caplog, "delivery transport unavailable")) == 1
        outage_requests = dict(network.counts())
        outage_subscribe_attempts = len(network.subscribe_attempts)
        outage_logs = dict(
            Counter(record.levelname.lower() for record in caplog.records)
        )

        network.request_down = False
        network.fail_subscribe = False
        await _wait_for_ready(worker, timeout=3.0)
        await worker.readiness()
        assert len(_messages(caplog, "request transport restored")) == 1
        assert len(_messages(caplog, "delivery transport restored")) == 1
        _emit(
            "both_down",
            {
                "requests": outage_requests,
                "subscribe_attempts": outage_subscribe_attempts,
                "logs": outage_logs,
                "outstanding": {
                    "pending_tasks": _pending_tasks() - baseline_tasks,
                    "active_tasks": len(worker._active_tasks),
                    "held_deliveries": len(worker._held_deliveries),
                },
            },
        )

        release.set()
        await _wait_until(
            lambda: network._promises["held-task"]["state"] == "resolved"
        )

        _make_task(network, "after-outage", "work", [21])
        await _active_sub(network, group).push(_execute("after-outage"))
        await _wait_until(
            lambda: network._promises["after-outage"]["state"] == "resolved"
        )
        assert _pending_tasks() == baseline_tasks
        assert worker._request_outage is None
        assert worker._delivery_outage is None
    finally:
        await _cancel(start_task)


async def test_bounded_wait_raises_a_rejection_before_the_deadline() -> None:
    async with Client.local(group="outage-rejected") as client:
        await client.promises.create("rejected-run")
        handle = client.promises.handle("rejected-run")

        async def _reject_soon() -> None:
            await asyncio.sleep(0.05)
            await client.promises.reject("rejected-run", reason="declined")

        reject_task = asyncio.create_task(_reject_soon())
        started = time.monotonic()
        with pytest.raises(ValueError, match="promise rejected") as caught:
            await handle.result(timeout=5.0)
        await reject_task

    assert not isinstance(caught.value, ResultWaitTimeoutError)
    assert time.monotonic() - started < 2.0


async def test_caller_wait_deadline_leaves_run_and_resources_untouched() -> None:
    network = RecordingNetwork()
    client = Client(network, "outage-caller", "pid")
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "pending-run",
                "timeoutAt": int(time.time() * 1000) + 60_000,
                "param": {},
                "tags": {"workflow:external": "true"},
            },
        )
    )
    handle = client.promises.handle("pending-run")
    baseline_tasks = _pending_tasks()

    network.request_down = True
    network.requests.clear()
    started = time.monotonic()
    with pytest.raises(ResultWaitTimeoutError) as caught:
        await handle.result(timeout=0.25)
    elapsed = time.monotonic() - started

    assert elapsed >= 0.2
    assert elapsed < 2.0
    assert isinstance(caught.value.first_error, TimeoutError)
    assert caught.value.promise_id == "pending-run"
    assert network._promises["pending-run"]["state"] == "pending"
    assert set(network.counts()) <= {"promise.get", "promise.register_listener"}
    assert network.counts()["promise.get"] >= 2
    assert _pending_tasks() == baseline_tasks
    assert _active_subscriptions(network) == 0
    _emit(
        "caller_wait_request_down",
        {
            "elapsed": round(elapsed, 4),
            "error": type(caught.value).__name__,
            "first_error": type(caught.value.first_error).__name__,
            "requests": dict(network.counts()),
            "outstanding": {
                "pending_tasks": _pending_tasks() - baseline_tasks,
                "active_subscriptions": _active_subscriptions(network),
            },
        },
    )

    network.request_down = False
    await client.promises.resolve("pending-run", value=42)
    assert await handle.result(timeout=1.0) == 42
    assert _pending_tasks() == baseline_tasks
    assert _active_subscriptions(network) == 0
    await client.close()


async def test_caller_wait_with_notification_path_down_uses_polling() -> None:
    network = NotificationDownNetwork()
    client = Client(network, "outage-notification", "pid")
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "notification-run",
                "timeoutAt": int(time.time() * 1000) + 60_000,
                "param": {},
                "tags": {},
            },
        )
    )
    handle = client.promises.handle("notification-run")
    baseline_tasks = _pending_tasks()

    async def resolve_later() -> None:
        await asyncio.sleep(0.1)
        await client.promises.resolve("notification-run", value="polled")

    resolver = asyncio.create_task(resolve_later())
    assert await handle.result(timeout=2.0) == "polled"
    await resolver
    assert _pending_tasks() == baseline_tasks
    assert _active_subscriptions(network) == 0
    await client.close()


async def test_caller_wait_with_closed_notification_subscription_uses_polling() -> None:
    network = ClosedNotificationNetwork()
    client = Client(network, "outage-notification-closed", "pid")
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "closed-notification-run",
                "timeoutAt": int(time.time() * 1000) + 60_000,
                "param": {},
                "tags": {},
            },
        )
    )
    handle = client.promises.handle("closed-notification-run")

    async def resolve_later() -> None:
        await asyncio.sleep(0.1)
        await client.promises.resolve("closed-notification-run", value="polled")

    resolver = asyncio.create_task(resolve_later())
    assert await handle.result(timeout=2.0) == "polled"
    await resolver
    assert _active_subscriptions(network) == 0
    await client.close()


async def test_caller_wait_zero_deadline_leaves_run_pending() -> None:
    network = RecordingNetwork()
    client = Client(network, "outage-zero-deadline", "pid")
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "zero-run",
                "timeoutAt": int(time.time() * 1000) + 60_000,
                "param": {},
                "tags": {},
            },
        )
    )
    handle = client.promises.handle("zero-run")
    with pytest.raises(ResultWaitTimeoutError):
        await handle.result(timeout=0)
    assert network._promises["zero-run"]["state"] == "pending"
    assert _active_subscriptions(network) == 0
    await client.close()


async def test_listener_addresses_are_stable_and_waits_leave_no_residue() -> None:
    network = RecordingNetwork()
    client = Client(network, "outage-listener", "pid")
    other_client = Client(network, "outage-listener", "pid")
    assert client.promises._listener_inbox("run-a") == client.promises._listener_inbox(
        "run-a"
    )
    assert client.promises._listener_inbox("run-a") != client.promises._listener_inbox(
        "run-b"
    )
    assert client.promises._listener_inbox("run-a") != other_client.promises._listener_inbox(
        "run-a"
    )

    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "pending-run",
                "timeoutAt": int(time.time() * 1000) + 60_000,
                "param": {},
                "tags": {"workflow:external": "true"},
            },
        )
    )
    handle = client.promises.handle("pending-run", reregister_interval=0.001)
    baseline_tasks = _pending_tasks()
    max_growth = 0
    for _ in range(1000):
        with pytest.raises(ResultWaitTimeoutError):
            await handle.result(timeout=0.002)
        max_growth = max(max_growth, _pending_tasks() - baseline_tasks)

    assert len(network._listeners["pending-run"]) == 1
    assert _active_subscriptions(network) == 0
    assert max_growth == 0
    _emit(
        "caller_wait_repeated",
        {
            "waits": 1000,
            "distinct_listener_addresses": len(network._listeners["pending-run"]),
            "max_pending_task_growth": max_growth,
            "active_subscriptions": _active_subscriptions(network),
        },
    )
    await client.close()


async def test_caller_wait_without_deadline_keeps_existing_error_behavior() -> None:
    network = RecordingNetwork()
    client = Client(network, "outage-caller-existing", "pid")
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "existing-run",
                "timeoutAt": int(time.time() * 1000) + 60_000,
                "param": {},
                "tags": {},
            },
        )
    )
    handle = client.promises.handle("existing-run")
    network.request_down = True
    with pytest.raises(TimeoutError) as caught:
        await handle.result()
    assert not isinstance(caught.value, ResultWaitTimeoutError)
    await client.close()


@pytest.mark.parametrize("timeout", [-1.0, float("inf"), float("nan"), True])
async def test_result_timeout_validation(timeout: float) -> None:
    network = RecordingNetwork()
    client = Client(network, "outage-timeout-validation", "pid")
    handle = client.promises.handle("missing")
    with pytest.raises(ValueError, match="finite non-negative"):
        await handle.result(timeout=timeout)
    await client.close()
