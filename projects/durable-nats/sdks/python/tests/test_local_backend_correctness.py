"""Regression tests for correctness divergences between LocalNetwork and the Rust engine.

Each test is annotated with the specific fix it covers so failures are easy to trace.
"""

from __future__ import annotations

import asyncio
import json
import time

import pytest

from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import ServerError, publish_subject
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


def _now_ms() -> int:
    return int(time.time() * 1000)


def _seed_task(
    network: LocalNetwork,
    task_id: str,
    target_subject: str,
    *,
    state: str = "pending",
) -> None:
    now = _now_ms()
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
        "state": state,
        "version": 1,
        "resumes": [],
        "ttl": 30_000,
        "pid": None,
    }


def _seed_acquired_task(
    network: LocalNetwork,
    task_id: str,
    target_subject: str,
    *,
    version: int = 1,
    state: str = "acquired",
) -> None:
    _seed_task(network, task_id, target_subject, state=state)
    task = network._tasks[task_id]
    task["version"] = version
    task["pid"] = "owner"
    task["lease_expires_at"] = _now_ms() + 30_000


def _task_mutation(operation: str, task_id: str, version: int) -> dict:
    if operation == "task.release":
        return {"id": task_id, "version": version}
    if operation == "task.suspend":
        return {"id": task_id, "version": version, "actions": []}
    return {
        "id": task_id,
        "version": version,
        "action": {"id": task_id, "state": "resolved", "value": {}},
    }


async def test_worker_announce_reports_reoffer_counts_like_the_engine():
    network = LocalNetwork()

    resp = await network.send(
        _make_envelope(
            "worker.announce",
            {
                "group": "announce-group",
                "declaration": [{"function": "work", "version": "v1"}],
            },
        )
    )

    assert resp.head.status == 200
    assert resp.data == {"reoffered": 0, "truncated": False}


async def test_worker_announce_rejects_an_empty_group():
    network = LocalNetwork()

    with pytest.raises(ServerError) as exc_info:
        await network.send(
            _make_envelope(
                "worker.announce", {"group": "", "declaration": []}
            )
        )

    assert exc_info.value.status == 400
    assert exc_info.value.data["error"] == "bad request"


@pytest.mark.parametrize(
    "operation", ["task.release", "task.suspend", "task.fulfill"]
)
async def test_task_mutation_rejects_a_stale_version(operation: str):
    network = LocalNetwork()
    task_id = f"stale-version-{operation}"
    _seed_acquired_task(
        network,
        task_id,
        publish_subject("stale-version-group"),
        version=2,
    )

    with pytest.raises(ServerError) as exc_info:
        await network.send(
            _make_envelope(operation, _task_mutation(operation, task_id, 1))
        )

    assert exc_info.value.status == 409
    assert exc_info.value.data["error"] == "conflict"
    assert network._tasks[task_id]["state"] == "acquired"
    assert network._tasks[task_id]["version"] == 2
    assert network._promises[task_id]["state"] == "pending"


@pytest.mark.parametrize("version", [0, 2, None])
async def test_task_acquire_rejects_a_version_the_task_does_not_hold(version):
    """The engine refuses an acquire whose version differs from the task's,
    and treats a missing version as one no task holds."""
    network = LocalNetwork()
    task_id = f"stale-acquire-{version}"
    _seed_task(network, task_id, publish_subject("stale-acquire-group"))
    body = {"id": task_id, "pid": "late-worker", "ttl": 30_000}
    if version is not None:
        body["version"] = version

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.acquire", body))

    assert exc_info.value.status == 409
    assert exc_info.value.data["error"] == "conflict"
    assert network._tasks[task_id]["state"] == "pending"
    assert network._tasks[task_id]["version"] == 1
    assert network._tasks[task_id]["pid"] is None


async def test_task_acquire_claims_the_version_the_task_holds():
    network = LocalNetwork()
    task_id = "current-acquire"
    _seed_task(network, task_id, publish_subject("current-acquire-group"))

    resp = await network.send(
        _make_envelope(
            "task.acquire",
            {"id": task_id, "version": 1, "pid": "worker", "ttl": 30_000},
        )
    )

    assert resp.head.status == 200
    assert network._tasks[task_id]["state"] == "acquired"
    assert network._tasks[task_id]["version"] == 2


@pytest.mark.parametrize("version", [2, None])
async def test_refused_acquire_leaves_no_task_for_a_promise_without_one(version):
    """A refused acquire must not keep the task it would have created."""
    network = LocalNetwork()
    task_id = f"taskless-acquire-{version}"
    _seed_task(network, task_id, publish_subject("taskless-acquire-group"))
    del network._tasks[task_id]
    body = {"id": task_id, "pid": "late-worker", "ttl": 30_000}
    if version is not None:
        body["version"] = version

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.acquire", body))

    assert exc_info.value.status == 409
    assert task_id not in network._tasks


async def test_acquire_creates_the_task_for_a_promise_without_one():
    network = LocalNetwork()
    task_id = "taskless-first-acquire"
    _seed_task(network, task_id, publish_subject("taskless-first-group"))
    del network._tasks[task_id]

    resp = await network.send(
        _make_envelope(
            "task.acquire",
            {"id": task_id, "version": 0, "pid": "worker", "ttl": 30_000},
        )
    )

    assert resp.head.status == 200
    assert network._tasks[task_id]["state"] == "acquired"
    assert network._tasks[task_id]["version"] == 1


@pytest.mark.parametrize("backing", ["settled", "timed_out"])
@pytest.mark.parametrize(
    "operation", ["task.release", "task.suspend", "task.fulfill"]
)
async def test_task_mutation_rejects_a_task_whose_backing_promise_is_gone(
    operation: str, backing: str
):
    """The engine refuses with a bare 409 conflict when the task's own promise
    is no longer pending, whatever promise a fulfill action targets."""
    network = LocalNetwork()
    task_id = f"stale-backing-{operation}-{backing}"
    _seed_acquired_task(
        network, task_id, publish_subject("stale-backing-group"), version=1
    )
    now = _now_ms()
    network._promises["other-target"] = {
        "id": "other-target",
        "state": "pending",
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }
    if backing == "settled":
        network._promises[task_id]["state"] = "resolved"
    else:
        network._promises[task_id]["timeoutAt"] = now - 1
    body = _task_mutation(operation, task_id, 1)
    if operation == "task.fulfill":
        body["action"]["id"] = "other-target"

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope(operation, body))

    assert exc_info.value.status == 409
    assert exc_info.value.data["error"] == "conflict"
    assert network._promises["other-target"]["state"] == "pending"


@pytest.mark.parametrize(
    "operation", ["task.release", "task.suspend", "task.fulfill"]
)
async def test_task_mutation_accepts_the_current_version(operation: str):
    network = LocalNetwork()
    task_id = f"current-{operation}"
    _seed_acquired_task(
        network, task_id, publish_subject("current-group"), version=2
    )

    resp = await network.send(
        _make_envelope(operation, _task_mutation(operation, task_id, 2))
    )

    assert resp.head.status == 200


@pytest.mark.parametrize(
    "operation", ["task.release", "task.suspend", "task.fulfill"]
)
async def test_task_mutation_rejects_a_caller_that_no_longer_owns_the_task(
    operation: str,
):
    network = LocalNetwork()
    task_id = f"stale-owner-{operation}"
    _seed_acquired_task(
        network,
        task_id,
        publish_subject("stale-owner-group"),
        version=2,
        state="pending",
    )

    with pytest.raises(ServerError) as exc_info:
        await network.send(
            _make_envelope(operation, _task_mutation(operation, task_id, 2))
        )

    assert exc_info.value.status == 409
    assert exc_info.value.data["error"] == "conflict"
    assert network._tasks[task_id]["state"] == "pending"
    assert network._tasks[task_id]["version"] == 2
    assert network._promises[task_id]["state"] == "pending"


# ---------------------------------------------------------------------------
# Fix 1: register_callback on already-settled promise with a SUSPENDED awaiter
# ---------------------------------------------------------------------------


async def test_register_callback_already_settled_suspended_awaiter_wakes():
    """A suspended awaiter must transition to pending and receive an execute push
    when register_callback is called and the awaited promise is already settled.

    Rust ref: promises.rs handle_promise_register_callback, lines 408-416.
    """
    network = LocalNetwork()
    awaited_id = "cb-settled-susp-awaited"
    awaiter_id = "cb-settled-susp-awaiter"
    subject = publish_subject("cb-settled-susp-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {"workflow:external": "true"},
    }))
    await network.send(_make_envelope("promise.settle", {
        "id": awaited_id,
        "state": "resolved",
        "value": {},
    }))

    _seed_task(network, awaiter_id, subject, state="suspended")
    sub = await network.subscribe(subject)
    received: list[dict] = []

    async def _collect() -> None:
        async for msg in sub.messages:
            received.append(json.loads(msg.data))
            break

    collect_task = asyncio.create_task(_collect())

    await network.send(_make_envelope("promise.register_callback", {
        "awaited": awaited_id,
        "awaiter": awaiter_id,
    }))

    await asyncio.wait_for(collect_task, timeout=HANG_DEADLINE)
    await sub.unsubscribe()

    assert len(received) == 1
    assert received[0]["kind"] == "execute"
    assert received[0]["data"]["task"]["id"] == awaiter_id

    assert network._tasks[awaiter_id]["state"] == "pending"


async def test_task_suspend_already_settled_awaited_suspended_awaiter_wakes():
    """task.suspend with an already-settled awaited must transition the
    acquired task to pending and deliver an execute push.

    Rust ref: tasks.rs handle_task_suspend, lines 428-432 (should_resume path).
    """
    network = LocalNetwork()
    awaited_id = "susp-settled-awaited"
    awaiter_id = "susp-settled-awaiter"
    subject = publish_subject("susp-settled-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {"workflow:external": "true"},
    }))
    await network.send(_make_envelope("promise.settle", {
        "id": awaited_id,
        "state": "resolved",
        "value": {},
    }))

    _seed_acquired_task(network, awaiter_id, subject)
    sub = await network.subscribe(subject)
    received: list[dict] = []

    async def _collect() -> None:
        async for msg in sub.messages:
            received.append(json.loads(msg.data))
            break

    collect_task = asyncio.create_task(_collect())

    await network.send(_make_envelope("task.suspend", {
        "id": awaiter_id,
        "version": 1,
        "actions": [{"awaiter": awaiter_id, "awaited": awaited_id}],
    }))

    await asyncio.wait_for(collect_task, timeout=HANG_DEADLINE)
    await sub.unsubscribe()

    assert len(received) == 1
    assert received[0]["kind"] == "execute"
    assert received[0]["data"]["task"]["id"] == awaiter_id

    assert network._tasks[awaiter_id]["state"] == "pending"


# ---------------------------------------------------------------------------
# Fix 2: callback dedup - same (awaiter, awaited) pair must not produce
#         duplicate resume dispatches
# ---------------------------------------------------------------------------


async def test_register_callback_dedup_no_duplicate_execute():
    """Registering the same (awaiter, awaited) pair twice must produce exactly
    one execute push when the awaited promise settles.

    Rust ref: promises.rs handle_promise_register_callback, lines 391-394.
    """
    network = LocalNetwork()
    awaited_id = "cb-dedup-awaited"
    awaiter_id = "cb-dedup-awaiter"
    subject = publish_subject("cb-dedup-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {"workflow:external": "true"},
    }))
    _seed_task(network, awaiter_id, subject)

    sub = await network.subscribe(subject)
    received: list[dict] = []

    async def _collect() -> None:
        async for msg in sub.messages:
            received.append(json.loads(msg.data))
            if len(received) >= 2:
                break

    collect_task = asyncio.create_task(_collect())

    cb_env = _make_envelope("promise.register_callback", {
        "awaited": awaited_id,
        "awaiter": awaiter_id,
    })
    await network.send(cb_env)
    await network.send(cb_env)

    await network.send(_make_envelope("promise.settle", {
        "id": awaited_id,
        "state": "resolved",
        "value": {},
    }))

    await asyncio.sleep(0.3)
    collect_task.cancel()
    await sub.unsubscribe()

    assert len(received) == 1, f"expected 1 execute push, got {len(received)}"


async def test_task_suspend_dedup_no_duplicate_execute():
    """A second suspend is refused once the first changes the task state, so
    the awaited promise still produces exactly one execute push.

    Rust ref: tasks.rs handle_task_suspend, lines 450-455.
    """
    network = LocalNetwork()
    awaited_id = "susp-dedup-awaited"
    awaiter_id = "susp-dedup-awaiter"
    subject = publish_subject("susp-dedup-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {"workflow:external": "true"},
    }))
    _seed_acquired_task(network, awaiter_id, subject)

    sub = await network.subscribe(subject)
    received: list[dict] = []

    async def _collect() -> None:
        async for msg in sub.messages:
            received.append(json.loads(msg.data))
            if len(received) >= 2:
                break

    collect_task = asyncio.create_task(_collect())

    suspend_env = _make_envelope("task.suspend", {
        "id": awaiter_id,
        "version": 1,
        "actions": [{"awaiter": awaiter_id, "awaited": awaited_id}],
    })
    await network.send(suspend_env)
    with pytest.raises(ServerError) as exc_info:
        await network.send(suspend_env)
    assert exc_info.value.status == 409

    await network.send(_make_envelope("promise.settle", {
        "id": awaited_id,
        "state": "resolved",
        "value": {},
    }))

    await asyncio.sleep(0.3)
    collect_task.cancel()
    await sub.unsubscribe()

    assert len(received) == 1, f"expected 1 execute push, got {len(received)}"


# ---------------------------------------------------------------------------
# Fix 3: task.fulfill must validate action and promise BEFORE mutating task
# ---------------------------------------------------------------------------


async def test_task_fulfill_missing_action_returns_400_task_not_mutated():
    """task.fulfill with no action must return 400, leaving the task unchanged.

    Rust ref: tasks.rs handle_task_fulfill, lines 538-543.
    """
    network = LocalNetwork()
    task_id = "fulfill-no-action"

    _seed_acquired_task(network, task_id, publish_subject("fulfill-no-action"))

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.fulfill", {
            "id": task_id,
            "version": 1,
            "action": {},
        }))
    assert exc_info.value.status == 400
    assert network._tasks[task_id]["state"] == "acquired"


async def test_task_fulfill_missing_promise_returns_409_task_not_mutated():
    """task.fulfill referencing a non-existent settle-target promise must
    return 409 (missing backing promise is a conflict, not a 404), leaving
    the task in its current state.

    Rust ref: tasks.rs handle_task_fulfill, backing-promise check.
    """
    network = LocalNetwork()
    task_id = "fulfill-no-promise"

    _seed_acquired_task(network, task_id, publish_subject("fulfill-no-promise"))

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.fulfill", {
            "id": task_id,
            "version": 1,
            "action": {"id": "no-such-promise", "state": "resolved", "value": {}},
        }))
    assert exc_info.value.status == 409
    assert network._tasks[task_id]["state"] == "acquired"


# ---------------------------------------------------------------------------
# Fix 4: settling an already-settled promise must not produce duplicate
#         side effects (settled_at unchanged, no duplicate unblock dispatches)
# ---------------------------------------------------------------------------


async def test_settle_already_settled_no_duplicate_unblock():
    """Settling an already-settled promise must not fire duplicate unblock
    pushes and must leave settled_at unchanged.

    Rust ref: promises.rs apply_promise_settle, lines 306-309.
    """
    network = LocalNetwork()
    awaited_id = "idempotent-settle"
    subject = publish_subject("idempotent-settle-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {},
    }))

    network._listeners.setdefault(awaited_id, []).append(subject)
    sub = await network.subscribe(subject)
    received: list[dict] = []

    async def _collect() -> None:
        async for msg in sub.messages:
            received.append(json.loads(msg.data))
            if len(received) >= 2:
                break

    collect_task = asyncio.create_task(_collect())

    r1 = await network.send(_make_envelope("promise.settle", {
        "id": awaited_id,
        "state": "resolved",
        "value": {},
    }))
    settled_at_first = r1.data["promise"]["settledAt"]

    r2 = await network.send(_make_envelope("promise.settle", {
        "id": awaited_id,
        "state": "resolved",
        "value": {},
    }))
    settled_at_second = r2.data["promise"]["settledAt"]

    await asyncio.sleep(0.3)
    collect_task.cancel()
    await sub.unsubscribe()

    assert settled_at_first == settled_at_second, "settledAt must not change on re-settle"
    assert len(received) == 1, f"expected 1 unblock push, got {len(received)}"


# ---------------------------------------------------------------------------
# Fix 5: schedule.create with a cron that has no future occurrence must error
# ---------------------------------------------------------------------------


async def test_schedule_create_past_only_cron_returns_400():
    """schedule.create with an @-style or fixed cron that cannot fire in the
    future must return 400 rather than storing next_run_at=now.

    Rust ref: schedules.rs handle_schedule_create, lines 137-147.

    We use a year-2000 fixed date to guarantee the expression has already passed.
    """
    network = LocalNetwork()

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("schedule.create", {
            "id": "bad-cron",
            "cron": "0 0 1 1 * 2000",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60_000,
        }))
    assert exc_info.value.status == 400


async def test_schedule_create_invalid_cron_returns_400():
    """schedule.create with a malformed cron expression must return 400."""
    network = LocalNetwork()

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("schedule.create", {
            "id": "invalid-cron",
            "cron": "not-a-cron",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60_000,
        }))
    assert exc_info.value.status == 400


async def test_schedule_create_valid_cron_stores_next_run_at_in_future():
    """A valid cron must store next_run_at strictly after now."""
    network = LocalNetwork()

    now_before = _now_ms()
    resp = await network.send(_make_envelope("schedule.create", {
        "id": "good-cron",
        "cron": "* * * * *",
        "promiseId": "p-{{.id}}",
        "promiseTimeout": 60_000,
    }))
    assert resp.head.status == 200
    assert resp.data["schedule"]["nextRunAt"] > now_before


# ---------------------------------------------------------------------------
# Fix 6: task.acquire / task.release / task.suspend must return 409 when the
#        task's own backing promise is missing, settled, or past its timeout.
#        Task-missing itself stays 404.
# ---------------------------------------------------------------------------


async def test_task_acquire_missing_backing_promise_returns_409():
    network = LocalNetwork()
    task_id = "acquire-no-promise"
    network._tasks[task_id] = {
        "id": task_id, "state": "pending", "version": 0,
        "resumes": [], "ttl": 30_000, "pid": None,
    }

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.acquire", {"id": task_id, "version": 0, "pid": "p1"}))
    assert exc_info.value.status == 409


async def test_task_acquire_settled_backing_promise_returns_409():
    network = LocalNetwork()
    task_id = "acquire-settled-promise"
    now = _now_ms()
    network._promises[task_id] = {
        "id": task_id, "state": "resolved", "param": {}, "value": {},
        "tags": {}, "timeoutAt": now + 3_600_000, "createdAt": now,
    }
    network._tasks[task_id] = {
        "id": task_id, "state": "pending", "version": 0,
        "resumes": [], "ttl": 30_000, "pid": None,
    }

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.acquire", {"id": task_id, "version": 0, "pid": "p1"}))
    assert exc_info.value.status == 409


async def test_task_acquire_timed_out_backing_promise_returns_409():
    network = LocalNetwork()
    task_id = "acquire-timed-out-promise"
    now = _now_ms()
    network._promises[task_id] = {
        "id": task_id, "state": "pending", "param": {}, "value": {},
        "tags": {}, "timeoutAt": now - 1_000, "createdAt": now - 5_000,
    }
    network._tasks[task_id] = {
        "id": task_id, "state": "pending", "version": 0,
        "resumes": [], "ttl": 30_000, "pid": None,
    }

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.acquire", {"id": task_id, "version": 0, "pid": "p1"}))
    assert exc_info.value.status == 409


async def test_task_acquire_missing_task_returns_404():
    """Task-missing itself must stay 404, distinct from the backing-promise 409."""
    network = LocalNetwork()
    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.acquire", {"id": "no-such-task", "version": 0, "pid": "p1"}))
    assert exc_info.value.status == 404


async def test_task_release_missing_backing_promise_returns_409():
    network = LocalNetwork()
    task_id = "release-no-promise"
    network._tasks[task_id] = {
        "id": task_id, "state": "acquired", "version": 1,
        "resumes": [], "ttl": 30_000, "pid": "p1",
    }

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.release", {"id": task_id}))
    assert exc_info.value.status == 409


async def test_task_release_missing_task_returns_404():
    network = LocalNetwork()
    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.release", {"id": "no-such-task"}))
    assert exc_info.value.status == 404


async def test_task_suspend_missing_backing_promise_returns_409():
    network = LocalNetwork()
    task_id = "suspend-no-promise"
    network._tasks[task_id] = {
        "id": task_id, "state": "acquired", "version": 1,
        "resumes": [], "ttl": 30_000, "pid": "p1",
    }

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.suspend", {"id": task_id, "actions": []}))
    assert exc_info.value.status == 409


async def test_task_suspend_missing_task_returns_404():
    network = LocalNetwork()
    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.suspend", {"id": "no-such-task", "actions": []}))
    assert exc_info.value.status == 404


# ---------------------------------------------------------------------------
# Fix 7: task.suspend actions referencing an unknown awaited promise must
#        return 422. This is distinct from the task's own backing-promise
#        409 check above.
# ---------------------------------------------------------------------------


async def test_task_suspend_awaited_promise_not_found_returns_422():
    network = LocalNetwork()
    task_id = "suspend-awaited-missing"
    subject = publish_subject("suspend-awaited-missing-group")
    _seed_acquired_task(network, task_id, subject)

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.suspend", {
            "id": task_id,
            "version": 1,
            "actions": [{"awaiter": task_id, "awaited": "no-such-awaited-promise"}],
        }))
    assert exc_info.value.status == 422


# ---------------------------------------------------------------------------
# Fix 8: settling a promise must unconditionally fulfill a same-id task,
#        regardless of whether the promise carries a workflow:target tag.
# ---------------------------------------------------------------------------


async def test_promise_settle_fulfills_same_id_task_without_target():
    network = LocalNetwork()
    task_id = "settle-fulfill-no-target"
    now = _now_ms()

    await network.send(_make_envelope("promise.create", {
        "id": task_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {},
    }))
    network._tasks[task_id] = {
        "id": task_id, "state": "acquired", "version": 1,
        "resumes": [], "ttl": 30_000, "pid": "p1",
    }

    await network.send(_make_envelope("promise.settle", {
        "id": task_id,
        "state": "resolved",
        "value": {},
    }))

    assert network._tasks[task_id]["state"] == "fulfilled"


# ---------------------------------------------------------------------------
# Fix 9: task.create semantics for existing vs fresh promises.
# ---------------------------------------------------------------------------


async def test_task_create_action_without_target_returns_400():
    """The `workflow:target` check on the nested action runs before any
    existing-promise lookup, so a targetless action is rejected outright.

    Rust ref: tasks.rs handle_task_create, lines 270-291.
    """
    network = LocalNetwork()
    promise_id = "create-no-target"

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.create", {
            "action": {"id": promise_id},
            "pid": "p1",
        }))
    assert exc_info.value.status == 400


async def test_task_create_existing_promise_without_target_returns_422():
    network = LocalNetwork()
    promise_id = "create-existing-no-target"
    now = _now_ms()
    network._promises[promise_id] = {
        "id": promise_id, "state": "pending", "param": {}, "value": {},
        "tags": {}, "timeoutAt": now + 3_600_000, "createdAt": now,
    }

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.create", {
            "action": {"id": promise_id, "tags": {"workflow:target": "nats://some-subject"}},
            "pid": "p1",
        }))
    assert exc_info.value.status == 422


async def test_task_create_existing_targeted_promise_without_task_returns_409():
    network = LocalNetwork()
    promise_id = "create-existing-targeted-no-task"
    now = _now_ms()
    network._promises[promise_id] = {
        "id": promise_id, "state": "pending", "param": {}, "value": {},
        "tags": {"workflow:target": "nats://some-subject"},
        "timeoutAt": now + 3_600_000, "createdAt": now,
    }

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.create", {
            "action": {"id": promise_id, "tags": {"workflow:target": "nats://some-subject"}},
            "pid": "p1",
        }))
    assert exc_info.value.status == 409


async def test_task_create_fresh_targeted_promise_yields_pending_and_acquired():
    network = LocalNetwork()
    promise_id = "create-fresh-targeted"

    resp = await network.send(_make_envelope("task.create", {
        "action": {"id": promise_id, "param": {}, "tags": {"workflow:target": "nats://some-subject"}},
        "pid": "p1",
        "ttl": 30_000,
    }))

    assert resp.head.status == 200
    assert resp.data["promise"]["state"] == "pending"
    assert resp.data["task"]["state"] == "acquired"
    assert resp.data["task"]["version"] == 1


# ---------------------------------------------------------------------------
# Fix 10: promise.register_callback requires the awaited promise to be
#         external (workflow:target, workflow:timer=="true", or
#         workflow:external=="true").
# ---------------------------------------------------------------------------


async def test_register_callback_non_external_awaited_returns_422():
    """Rust ref: promises.rs handle_promise_register_callback (is_external check)."""
    network = LocalNetwork()
    awaited_id = "cb-non-external-awaited"
    awaiter_id = "cb-non-external-awaiter"
    subject = publish_subject("cb-non-external-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {},
    }))
    _seed_task(network, awaiter_id, subject)

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("promise.register_callback", {
            "awaited": awaited_id,
            "awaiter": awaiter_id,
        }))
    assert exc_info.value.status == 422
    assert "not external" in exc_info.value.data["error"]


@pytest.mark.parametrize(
    "tags",
    [
        {"workflow:target": "nats://some-subject"},
        {"workflow:timer": "true"},
        {"workflow:external": "true"},
    ],
)
async def test_register_callback_external_awaited_succeeds(tags):
    network = LocalNetwork()
    awaited_id = f"cb-external-awaited-{tags}"
    awaiter_id = f"cb-external-awaiter-{tags}"
    subject = publish_subject("cb-external-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": tags,
    }))
    _seed_task(network, awaiter_id, subject)

    resp = await network.send(_make_envelope("promise.register_callback", {
        "awaited": awaited_id,
        "awaiter": awaiter_id,
    }))
    assert resp.head.status == 200


# ---------------------------------------------------------------------------
# Fix 11: promise.register_listener requires the awaited promise to be
#         external (workflow:target, workflow:timer=="true", or
#         workflow:external=="true").
# ---------------------------------------------------------------------------


async def test_register_listener_non_external_awaited_returns_422():
    """Rust ref: promises.rs handle_promise_register_listener (is_external check)."""
    network = LocalNetwork()
    awaited_id = "listener-non-external-awaited"
    subject = publish_subject("listener-non-external-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": {},
    }))

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("promise.register_listener", {
            "awaited": awaited_id,
            "address": subject,
        }))
    assert exc_info.value.status == 422
    assert "not external" in exc_info.value.data["error"]


@pytest.mark.parametrize(
    "tags",
    [
        {"workflow:target": "nats://some-subject"},
        {"workflow:timer": "true"},
        {"workflow:external": "true"},
    ],
)
async def test_register_listener_external_awaited_succeeds(tags):
    network = LocalNetwork()
    awaited_id = f"listener-external-awaited-{tags}"
    subject = publish_subject("listener-external-group")

    now = _now_ms()
    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": now + 3_600_000,
        "param": {},
        "tags": tags,
    }))

    resp = await network.send(_make_envelope("promise.register_listener", {
        "awaited": awaited_id,
        "address": subject,
    }))
    assert resp.head.status == 200
    assert network._listeners[awaited_id] == [subject]


# ---------------------------------------------------------------------------
# Fix 11: a timer can never be targeted (tags_timer_targeted).
#
# Rust ref: protocol.rs tags_timer_targeted, enforced in promises.rs
# handle_promise_create, tasks.rs handle_task_create, and schedules.rs
# handle_schedule_create.
# ---------------------------------------------------------------------------


async def test_promise_create_timer_targeted_returns_400():
    network = LocalNetwork()
    promise_id = "timer-targeted-promise"

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("promise.create", {
            "id": promise_id,
            "timeoutAt": _now_ms() + 3_600_000,
            "param": {},
            "tags": {"workflow:timer": "true", "workflow:target": "nats://some-subject"},
        }))
    assert exc_info.value.status == 400
    assert promise_id not in network._promises


async def test_promise_create_timer_with_empty_target_is_allowed():
    network = LocalNetwork()

    resp = await network.send(_make_envelope("promise.create", {
        "id": "timer-empty-target-promise",
        "timeoutAt": _now_ms() + 3_600_000,
        "param": {},
        "tags": {"workflow:timer": "true", "workflow:target": ""},
    }))
    assert resp.head.status == 200


async def test_promise_create_timer_targeted_rejected_even_on_retry():
    """The timer-targeted guard runs before the idempotent existing-id
    lookup, so a retried request is rejected every time, not just the first."""
    network = LocalNetwork()
    data = {
        "id": "timer-targeted-retry",
        "timeoutAt": _now_ms() + 3_600_000,
        "param": {},
        "tags": {"workflow:timer": "true", "workflow:target": "nats://some-subject"},
    }

    for _ in range(2):
        with pytest.raises(ServerError) as exc_info:
            await network.send(_make_envelope("promise.create", data))
        assert exc_info.value.status == 400


async def test_task_create_timer_targeted_action_returns_400():
    network = LocalNetwork()

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("task.create", {
            "action": {
                "id": "timer-targeted-task",
                "tags": {"workflow:timer": "true", "workflow:target": "nats://some-subject"},
            },
            "pid": "p1",
        }))
    assert exc_info.value.status == 400


async def test_schedule_create_timer_targeted_promise_tags_returns_400():
    network = LocalNetwork()

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("schedule.create", {
            "id": "timer-targeted-schedule",
            "cron": "* * * * *",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60_000,
            "promiseTags": {"workflow:timer": "true", "workflow:target": "nats://some-subject"},
        }))
    assert exc_info.value.status == 400
    assert "timer-targeted-schedule" not in network._schedules


# ---------------------------------------------------------------------------
# Fix 12: workflow:scope == "global" counts as external.
#
# Rust ref: store.rs StoredPromise::is_external.
# ---------------------------------------------------------------------------


async def test_register_listener_global_scope_awaited_succeeds():
    network = LocalNetwork()
    awaited_id = "listener-global-scope-awaited"
    subject = publish_subject("listener-global-scope-group")

    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": _now_ms() + 3_600_000,
        "param": {},
        "tags": {"workflow:scope": "global"},
    }))

    resp = await network.send(_make_envelope("promise.register_listener", {
        "awaited": awaited_id,
        "address": subject,
    }))
    assert resp.head.status == 200
    assert network._listeners[awaited_id] == [subject]


async def test_register_listener_non_global_scope_is_not_external():
    network = LocalNetwork()
    awaited_id = "listener-non-global-scope-awaited"
    subject = publish_subject("listener-non-global-scope-group")

    await network.send(_make_envelope("promise.create", {
        "id": awaited_id,
        "timeoutAt": _now_ms() + 3_600_000,
        "param": {},
        "tags": {"workflow:scope": "local"},
    }))

    with pytest.raises(ServerError) as exc_info:
        await network.send(_make_envelope("promise.register_listener", {
            "awaited": awaited_id,
            "address": subject,
        }))
    assert exc_info.value.status == 422
