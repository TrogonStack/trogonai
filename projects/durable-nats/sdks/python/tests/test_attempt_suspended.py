"""A leased attempt ends once the server has suspended its task."""

from __future__ import annotations

import base64
import json
import time

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine, TaskLease, _make_envelope
from durable_nats_sdk.errors import AttemptSuspendedError
from durable_nats_sdk.local_network import LocalNetwork

pytestmark = pytest.mark.asyncio

TASK_ID = "suspend-root"


async def _acquired_task(network: LocalNetwork) -> TaskLease:
    now = int(time.time() * 1000)
    param = json.dumps({"func": "workflow", "args": [], "kwargs": {}}, separators=(",", ":")).encode()
    action = {
        "id": TASK_ID,
        "timeoutAt": now + 1_000_000,
        "param": {"data": base64.urlsafe_b64encode(param).rstrip(b"=").decode()},
        "tags": {"workflow:target": "workers.test-group"},
    }
    await network.send(_make_envelope("promise.create", action))
    resp = await network.send(
        _make_envelope("task.create", {"pid": "p", "ttl": 30_000, "action": action})
    )
    return TaskLease(TASK_ID, resp.data["task"]["version"])


def _engine(network: LocalNetwork, lease: TaskLease | None) -> CoroutineEngine:
    return CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={},
        task_id=TASK_ID,
        pid="p",
        worker_target="workers.test-group",
        lease=lease,
    )


async def test_leased_attempt_ends_after_a_successful_suspend():
    network = LocalNetwork()
    lease = await _acquired_task(network)
    ran_after_call = []

    def workflow(ctx: Context):
        value = yield ctx.lfc.run("remote")
        ran_after_call.append(value)
        return value

    with pytest.raises(AttemptSuspendedError) as excinfo:
        await _engine(network, lease).run(workflow, (), {})

    assert excinfo.value.task_id == TASK_ID
    assert excinfo.value.awaited_id == f"{TASK_ID}/0"
    assert ran_after_call == []
    assert network._tasks[TASK_ID]["state"] == "suspended"


async def test_run_unless_aborted_lets_the_suspended_attempt_end_unchanged():
    network = LocalNetwork()
    lease = await _acquired_task(network)

    def workflow(ctx: Context):
        return (yield ctx.lfc.run("remote"))

    with pytest.raises(AttemptSuspendedError):
        await _engine(network, lease).run_unless_aborted(workflow, (), {})


class _AwaitedAlreadySettledNetwork(LocalNetwork):
    async def send(self, envelope):
        resp = await super().send(envelope)
        if envelope.kind == "task.suspend":
            resp.head.status = 300
            value = base64.urlsafe_b64encode(b"7").rstrip(b"=").decode()
            awaited = envelope.data["actions"][0]["data"]["awaited"]
            await self.send(
                _make_envelope("promise.settle", {"id": awaited, "state": "resolved", "value": {"data": value}})
            )
        return resp


async def test_attempt_carries_on_when_the_awaited_promise_already_settled():
    network = _AwaitedAlreadySettledNetwork()
    lease = await _acquired_task(network)

    def workflow(ctx: Context):
        return (yield ctx.lfc.run("remote")) + 1

    assert await _engine(network, lease).run(workflow, (), {}) == 8
