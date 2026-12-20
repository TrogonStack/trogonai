"""Tests for `promises.register_callback` (multi-awaiter) direct API.

Item 3: `Promises.register_callback(awaited_id, awaiter_id)` registers a
callback so that when `awaited_id` settles the awaiter task receives an
execute push. This is a direct path that bypasses task.suspend.

We verify with LocalNetwork:
- A single awaiter wakes when the awaited promise settles.
- Two awaiters registered on the same promise both receive execute pushes.
"""

from __future__ import annotations

import asyncio
import json
import time

import pytest

from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import publish_subject
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


def _seed_task(network: LocalNetwork, task_id: str, target_subject: str) -> None:
    """Directly plant a promise + task in the local network state so that
    _resume_task_async can find a target address to push to."""
    now = int(time.time() * 1000)
    network._promises[task_id] = {
        "id": task_id,
        "state": "pending",
        "param": {},
        "value": {},
        "tags": {"workflow:target": f"nats://{target_subject}"},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }
    network._tasks[task_id] = {
        "id": task_id,
        "state": "pending",
        "version": 1,
        "resumes": [],
        "ttl": 30_000,
        "pid": None,
    }


async def test_register_callback_single_awaiter():
    """Single awaiter receives an execute push when the awaited promise settles."""
    network = LocalNetwork()

    awaited_id = "cb-awaited-1"
    awaiter_id = "cb-awaiter-1"
    subject = publish_subject("cb-group-1")

    # Seed promises/tasks
    now = int(time.time() * 1000)
    env = _make_envelope(
        "promise.create",
        {"id": awaited_id, "timeoutAt": now + 3_600_000, "param": {}, "tags": {"workflow:external": "true"}},
    )
    await network.send(env)

    _seed_task(network, awaiter_id, subject)

    # Subscribe to the awaiter's subject to observe the execute push
    sub = await network.subscribe(subject)
    received: list[dict] = []

    async def _collect():
        async for msg in sub.messages:
            received.append(json.loads(msg.data))
            if received:
                break

    collect_task = asyncio.create_task(_collect())

    # Register callback directly (without task.suspend) using the raw network
    env_cb = _make_envelope("promise.register_callback", {"awaited": awaited_id, "awaiter": awaiter_id})
    await network.send(env_cb)

    # Settle the awaited promise - should trigger the awaiter execute push
    env_settle = _make_envelope("promise.settle", {"id": awaited_id, "state": "resolved", "value": {}})
    await network.send(env_settle)

    await asyncio.wait_for(collect_task, timeout=HANG_DEADLINE)
    await sub.unsubscribe()

    assert len(received) == 1
    assert received[0]["kind"] == "execute"
    assert received[0]["data"]["task"]["id"] == awaiter_id


async def test_register_callback_two_awaiters_both_wake():
    """Two awaiters registered on the same awaited promise both wake on settlement."""
    network = LocalNetwork()

    awaited_id = "cb-awaited-2"
    awaiter_a = "cb-awaiter-2a"
    awaiter_b = "cb-awaiter-2b"
    subject_a = publish_subject("cb-group-2a")
    subject_b = publish_subject("cb-group-2b")

    now = int(time.time() * 1000)
    env = _make_envelope(
        "promise.create",
        {"id": awaited_id, "timeoutAt": now + 3_600_000, "param": {}, "tags": {"workflow:external": "true"}},
    )
    await network.send(env)

    _seed_task(network, awaiter_a, subject_a)
    _seed_task(network, awaiter_b, subject_b)

    sub_a = await network.subscribe(subject_a)
    sub_b = await network.subscribe(subject_b)
    received_a: list[dict] = []
    received_b: list[dict] = []

    async def _collect_a():
        async for msg in sub_a.messages:
            received_a.append(json.loads(msg.data))
            break

    async def _collect_b():
        async for msg in sub_b.messages:
            received_b.append(json.loads(msg.data))
            break

    task_a = asyncio.create_task(_collect_a())
    task_b = asyncio.create_task(_collect_b())

    # Register both callbacks, then settle
    env_cb_a = _make_envelope("promise.register_callback", {"awaited": awaited_id, "awaiter": awaiter_a})
    env_cb_b = _make_envelope("promise.register_callback", {"awaited": awaited_id, "awaiter": awaiter_b})
    await network.send(env_cb_a)
    await network.send(env_cb_b)

    env_settle = _make_envelope("promise.settle", {"id": awaited_id, "state": "resolved", "value": {}})
    await network.send(env_settle)

    await asyncio.wait_for(asyncio.gather(task_a, task_b), timeout=HANG_DEADLINE)
    await sub_a.unsubscribe()
    await sub_b.unsubscribe()

    assert len(received_a) == 1
    assert received_a[0]["kind"] == "execute"
    assert received_a[0]["data"]["task"]["id"] == awaiter_a

    assert len(received_b) == 1
    assert received_b[0]["kind"] == "execute"
    assert received_b[0]["data"]["task"]["id"] == awaiter_b


async def test_register_callback_already_settled_fires_immediately():
    """Registering a callback on an already-settled promise fires immediately."""
    network = LocalNetwork()

    awaited_id = "cb-awaited-3"
    awaiter_id = "cb-awaiter-3"
    subject = publish_subject("cb-group-3")

    now = int(time.time() * 1000)
    env = _make_envelope(
        "promise.create",
        {"id": awaited_id, "timeoutAt": now + 3_600_000, "param": {}, "tags": {"workflow:external": "true"}},
    )
    await network.send(env)

    # Settle BEFORE registering
    env_settle = _make_envelope("promise.settle", {"id": awaited_id, "state": "resolved", "value": {}})
    await network.send(env_settle)

    _seed_task(network, awaiter_id, subject)
    sub = await network.subscribe(subject)
    received: list[dict] = []

    async def _collect():
        async for msg in sub.messages:
            received.append(json.loads(msg.data))
            break

    collect_task = asyncio.create_task(_collect())

    env_cb = _make_envelope("promise.register_callback", {"awaited": awaited_id, "awaiter": awaiter_id})
    await network.send(env_cb)

    await asyncio.wait_for(collect_task, timeout=HANG_DEADLINE)
    await sub.unsubscribe()

    assert len(received) == 1
    assert received[0]["kind"] == "execute"
