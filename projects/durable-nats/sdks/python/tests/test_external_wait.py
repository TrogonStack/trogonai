"""One-time external waits: workflow side and client-side settlement."""

from __future__ import annotations

import asyncio
import json

import httpx
import pytest

from durable_nats_sdk import ExternalWaitNotExternalError, NotExternalError
from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.connect_network import ConnectNetwork
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine, TaskLease, _make_envelope
from durable_nats_sdk.errors import AttemptSuspendedError
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import LazyNatsNetwork, ServerError, UnknownReplyError
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import CallKind, Completed, Failed, NewEffect
from durable_nats_sdk.waits import (
    EXTERNAL_WAIT_TAG,
    EXTERNAL_WAIT_TIMEOUT_AT,
    ExternalWaitId,
    external_wait_create_data,
)
from tests._timeouts import HANG_DEADLINE
from tests.test_child_suspend_e2e import (
    _client,
    _E2E_ENABLED,
    _running,
    _SKIP_MSG,
    _wait_for_task_state,
)

pytestmark = pytest.mark.asyncio

WAIT_ID = "order-42/approval"


async def _wait_until(predicate, timeout: float = HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.01)

    await asyncio.wait_for(poll(), timeout)


async def _start_worker(
    network: LocalNetwork, group: str, fn
) -> tuple:
    worker = Client(network, group, "worker-1").worker()
    worker.register("approval", fn)
    task = asyncio.create_task(worker.start())
    await _wait_until(
        lambda: any(
            not getattr(sub, "_closed", False)
            for sub in network._subs.get(f"workers.{group}", ())
        )
    )
    return worker, task


async def _stop_worker(worker, task: asyncio.Task) -> None:
    await worker.stop()
    await asyncio.wait_for(task, timeout=HANG_DEADLINE)


def _approval(ctx: Context, wait_id: str):
    decision = yield ctx.external(wait_id)
    return "approved" if decision["approved"] else "rejected"


def _execute(task_id: str, version: int) -> bytes:
    return json.dumps(
        {
            "kind": "execute",
            "head": {"serverUrl": ""},
            "data": {"task": {"id": task_id, "version": version}},
        }
    ).encode()


async def test_approval_settled_before_the_waiter_starts() -> None:
    async with Client.local(group="early") as client:
        settled = await client.waits.resolve(WAIT_ID, {"approved": True})
        assert settled.is_resolved
        assert settled.tags[EXTERNAL_WAIT_TAG] == "true"
        assert settled.timeout_at == EXTERNAL_WAIT_TIMEOUT_AT

        worker = client.worker()
        worker.register("approval", _approval)
        task = asyncio.create_task(worker.start())
        await _wait_until(lambda: client.worker_subject in client._network._subs)
        try:
            handle = await client.workflows.start("early-order", "approval", [WAIT_ID])
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "approved"
        finally:
            await _stop_worker(worker, task)


async def test_ctx_external_resumes_a_precreated_external_promise() -> None:
    network = LocalNetwork()
    client = Client(network, "legacy", "worker-1")
    create = external_wait_create_data(ExternalWaitId.parse(WAIT_ID))
    await network.send(_make_envelope("promise.create", create.to_dict()))
    await client.promises.resolve(WAIT_ID, {"approved": True})

    worker, task = await _start_worker(network, "legacy", _approval)
    try:
        handle = await client.workflows.start("legacy-order", "approval", [WAIT_ID])
        assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "approved"
    finally:
        await _stop_worker(worker, task)


async def test_approval_settled_after_the_workflow_suspended() -> None:
    network = LocalNetwork()
    client = Client(network, "late", "worker-1")
    worker, task = await _start_worker(network, "late", _approval)
    try:
        handle = await client.workflows.start("late-order", "approval", [WAIT_ID])
        await _wait_until(
            lambda: network._tasks.get("late-order", {}).get("state") == "suspended"
        )
        assert (await client.waits.get(WAIT_ID)).is_pending

        await client.waits.resolve(WAIT_ID, {"approved": True})

        assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "approved"
        with pytest.raises(ServerError) as exc_info:
            await client.promises.get("late-order/0")
        assert exc_info.value.status == 404
    finally:
        await _stop_worker(worker, task)


async def test_replacement_worker_finishes_a_run_settled_while_no_worker_runs() -> None:
    network = LocalNetwork()
    client = Client(network, "replacement", "worker-1")
    worker, task = await _start_worker(network, "replacement", _approval)
    handle = await client.workflows.start("replacement-order", "approval", [WAIT_ID])
    await _wait_until(
        lambda: network._tasks.get("replacement-order", {}).get("state") == "suspended"
    )
    await _stop_worker(worker, task)

    await client.waits.resolve(WAIT_ID, {"approved": True})
    await client.waits.reject(WAIT_ID, {"reason": "too late"})
    assert (await client.workflows.get("replacement-order")).is_pending

    replacement, replacement_task = await _start_worker(
        network,
        "replacement",
        _approval,
    )
    try:
        network._schedule_push(
            client.worker_subject,
            _execute("replacement-order", network._tasks["replacement-order"]["version"]),
        )
        assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "approved"
    finally:
        await _stop_worker(replacement, replacement_task)


async def test_repeated_identical_settlement_is_accepted() -> None:
    async with Client.local(group="repeat") as client:
        first = await client.waits.resolve(WAIT_ID, {"approved": True})
        repeated = await client.waits.resolve(WAIT_ID, {"approved": True})

        assert repeated.state == "resolved"
        assert repeated.value == first.value


async def test_conflicting_settlement_cannot_overwrite_the_first_decision() -> None:
    async with Client.local(group="conflict") as client:
        first = await client.waits.resolve(WAIT_ID, {"approved": True})
        conflicting = await client.waits.settle(WAIT_ID, {"approved": False})
        rejected = await client.waits.reject(WAIT_ID, {"reason": "too late"})

        assert first.is_resolved
        for settled in (conflicting, rejected):
            assert settled.is_resolved
            assert settled.value == first.value


@pytest.mark.parametrize("method", ["get", "resolve", "reject", "settle"])
@pytest.mark.parametrize("settled", [False, True])
async def test_waits_refuse_ordinary_promises(method: str, settled: bool) -> None:
    async with Client.local(group="approval-collision") as client:
        before = await client.promises.create(WAIT_ID)
        if settled:
            before = await client.promises.resolve(WAIT_ID, "unrelated")

        with pytest.raises(NotExternalError) as caught:
            await getattr(client.waits, method)(WAIT_ID)

        assert caught.value.wait_id == WAIT_ID
        assert isinstance(caught.value, ValueError)
        assert ExternalWaitNotExternalError is NotExternalError
        assert await client.promises.get(WAIT_ID) == before


@pytest.mark.parametrize("status, code", [(404, "future_error"), (503, "unavailable")])
async def test_failed_wait_lookup_never_creates_an_approval(status: int, code: str) -> None:
    paths = []

    def respond(request: httpx.Request) -> httpx.Response:
        paths.append(request.url.path)
        return httpx.Response(status, json={"code": code, "message": "lookup failed"})

    async with httpx.AsyncClient(transport=httpx.MockTransport(respond)) as http:
        network = ConnectNetwork(
            LazyNatsNetwork("nats://localhost:4222", "approval"), "http://engine.test", http
        )
        client = Client(network, "approval", "worker-1")
        with pytest.raises(UnknownReplyError if status == 404 else ServerError) as caught:
            await client.waits.resolve(WAIT_ID, True)
        assert caught.value.status == status
        assert paths == ["/durable_nats.v1.PromiseService/Get"]


async def test_an_unrelated_resolved_promise_is_not_accepted_as_approval() -> None:
    async with Client.local(group="collision") as client:
        await client.promises.create(WAIT_ID)
        await client.promises.resolve(WAIT_ID, "unrelated")

        with pytest.raises(NotExternalError, match="not an external wait"):
            await client.waits.resolve(WAIT_ID, "approved")
        stored = await client.promises.get(WAIT_ID)
        assert JsonCodec().decode(stored.value) == "unrelated"

        def order(ctx: Context):
            try:
                yield ctx.external(WAIT_ID)
            except ValueError as error:
                return str(error)
            return "approved"

        worker = client.worker()
        worker.register("order", order)
        task = asyncio.create_task(worker.start())
        await _wait_until(lambda: client.worker_subject in client._network._subs)
        try:
            handle = await client.workflows.start("collision-order", "order", [])
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == (
                f'promise "{WAIT_ID}" is not an external wait'
            )
        finally:
            await _stop_worker(worker, task)


async def test_rejected_wait_is_delivered_to_the_workflow() -> None:
    async with Client.local(group="rejected") as client:
        await client.waits.reject(WAIT_ID, {"reason": "not approved"})

        def order(ctx: Context):
            try:
                yield ctx.external(WAIT_ID)
            except ValueError:
                return "rejected"
            return "approved"

        worker = client.worker()
        worker.register("order", order)
        task = asyncio.create_task(worker.start())
        await _wait_until(lambda: client.worker_subject in client._network._subs)
        try:
            handle = await client.workflows.start("rejected-order", "order", [])
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "rejected"
        finally:
            await _stop_worker(worker, task)


async def test_ctx_external_rejects_a_plain_promise_with_the_typed_error() -> None:
    network = LocalNetwork()
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": WAIT_ID,
                "timeoutAt": 2_000_000_000_000,
                "param": {},
                "tags": {},
            },
        )
    )

    def order(ctx: Context):
        yield ctx.external(WAIT_ID)

    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={"order": order},
        task_id="typed-collision",
        pid="worker-1",
    )

    with pytest.raises(NotExternalError, match="not an external wait"):
        await engine.run(order, (), {})

    assert issubclass(NotExternalError, ValueError)


class _SpyNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.kinds: list[str] = []

    async def send(self, envelope):
        self.kinds.append(envelope.kind)
        return await super().send(envelope)


async def test_replay_of_a_recorded_wait_does_not_wait_again() -> None:
    network = _SpyNetwork()
    client = Client(network, "replay", "worker-1")

    def workflow(ctx: Context):
        decision = yield ctx.external(WAIT_ID)
        return "approved" if decision["approved"] else "rejected"

    await client.workflows.start("replay-order", "workflow", [])
    acquire = await network.send(
        _make_envelope(
            "task.acquire",
            {"id": "replay-order", "version": 0, "pid": "worker-1", "ttl": 30_000},
        )
    )
    lease = TaskLease("replay-order", acquire.data["task"]["version"])
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={"workflow": workflow},
        task_id="replay-order",
        pid="worker-1",
        lease=lease,
    )

    with pytest.raises(AttemptSuspendedError):
        await engine.run(workflow, (), {})
    await client.waits.resolve(WAIT_ID, {"approved": True})

    network.kinds.clear()
    assert await engine.run(workflow, (), {}) == "approved"
    assert "task.suspend" not in network.kinds
    assert "promise.create" not in network.kinds


async def test_replay_debugger_reads_a_settled_external_wait() -> None:
    network = LocalNetwork()
    client = Client(network, "replay-debugger", "worker-1")

    def workflow(ctx: Context):
        return (yield ctx.external(WAIT_ID))

    await client.waits.resolve(WAIT_ID, "approved")
    await client.workflows.start("debugger-order", "workflow", [])

    report = await replay(network, {"workflow": workflow}, "debugger-order")

    assert report.outcome == Completed("approved", None)
    assert [(call.seq, call.kind) for call in report.calls] == [
        (None, CallKind.EXTERNAL)
    ]


async def test_replay_debugger_halts_at_an_unopened_external_wait() -> None:
    network = LocalNetwork()
    client = Client(network, "replay-debugger", "worker-1")

    def workflow(ctx: Context):
        return (yield ctx.external(WAIT_ID))

    await client.workflows.start("debugger-frontier", "workflow", [])

    report = await replay(network, {"workflow": workflow}, "debugger-frontier")

    assert report.outcome == NewEffect(WAIT_ID, CallKind.EXTERNAL, None)


async def test_replay_debugger_reports_a_plain_promise_as_not_external() -> None:
    network = LocalNetwork()
    client = Client(network, "replay-debugger", "worker-1")
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": WAIT_ID,
                "timeoutAt": 2_000_000_000_000,
                "param": {},
                "tags": {},
            },
        )
    )

    def workflow(ctx: Context):
        return (yield ctx.external(WAIT_ID))

    await client.workflows.start("debugger-collision", "workflow", [])

    report = await replay(network, {"workflow": workflow}, "debugger-collision")

    assert report.outcome == Failed(str(NotExternalError(WAIT_ID)), None)
    assert report.calls == ()


@pytest.mark.parametrize("wait_id", ["", None, 7])
async def test_external_wait_id_is_validated_at_the_boundary(wait_id) -> None:
    with pytest.raises((TypeError, ValueError)):
        ExternalWaitId.parse(wait_id)


@pytest.mark.parametrize("timeout_at", [1.5, True, 2**53, -(2**53)])
async def test_external_wait_timeout_is_validated_before_creating(timeout_at) -> None:
    async with Client.local(group="validation") as client:
        with pytest.raises((TypeError, ValueError)):
            await client.waits.resolve(WAIT_ID, True, timeout_at=timeout_at)
        with pytest.raises(ServerError) as exc_info:
            await client.promises.get(WAIT_ID)
        assert exc_info.value.status == 404


@pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)
async def test_real_broker_replacement_worker_finishes_offline_settlement(live_engine) -> None:
    wait_id = "e2e-order/approval"

    def approval(ctx: Context):
        return (yield ctx.external(wait_id))

    async with _client(live_engine, "e2e-external-wait") as client:
        worker = client.worker()
        worker.register("approval", approval)
        async with _running(worker):
            handle = await client.workflows.start("e2e-order", "approval", [])
            assert (
                await _wait_for_task_state(client, "e2e-order", "suspended", 10.0)
                == "suspended"
            )
            assert (await client.waits.get(wait_id)).is_pending

        await client.waits.resolve(wait_id, "approved offline")
        await client.waits.reject(wait_id, "later decision")
        assert (await client.workflows.get("e2e-order")).is_pending

        replacement = client.worker()
        replacement.register("approval", approval)
        async with _running(replacement):
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == "approved offline"
