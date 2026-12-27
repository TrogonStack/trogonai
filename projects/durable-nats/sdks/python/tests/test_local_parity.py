"""Local capability flags, durable timers, and the payload limit."""

from __future__ import annotations

import asyncio
import copy
import logging
import time
from typing import Any

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _make_envelope,
    _promise_create,
)
from durable_nats_sdk.local_network import (
    LOCAL_SUPPORTED_CAPABILITIES,
    LOCAL_UNSUPPORTED_CAPABILITIES,
    LocalCapability,
    LocalNetwork,
    ManualClock,
    UnsupportedLocalOperationError,
)
from durable_nats_sdk.network import ServerError, discover_engine
from durable_nats_sdk.wire import ENGINE_INFO_CAPABILITY
from tests._timeouts import HANG_DEADLINE

CODEC = JsonCodec()


async def _wait_until(predicate, timeout: float = HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0)

    await asyncio.wait_for(poll(), timeout)


async def _create_timer(
    network: LocalNetwork, promise_id: str, timeout_at: int
) -> None:
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": promise_id,
                "timeoutAt": timeout_at,
                "param": {},
                "tags": {"workflow:timer": "true"},
            },
        )
    )


@pytest.mark.parametrize("value", [0, -1, True, 1.5])
def test_invalid_payload_limit_is_rejected(value) -> None:
    with pytest.raises(ValueError):
        LocalNetwork(payload_limit=value)


@pytest.mark.parametrize("value", [0, -1, True, 1.5])
def test_invalid_pending_timer_capacity_is_rejected(value) -> None:
    with pytest.raises(ValueError):
        LocalNetwork(max_pending_timers=value)


def test_capability_flags_cover_every_dispatched_operation() -> None:
    supported = {capability.value for capability in LOCAL_SUPPORTED_CAPABILITIES}
    assert set(LocalNetwork._dispatch) <= supported
    assert LOCAL_SUPPORTED_CAPABILITIES.isdisjoint(LOCAL_UNSUPPORTED_CAPABILITIES)
    assert set(LocalCapability) == (
        LOCAL_SUPPORTED_CAPABILITIES | LOCAL_UNSUPPORTED_CAPABILITIES
    )


async def test_local_capability_gaps_are_explicit() -> None:
    network = LocalNetwork()
    for capability in LOCAL_UNSUPPORTED_CAPABILITIES:
        assert capability not in network.capabilities
        assert not network.supports(capability)
        assert network.missing_capability(capability) is capability


async def test_unsupported_operation_raises_typed_error_with_capability() -> None:
    network = LocalNetwork()
    with pytest.raises(UnsupportedLocalOperationError) as caught:
        await network.send(_make_envelope("task.search", {}))

    assert caught.value.status == 400
    assert caught.value.operation == "task.search"
    assert caught.value.capability is LocalCapability.TASK_SEARCH
    assert caught.value.flag is LocalCapability.TASK_SEARCH
    assert network._promises == {}


async def test_unknown_operation_is_typed_without_a_capability() -> None:
    network = LocalNetwork()
    with pytest.raises(UnsupportedLocalOperationError) as caught:
        await network.send(_make_envelope("future.operation", {}))

    assert caught.value.status == 400
    assert caught.value.operation == "future.operation"
    assert caught.value.capability is None


async def test_local_engine_info_reports_supported_record_capabilities() -> None:
    info = await discover_engine(LocalNetwork())
    assert info.capabilities == frozenset(
        {
            ENGINE_INFO_CAPABILITY,
            "object.invoke.v1",
            "object.coordination.v1",
            "object.state.v1",
            "object.turn.v1",
            "object.turn.fifo.v1",
            "run.compensation.v1",
            "promise.settlement_sequence.v1",
            "task.attempt.v1",
            "task.version_admission.v1",
            "task.version_routing.v1",
        }
    )


async def test_local_payload_limit_returns_engine_status_and_message() -> None:
    network = LocalNetwork(payload_limit=512)
    with pytest.raises(ServerError) as caught:
        await network.send(
            _make_envelope(
                "promise.create",
                {
                    "id": "too-big",
                    "timeoutAt": 2**62,
                    "param": {"data": "x" * 2_000},
                    "tags": {},
                },
            )
        )

    assert caught.value.status == 400
    message = caught.value.data
    assert isinstance(message, str)
    assert message.startswith("resulting state of ")
    assert message.endswith(" bytes exceeds the 512 byte payload limit")
    assert network._promises == {}


async def test_local_payload_limit_leaves_state_unchanged() -> None:
    network = LocalNetwork(payload_limit=1_200)
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "small",
                "timeoutAt": 2**62,
                "param": {},
                "tags": {},
            },
        )
    )
    before = copy.deepcopy(
        (
            network._promises,
            network._tasks,
            network._schedules,
            network._listeners,
            network._callbacks,
        )
    )

    with pytest.raises(ServerError) as caught:
        await network.send(
            _make_envelope(
                "promise.settle",
                {
                    "id": "small",
                    "state": "resolved",
                    "value": {"data": "x" * 5_000},
                },
            )
        )

    assert caught.value.status == 400
    after = (
        network._promises,
        network._tasks,
        network._schedules,
        network._listeners,
        network._callbacks,
    )
    assert after == before


async def test_local_payload_limit_is_configurable() -> None:
    data = {
        "id": "same",
        "timeoutAt": 2**62,
        "param": {"data": "x" * 1_000},
        "tags": {},
    }
    small = LocalNetwork(payload_limit=512)
    large = LocalNetwork(payload_limit=1_048_320)

    with pytest.raises(ServerError):
        await small.send(_make_envelope("promise.create", data))
    response = await large.send(_make_envelope("promise.create", data))
    assert response.head.status == 200


async def test_pending_timer_capacity_is_bounded() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock, max_pending_timers=1)
    await _create_timer(network, "timer-1", 10_000)

    with pytest.raises(ServerError) as caught:
        await _create_timer(network, "timer-2", 10_000)

    assert caught.value.status == 429
    assert "timer-2" not in network._promises
    assert len(network._timer_tasks) == 1
    await network.close()


async def test_due_timer_does_not_consume_pending_capacity() -> None:
    clock = ManualClock(1_000)
    network = LocalNetwork(clock=clock, max_pending_timers=1)
    await _create_timer(network, "timer-1", 10_000)
    await _create_timer(network, "timer-due", 1_000)

    due = network._promises["timer-due"]
    assert due["state"] == "resolved"
    assert due["settledAt"] == 1_000
    assert "timer-due" not in network._timer_tasks
    assert len(network._timer_tasks) == 1
    await network.close()


async def test_pending_timer_capacity_ignores_non_timer_promises() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock, max_pending_timers=1)
    await _create_timer(network, "timer-1", 10_000)
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "ordinary",
                "timeoutAt": 10_000,
                "param": {},
                "tags": {},
            },
        )
    )

    assert network._promises["ordinary"]["state"] == "pending"
    assert "ordinary" not in network._timer_tasks
    await network.close()


async def test_cancel_timer_ignores_the_current_task() -> None:
    network = LocalNetwork()

    async def cancel_self() -> bool:
        network._timer_tasks["self"] = asyncio.current_task()
        network._cancel_timer("self")
        await asyncio.sleep(0)
        return True

    assert await asyncio.create_task(cancel_self()) is True


async def test_payload_limit_none_disables_the_check() -> None:
    network = LocalNetwork(payload_limit=None)
    response = await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "large",
                "timeoutAt": 2**62,
                "param": {"data": "x" * 100_000},
                "tags": {},
            },
        )
    )
    assert response.head.status == 200


async def test_error_response_is_not_replaced_by_a_payload_error() -> None:
    network = LocalNetwork(payload_limit=10_000)
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "large",
                "timeoutAt": 2**62,
                "param": {"data": "x" * 5_000},
                "tags": {},
            },
        )
    )
    network._payload_limit = 1

    with pytest.raises(ServerError) as caught:
        await network.send(_make_envelope("promise.create", {"id": ""}))

    assert caught.value.data["error"] == "id is required"


async def test_reads_are_not_subject_to_the_payload_limit() -> None:
    network = LocalNetwork(payload_limit=10_000)
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "large",
                "timeoutAt": 2**62,
                "param": {"data": "x" * 5_000},
                "tags": {},
            },
        )
    )
    network._payload_limit = 1

    response = await network.send(_make_envelope("promise.get", {"id": "large"}))

    assert response.head.status == 200
    assert response.data["promise"]["id"] == "large"


async def test_settling_a_non_timer_does_not_touch_timer_tasks() -> None:
    network = LocalNetwork()
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "ordinary",
                "timeoutAt": 2**62,
                "param": {},
                "tags": {},
            },
        )
    )
    response = await network.send(
        _make_envelope(
            "promise.settle",
            {"id": "ordinary", "state": "resolved", "value": {}},
        )
    )

    assert response.head.status == 200
    assert network._timer_tasks == {}


async def test_manual_clock_controls_durable_sleep() -> None:
    clock = ManualClock(1_000)
    network = LocalNetwork(clock=clock)
    root_id = "manual-sleep"
    await _promise_create(
        network,
        CODEC,
        root_id,
        {"func": "workflow", "args": [], "kwargs": {}},
        tags={"workflow:fn": "workflow"},
    )

    def workflow(ctx: Context) -> Any:
        yield ctx.sleep(60.0)
        return "done"

    engine = CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"workflow": workflow},
        task_id=root_id,
        pid="p",
    )
    started = time.monotonic()
    run_task = asyncio.create_task(engine.run(workflow, (), {}))
    await _wait_until(lambda: f"{root_id}/0" in network._promises)
    assert network._promises[f"{root_id}/0"]["state"] == "pending"

    clock.advance_by_ms(60_000)

    assert await asyncio.wait_for(run_task, HANG_DEADLINE) == "done"
    assert time.monotonic() - started < 1.0
    timer = network._promises[f"{root_id}/0"]
    assert timer["state"] == "resolved"
    assert timer["settledAt"] == timer["timeoutAt"]
    await network.close()


async def test_timer_survives_the_waiting_engine_task() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock)
    root_id = "abandoned-sleep"
    await _promise_create(
        network,
        CODEC,
        root_id,
        {"func": "workflow", "args": [], "kwargs": {}},
        tags={"workflow:fn": "workflow"},
    )

    def workflow(ctx: Context) -> Any:
        yield ctx.sleep(5.0)
        return "done"

    def new_engine() -> CoroutineEngine:
        return CoroutineEngine(
            network=network,
            codec=CODEC,
            registry={"workflow": workflow},
            task_id=root_id,
            pid="p",
        )

    first = asyncio.create_task(new_engine().run(workflow, (), {}))
    await _wait_until(lambda: f"{root_id}/0" in network._promises)
    first.cancel()
    await asyncio.gather(first, return_exceptions=True)

    clock.advance_by_ms(5_000)
    await _wait_until(lambda: network._promises[f"{root_id}/0"]["state"] == "resolved")

    assert await new_engine().run(workflow, (), {}) == "done"
    await network.close()


async def test_timer_promise_resolves_at_timeout_without_a_waiter() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock)
    await _create_timer(network, "standalone-timer", 5_000)

    clock.advance_to_ms(10_000)
    await _wait_until(
        lambda: network._promises["standalone-timer"]["state"] == "resolved"
    )

    timer = network._promises["standalone-timer"]
    assert timer["settledAt"] == 5_000
    await network.close()


async def test_close_prevents_new_timer_tasks() -> None:
    network = LocalNetwork()
    await network.close()
    network._start_timer_task("late", 0)
    assert network._timer_tasks == {}


async def test_start_timer_task_is_idempotent() -> None:
    network = LocalNetwork()
    network._start_timer_task("timer", 2**62)
    first = network._timer_tasks["timer"]
    network._start_timer_task("timer", 2**62)
    assert network._timer_tasks["timer"] is first
    first.cancel()
    await asyncio.gather(first, return_exceptions=True)
    await network.close()


async def test_wait_for_promise_returns_for_a_missing_promise() -> None:
    network = LocalNetwork()
    await asyncio.wait_for(network.wait_for_promise("missing"), HANG_DEADLINE)


async def test_wait_for_promise_returns_for_a_settled_promise() -> None:
    network = LocalNetwork()
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "ordinary",
                "timeoutAt": 2**62,
                "param": {},
                "tags": {},
            },
        )
    )
    await network.send(
        _make_envelope(
            "promise.settle",
            {"id": "ordinary", "state": "resolved", "value": {}},
        )
    )

    await asyncio.wait_for(network.wait_for_promise("ordinary"), HANG_DEADLINE)


async def test_wait_for_promise_after_close_raises() -> None:
    network = LocalNetwork()
    await network.close()
    with pytest.raises(ConnectionError):
        await network.wait_for_promise("anything")


async def test_timer_task_ignores_a_missing_promise(caplog) -> None:
    network = LocalNetwork()
    with caplog.at_level(logging.ERROR, logger="durable_nats_sdk.local_network"):
        await network._run_timer("missing", 0)
    assert not [
        record
        for record in caplog.records
        if "local timer failed" in record.getMessage()
    ]


async def test_timer_task_skips_a_settled_promise() -> None:
    network = LocalNetwork()
    await _create_timer(network, "timer", 10_000)
    await network.send(
        _make_envelope(
            "promise.settle",
            {"id": "timer", "state": "resolved", "value": {}},
        )
    )
    called = False

    def record(promise_id: str) -> None:
        nonlocal called
        called = True

    network._schedule_unblock = record  # type: ignore[method-assign]
    await network._run_timer("timer", 10_000)

    assert called is False


async def test_timer_task_skips_a_non_timer_promise() -> None:
    network = LocalNetwork()
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "ordinary",
                "timeoutAt": 2**62,
                "param": {},
                "tags": {},
            },
        )
    )

    await network._run_timer("ordinary", 0)

    assert network._promises["ordinary"]["state"] == "pending"


async def test_task_get_missing_returns_404() -> None:
    network = LocalNetwork()
    with pytest.raises(ServerError) as caught:
        await network.send(_make_envelope("task.get", {"id": "missing"}))
    assert caught.value.status == 404


async def test_immediately_settled_target_does_not_dispatch() -> None:
    network = LocalNetwork()
    subscription = await network.subscribe("workers.group")
    now = network.clock.now_ms()

    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": "immediate",
                "timeoutAt": now - 1,
                "param": {},
                "tags": {"workflow:target": "nats://workers.group"},
            },
        )
    )
    await asyncio.sleep(0)

    assert network._tasks["immediate"]["state"] == "fulfilled"
    assert subscription._queue.empty()
    await subscription.unsubscribe()
