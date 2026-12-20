"""Tests for versioned function registry.

Item 5: The worker supports multiple versions of the same function name.
Registration: `worker.register(name, fn, version=N)`.
Dispatch: wire func reference ``name@version`` routes to the correct callable.
"""

from __future__ import annotations

import asyncio
import time
from contextlib import asynccontextmanager

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.worker import Worker, _parse_func_ref
from durable_nats_sdk.retry import ExponentialRetry, NeverRetry
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio


def _make_task_state(network: LocalNetwork, task_id: str, func_ref: str, args: list) -> None:
    """Directly plant promise + task in the local network with the given func_ref."""
    codec = JsonCodec()
    param = codec.encode({"func": func_ref, "args": args, "kwargs": {}})
    now = int(time.time() * 1000)
    network._promises[task_id] = {
        "id": task_id,
        "state": "pending",
        "param": {"data": param.data},
        "value": {},
        "tags": {},
        "timeoutAt": now + 3_600_000,
        "createdAt": now,
    }
    network._tasks[task_id] = {
        "id": task_id,
        "state": "pending",
        "version": 0,
        "resumes": [],
        "ttl": 30_000,
        "pid": None,
    }


class TestParseFuncRef:
    def test_plain_name_is_legacy(self):
        assert _parse_func_ref("my_fn") == ("my_fn", None)

    def test_versioned_name_parsed_correctly(self):
        assert _parse_func_ref("my_fn@2") == ("my_fn", "2")

    def test_versioned_name_v1_explicit(self):
        assert _parse_func_ref("my_fn@1") == ("my_fn", "1")

    def test_version_suffix_is_an_opaque_token(self):
        assert _parse_func_ref("my_fn@bad") == ("my_fn", "bad")


class TestVersionedRegistry:
    async def test_two_versions_dispatch_correctly(self):
        """Dispatching name@1 and name@2 calls the right implementation."""
        network = LocalNetwork()
        pid = "ver-pid"
        group = "ver-group"

        calls: list[tuple[str, int]] = []

        def fn_v1(ctx: Context) -> str:
            calls.append(("v1", 1))
            return "result-v1"

        def fn_v2(ctx: Context) -> str:
            calls.append(("v2", 2))
            return "result-v2"

        worker = Worker(network=network, group=group, pid=pid)
        worker.register("compute", fn_v1, version=1)
        worker.register("compute", fn_v2, version=2)

        # Execute via version 1 wire reference
        task_v1 = "task-compute-v1"
        _make_task_state(network, task_v1, "compute@1", [])
        await worker._execute_task(task_v1, 0)

        # Execute via version 2 wire reference
        task_v2 = "task-compute-v2"
        _make_task_state(network, task_v2, "compute@2", [])
        await worker._execute_task(task_v2, 0)

        assert ("v1", 1) in calls
        assert ("v2", 2) in calls

        from durable_nats_sdk.durable import _make_envelope
        from durable_nats_sdk.wire import Value

        resp1 = await network.send(_make_envelope("promise.get", {"id": task_v1}))
        codec = JsonCodec()
        val1 = codec.decode(Value.model_validate(resp1.data["promise"]["value"]))
        assert val1 == "result-v1"

        resp2 = await network.send(_make_envelope("promise.get", {"id": task_v2}))
        val2 = codec.decode(Value.model_validate(resp2.data["promise"]["value"]))
        assert val2 == "result-v2"

    async def test_plain_name_dispatches_legacy_registration(self):
        """A plain wire reference uses the explicitly registered legacy name."""
        network = LocalNetwork()
        pid = "ver-default-pid"
        group = "ver-default-group"

        calls: list[str] = []

        def legacy(ctx: Context) -> str:
            calls.append("legacy")
            return "from-legacy"

        def fn_v2(ctx: Context) -> str:
            calls.append("v2")
            return "from-v2"

        worker = Worker(network=network, group=group, pid=pid)
        worker.register("myfn", legacy)
        worker.register("myfn", fn_v2, version=2)

        task_id = "task-myfn-default"
        _make_task_state(network, task_id, "myfn", [])
        await worker._execute_task(task_id, 0)

        assert calls == ["legacy"]

    async def test_plain_name_falls_back_to_version_one_for_previous_release(self):
        """An old plain reference still finds a version-1 registration."""
        network = LocalNetwork()
        called = False

        def fn_v1(ctx: Context) -> str:
            nonlocal called
            called = True
            return "from-v1"

        pid = "ver-legacy-v1-pid"
        worker = Worker(network=network, group="ver-legacy-v1", pid=pid)
        worker.register("myfn", fn_v1, version=1)

        task_id = "task-myfn-previous-release"
        _make_task_state(network, task_id, "myfn", [])
        await worker._execute_task(task_id, 0)

        assert called

    async def test_unknown_version_rejects(self):
        """Requesting an unregistered version rejects the promise."""
        network = LocalNetwork()
        pid = "ver-missing-pid"
        group = "ver-missing-group"

        def fn_v1(ctx: Context) -> str:
            return "v1"

        worker = Worker(network=network, group=group, pid=pid)
        worker.register("myfn", fn_v1, version=1)

        task_id = "task-myfn-v99"
        _make_task_state(network, task_id, "myfn@99", [])
        await worker._execute_task(task_id, 0)

        from durable_nats_sdk.durable import _make_envelope
        resp = await network.send(_make_envelope("promise.get", {"id": task_id}))
        assert resp.data["promise"]["state"] == "rejected"


class _ReadyNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.ready = asyncio.Event()

    async def subscribe(self, subject, queue_group=None):
        sub = await super().subscribe(subject, queue_group)
        if queue_group is not None:
            self.ready.set()
        return sub


@asynccontextmanager
async def _running_worker(client: Client, worker: Worker, network: _ReadyNetwork):
    worker_task = asyncio.create_task(worker.start())
    try:
        await asyncio.wait_for(network.ready.wait(), timeout=HANG_DEADLINE)
        yield
    finally:
        worker_task.cancel()
        await worker_task
        await client.close()


@pytest.mark.parametrize("registration_order", [(1, 2), (2, 1)])
@pytest.mark.parametrize("fn_ref", ["charge", "charge@1", "charge@2"])
async def test_versioned_task_keeps_its_interruption_policy(registration_order, fn_ref):
    network = _ReadyNetwork()
    client = Client(network, "versioned", "worker")
    worker = client.worker()
    calls = []

    def charge(ctx: Context):
        calls.append(ctx.corr_id)
        return "charged"

    worker.register("charge", charge)
    for version in registration_order:
        worker.register("charge", charge, version=version, idempotent=version == 2)

    await client.promises.create("payment/inflight/0", tags={"workflow:marker": "inflight"})
    async with _running_worker(client, worker, network):
        handle = await client.workflows.start("payment", fn_ref)
        if fn_ref in ("charge", "charge@2"):
            assert await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE) == "charged"
            assert calls == ["payment"]
        else:
            with pytest.raises(ValueError, match="interrupted"):
                await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
            assert calls == []


@pytest.mark.parametrize("registration_order", [(1, 2), (2, 1)])
@pytest.mark.parametrize("fn_ref", ["charge", "charge@1", "charge@2"])
async def test_versioned_child_keeps_its_interruption_policy(registration_order, fn_ref):
    network = _ReadyNetwork()
    client = Client(network, "versioned", "worker")
    worker = client.worker()
    calls = []

    def charge(ctx: Context):
        calls.append(ctx.corr_id)
        return "charged"

    def workflow(ctx: Context):
        return (yield ctx.step(fn_ref))

    worker.register("charge", charge)
    for version in registration_order:
        worker.register("charge", charge, version=version, idempotent=version == 2)
    worker.register("workflow", workflow)

    await client.promises.create(
        "payment/0",
        param={"func": fn_ref, "args": [], "kwargs": {}},
        tags={"workflow:fn": fn_ref},
    )
    async with _running_worker(client, worker, network):
        handle = await client.workflows.start("payment", "workflow")
        if fn_ref in ("charge", "charge@2"):
            assert await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE) == "charged"
            assert calls == ["payment/0"]
        else:
            with pytest.raises(ValueError, match="interrupted"):
                await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
            assert calls == []


@pytest.mark.parametrize("registration_order", [(1, 2), (2, 1)])
async def test_versioned_task_keeps_its_retry_policy(registration_order):
    network = _ReadyNetwork()
    client = Client(network, "versioned", "worker")
    worker = client.worker()
    calls = []

    def fail(ctx: Context):
        calls.append(ctx.corr_id)
        raise RuntimeError("declined")

    worker.register("charge", fail)
    for version in registration_order:
        retry = ExponentialRetry(max_attempts=3, base_delay_ms=0) if version == 1 else NeverRetry()
        worker.register("charge", fail, version=version, retry=retry)

    async with _running_worker(client, worker, network):
        for fn_ref, task_id, attempts in [
            ("charge", "legacy", 1),
            ("charge@1", "explicit-v1", 3),
            ("charge@2", "v2", 1),
        ]:
            handle = await client.workflows.start(task_id, fn_ref)
            with pytest.raises(ValueError, match="declined"):
                await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
            assert calls.count(task_id) == attempts
