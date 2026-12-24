"""Process-side resource bounds for finished SDK work.

The workloads, measured values, and the plateau are documented in
`docs/resource-bounds.md`. The pinned values live in
`tests/fixtures/resource_bounds/plateau.json`.
"""

from __future__ import annotations

import asyncio
import json
from dataclasses import asdict
from pathlib import Path
from typing import Any

import pytest

from durable_nats_sdk._testing import (
    NetworkResources,
    ProcessResources,
    network_resources,
    process_resources,
    worker_resources,
)
from durable_nats_sdk.client import Client
from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.errors import ResultWaitTimeoutError
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import (
    LazyNatsNetwork,
    NatsNetwork,
    Network,
    _ConnectionTracker,
)
from durable_nats_sdk.worker import Worker, _ObservedNetwork
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio

FIXTURE_PATH = Path(__file__).parent / "fixtures" / "resource_bounds" / "plateau.json"
SUSPEND_RESUME_CYCLES = 4
ABANDONED_WAITS = 4
WORKER_DELIVERIES = 3


def _emit(label: str, payload: dict[str, Any]) -> None:
    print(f"RESOURCE_MEASURE {label} " + json.dumps(payload, sort_keys=True))


def _snapshot(network: Any, worker: Any | None = None) -> dict[str, Any]:
    return {
        "process": asdict(process_resources()),
        "network": asdict(network_resources(network)),
        "worker": asdict(worker_resources(worker)) if worker is not None else None,
    }


async def _wait_until(predicate: Any, timeout: float = HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.001)

    await asyncio.wait_for(poll(), timeout)


async def _wait_for_worker_subscription(network: Any, group: str) -> None:
    subject = f"workers.{group}"
    await _wait_until(
        lambda: any(
            not getattr(sub, "_closed", False) for sub in network._subs.get(subject, ())
        )
    )


async def _quiesce(
    *,
    process: ProcessResources,
    network: Any,
    worker: Any | None = None,
) -> None:
    def settled() -> bool:
        current_process = process_resources()
        if (
            current_process.pending_tasks != process.pending_tasks
            or current_process.heartbeat_loops != process.heartbeat_loops
        ):
            return False
        counts = network_resources(network)
        if counts.queued_messages != 0 or counts.callbacks != 0:
            return False
        if counts.listener_addresses != 0:
            return False
        if worker is not None:
            current = worker_resources(worker)
            if (
                current.active_tasks != 0
                or current.queued_tasks != 0
                or current.held_deliveries != 0
                or current.running_handlers != 0
                or current.unsubscribe_tasks != 0
            ):
                return False
        return True

    await _wait_until(settled)


def _load_fixture() -> dict[str, Any]:
    return json.loads(FIXTURE_PATH.read_text())


async def _measure_suspend_resume(
    cycles: int, label: str
) -> tuple[dict[str, Any], dict[str, Any]]:
    client = Client.local(group=f"resource-bounds-{label}")
    network = client._network
    worker = client.worker()

    def remote(ctx: Context, value: int) -> int:
        return value + 1

    def root(ctx: Context, value: int) -> int:
        child = yield ctx.lfc.run("remote", value)
        return child * 2

    worker.register("remote", remote)
    worker.register("root", root)
    start_task = asyncio.create_task(worker.start())
    await _wait_for_worker_subscription(network, f"resource-bounds-{label}")
    baseline = _snapshot(network, worker)

    for index in range(cycles):
        handle = await client.workflows.start(f"{label}-{index}", "root", [index])
        assert await handle.result(timeout=HANG_DEADLINE) == (index + 1) * 2

    await _quiesce(
        process=ProcessResources(**baseline["process"]),
        network=network,
        worker=worker,
    )
    after = _snapshot(network, worker)
    _emit(
        f"suspend_resume_{label}",
        {"cycles": cycles, "baseline": baseline, "after": after},
    )

    await worker.stop()
    await start_task
    await client.close()
    return baseline, after


async def _measure_abandoned_timeouts(
    count: int, label: str
) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any], dict[str, Any]]:
    client = Client.local(group=f"resource-bounds-{label}")
    network = client._network
    for index in range(count):
        await client.promises.create(
            f"{label}-{index}",
            param={"func": "waiting", "args": [], "kwargs": {}},
            tags={"workflow:external": "true"},
        )
    baseline = _snapshot(network)

    for index in range(count):
        handle = client.promises.handle(f"{label}-{index}")
        with pytest.raises(ResultWaitTimeoutError):
            await handle.result(timeout=0.01)

    after_waits = _snapshot(network)
    for index in range(count):
        await client.promises.resolve(f"{label}-{index}", index)
    await _quiesce(process=ProcessResources(**baseline["process"]), network=network)
    after_completion = _snapshot(network)
    await client.close()
    after_close = _snapshot(network)
    _emit(
        f"abandoned_timeouts_{label}",
        {
            "count": count,
            "baseline": baseline,
            "after_waits": after_waits,
            "after_completion": after_completion,
            "after_close": after_close,
        },
    )
    return baseline, after_waits, after_completion, after_close


async def _measure_worker_stop() -> dict[str, Any]:
    client = Client.local(group="resource-bounds-worker-stop")
    network = client._network
    worker = client.worker(max_concurrency=1)
    release = asyncio.Event()
    first_entered = asyncio.Event()
    started: list[str] = []

    async def slow(ctx: Context) -> str:
        started.append(ctx.corr_id)
        if len(started) == 1:
            first_entered.set()
        await release.wait()
        return "done"

    worker.register("slow", slow)
    start_task = asyncio.create_task(worker.start())
    await _wait_for_worker_subscription(network, "resource-bounds-worker-stop")
    baseline = _snapshot(network, worker)

    for index in range(WORKER_DELIVERIES):
        await client.promises.create(
            f"worker-stop-{index}",
            param={"func": "slow", "args": [], "kwargs": {}},
            tags={"workflow:target": client.worker_address},
        )
    await asyncio.wait_for(first_entered.wait(), HANG_DEADLINE)
    await _wait_until(lambda: worker_resources(worker).queued_tasks == 2)
    during = _snapshot(network, worker)
    assert during["worker"]["active_tasks"] == WORKER_DELIVERIES
    assert during["worker"]["queued_tasks"] == WORKER_DELIVERIES - 1
    assert during["worker"]["held_deliveries"] == 1
    assert during["worker"]["running_handlers"] == 1
    assert during["process"]["heartbeat_loops"] == 1

    stopping = asyncio.create_task(worker.stop())
    await _wait_until(lambda: worker._stop_requested)
    release.set()
    assert (await stopping).outcome == "drained"
    after_stop = _snapshot(network, worker)
    await start_task
    after_start = _snapshot(network, worker)

    second = client.worker(max_concurrency=1)
    second.register("slow", slow)
    second_start = asyncio.create_task(second.start())
    await _wait_for_worker_subscription(network, "resource-bounds-worker-stop")
    second_baseline = _snapshot(network, second)
    await second.stop()
    await second_start
    await client.close()
    after_close = _snapshot(network, second)

    payload = {
        "baseline": baseline,
        "after_stop": after_stop,
        "after_start": after_start,
        "second_baseline": second_baseline,
        "after_close": after_close,
    }
    _emit("worker_stop", payload)
    return payload


async def test_suspend_resume_plateau_is_independent_of_finished_cycles() -> None:
    baseline, after = await _measure_suspend_resume(
        SUSPEND_RESUME_CYCLES, "suspend-resume-n"
    )
    _, after_double = await _measure_suspend_resume(
        SUSPEND_RESUME_CYCLES * 2, "suspend-resume-2n"
    )
    fixture = _load_fixture()["suspend_resume_plateau"]

    assert after == baseline
    assert after_double == after
    assert after == fixture


async def test_abandoned_result_waits_leave_nothing_after_completion() -> None:
    (
        baseline,
        after_waits,
        after_completion,
        after_close,
    ) = await _measure_abandoned_timeouts(ABANDONED_WAITS, "abandoned-n")
    (
        _,
        after_waits_double,
        after_completion_double,
        _,
    ) = await _measure_abandoned_timeouts(ABANDONED_WAITS * 2, "abandoned-2n")
    fixture = _load_fixture()

    assert after_waits["network"]["listener_addresses"] == ABANDONED_WAITS
    assert after_waits_double["network"]["listener_addresses"] == (ABANDONED_WAITS * 2)
    assert after_waits["network"]["subscriptions"] == 0
    assert after_waits["process"] == baseline["process"]
    assert after_completion == baseline
    assert after_completion_double == after_completion
    assert after_completion["network"] == fixture["empty_network"]
    assert after_close["network"] == fixture["empty_network"]
    assert after_close["process"] == fixture["empty_process"]


async def test_cancelled_result_wait_releases_tasks_before_returning() -> None:
    client = Client.local(group="resource-bounds-cancelled")
    network = client._network
    for index in range(ABANDONED_WAITS):
        await client.promises.create(
            f"cancelled-{index}",
            param={"func": "waiting", "args": [], "kwargs": {}},
            tags={"workflow:external": "true"},
        )
    baseline = _snapshot(network)

    for index in range(ABANDONED_WAITS):
        task = asyncio.create_task(
            client.promises.handle(f"cancelled-{index}").result()
        )
        expected_listeners = index + 1
        await _wait_until(
            lambda expected=expected_listeners: (
                network_resources(network).listener_addresses == expected
            )
        )
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
        current = _snapshot(network)
        _emit(f"cancelled_wait_{index}", current)
        assert current["process"] == baseline["process"]
        assert current["network"]["subscriptions"] == 0
        assert current["network"]["live_subscriptions"] == 0

    for index in range(ABANDONED_WAITS):
        await client.promises.resolve(f"cancelled-{index}", index)
    await _quiesce(process=ProcessResources(**baseline["process"]), network=network)
    assert _snapshot(network)["network"] == _load_fixture()["empty_network"]
    await client.close()


async def test_busy_worker_stop_leaves_no_worker_resources() -> None:
    measured = await _measure_worker_stop()
    fixture = _load_fixture()

    assert measured["after_stop"]["process"] == fixture["empty_process"]
    assert measured["after_stop"]["network"] == fixture["empty_network"]
    assert measured["after_stop"]["worker"] == fixture["empty_worker"]
    assert measured["after_start"]["process"] == fixture["empty_process"]
    assert measured["second_baseline"] == measured["baseline"]
    assert measured["after_close"]["network"] == fixture["empty_network"]
    assert measured["after_close"]["worker"] == fixture["empty_worker"]


async def test_client_close_releases_network_and_process_resources() -> None:
    client = Client.local(group="resource-bounds-close")
    network = client._network
    worker = client.worker()

    def remote(ctx: Context, value: int) -> int:
        return value + 1

    def root(ctx: Context, value: int) -> int:
        child = yield ctx.lfc.run("remote", value)
        return child

    worker.register("remote", remote)
    worker.register("root", root)
    start_task = asyncio.create_task(worker.start())
    await _wait_for_worker_subscription(network, "resource-bounds-close")
    handle = await client.workflows.start("close-run", "root", [1])
    assert await handle.result(timeout=HANG_DEADLINE) == 2
    pending = await client.promises.create(
        "close-abandoned",
        param={"func": "root", "args": [1], "kwargs": {}},
        tags={"workflow:external": "true"},
    )
    with pytest.raises(ResultWaitTimeoutError):
        await client.promises.handle(pending.id).result(timeout=0.01)

    await worker.stop()
    await start_task
    before_close = _snapshot(network, worker)
    await client.close()
    after_close = _snapshot(network, worker)
    fixture = _load_fixture()

    assert before_close["network"]["listener_addresses"] == 1
    assert after_close["network"] == fixture["empty_network"]
    assert after_close["process"] == fixture["empty_process"]
    assert after_close["worker"] == fixture["empty_worker"]


async def test_network_close_clears_pending_registrations() -> None:
    network = LocalNetwork()
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "close-awaited",
                "param": {},
                "tags": {"workflow:external": "true"},
            },
        )
    )
    await network.send(
        _make_envelope(
            "promise.create",
            {"id": "close-awaiter", "param": {}, "tags": {}},
        )
    )
    await network.send(
        _make_envelope(
            "promise.register_listener",
            {"awaited": "close-awaited", "address": "nats://close-inbox"},
        )
    )
    await network.send(
        _make_envelope(
            "promise.register_callback",
            {"awaited": "close-awaited", "awaiter": "close-awaiter"},
        )
    )

    def connection_listener(state: str) -> None:
        return None

    await network.subscribe("close-live")
    network.add_connection_listener(connection_listener)

    before = network_resources(network)
    assert before.subscriptions == 1
    assert before.listener_addresses == 1
    assert before.callbacks == 1
    assert before.connection_listeners == 1

    await network.close()

    assert network_resources(network) == NetworkResources(0, 0, 0, 0, 0, 0)


async def test_finish_stop_unregisters_the_connection_listener() -> None:
    network = LocalNetwork()
    worker = Worker(network, "resource-finish-stop", "pid")
    worker._connection_listener_registered = True
    network.add_connection_listener(worker._on_connection_state)
    assert network_resources(network).connection_listeners == 1

    await worker._finish_stop()

    assert network_resources(network).connection_listeners == 0


async def test_subscription_counters_observe_queued_messages() -> None:
    network = LocalNetwork()
    subscription = await network.subscribe("resource-probe")
    await subscription.push(b"payload")

    before = network_resources(network)
    assert before.subscriptions == 1
    assert before.live_subscriptions == 1
    assert before.queued_messages == 1

    await subscription.unsubscribe()

    assert network_resources(network) == NetworkResources(0, 0, 0, 0, 0, 0)


async def test_worker_counters_observe_retry_event_and_finalizer_state() -> None:
    worker = Worker(
        LocalNetwork(),
        "resource-counters",
        "pid",
        event_observer=lambda event: None,
    )
    worker._start_event_dispatcher()
    worker._failed_attempts.record_failure("task")
    assert worker._event_state is not None
    worker._event_state.suspensions.record("task", 1, 0.0)
    finalizer = asyncio.create_task(asyncio.sleep(10.0))
    worker._drain_finalizer = finalizer

    counts = worker_resources(worker)
    assert counts.failed_attempts == 1
    assert counts.suspensions == 1
    assert counts.event_thread_alive == 1
    assert counts.drain_finalizer_pending == 1

    finalizer.cancel()
    await asyncio.gather(finalizer, return_exceptions=True)
    worker._drain_finalizer = None
    worker._close_event_dispatcher()

    assert worker_resources(worker).event_thread_alive == 0


async def test_process_counters_observe_pending_tasks_and_timers() -> None:
    sleeper = asyncio.create_task(asyncio.sleep(10.0))
    await asyncio.sleep(0)

    counts = process_resources()
    assert counts.pending_tasks >= 1
    assert counts.active_timers >= 1

    sleeper.cancel()
    await asyncio.gather(sleeper, return_exceptions=True)


async def test_join_active_drains_background_unsubscribe_tasks() -> None:
    worker = object.__new__(Worker)
    worker._active_tasks = set()
    worker._unsubscribe_tasks = set()
    worker._stop_requested = False
    finished = asyncio.Event()

    async def background() -> None:
        await asyncio.sleep(0.01)
        finished.set()

    task = asyncio.create_task(background())
    worker._unsubscribe_tasks.add(task)
    task.add_done_callback(worker._unsubscribe_tasks.discard)
    assert worker_resources(worker).unsubscribe_tasks == 1

    await worker._join_active()

    assert finished.is_set()
    assert worker_resources(worker).unsubscribe_tasks == 0


async def test_cancelled_worker_start_releases_its_connection_listener() -> None:
    network = LocalNetwork()
    worker = Worker(network, "resource-cancel-start", "pid")
    worker.register("noop", lambda ctx: None)
    start_task = asyncio.create_task(worker.start())
    await _wait_for_worker_subscription(network, "resource-cancel-start")
    assert network_resources(network).connection_listeners == 1

    start_task.cancel()
    await asyncio.gather(start_task, return_exceptions=True)

    after = network_resources(network)
    assert after.connection_listeners == 0
    assert after.subscriptions == 0

    restarted = asyncio.create_task(worker.start())
    await _wait_for_worker_subscription(network, "resource-cancel-start")
    assert network_resources(network).connection_listeners == 1
    restarted.cancel()
    await asyncio.gather(restarted, return_exceptions=True)
    assert network_resources(network).connection_listeners == 0


async def test_nats_transports_release_connection_listeners() -> None:
    class _FakeNatsClient:
        def __init__(self) -> None:
            self._subs: dict[int, object] = {}

        async def drain(self) -> None:
            return None

    class _FailingDrainNatsClient(_FakeNatsClient):
        async def drain(self) -> None:
            raise RuntimeError("drain failed")

    nats_network = object.__new__(NatsNetwork)
    nats_network._nc = _FakeNatsClient()
    nats_network._connection = _ConnectionTracker("connected")
    nats_network._nc._subs[1] = object()
    assert network_resources(nats_network).subscriptions == 1
    assert network_resources(nats_network).live_subscriptions == 1
    nats_network._nc._subs.clear()

    def callback(state: str) -> None:
        return None

    nats_network.add_connection_listener(callback)
    assert network_resources(nats_network).connection_listeners == 1
    nats_network._remove_connection_listener(callback)
    assert network_resources(nats_network).connection_listeners == 0

    nats_network.add_connection_listener(callback)
    await nats_network.close()
    assert network_resources(nats_network).connection_listeners == 0

    failing = object.__new__(NatsNetwork)
    failing._nc = _FailingDrainNatsClient()
    failing._connection = _ConnectionTracker("connected")
    failing.add_connection_listener(callback)
    with pytest.raises(RuntimeError, match="drain failed"):
        await failing.close()
    assert network_resources(failing).connection_listeners == 0

    inner = LocalNetwork()
    lazy = LazyNatsNetwork("nats://127.0.0.1:1", "origin")
    lazy._inner = inner
    lazy.add_connection_listener(callback)
    assert network_resources(lazy).connection_listeners == 2
    lazy._remove_connection_listener(callback)
    assert network_resources(lazy).connection_listeners == 0
    lazy.add_connection_listener(callback)
    await lazy.close()
    assert lazy._listeners == []

    connect = ConnectNetwork.wrap(LocalNetwork(), "http://127.0.0.1:1")
    connect.add_connection_listener(callback)
    assert network_resources(connect).connection_listeners == 1
    connect._remove_connection_listener(callback)
    assert network_resources(connect).connection_listeners == 0
    await connect.close()

    observed_inner = LocalNetwork()
    observed = _ObservedNetwork(observed_inner, lambda *args: None)
    observed.add_connection_listener(callback)
    assert network_resources(observed_inner).connection_listeners == 1
    observed._remove_connection_listener(callback)
    assert network_resources(observed_inner).connection_listeners == 0


async def test_default_network_listener_hooks_are_noops() -> None:
    class _BareNetwork(Network):
        async def send(self, envelope: Any) -> Any:
            return None

        async def subscribe(self, subject: str, queue_group: str | None = None):
            return None

        async def close(self) -> None:
            return None

    network = _BareNetwork()
    def callback(state: object) -> None:
        return None

    assert network.add_connection_listener(callback) is None
    assert network._remove_connection_listener(callback) is None
