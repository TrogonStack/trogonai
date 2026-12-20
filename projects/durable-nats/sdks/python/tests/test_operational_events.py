"""Worker operational events, observer isolation, and their bounds."""

from __future__ import annotations

import asyncio
import copy
import gc
import json
import threading
import time

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _promise_create,
    _settle_promise,
)
from durable_nats_sdk.errors import NondeterminismError
from durable_nats_sdk.events import (
    DEFAULT_EVENT_QUEUE_CAPACITY,
    DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS,
    SUSPENSION_TRACKING_CAPACITY,
    EventDispatcher,
    HandlerAdmitted,
    HandlerFinished,
    HandlerOutcome,
    OperationalEvent,
    OperationalEventStats,
    OwnershipLost,
    OwnershipLossReason,
    ReplayPerformed,
    ReplayTracker,
    SuspensionTracker,
    WaitLatency,
)
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import Network, ServerError, UnknownReplyError
from durable_nats_sdk.retry import ExponentialRetry
from durable_nats_sdk.wire import Value
from durable_nats_sdk.worker import Worker
from tests._timeouts import HANG_DEADLINE
from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()
WAIT_ID = "order-1/approval"


async def _wait_until(predicate, timeout: float = HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.005)

    await asyncio.wait_for(poll(), timeout)


class _Collector:
    def __init__(self) -> None:
        self._events: list[OperationalEvent] = []
        self._lock = threading.Lock()

    def __call__(self, event: OperationalEvent) -> None:
        with self._lock:
            self._events.append(event)

    def snapshot(self) -> list[OperationalEvent]:
        with self._lock:
            return list(self._events)


class _RecordingNetwork(Network):
    def __init__(self, inner: LocalNetwork, failures=None) -> None:
        self._inner = inner
        self.requests: list[tuple[str, object]] = []
        self.heartbeats = 0
        self._failures = failures or {}

    async def send(self, envelope):
        failure = self._failures.get(envelope.kind)
        if failure is not None:
            raise failure
        self.requests.append((envelope.kind, copy.deepcopy(envelope.data)))
        if envelope.kind == "task.heartbeat":
            self.heartbeats += 1
        return await self._inner.send(envelope)

    async def subscribe(self, subject: str, queue_group: str | None = None):
        return await self._inner.subscribe(subject, queue_group)

    async def close(self) -> None:
        await self._inner.close()

    @property
    def delivery_state(self) -> str | None:
        return getattr(self._inner, "delivery_state", None)

    def add_connection_listener(self, callback) -> None:
        add = getattr(self._inner, "add_connection_listener", None)
        if add is not None:
            add(callback)


def _execute(task_id: str, version: int) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


def _direct_worker(network, group: str, observer) -> Worker:
    worker = Worker(network, group, "pid", event_observer=observer)
    worker._start_event_dispatcher()
    return worker


async def _start_direct(network, group: str, observer, fn, *, retry=None):
    worker = _direct_worker(network, group, observer)
    worker.register("fn", fn, retry=retry)
    return worker


def _step(ctx: Context) -> int:
    return 1


def _one_step(ctx: Context):
    return (yield ctx.step(_step)) + 1


async def test_event_inventory_is_bounded() -> None:
    events = (
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.COMPLETED),
        ReplayPerformed(0, True),
        WaitLatency(0),
        OwnershipLost(OwnershipLossReason.FENCING_CONFLICT),
    )
    assert [event.name for event in events] == [
        "handler_admitted",
        "handler_finished",
        "replay_performed",
        "wait_latency",
        "ownership_lost",
    ]
    assert [event.unit for event in events] == [
        "count",
        "count",
        "count",
        "ms",
        "count",
    ]
    assert set(HandlerOutcome) == {
        HandlerOutcome.COMPLETED,
        HandlerOutcome.FAILED,
        HandlerOutcome.SUSPENDED,
        HandlerOutcome.RELEASED,
        HandlerOutcome.LOST_OWNERSHIP,
        HandlerOutcome.ABANDONED,
    }
    assert set(OwnershipLossReason) == {OwnershipLossReason.FENCING_CONFLICT}
    assert HandlerAdmitted().fields() == ()
    assert HandlerFinished(HandlerOutcome.FAILED).fields() == (("outcome", "failed"),)
    assert ReplayPerformed(2, False).fields() == (
        ("replayed_steps", "2"),
        ("matched", "false"),
    )
    assert WaitLatency(7).fields() == (("wait_ms", "7"),)
    assert OwnershipLost(OwnershipLossReason.FENCING_CONFLICT).fields() == (
        ("reason", "fencing_conflict"),
    )


async def test_handler_completed_event() -> None:
    network = LocalNetwork()
    _make_task(network, "task-completed", "fn", [])
    collector = _Collector()
    worker = await _start_direct(network, "events-completed", collector, lambda ctx: 42)

    await worker._execute_task("task-completed", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.COMPLETED),
    ]
    await worker.stop()


async def test_handler_failed_event() -> None:
    network = LocalNetwork()
    _make_task(network, "task-failed", "fn", [])
    collector = _Collector()

    def fail(ctx: Context) -> None:
        raise RuntimeError("boom")

    worker = await _start_direct(network, "events-failed", collector, fail)

    await worker._execute_task("task-failed", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.FAILED),
    ]
    await worker.stop()


async def test_handler_released_event() -> None:
    network = LocalNetwork()
    _make_task(network, "task-released", "fn", [])
    collector = _Collector()

    def fail(ctx: Context) -> None:
        raise RuntimeError("retry")

    retry = ExponentialRetry(max_attempts=2, base_delay_ms=1, max_delay_ms=2, jitter=False)
    worker = await _start_direct(network, "events-released", collector, fail, retry=retry)

    await worker._execute_task("task-released", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.RELEASED),
    ]
    await worker.stop()


async def test_handler_suspended_event() -> None:
    network = LocalNetwork()
    _make_task(network, "task-suspended", "fn", [])
    collector = _Collector()

    def suspend(ctx: Context):
        yield ctx.external(WAIT_ID)

    worker = await _start_direct(network, "events-suspended", collector, suspend)

    await worker._execute_task("task-suspended", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.SUSPENDED),
    ]
    await worker.stop()


async def test_handler_abandoned_event() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"promise.get": ServerError(400, "promise.get", {})},
    )
    _make_task(network._inner, "task-abandoned", "fn", [])
    collector = _Collector()
    worker = await _start_direct(network, "events-abandoned", collector, lambda ctx: 1)

    await worker._execute_task("task-abandoned", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.ABANDONED),
    ]
    await worker.stop()


async def test_fulfill_fencing_conflict_emits_ownership_lost_once() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.fulfill": ServerError(409, "task.fulfill", {})},
    )
    _make_task(network._inner, "task-lost", "fn", [])
    collector = _Collector()
    worker = await _start_direct(network, "events-lost", collector, lambda ctx: 1)

    await worker._execute_task("task-lost", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 3)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        OwnershipLost(OwnershipLossReason.FENCING_CONFLICT),
        HandlerFinished(HandlerOutcome.LOST_OWNERSHIP),
    ]
    await worker.stop()


async def test_release_fencing_conflict_emits_ownership_lost() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.release": ServerError(409, "task.release", {})},
    )
    _make_task(network._inner, "task-release-lost", "fn", [])
    collector = _Collector()

    def fail(ctx: Context) -> None:
        raise RuntimeError("retry")

    retry = ExponentialRetry(max_attempts=2, base_delay_ms=1, max_delay_ms=2, jitter=False)
    worker = await _start_direct(
        network, "events-release-lost", collector, fail, retry=retry
    )

    await worker._execute_task("task-release-lost", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 3)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        OwnershipLost(OwnershipLossReason.FENCING_CONFLICT),
        HandlerFinished(HandlerOutcome.LOST_OWNERSHIP),
    ]
    await worker.stop()


async def test_suspend_refused_fencing_conflict_emits_ownership_lost() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.suspend": ServerError(409, "task.suspend", {})},
    )
    _make_task(network._inner, "task-suspend-lost", "fn", [])
    collector = _Collector()

    def suspend(ctx: Context):
        yield ctx.external(WAIT_ID)

    worker = await _start_direct(network, "events-suspend-lost", collector, suspend)

    await worker._execute_task("task-suspend-lost", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 3)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        OwnershipLost(OwnershipLossReason.FENCING_CONFLICT),
        HandlerFinished(HandlerOutcome.LOST_OWNERSHIP),
    ]
    await worker.stop()


async def test_heartbeat_fencing_conflict_emits_ownership_lost_once(monkeypatch) -> None:
    monkeypatch.setattr("durable_nats_sdk.worker._TASK_TTL_MS", 100)
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={
            "task.heartbeat": ServerError(409, "task.heartbeat", {}),
            "task.fulfill": ServerError(409, "task.fulfill", {}),
        },
    )
    _make_task(network._inner, "task-heartbeat-lost", "fn", [])
    collector = _Collector()

    async def slow(ctx: Context) -> int:
        await asyncio.sleep(0.2)
        return 1

    worker = Worker(
        network, "events-heartbeat-lost", "pid", event_observer=collector
    )
    worker.register("fn", slow)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: "workers.events-heartbeat-lost" in network._inner._subs)
    await network._inner._subs["workers.events-heartbeat-lost"][0].push(
        _execute("task-heartbeat-lost", 0)
    )
    await _wait_until(
        lambda: any(
            isinstance(event, HandlerFinished) for event in collector.snapshot()
        )
    )

    assert collector.snapshot() == [
        HandlerAdmitted(),
        OwnershipLost(OwnershipLossReason.FENCING_CONFLICT),
        HandlerFinished(HandlerOutcome.LOST_OWNERSHIP),
    ]
    await worker.stop()
    await asyncio.wait_for(start_task, HANG_DEADLINE)


async def test_replay_performed_counts_journal_steps() -> None:
    network = LocalNetwork()
    await _promise_create(
        network,
        CODEC,
        "root",
        {"func": "wf", "args": [], "kwargs": {}},
        tags={"workflow:fn": "wf"},
    )

    first = ReplayTracker()
    await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"step": _step},
        task_id="root",
        pid="p",
        replay_tracker=first,
    ).run(_one_step, (), {})
    assert first.replayed_steps == 0
    assert first.matched

    second = ReplayTracker()
    assert (
        await CoroutineEngine(
            network=network,
            codec=CODEC,
            registry={"step": _step},
            task_id="root",
            pid="p",
            replay_tracker=second,
        ).run(_one_step, (), {})
        == 2
    )
    assert second.replayed_steps == 1
    assert second.matched


async def test_engine_without_tracker_replays_silently() -> None:
    network = LocalNetwork()
    await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"step": _step},
        task_id="root",
        pid="p",
    ).run(_one_step, (), {})

    assert (
        await CoroutineEngine(
            network=network,
            codec=CODEC,
            registry={"step": _step},
            task_id="root",
            pid="p",
        ).run(_one_step, (), {})
        == 2
    )


async def test_replay_performed_reports_divergence() -> None:
    network = LocalNetwork()
    await _promise_create(
        network,
        CODEC,
        "root",
        {"func": "wf", "args": [], "kwargs": {}},
        tags={"workflow:fn": "wf"},
    )

    def other(ctx: Context) -> int:
        return 2

    def changed(ctx: Context):
        return (yield ctx.step(other))

    await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"step": _step, "other": other},
        task_id="root",
        pid="p",
    ).run(_one_step, (), {})

    tracker = ReplayTracker()
    with pytest.raises(NondeterminismError):
        await CoroutineEngine(
            network=network,
            codec=CODEC,
            registry={"step": _step, "other": other},
            task_id="root",
            pid="p",
            replay_tracker=tracker,
        ).run(changed, (), {})
    assert tracker.replayed_steps == 0
    assert not tracker.matched


async def test_detached_replay_counts_recorded_call() -> None:
    network = LocalNetwork()
    await _promise_create(
        network,
        CODEC,
        "root/0",
        {"func": "child", "args": [], "kwargs": {}},
        tags={"workflow:fn": "child"},
    )

    def child(ctx: Context) -> int:
        return 1

    def wf(ctx: Context):
        yield ctx.detached(child)
        return 1

    tracker = ReplayTracker()
    await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"child": child},
        task_id="root",
        pid="p",
        replay_tracker=tracker,
    ).run(wf, (), {})

    assert tracker.replayed_steps == 1


async def test_heartbeat_fencing_conflict_emits_ownership_lost(monkeypatch) -> None:
    monkeypatch.setattr("durable_nats_sdk.worker._TASK_TTL_MS", 100)
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.heartbeat": ServerError(409, "task.heartbeat", {})},
    )
    _make_task(network._inner, "task-heartbeat-only", "fn", [])
    collector = _Collector()

    async def slow(ctx: Context) -> int:
        await asyncio.sleep(0.2)
        return 1

    worker = Worker(
        network, "events-heartbeat-only", "pid", event_observer=collector
    )
    worker.register("fn", slow)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: "workers.events-heartbeat-only" in network._inner._subs)
    await network._inner._subs["workers.events-heartbeat-only"][0].push(
        _execute("task-heartbeat-only", 0)
    )
    await _wait_until(
        lambda: any(
            isinstance(event, HandlerFinished) for event in collector.snapshot()
        )
    )

    assert collector.snapshot() == [
        HandlerAdmitted(),
        OwnershipLost(OwnershipLossReason.FENCING_CONFLICT),
        HandlerFinished(HandlerOutcome.LOST_OWNERSHIP),
    ]
    await worker.stop()
    await asyncio.wait_for(start_task, HANG_DEADLINE)


async def test_child_replay_counts_into_parent_tracker() -> None:
    network = LocalNetwork()
    await _promise_create(
        network,
        CODEC,
        "root/0",
        {"func": "child", "args": [], "kwargs": {}},
        tags={"workflow:fn": "child"},
    )
    await _promise_create(
        network,
        CODEC,
        "root/0/0",
        {"func": "step", "args": [], "kwargs": {}},
        tags={"workflow:fn": "step"},
    )
    await _settle_promise(network, CODEC, "root/0/0", "resolved", 1)

    def child(ctx: Context):
        return (yield ctx.step(_step)) + 1

    def root(ctx: Context):
        return (yield ctx.step(child))

    tracker = ReplayTracker()
    result = await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"child": child, "step": _step},
        task_id="root",
        pid="p",
        replay_tracker=tracker,
    ).run(root, (), {})

    assert result == 2
    assert tracker.replayed_steps == 1


async def test_replay_args_divergence_marks_unmatched() -> None:
    network = LocalNetwork()

    def step_with_arg(ctx: Context, value: int) -> int:
        return value

    def wf(ctx: Context, value: int):
        return (yield ctx.step(step_with_arg, value))

    await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"step": step_with_arg},
        task_id="root",
        pid="p",
    ).run(wf, (1,), {})

    tracker = ReplayTracker()
    with pytest.raises(NondeterminismError):
        await CoroutineEngine(
            network=network,
            codec=CODEC,
            registry={"step": step_with_arg},
            task_id="root",
            pid="p",
            replay_tracker=tracker,
        ).run(wf, (2,), {})

    assert not tracker.matched


async def test_replay_unconsumed_journal_marks_unmatched() -> None:
    network = LocalNetwork()

    def two_steps(ctx: Context):
        yield ctx.step(_step)
        return (yield ctx.step(_step))

    def one_step(ctx: Context):
        yield ctx.step(_step)
        return 1

    await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"step": _step},
        task_id="root",
        pid="p",
    ).run(two_steps, (), {})

    tracker = ReplayTracker()
    with pytest.raises(NondeterminismError):
        await CoroutineEngine(
            network=network,
            codec=CODEC,
            registry={"step": _step},
            task_id="root",
            pid="p",
            replay_tracker=tracker,
        ).run(one_step, (), {})

    assert not tracker.matched


async def test_wait_latency_event_sequence_end_to_end() -> None:
    async with Client.local(group="events-e2e") as client:
        collector = _Collector()
        worker = client.worker(event_observer=collector)

        clock = _Clock()
        worker._clock = clock

        def workflow(ctx: Context):
            step_value = yield ctx.step(_step)
            decision = yield ctx.external(WAIT_ID)
            return step_value + decision

        worker.register("workflow", workflow)
        worker.register("step", _step)
        start_task = asyncio.create_task(worker.start())
        await _wait_until(lambda: client.worker_subject in client._network._subs)

        handle = await client.workflows.start("order-1", "workflow", [])
        await _wait_until(
            lambda: client._network._tasks.get("order-1", {}).get("state")
            == "suspended"
        )
        await _wait_until(
            lambda: HandlerFinished(HandlerOutcome.SUSPENDED)
            in collector.snapshot()
        )

        clock.now += 1.5
        await client.waits.resolve(WAIT_ID, 41)
        assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == 42
        await _wait_until(
            lambda: HandlerFinished(HandlerOutcome.COMPLETED)
            in collector.snapshot()
        )

        assert collector.snapshot() == [
            HandlerAdmitted(),
            HandlerFinished(HandlerOutcome.SUSPENDED),
            HandlerAdmitted(),
            WaitLatency(1500),
            ReplayPerformed(1, True),
            HandlerFinished(HandlerOutcome.COMPLETED),
        ]
        await worker.stop()
        await asyncio.wait_for(start_task, HANG_DEADLINE)


class _Clock:
    def __init__(self) -> None:
        self.now = 1_000.0

    def __call__(self) -> float:
        return self.now


async def test_no_wait_latency_without_a_suspension_record() -> None:
    network = LocalNetwork()
    _make_task(network, "task-no-wait", "fn", [])
    collector = _Collector()
    worker = await _start_direct(network, "events-no-wait", collector, lambda ctx: 1)

    await worker._execute_task("task-no-wait", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert not any(isinstance(event, WaitLatency) for event in collector.snapshot())
    await worker.stop()


async def test_suspension_tracker_requires_the_same_version() -> None:
    tracker = SuspensionTracker()
    tracker.record("task", 3, 10.0)

    assert tracker.take("task", 4) is None
    assert tracker.take("task", 3) is None


async def test_suspension_tracker_is_bounded() -> None:
    tracker = SuspensionTracker(capacity=4)
    for index in range(9):
        tracker.record(f"task-{index}", 1, float(index))

    assert len(tracker) == 4
    assert tracker.take("task-0", 1) is None
    assert tracker.take("task-8", 1) == 8.0


async def test_full_queue_drops_and_counts() -> None:
    entered = threading.Event()
    release = threading.Event()

    def blocking_observer(event: OperationalEvent) -> None:
        entered.set()
        release.wait(5.0)

    dispatcher = EventDispatcher(blocking_observer, capacity=1)
    dispatcher.emit(HandlerAdmitted())
    assert entered.wait(1.0)
    for _ in range(99):
        dispatcher.emit(HandlerAdmitted())

    assert dispatcher.stats().dropped == 98
    release.set()
    dispatcher.close(1.0)


async def test_close_with_full_queue_stops_dispatcher() -> None:
    entered = threading.Event()
    release = threading.Event()

    def blocking_observer(event: OperationalEvent) -> None:
        entered.set()
        release.wait(5.0)

    dispatcher = EventDispatcher(blocking_observer, capacity=1)
    dispatcher.emit(HandlerAdmitted())
    assert entered.wait(1.0)
    dispatcher.emit(HandlerAdmitted())
    release.set()

    dispatcher.close(1.0)

    assert not dispatcher._thread.is_alive()


async def test_emit_after_close_counts_as_dropped() -> None:
    dispatcher = EventDispatcher(lambda event: None, capacity=1)
    dispatcher.close(1.0)

    dispatcher.emit(HandlerAdmitted())

    assert dispatcher.stats().dropped == 1


async def test_close_is_idempotent() -> None:
    dispatcher = EventDispatcher(lambda event: None, capacity=1)
    joins: list[float] = []
    dispatcher._thread.join = lambda timeout: joins.append(timeout)

    dispatcher.close(0.25)
    dispatcher.close(0.25)

    assert joins == [0.25]


async def test_throwing_observer_is_counted() -> None:
    def throwing_observer(event: OperationalEvent) -> None:
        raise RuntimeError("observer failed")

    dispatcher = EventDispatcher(throwing_observer, capacity=4)
    dispatcher.emit(HandlerAdmitted())
    await _wait_until(lambda: dispatcher.stats().failed == 1)

    assert dispatcher.stats().dropped == 0
    dispatcher.close(1.0)


async def test_worker_event_stats_reports_observer_failures() -> None:
    network = LocalNetwork()
    _make_task(network, "task-stats", "fn", [])

    def throwing_observer(event: OperationalEvent) -> None:
        raise RuntimeError("observer failed")

    worker = await _start_direct(network, "events-stats", throwing_observer, lambda ctx: 1)
    assert worker._event_state is not None
    assert (
        worker._event_state.dispatcher._queue.maxsize
        == DEFAULT_EVENT_QUEUE_CAPACITY
    )
    await worker._execute_task("task-stats", 0)
    await _wait_until(lambda: worker.event_stats().failed >= 1)

    assert worker.event_stats().failed >= 1
    await worker.stop()


async def test_async_observer_receives_events() -> None:
    network = LocalNetwork()
    _make_task(network, "task-async", "fn", [])
    received: list[OperationalEvent] = []
    done = threading.Event()

    async def observer(event: OperationalEvent) -> None:
        received.append(event)
        if isinstance(event, HandlerFinished):
            done.set()

    worker = await _start_direct(network, "events-async", observer, lambda ctx: 1)
    await worker._execute_task("task-async", 0)

    assert await asyncio.to_thread(done.wait, 2.0)
    assert received == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.COMPLETED),
    ]
    await worker.stop()


async def test_no_observer_allocates_no_events(monkeypatch) -> None:
    network = LocalNetwork()
    _make_task(network, "task-quiet", "fn", [])
    worker = Worker(network, "events-quiet", "pid")
    worker.register("fn", lambda ctx: 1)

    def forbidden(*args) -> None:
        raise AssertionError("event work ran without an observer")

    monkeypatch.setattr(Worker, "_begin_handler", forbidden)
    monkeypatch.setattr(Worker, "_finish_handler", forbidden)

    event_types = (
        HandlerAdmitted,
        HandlerFinished,
        ReplayPerformed,
        WaitLatency,
        OwnershipLost,
    )
    gc.collect()
    before = sum(1 for obj in gc.get_objects() if isinstance(obj, event_types))

    await worker._execute_task("task-quiet", 0)

    gc.collect()
    after = sum(1 for obj in gc.get_objects() if isinstance(obj, event_types))
    assert after == before
    assert worker._event_state is None
    assert worker.event_stats() == OperationalEventStats()
    await worker.stop()


async def test_no_observer_start_creates_no_dispatcher() -> None:
    network = LocalNetwork()
    worker = Worker(network, "events-no-dispatcher", "pid")
    worker.register("noop", lambda ctx: None)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(
        lambda: "workers.events-no-dispatcher" in network._subs
    )

    assert worker._event_state is None
    await worker.stop()
    await asyncio.wait_for(start_task, HANG_DEADLINE)


async def test_never_returning_observer_does_not_delay_handler_settle_or_heartbeat(
    monkeypatch,
) -> None:
    monkeypatch.setattr("durable_nats_sdk.worker._TASK_TTL_MS", 500)
    inner = LocalNetwork()
    network = _RecordingNetwork(inner)
    _make_task(inner, "task-blocked-observer", "fn", [])
    entered = threading.Event()
    release = threading.Event()

    def blocking_observer(event: OperationalEvent) -> None:
        entered.set()
        release.wait()

    async def slow(ctx: Context) -> int:
        # Keep the handler live until two renewals occur with the observer blocked.
        await _wait_until(entered.is_set)
        before = network.heartbeats
        await _wait_until(lambda: network.heartbeats >= before + 2)
        return 7

    worker = Worker(
        network, "events-blocked", "pid", event_observer=blocking_observer
    )
    worker.register("fn", slow)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: "workers.events-blocked" in inner._subs)

    try:
        started = time.monotonic()
        await inner._subs["workers.events-blocked"][0].push(
            _execute("task-blocked-observer", 0)
        )
        await _wait_until(
            lambda: inner._promises["task-blocked-observer"]["state"] == "resolved"
        )
        elapsed = time.monotonic() - started

        assert elapsed < 2.0
        assert network.heartbeats >= 2
        assert (
            CODEC.decode(Value.model_validate(inner._promises["task-blocked-observer"]["value"]))
            == 7
        )

        stopped = time.monotonic()
        result = await worker.stop()
        stop_elapsed = time.monotonic() - stopped
        assert result.outcome == "drained"
        assert stop_elapsed < DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS + 0.5
        await asyncio.wait_for(start_task, HANG_DEADLINE)
    finally:
        release.set()


async def test_async_never_returning_observer_does_not_delay_shutdown() -> None:
    network = LocalNetwork()
    _make_task(network, "task-async-blocked", "fn", [])

    async def blocking_observer(event: OperationalEvent) -> None:
        await asyncio.sleep(3600)

    worker = await _start_direct(
        network, "events-async-blocked", blocking_observer, lambda ctx: 1
    )
    started = time.monotonic()
    await worker._execute_task("task-async-blocked", 0)
    assert time.monotonic() - started < 1.0

    stopped = time.monotonic()
    await worker.stop()
    assert time.monotonic() - stopped < DEFAULT_EVENT_SHUTDOWN_TIMEOUT_SECS + 0.5


async def _run_parity(observer_factory, monkeypatch) -> tuple[object, list]:
    monkeypatch.setattr(time, "time", lambda: 1_000_000.0)
    inner = LocalNetwork()
    network = _RecordingNetwork(inner)
    _make_task(inner, "parity-task", "wf", [])
    worker = Worker(
        network, "events-parity", "pid", event_observer=observer_factory()
    )
    worker.register("wf", _one_step)
    worker.register("step", _step)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: "workers.events-parity" in inner._subs)
    await inner._subs["workers.events-parity"][0].push(_execute("parity-task", 0))
    await _wait_until(lambda: inner._promises["parity-task"]["state"] == "resolved")
    result = CODEC.decode(Value.model_validate(inner._promises["parity-task"]["value"]))
    await worker.stop()
    await asyncio.wait_for(start_task, HANG_DEADLINE)
    return result, network.requests


async def test_observer_modes_send_identical_requests(monkeypatch) -> None:
    def throwing_observer(event: OperationalEvent) -> None:
        raise RuntimeError("observer failed")

    def slow_observer(event: OperationalEvent) -> None:
        time.sleep(0.02)

    baseline = await _run_parity(lambda: None, monkeypatch)
    throwing = await _run_parity(lambda: throwing_observer, monkeypatch)
    slow = await _run_parity(lambda: slow_observer, monkeypatch)

    assert throwing[0] == baseline[0] == slow[0] == 2
    assert throwing[1] == baseline[1]
    assert slow[1] == baseline[1]


async def test_default_queue_capacity_is_1024() -> None:
    assert DEFAULT_EVENT_QUEUE_CAPACITY == 1024
    assert SUSPENSION_TRACKING_CAPACITY == 1024


async def test_invalid_capacities_are_rejected() -> None:
    with pytest.raises(ValueError):
        EventDispatcher(lambda event: None, capacity=0)
    with pytest.raises(ValueError):
        SuspensionTracker(capacity=0)


async def test_suspension_tracker_replaces_same_task() -> None:
    tracker = SuspensionTracker(capacity=3)
    tracker.record("a", 1, 1.0)
    tracker.record("b", 1, 2.0)
    tracker.record("c", 1, 3.0)
    tracker.record("b", 2, 4.0)
    tracker.record("d", 1, 5.0)
    tracker.record("e", 1, 6.0)

    assert len(tracker) == 3
    assert tracker.take("a", 1) is None
    assert tracker.take("b", 2) == 4.0
    assert tracker.take("d", 1) == 5.0
    assert tracker.take("e", 1) == 6.0


async def test_async_observer_loop_is_closed_after_close() -> None:
    async def observer(event: OperationalEvent) -> None:
        return None

    dispatcher = EventDispatcher(observer, capacity=1)
    dispatcher.emit(HandlerAdmitted())
    await _wait_until(lambda: dispatcher._loop is not None)
    dispatcher.close(1.0)

    assert dispatcher._loop is not None
    assert dispatcher._loop.is_closed()


async def test_restart_replaces_dispatcher() -> None:
    worker = Worker(
        LocalNetwork(), "events-restart", "pid", event_observer=lambda event: None
    )
    worker._start_event_dispatcher()
    first_state = worker._event_state
    assert first_state is not None
    first = first_state.dispatcher

    worker._start_event_dispatcher()

    assert worker._event_state is not None
    assert worker._event_state is not first_state
    assert not first._thread.is_alive()
    assert worker._event_state.suspensions._capacity == SUSPENSION_TRACKING_CAPACITY
    worker._close_event_dispatcher()


async def test_stop_clears_suspension_records() -> None:
    worker = Worker(
        LocalNetwork(), "events-clear", "pid", event_observer=lambda event: None
    )
    worker._start_event_dispatcher()
    assert worker._event_state is not None
    worker._event_state.suspensions.record("task", 1, 10.0)
    assert len(worker._event_state.suspensions) == 1

    await worker.stop()

    assert len(worker._event_state.suspensions) == 0


async def test_no_observer_fencing_stays_silent() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.fulfill": ServerError(409, "task.fulfill", {})},
    )
    _make_task(network._inner, "task-quiet-fencing", "fn", [])
    worker = Worker(network, "events-quiet-fencing", "pid")
    worker.register("fn", lambda ctx: 1)

    await worker._execute_task("task-quiet-fencing", 0)

    assert worker.event_stats() == OperationalEventStats()
    await worker.stop()


async def test_no_observer_generator_stays_silent() -> None:
    network = LocalNetwork()
    _make_task(network, "task-quiet-generator", "fn", [])
    worker = Worker(network, "events-quiet-generator", "pid")
    worker.register("fn", _one_step)
    worker.register("step", _step)

    await worker._execute_task("task-quiet-generator", 0)

    assert network._promises["task-quiet-generator"]["state"] == "resolved"
    await worker.stop()


async def test_no_observer_suspension_stays_silent() -> None:
    network = LocalNetwork()
    _make_task(network, "task-quiet-suspend", "fn", [])

    def suspend(ctx: Context):
        yield ctx.external(WAIT_ID)

    worker = Worker(network, "events-quiet-suspend", "pid")
    worker.register("fn", suspend)

    await worker._execute_task("task-quiet-suspend", 0)

    assert network._tasks["task-quiet-suspend"]["state"] == "suspended"
    await worker.stop()


async def test_replay_divergence_emits_replay_event() -> None:
    network = LocalNetwork()
    _make_task(network, "task-diverged", "fn", [])
    await CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"step": _step},
        task_id="task-diverged",
        pid="p",
    ).run(_one_step, (), {})

    def other(ctx: Context) -> int:
        return 2

    def changed(ctx: Context):
        return (yield ctx.step(other))

    collector = _Collector()
    worker = await _start_direct(network, "events-diverged", collector, changed)
    worker.register("other", other)

    await worker._execute_task("task-diverged", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 3)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        ReplayPerformed(0, False),
        HandlerFinished(HandlerOutcome.RELEASED),
    ]
    await worker.stop()


class _JournalUnavailableNetwork(_RecordingNetwork):
    async def send(self, envelope):
        if envelope.kind == "promise.get" and str(
            envelope.data.get("id", "")
        ).endswith("/0"):
            raise ServerError(503, "promise.get", {})
        return await super().send(envelope)


async def test_store_unavailable_releases_handler() -> None:
    network = _JournalUnavailableNetwork(LocalNetwork())
    _make_task(network._inner, "task-store-unavailable", "fn", [])
    collector = _Collector()
    worker = await _start_direct(
        network, "events-store-unavailable", collector, _one_step
    )
    worker.register("step", _step)

    await worker._execute_task("task-store-unavailable", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.RELEASED),
    ]
    await worker.stop()


async def test_ambiguous_reply_abandons_handler() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={
            "promise.create": UnknownReplyError(500, "promise.create", {}),
        },
    )
    _make_task(network._inner, "task-ambiguous", "fn", [])
    collector = _Collector()
    worker = await _start_direct(
        network, "events-ambiguous", collector, _one_step
    )
    worker.register("step", _step)

    await worker._execute_task("task-ambiguous", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.ABANDONED),
    ]
    await worker.stop()


async def test_fulfill_server_fault_releases_handler() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.fulfill": ServerError(503, "task.fulfill", {})},
    )
    _make_task(network._inner, "task-fulfill-fault", "fn", [])
    collector = _Collector()
    worker = await _start_direct(
        network, "events-fulfill-fault", collector, lambda ctx: 1
    )

    await worker._execute_task("task-fulfill-fault", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.RELEASED),
    ]
    await worker.stop()


async def test_fulfill_unknown_reply_abandons_handler() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={
            "task.fulfill": UnknownReplyError(409, "task.fulfill", {}),
        },
    )
    _make_task(network._inner, "task-fulfill-unknown", "fn", [])
    collector = _Collector()
    worker = await _start_direct(
        network, "events-fulfill-unknown", collector, lambda ctx: 1
    )

    await worker._execute_task("task-fulfill-unknown", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.ABANDONED),
    ]
    await worker.stop()


async def test_fulfill_refusal_abandons_handler() -> None:
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.fulfill": ServerError(400, "task.fulfill", {})},
    )
    _make_task(network._inner, "task-fulfill-refused", "fn", [])
    collector = _Collector()
    worker = await _start_direct(
        network, "events-fulfill-refused", collector, lambda ctx: 1
    )

    await worker._execute_task("task-fulfill-refused", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.ABANDONED),
    ]
    await worker.stop()


async def test_close_waits_for_queued_events() -> None:
    received: list[OperationalEvent] = []

    def observer(event: OperationalEvent) -> None:
        time.sleep(0.05)
        received.append(event)

    dispatcher = EventDispatcher(observer, capacity=4)
    dispatcher.emit(HandlerAdmitted())
    dispatcher.close(1.0)

    assert received == [HandlerAdmitted()]


async def test_wait_latency_clock_regression_clamps_to_zero() -> None:
    network = LocalNetwork()
    collector = _Collector()
    worker = _direct_worker(network, "events-clock", collector)
    assert worker._event_state is not None
    worker._event_state.suspensions.record("task", 1, 100.0)
    worker._clock = lambda: 99.0

    worker._begin_handler(worker._event_state, "task", 1)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [HandlerAdmitted(), WaitLatency(0)]
    await worker.stop()


class _UnhandledNetwork(_RecordingNetwork):
    async def send(self, envelope):
        if (
            envelope.kind == "promise.get"
            and envelope.data.get("id") == "task-unhandled"
        ):
            raise RuntimeError("boom")
        return await super().send(envelope)


async def test_unhandled_failure_finishes_abandoned() -> None:
    network = _UnhandledNetwork(LocalNetwork())
    _make_task(network._inner, "task-unhandled", "fn", [])
    collector = _Collector()
    worker = await _start_direct(
        network, "events-unhandled", collector, lambda ctx: 1
    )

    with pytest.raises(RuntimeError, match="boom"):
        await worker._execute_task("task-unhandled", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 2)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        HandlerFinished(HandlerOutcome.ABANDONED),
    ]
    await worker.stop()


async def test_release_after_heartbeat_loss_keeps_lost_outcome(monkeypatch) -> None:
    monkeypatch.setattr("durable_nats_sdk.worker._TASK_TTL_MS", 100)
    network = _RecordingNetwork(
        LocalNetwork(),
        failures={"task.heartbeat": ServerError(409, "task.heartbeat", {})},
    )
    _make_task(network._inner, "task-release-after-loss", "fn", [])
    collector = _Collector()

    def fail(ctx: Context) -> None:
        raise RuntimeError("retry")

    retry = ExponentialRetry(
        max_attempts=2, base_delay_ms=300, max_delay_ms=300, jitter=False
    )
    worker = await _start_direct(
        network, "events-release-after-loss", collector, fail, retry=retry
    )

    await worker._execute_task("task-release-after-loss", 0)
    await _wait_until(lambda: len(collector.snapshot()) >= 3)

    assert collector.snapshot() == [
        HandlerAdmitted(),
        OwnershipLost(OwnershipLossReason.FENCING_CONFLICT),
        HandlerFinished(HandlerOutcome.LOST_OWNERSHIP),
    ]
    await worker.stop()


async def test_no_observer_release_stays_silent() -> None:
    network = LocalNetwork()
    _make_task(network, "task-quiet-release", "fn", [])

    def fail(ctx: Context) -> None:
        raise RuntimeError("retry")

    retry = ExponentialRetry(
        max_attempts=2, base_delay_ms=1, max_delay_ms=2, jitter=False
    )
    worker = Worker(network, "events-quiet-release", "pid")
    worker.register("fn", fail, retry=retry)

    await worker._execute_task("task-quiet-release", 0)

    assert worker.event_stats() == OperationalEventStats()
    await worker.stop()
