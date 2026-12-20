"""Worker readiness, reconnect, and connection ownership contracts."""

from __future__ import annotations

import asyncio
import json
import time
from typing import Any

import pytest

import durable_nats_sdk.worker as worker_module
from durable_nats_sdk import (
    Client,
    WorkerClosedReason,
    WorkerReadiness,
    WorkerReadinessState,
    WorkerTransport,
)
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.errors import EngineUnavailableError
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import (
    ServerError,
    _ConnectionTracker,
    _install_nats_connection_tracking,
)
from durable_nats_sdk.worker import Worker

from tests._timeouts import HANG_DEADLINE
from tests.test_retry import _make_task

pytestmark = pytest.mark.asyncio


def _execute(task_id: str, version: int = 0) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


async def _wait_until(predicate, timeout: float = HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.005)

    await asyncio.wait_for(poll(), timeout)


async def _wait_task(task: asyncio.Task[Any], timeout: float = HANG_DEADLINE) -> None:
    await asyncio.wait_for(asyncio.gather(task, return_exceptions=True), timeout)


async def _cancel_and_wait(
    task: asyncio.Task[Any] | None, timeout: float = HANG_DEADLINE
) -> None:
    if task is None:
        return
    if not task.done():
        task.cancel()
    await _wait_task(task, timeout)


def _healthy_worker(network: LocalNetwork | None = None) -> Worker:
    worker = Worker(network or LocalNetwork(), "readiness-unit", "pid")
    worker._has_subscribed_once = True
    worker._engine_answered = True
    worker._subscription_active = True
    worker._request_available = True
    return worker


async def _wait_for_ready(
    worker: Worker,
    state: WorkerReadinessState,
    transport: WorkerTransport | None = None,
    timeout: float = HANG_DEADLINE,
) -> WorkerReadiness:
    async def poll() -> WorkerReadiness:
        while True:
            readiness = await worker.readiness()
            if readiness.state is state and (
                transport is None or readiness.transport is transport
            ):
                return readiness
            await asyncio.sleep(0.005)

    return await asyncio.wait_for(poll(), timeout)


class ControllableNetwork(LocalNetwork):
    """LocalNetwork with a settable delivery transport state."""

    def __init__(self) -> None:
        super().__init__()
        self._delivery_state = "connected"
        self.subscribe_calls = 0
        self.fail_subscribe = False

    @property
    def delivery_state(self) -> str:
        return self._delivery_state

    def set_delivery_state(self, state: str) -> None:
        self._delivery_state = state
        for callback in tuple(self._connection_listeners):
            callback(state)

    async def subscribe(self, subject: str, queue_group: str | None = None):
        self.subscribe_calls += 1
        if self.fail_subscribe:
            raise ConnectionError("delivery transport unavailable")
        return await super().subscribe(subject, queue_group)


class NoAnswerNetwork(LocalNetwork):
    """Subscription works, but no request ever reaches an engine."""

    async def send(self, envelope: Any) -> Any:
        raise TimeoutError("engine did not answer")


class RequestDropNetwork(LocalNetwork):
    """LocalNetwork whose request transport can be dropped."""

    def __init__(self) -> None:
        super().__init__()
        self.drop_requests = False
        self.fulfill_calls: list[str] = []

    async def send(self, envelope: Any) -> Any:
        if self.drop_requests:
            raise TimeoutError("request transport unavailable")
        if envelope.kind == "task.fulfill":
            self.fulfill_calls.append(envelope.data.get("id", ""))
        return await super().send(envelope)


async def _start_worker(
    network: LocalNetwork, group: str, register=None, **kwargs: Any
) -> tuple[Worker, asyncio.Task[None]]:
    worker = Worker(network, group, "worker-1", **kwargs)
    if register is not None:
        register(worker)
    if not worker._registry:
        worker.register("noop", lambda ctx: None)
    task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network._subs.get(f"workers.{group}")))
    return worker, task


async def test_five_states_are_reachable() -> None:
    worker = Worker(LocalNetwork(), "readiness-states", "pid")
    assert (await worker.readiness()).state is WorkerReadinessState.STARTUP

    network = NoAnswerNetwork()
    worker, start_task = await _start_worker(network, "readiness-states-startup")
    try:
        assert (await worker.readiness()).state is WorkerReadinessState.STARTUP
    finally:
        await _cancel_and_wait(start_task)

    network = LocalNetwork()
    worker, start_task = await _start_worker(network, "readiness-states-healthy")
    try:
        healthy = await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
        assert healthy.transport is None
        assert healthy.reason is None
    finally:
        await _cancel_and_wait(start_task)

    network = ControllableNetwork()
    worker, start_task = await _start_worker(network, "readiness-states-degraded")
    try:
        await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
        network.set_delivery_state("disconnected")
        degraded = await _wait_for_ready(
            worker, WorkerReadinessState.DEGRADED, WorkerTransport.DELIVERY
        )
        assert degraded.transport is WorkerTransport.DELIVERY
    finally:
        await _cancel_and_wait(start_task)

    network = LocalNetwork()
    _make_task(network, "readiness-drain", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker, start_task = await _start_worker(
        network, "readiness-states-draining", lambda w: w.register("slow", slow)
    )
    stopping: asyncio.Task[Any] | None = None
    try:
        await network._subs["workers.readiness-states-draining"][0].push(
            _execute("readiness-drain")
        )
        await asyncio.wait_for(entered.wait(), HANG_DEADLINE)
        stopping = asyncio.create_task(worker.stop())
        draining = await _wait_for_ready(worker, WorkerReadinessState.DRAINING)
        assert draining.transport is None
        release.set()
        assert (await asyncio.wait_for(stopping, HANG_DEADLINE)).outcome == "drained"
        await asyncio.wait_for(start_task, HANG_DEADLINE)

        closed = await worker.readiness()
        assert closed.state is WorkerReadinessState.CLOSED
        assert closed.reason is WorkerClosedReason.STOPPED
    finally:
        release.set()
        if stopping is not None:
            await _wait_task(stopping)
        await _cancel_and_wait(start_task)


async def test_delivery_drop_resubscribes_and_recovers() -> None:
    network = ControllableNetwork()
    worker, start_task = await _start_worker(network, "readiness-delivery")
    try:
        await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
        assert network.subscribe_calls == 1
        subscription = network._subs["workers.readiness-delivery"][0]

        network.set_delivery_state("disconnected")
        network.fail_subscribe = True
        subscription._closed = True
        await _wait_for_ready(
            worker, WorkerReadinessState.DEGRADED, WorkerTransport.DELIVERY
        )

        network.fail_subscribe = False
        network.set_delivery_state("connected")
        await _wait_until(lambda: network.subscribe_calls >= 2)
        await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
    finally:
        await _cancel_and_wait(start_task)


async def test_request_drop_recovers_after_a_successful_request() -> None:
    network = RequestDropNetwork()
    _make_task(network, "readiness-request", "noop", [])

    def noop(ctx: Context) -> str:
        return "ok"

    worker, start_task = await _start_worker(
        network, "readiness-request", lambda w: w.register("noop", noop)
    )
    try:
        await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
        network.drop_requests = True
        await network._subs["workers.readiness-request"][0].push(
            _execute("readiness-request")
        )
        await _wait_for_ready(
            worker, WorkerReadinessState.DEGRADED, WorkerTransport.REQUEST
        )

        network.drop_requests = False
        await network._subs["workers.readiness-request"][0].push(
            _execute("readiness-request")
        )
        await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
    finally:
        await _cancel_and_wait(start_task)


async def test_application_owned_network_survives_worker_stop() -> None:
    network = LocalNetwork()
    client = Client(network, "readiness-app-owned", "pid")
    worker = client.worker()
    worker.register("noop", lambda ctx: None)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network._subs.get("workers.readiness-app-owned")))
    await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)

    assert (await worker.stop()).outcome == "drained"
    await asyncio.wait_for(start_task, HANG_DEADLINE)
    assert network.delivery_state == "connected"

    # The application can still use the connection in both directions.
    sub = await network.subscribe("app.after.stop")
    await sub.push(b"still-open")
    message = await asyncio.wait_for(sub.messages.__anext__(), HANG_DEADLINE)
    assert message.data == b"still-open"
    await sub.unsubscribe()

    response = await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "after-stop",
                "timeoutAt": 0,
                "param": {},
                "tags": {},
            },
        )
    )
    assert response.data["promise"]["id"] == "after-stop"


async def test_direct_worker_network_is_application_owned() -> None:
    network = LocalNetwork()
    worker = Worker(network, "readiness-direct", "pid")
    worker.register("noop", lambda ctx: None)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network._subs.get("workers.readiness-direct")))
    await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)

    assert (await worker.stop()).outcome == "drained"
    await asyncio.wait_for(start_task, HANG_DEADLINE)
    assert network.delivery_state == "connected"


async def test_sdk_owned_connection_closes_on_worker_stop() -> None:
    client = await Client.connect(
        "nats://127.0.0.1:1",
        "http://127.0.0.1:1",
        group="readiness-sdk-owned",
    )
    inner = LocalNetwork()
    client._network._inner._inner = inner
    worker = client.worker()

    assert (await worker.stop()).outcome == "drained"
    assert inner.delivery_state == "closed"
    assert client._network._inner._inner is None
    assert client._network._http_client.is_closed


async def test_sdk_owned_connection_closes_on_client_close() -> None:
    client = await Client.connect(
        "nats://127.0.0.1:1",
        "http://127.0.0.1:1",
        group="readiness-sdk-close",
    )
    inner = LocalNetwork()
    client._network._inner._inner = inner
    client.worker()

    await client.close()
    assert inner.delivery_state == "closed"


async def test_draining_finishes_admitted_task_and_rejects_new_delivery() -> None:
    network = RequestDropNetwork()
    for task_id in ("drain-active", "drain-late"):
        _make_task(network, task_id, "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()
    started: list[str] = []

    async def slow(ctx: Context) -> str:
        started.append(ctx.corr_id)
        if ctx.corr_id == "drain-active":
            entered.set()
            await release.wait()
        return "done"

    worker, start_task = await _start_worker(
        network, "readiness-drain-admission", lambda w: w.register("slow", slow)
    )
    subscription = network._subs["workers.readiness-drain-admission"][0]
    stopping: asyncio.Task[Any] | None = None
    try:
        await subscription.push(_execute("drain-active"))
        await asyncio.wait_for(entered.wait(), HANG_DEADLINE)
        stopping = asyncio.create_task(worker.stop())
        await _wait_until(lambda: worker._stop_requested)
        assert (await worker.readiness()).state is WorkerReadinessState.DRAINING

        await subscription.push(_execute("drain-late"))
        release.set()
        assert (await asyncio.wait_for(stopping, HANG_DEADLINE)).outcome == "drained"
        await asyncio.wait_for(start_task, HANG_DEADLINE)

        assert started == ["drain-active"]
        assert network.fulfill_calls.count("drain-active") == 1
        assert network._promises["drain-active"]["state"] == "resolved"
        assert network._tasks["drain-late"]["state"] == "pending"
    finally:
        release.set()
        if stopping is not None:
            await _wait_task(stopping)
        await _cancel_and_wait(start_task)


async def test_unrecoverable_delivery_loss_ends_closed() -> None:
    network = ControllableNetwork()
    worker, start_task = await _start_worker(network, "readiness-closed")
    await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)

    network.set_delivery_state("closed")
    for subscription in network._subs.get("workers.readiness-closed", []):
        subscription._closed = True

    await asyncio.wait_for(start_task, HANG_DEADLINE)
    closed = await worker.readiness()
    assert closed.state is WorkerReadinessState.CLOSED
    assert closed.reason is WorkerClosedReason.CONNECTION_CLOSED


async def test_readiness_probe_is_bounded_by_heartbeat_cadence() -> None:
    class CountingNetwork(LocalNetwork):
        def __init__(self) -> None:
            super().__init__()
            self.engine_info_calls = 0

        async def send(self, envelope: Any) -> Any:
            if envelope.kind == "engine.info":
                self.engine_info_calls += 1
            return await super().send(envelope)

    network = CountingNetwork()
    worker, start_task = await _start_worker(network, "readiness-probe-rate")
    try:
        for _ in range(5):
            assert (await worker.readiness()).state is WorkerReadinessState.HEALTHY
        assert network.engine_info_calls == 1
    finally:
        await _cancel_and_wait(start_task)


async def test_start_failure_is_closed_with_bounded_reason() -> None:
    class FailingSubscribeNetwork(LocalNetwork):
        async def subscribe(self, subject: str, queue_group: str | None = None):
            raise ConnectionError("no NATS")

    worker = Worker(FailingSubscribeNetwork(), "readiness-start-failed", "pid")
    worker.register("noop", lambda ctx: None)
    with pytest.raises(ConnectionError):
        await worker.start()

    closed = await worker.readiness()
    assert closed.state is WorkerReadinessState.CLOSED
    assert closed.reason is WorkerClosedReason.START_FAILED


async def test_incompatible_engine_is_closed_with_bounded_reason() -> None:
    from durable_nats_sdk.errors import EngineIncompatibleError

    from tests.test_engine_discovery import _info, _Network

    network = _Network(info=_info(set()))
    worker = Worker(
        network,
        "readiness-incompatible",
        "pid",
        required_capabilities={"engine.recovery.v1"},
    )
    with pytest.raises(EngineIncompatibleError):
        await worker.start()

    closed = await worker.readiness()
    assert closed.state is WorkerReadinessState.CLOSED
    assert closed.reason is WorkerClosedReason.ENGINE_INCOMPATIBLE


async def test_server_fault_is_degraded_request_after_the_engine_answered() -> None:
    from durable_nats_sdk.network import ServerError

    class ServerFaultNetwork(LocalNetwork):
        async def send(self, envelope: Any) -> Any:
            if envelope.kind == "engine.info":
                raise ServerError(503, "engine.info", "unavailable")
            return await super().send(envelope)

    network = ServerFaultNetwork()
    worker, start_task = await _start_worker(network, "readiness-server-fault")
    try:
        degraded = await _wait_for_ready(
            worker, WorkerReadinessState.DEGRADED, WorkerTransport.REQUEST
        )
        assert degraded.transport is WorkerTransport.REQUEST
    finally:
        await _cancel_and_wait(start_task)


class _CountingInfoNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.engine_info_calls = 0

    async def send(self, envelope: Any) -> Any:
        if envelope.kind == "engine.info":
            self.engine_info_calls += 1
        return await super().send(envelope)


async def test_startup_requires_first_subscription_even_after_engine_answer() -> None:
    worker = _healthy_worker()
    worker._has_subscribed_once = False
    worker._subscription_active = False

    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.STARTUP


async def test_degraded_delivery_when_delivery_lost_is_the_only_signal() -> None:
    worker = _healthy_worker()
    worker._delivery_lost = True

    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.DEGRADED
    assert readiness.transport is WorkerTransport.DELIVERY


async def test_degraded_delivery_when_connection_disconnected_is_the_only_signal() -> None:
    network = ControllableNetwork()
    worker = _healthy_worker(network)
    network._delivery_state = "disconnected"

    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.DEGRADED
    assert readiness.transport is WorkerTransport.DELIVERY


async def test_degraded_delivery_when_subscription_inactive_is_the_only_signal() -> None:
    worker = _healthy_worker()
    worker._subscription_active = False

    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.DEGRADED
    assert readiness.transport is WorkerTransport.DELIVERY


async def test_readiness_sends_a_probe_when_the_signal_window_elapsed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    network = _CountingInfoNetwork()
    worker, start_task = await _start_worker(network, "readiness-probe-fires")
    try:
        monkeypatch.setattr(
            worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.0
        )
        assert network.engine_info_calls == 0

        await worker.readiness()
        assert network.engine_info_calls == 1

        await worker.readiness()
        assert network.engine_info_calls == 2
    finally:
        await _cancel_and_wait(start_task)


async def test_concurrent_readiness_calls_send_one_probe_per_window(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    network = _CountingInfoNetwork()
    worker, start_task = await _start_worker(network, "readiness-probe-window")
    try:
        monkeypatch.setattr(
            worker_module, "_READINESS_PROBE_INTERVAL_SECS", 3600.0
        )

        await asyncio.gather(*(worker.readiness() for _ in range(8)))

        assert network.engine_info_calls == 1
    finally:
        await _cancel_and_wait(start_task)


async def test_request_traffic_inside_the_window_suppresses_the_probe(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    network = _CountingInfoNetwork()
    worker, start_task = await _start_worker(network, "readiness-probe-suppressed")
    try:
        try:
            await worker._network.send(
                _make_envelope("promise.get", {"id": "missing"})
            )
        except ServerError:
            pass
        worker._last_probe_at = time.monotonic() - 1000.0
        monkeypatch.setattr(
            worker_module, "_READINESS_PROBE_INTERVAL_SECS", 100.0
        )

        await worker.readiness()

        assert network.engine_info_calls == 0
    finally:
        await _cancel_and_wait(start_task)


async def test_readiness_does_not_probe_before_the_first_subscription(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    network = _CountingInfoNetwork()
    worker = Worker(network, "readiness-probe-unsubscribed", "pid")
    monkeypatch.setattr(worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.0)

    await worker.readiness()

    assert network.engine_info_calls == 0


async def test_readiness_does_not_probe_after_delivery_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    network = _CountingInfoNetwork()
    worker, start_task = await _start_worker(network, "readiness-probe-closed")
    try:
        monkeypatch.setattr(
            worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.0
        )
        worker._delivery_closed = True

        await worker.readiness()

        assert network.engine_info_calls == 0
    finally:
        await _cancel_and_wait(start_task)


async def test_probe_timeout_marks_request_transport_degraded(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class HangingInfoNetwork(LocalNetwork):
        async def send(self, envelope: Any) -> Any:
            if envelope.kind == "engine.info":
                await asyncio.Event().wait()
            return await super().send(envelope)

    network = HangingInfoNetwork()
    worker, start_task = await _start_worker(network, "readiness-probe-timeout")
    try:
        try:
            await worker._network.send(
                _make_envelope("promise.get", {"id": "missing"})
            )
        except ServerError:
            pass
        monkeypatch.setattr(
            worker_module, "_READINESS_PROBE_INTERVAL_SECS", 0.0
        )
        monkeypatch.setattr(worker_module, "_READINESS_PROBE_TIMEOUT_SECS", 0.01)

        readiness = await worker.readiness()

        assert readiness.state is WorkerReadinessState.DEGRADED
        assert readiness.transport is WorkerTransport.REQUEST
    finally:
        await _cancel_and_wait(start_task)


async def test_4xx_reply_proves_request_transport_reachable() -> None:
    worker = _healthy_worker()

    worker._record_request_failure(ServerError(404, "promise.get", {}))
    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.HEALTHY


async def test_disconnected_callback_marks_delivery_lost() -> None:
    worker = _healthy_worker()

    worker._on_connection_state("disconnected")
    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.DEGRADED
    assert readiness.transport is WorkerTransport.DELIVERY


async def test_connected_callback_restores_delivery() -> None:
    worker = _healthy_worker()
    worker._on_connection_state("disconnected")
    assert (
        worker._readiness_snapshot().state is WorkerReadinessState.DEGRADED
    )

    worker._on_connection_state("connected")
    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.HEALTHY


async def test_closed_callback_is_terminal_connection_closed() -> None:
    worker = _healthy_worker()

    worker._on_connection_state("closed")
    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.CLOSED
    assert readiness.reason is WorkerClosedReason.CONNECTION_CLOSED


async def test_connection_tracking_chains_application_callbacks() -> None:
    class StandInNatsClient:
        def __init__(self) -> None:
            self.calls: list[str] = []

            async def disconnected() -> None:
                self.calls.append("disconnected")

            async def reconnected() -> None:
                self.calls.append("reconnected")

            async def closed() -> None:
                self.calls.append("closed")

            self._disconnected_cb = disconnected
            self._reconnected_cb = reconnected
            self._closed_cb = closed

    nc = StandInNatsClient()
    tracker = _ConnectionTracker("connected")
    states: list[str] = []
    tracker.add_listener(states.append)
    _install_nats_connection_tracking(nc, tracker)

    await nc._disconnected_cb()
    assert nc.calls == ["disconnected"]
    assert tracker.state == "disconnected"

    await nc._reconnected_cb()
    assert nc.calls == ["disconnected", "reconnected"]
    assert tracker.state == "connected"

    await nc._closed_cb()
    assert nc.calls == ["disconnected", "reconnected", "closed"]
    assert tracker.state == "closed"
    assert states == ["disconnected", "connected", "closed"]


async def test_closed_connection_unsubscribe_task_is_retained() -> None:
    class BlockingSubscription:
        def __init__(self) -> None:
            self.started = asyncio.Event()
            self.finish = asyncio.Event()

        async def unsubscribe(self) -> None:
            self.started.set()
            await self.finish.wait()

    worker = Worker(LocalNetwork(), "readiness-unsubscribe-task", "pid")
    subscription = BlockingSubscription()
    worker._subscription = subscription

    worker._on_connection_state("closed")
    await asyncio.wait_for(subscription.started.wait(), HANG_DEADLINE)

    assert len(worker._unsubscribe_tasks) == 1

    subscription.finish.set()
    await _wait_until(lambda: not worker._unsubscribe_tasks)


async def test_sdk_owned_connection_stays_open_until_last_worker_stops() -> None:
    client = await Client.connect(
        "nats://127.0.0.1:1",
        "http://127.0.0.1:1",
        group="readiness-shared-ownership",
    )
    inner = LocalNetwork()
    client._network._inner._inner = inner
    first = client.worker()
    second = client.worker()

    assert (await asyncio.wait_for(first.stop(), HANG_DEADLINE)).outcome == "drained"
    assert inner.delivery_state == "connected"

    assert (await asyncio.wait_for(second.stop(), HANG_DEADLINE)).outcome == "drained"
    assert inner.delivery_state == "closed"


async def test_stop_deadline_finalizes_closed_after_handler_finishes() -> None:
    network = LocalNetwork()
    _make_task(network, "readiness-deadline-finalizer", "slow", [])
    entered = asyncio.Event()
    release = asyncio.Event()

    async def slow(ctx: Context) -> str:
        entered.set()
        await release.wait()
        return "done"

    worker, start_task = await _start_worker(
        network,
        "readiness-deadline-finalizer",
        lambda w: w.register("slow", slow),
    )
    try:
        await network._subs["workers.readiness-deadline-finalizer"][0].push(
            _execute("readiness-deadline-finalizer")
        )
        await asyncio.wait_for(entered.wait(), HANG_DEADLINE)

        result = await asyncio.wait_for(worker.stop(timeout=0), HANG_DEADLINE)

        assert result.outcome == "deadline"
        assert worker._drain_finalizer is not None
        assert (await worker.readiness()).state is WorkerReadinessState.DRAINING

        release.set()
        await asyncio.wait_for(start_task, HANG_DEADLINE)
        closed = await _wait_for_ready(worker, WorkerReadinessState.CLOSED)
        assert closed.reason is WorkerClosedReason.STOPPED
    finally:
        release.set()
        await _wait_task(start_task)


async def test_cancelling_start_closes_with_stopped() -> None:
    network = LocalNetwork()
    worker, start_task = await _start_worker(network, "readiness-cancel-start")

    start_task.cancel()
    await _wait_task(start_task)
    readiness = await worker.readiness()

    assert readiness.state is WorkerReadinessState.CLOSED
    assert readiness.reason is WorkerClosedReason.STOPPED


async def test_discovery_failure_during_start_closes_with_start_failed() -> None:
    class FailingDiscoveryNetwork(LocalNetwork):
        async def send(self, envelope: Any) -> Any:
            if envelope.kind == "engine.info":
                raise ConnectionError("engine unreachable")
            return await super().send(envelope)

    worker = Worker(
        FailingDiscoveryNetwork(),
        "readiness-discovery-failed",
        "pid",
        required_capabilities={"engine.info.v1"},
    )

    with pytest.raises(EngineUnavailableError):
        await asyncio.wait_for(worker.start(), HANG_DEADLINE)

    readiness = await worker.readiness()
    assert readiness.state is WorkerReadinessState.CLOSED
    assert readiness.reason is WorkerClosedReason.START_FAILED


async def test_stop_cancels_deliveries_waiting_for_an_admission_slot() -> None:
    network = LocalNetwork()
    _make_task(network, "readiness-active", "slow", [])
    _make_task(network, "readiness-queued", "slow", [])
    active_entered = asyncio.Event()
    release_active = asyncio.Event()
    started: list[str] = []

    async def slow(ctx: Context) -> str:
        started.append(ctx.corr_id)
        if ctx.corr_id == "readiness-active":
            active_entered.set()
            await release_active.wait()
        return "done"

    worker = Worker(
        network, "readiness-queued", "pid", max_concurrency=1
    )
    worker.register("slow", slow)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network._subs.get("workers.readiness-queued")))
    subscription = network._subs["workers.readiness-queued"][0]

    async def noop_unsubscribe() -> None:
        return None

    subscription.unsubscribe = noop_unsubscribe
    await subscription.push(_execute("readiness-active"))
    await asyncio.wait_for(active_entered.wait(), HANG_DEADLINE)
    await subscription.push(_execute("readiness-queued"))
    await _wait_until(lambda: bool(worker._queued_tasks))

    stopping = asyncio.create_task(worker.stop())
    try:
        await _wait_until(lambda: worker._stop_requested)
        release_active.set()

        assert (await asyncio.wait_for(stopping, HANG_DEADLINE)).outcome == "drained"
        assert started == ["readiness-active"]
        assert network._tasks["readiness-queued"]["state"] == "pending"
    finally:
        release_active.set()
        await _wait_task(stopping)
        await _cancel_and_wait(start_task)


async def test_stop_requested_reports_draining_before_terminal_state() -> None:
    worker = _healthy_worker()
    worker._stop_requested = True

    readiness = worker._readiness_snapshot()

    assert readiness.state is WorkerReadinessState.DRAINING


async def test_sdk_owned_worker_cannot_restart_after_connection_closed() -> None:
    client = await Client.connect(
        "nats://127.0.0.1:1",
        "http://127.0.0.1:1",
        group="readiness-no-restart",
    )
    inner = LocalNetwork()
    client._network._inner._inner = inner
    worker = client.worker()
    worker.register("noop", lambda ctx: None)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(inner._subs.get("workers.readiness-no-restart")))
    assert (await asyncio.wait_for(worker.stop(), HANG_DEADLINE)).outcome == "drained"
    await asyncio.wait_for(start_task, HANG_DEADLINE)

    with pytest.raises(RuntimeError, match="cannot be restarted"):
        await asyncio.wait_for(worker.start(), HANG_DEADLINE)

    readiness = await worker.readiness()
    assert readiness.state is WorkerReadinessState.CLOSED
    assert readiness.reason is WorkerClosedReason.STOPPED


async def test_application_owned_worker_restarts_on_the_open_network() -> None:
    network = LocalNetwork()
    worker = Worker(network, "readiness-restart", "pid")
    worker.register("noop", lambda ctx: None)
    first = asyncio.create_task(worker.start())
    await _wait_until(lambda: bool(network._subs.get("workers.readiness-restart")))
    await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
    assert (await asyncio.wait_for(worker.stop(), HANG_DEADLINE)).outcome == "drained"
    await asyncio.wait_for(first, HANG_DEADLINE)
    assert (await worker.readiness()).state is WorkerReadinessState.CLOSED

    second = asyncio.create_task(worker.start())
    try:
        await _wait_for_ready(worker, WorkerReadinessState.HEALTHY)
    finally:
        await asyncio.wait_for(worker.stop(), HANG_DEADLINE)
        await _wait_task(second)


async def test_client_requests_fail_after_last_worker_stop() -> None:
    client = await Client.connect(
        "nats://127.0.0.1:1",
        "http://127.0.0.1:1",
        group="readiness-client-after-stop",
    )
    inner = LocalNetwork()
    client._network._inner._inner = inner
    worker = client.worker()
    worker.register("noop", lambda ctx: None)
    start_task = asyncio.create_task(worker.start())
    await _wait_until(
        lambda: bool(inner._subs.get("workers.readiness-client-after-stop"))
    )
    assert (await asyncio.wait_for(worker.stop(), HANG_DEADLINE)).outcome == "drained"
    await asyncio.wait_for(start_task, HANG_DEADLINE)

    with pytest.raises(RuntimeError, match="client has been closed"):
        await client.promises.get("anything")
