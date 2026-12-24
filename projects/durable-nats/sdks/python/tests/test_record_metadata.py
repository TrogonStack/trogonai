"""Optional settlement sequence and task attempt behavior."""

from __future__ import annotations

import asyncio
from typing import Any

import pytest

from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.local_network import (
    LOCAL_SUPPORTED_CAPABILITIES,
    LocalCapability,
    LocalNetwork,
    ManualClock,
)
from durable_nats_sdk.network import ServerError, discover_engine
from durable_nats_sdk.wire import ENGINE_INFO_CAPABILITY

TARGET = "nats://workers.metadata"


async def _create_promise(
    network: LocalNetwork,
    promise_id: str,
    timeout_at: int,
    *,
    tags: dict[str, str] | None = None,
) -> dict[str, Any]:
    response = await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": promise_id,
                "timeoutAt": timeout_at,
                "param": {},
                "tags": tags or {},
            },
        )
    )
    return response.data["promise"]


async def _get_promise(network: LocalNetwork, promise_id: str) -> dict[str, Any]:
    response = await network.send(
        _make_envelope("promise.get", {"id": promise_id})
    )
    return response.data["promise"]


async def _settle_promise(
    network: LocalNetwork,
    promise_id: str,
    state: str = "resolved",
) -> dict[str, Any]:
    response = await network.send(
        _make_envelope(
            "promise.settle",
            {"id": promise_id, "state": state, "value": {}},
        )
    )
    return response.data["promise"]


async def _create_task(
    network: LocalNetwork,
    task_id: str,
    *,
    timeout_at: int,
    ttl: int = 30_000,
    pid: str = "metadata-pid",
) -> dict[str, Any]:
    response = await network.send(
        _make_envelope(
            "task.create",
            {
                "pid": pid,
                "ttl": ttl,
                "action": {
                    "id": task_id,
                    "timeoutAt": timeout_at,
                    "param": {},
                    "tags": {"workflow:target": TARGET},
                },
            },
        )
    )
    return response.data


async def _acquire_task(
    network: LocalNetwork,
    task_id: str,
    version: int,
    *,
    ttl: int = 30_000,
    pid: str = "metadata-pid",
) -> dict[str, Any]:
    response = await network.send(
        _make_envelope(
            "task.acquire",
            {"id": task_id, "version": version, "pid": pid, "ttl": ttl},
        )
    )
    return response.data


async def _release_task(
    network: LocalNetwork,
    task_id: str,
    version: int,
) -> dict[str, Any]:
    response = await network.send(
        _make_envelope("task.release", {"id": task_id, "version": version})
    )
    return response.data


async def _get_task(network: LocalNetwork, task_id: str) -> dict[str, Any]:
    response = await network.send(_make_envelope("task.get", {"id": task_id}))
    return response.data["task"]


async def test_settlement_sequence_is_absent_until_settlement_and_follows_order() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    await _create_promise(network, "first", 10_000)
    await _create_promise(network, "second", 10_000)

    pending = await _get_promise(network, "first")
    assert "settlementSeq" not in pending

    second = await _settle_promise(network, "second")
    first = await _settle_promise(network, "first")

    assert second["settlementSeq"] == 1
    assert first["settlementSeq"] == 2


async def test_settlement_sequence_starts_at_one_per_local_origin() -> None:
    first_network = LocalNetwork(clock=ManualClock(1_000))
    second_network = LocalNetwork(clock=ManualClock(1_000))
    await _create_promise(first_network, "shared", 10_000)
    await _create_promise(second_network, "shared", 10_000)

    first = await _settle_promise(first_network, "shared")
    second = await _settle_promise(second_network, "shared")

    assert first["settlementSeq"] == 1
    assert second["settlementSeq"] == 1


async def test_timeout_batch_assigns_settlement_sequence_by_timeout_then_id() -> None:
    clock = ManualClock(0)
    network = LocalNetwork(clock=clock)
    for promise_id, timeout_at in (
        ("b", 100),
        ("a", 100),
        ("early", 50),
        ("c", 100),
    ):
        await _create_promise(network, promise_id, timeout_at)

    clock.advance_to_ms(1_000)

    expected = {"early": 1, "a": 2, "b": 3, "c": 4}
    for promise_id, sequence in expected.items():
        promise = await _get_promise(network, promise_id)
        assert promise["state"] == "rejected_timedout"
        assert promise["settledAt"] == (
            50 if promise_id == "early" else 100
        )
        assert promise["settlementSeq"] == sequence


async def test_every_terminal_state_and_expired_create_get_a_sequence() -> None:
    clock = ManualClock(1_000)
    network = LocalNetwork(clock=clock)
    for promise_id in ("resolved", "rejected", "canceled"):
        await _create_promise(network, promise_id, 10_000)

    assert (await _settle_promise(network, "resolved"))["settlementSeq"] == 1
    assert (
        await _settle_promise(network, "rejected", "rejected")
    )["settlementSeq"] == 2
    assert (
        await _settle_promise(network, "canceled", "rejected_canceled")
    )["settlementSeq"] == 3

    expired = await _create_promise(network, "expired", 100)

    assert expired["state"] == "rejected_timedout"
    assert expired["settlementSeq"] == 4


async def test_existing_settled_record_does_not_get_a_sequence() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    network._promises["old"] = {
        "id": "old",
        "state": "resolved",
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": 100,
        "createdAt": 1,
        "settledAt": 100,
    }

    old = await _settle_promise(network, "old")
    assert "settlementSeq" not in old

    await _create_promise(network, "new", 10_000)
    new = await _settle_promise(network, "new")
    assert new["settlementSeq"] == 1


async def test_pending_record_with_a_sequence_is_not_renumbered() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    network._promises["numbered"] = {
        "id": "numbered",
        "state": "pending",
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": 10_000,
        "createdAt": 1,
        "settlementSeq": 7,
    }

    numbered = await _settle_promise(network, "numbered")
    assert numbered["settlementSeq"] == 7

    await _create_promise(network, "next", 10_000)
    following = await _settle_promise(network, "next")
    assert following["settlementSeq"] == 1


async def test_task_create_starts_attempt_one_and_fulfilled_task_has_none() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))

    active = await _create_task(network, "active", timeout_at=10_000)
    fulfilled = await _create_task(network, "done", timeout_at=100)

    assert active["task"]["attempt"] == 1
    assert "attemptEnded" not in active["task"]
    assert fulfilled["task"]["state"] == "fulfilled"
    assert "attempt" not in fulfilled["task"]


async def test_first_acquisition_after_targeted_create_starts_attempt_one() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    await _create_promise(
        network,
        "targeted",
        10_000,
        tags={"workflow:target": TARGET},
    )

    acquired = await _acquire_task(network, "targeted", 0)

    assert acquired["task"]["attempt"] == 1


async def test_release_then_acquisition_increments_attempt() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    created = await _create_task(network, "released", timeout_at=10_000)

    released = await _release_task(network, "released", created["task"]["version"])
    acquired = await _acquire_task(
        network, "released", created["task"]["version"]
    )

    assert released["task"]["attempt"] == 1
    assert acquired["task"]["attempt"] == 2


async def test_lease_expiry_then_acquisition_increments_attempt() -> None:
    clock = ManualClock(1_000)
    network = LocalNetwork(clock=clock)
    created = await _create_task(
        network, "lease-expiry", timeout_at=100_000, ttl=100
    )

    clock.advance_to_ms(1_101)
    acquired = await _acquire_task(
        network, "lease-expiry", created["task"]["version"]
    )

    assert acquired["task"]["attempt"] == 2


async def test_suspend_resume_keeps_the_same_attempt() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    created = await _create_task(network, "suspended", timeout_at=10_000)
    await _create_promise(
        network,
        "approval",
        10_000,
        tags={"workflow:external": "true"},
    )

    response = await network.send(
        _make_envelope(
            "task.suspend",
            {
                "id": "suspended",
                "version": created["task"]["version"],
                "actions": [
                    {"awaiter": "suspended", "awaited": "approval"}
                ],
            },
        )
    )
    assert response.data["task"]["attempt"] == 1

    await _settle_promise(network, "approval")
    for _ in range(100):
        task = await _get_task(network, "suspended")
        if task["state"] == "pending":
            break
        await asyncio.sleep(0)
    assert task["state"] == "pending"

    acquired = await _acquire_task(
        network, "suspended", created["task"]["version"]
    )
    assert acquired["task"]["attempt"] == 1


async def test_duplicate_acquire_and_create_do_not_advance_attempt() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    created = await _create_task(network, "duplicate", timeout_at=10_000)
    version = created["task"]["version"]

    with pytest.raises(ServerError) as acquire_error:
        await _acquire_task(network, "duplicate", version)
    assert acquire_error.value.status == 409

    with pytest.raises(ServerError) as create_error:
        await _create_task(network, "duplicate", timeout_at=10_000)
    assert create_error.value.status == 409

    task = await _get_task(network, "duplicate")
    assert task["attempt"] == 1


async def test_task_create_reacquires_released_task_at_next_attempt() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    created = await _create_task(network, "recreated", timeout_at=10_000)
    await _release_task(network, "recreated", created["task"]["version"])

    recreated = await _create_task(network, "recreated", timeout_at=10_000)

    assert recreated["task"]["version"] == created["task"]["version"] + 1
    assert recreated["task"]["attempt"] == 2


async def test_pre_change_task_record_starts_at_attempt_one() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    network._promises["legacy"] = {
        "id": "legacy",
        "state": "pending",
        "param": {},
        "value": {},
        "tags": {"workflow:target": TARGET},
        "timeoutAt": 100_000,
        "createdAt": 1,
    }
    network._tasks["legacy"] = {
        "id": "legacy",
        "state": "pending",
        "version": 3,
        "resumes": [],
        "ttl": None,
        "pid": None,
    }

    acquired = await _acquire_task(network, "legacy", 3)

    assert acquired["task"]["attempt"] == 1
    assert "attemptEnded" not in acquired["task"]


def test_local_capability_flags_include_record_metadata() -> None:
    assert (
        LocalCapability.PROMISE_SETTLEMENT_SEQUENCE
        in LOCAL_SUPPORTED_CAPABILITIES
    )
    assert LocalCapability.TASK_ATTEMPT in LOCAL_SUPPORTED_CAPABILITIES


def test_engine_attempt_is_not_exposed_on_workflow_context() -> None:
    context = Context("task")

    assert not hasattr(context, "task_attempt")


async def test_local_engine_info_advertises_record_metadata() -> None:
    info = await discover_engine(LocalNetwork())

    assert info.capabilities >= {
        ENGINE_INFO_CAPABILITY,
        "promise.settlement_sequence.v1",
        "task.attempt.v1",
    }
