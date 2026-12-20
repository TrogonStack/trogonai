from __future__ import annotations

import asyncio
from contextlib import asynccontextmanager

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import ServerError
from tests._timeouts import HANG_DEADLINE


class _Network(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.ready = asyncio.Event()
        self.fulfilling = asyncio.Event()
        self.allow_fulfill = asyncio.Event()
        self.fail_version_write = False
        self.fail_fulfill = False
        self.refuse_fulfill = False
        self.hold_release = False
        self.releasing = asyncio.Event()
        self.allow_release = asyncio.Event()

    async def subscribe(self, subject, queue_group=None):
        sub = await super().subscribe(subject, queue_group)
        if queue_group is not None:
            self.ready.set()
        return sub

    async def send(self, envelope):
        if self.hold_release and envelope.kind == "task.release":
            self.releasing.set()
            await self.allow_release.wait()
        if self.fail_version_write and envelope.kind == "promise.create" and "/version/" in envelope.data["id"]:
            self.fail_version_write = False
            raise ConnectionError("journal unavailable after the effect")
        if envelope.kind == "task.fulfill":
            if self.refuse_fulfill:
                self.fulfilling.set()
                raise ServerError(409, "task.fulfill", {"error": "lease moved"})
            if self.fail_fulfill:
                self.fail_fulfill = False
                raise ConnectionError("outcome could not be committed")
            self.fulfilling.set()
            await self.allow_fulfill.wait()
        return await super().send(envelope)


@asynccontextmanager
async def _running_worker(network, client, worker):
    worker_task = asyncio.create_task(worker.start())
    try:
        await asyncio.wait_for(network.ready.wait(), timeout=HANG_DEADLINE)
        yield
    finally:
        network.allow_fulfill.set()
        network.allow_release.set()
        worker_task.cancel()
        await worker_task
        await client.close()


@pytest.mark.asyncio
async def test_prior_marker_stays_pending_until_interruption_rejection_commits():
    network = _Network()
    client = Client(network, "g", "p")
    worker = client.worker()
    calls = []
    worker.register("charge", lambda ctx: calls.append(1), idempotent=False)
    await client.promises.create("payment/inflight/0", tags={"workflow:marker": "inflight"})

    async with _running_worker(network, client, worker):
        handle = await client.workflows.start("payment", "charge")
        await asyncio.wait_for(network.fulfilling.wait(), timeout=HANG_DEADLINE)
        try:
            assert (await client.promises.get("payment/inflight/0")).is_pending
        finally:
            network.allow_fulfill.set()
            with pytest.raises(ValueError, match="interrupted"):
                await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        assert calls == []


@pytest.mark.asyncio
async def test_transient_journal_failure_does_not_replay_an_unsafe_effect():
    network = _Network()
    client = Client(network, "g", "p")
    worker = client.worker()
    calls = []

    def charge(ctx: Context):
        calls.append(1)
        return (yield ctx.version("after-charge", 1))

    worker.register("charge", charge, idempotent=False)
    network.fail_version_write = True
    network.allow_fulfill.set()
    async with _running_worker(network, client, worker):
        handle = await client.workflows.start("payment", "charge")
        with pytest.raises(ValueError, match="interrupted"):
            await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        assert calls == [1]


@pytest.mark.asyncio
@pytest.mark.parametrize("previously_interrupted,raises", [(False, False), (False, True), (True, False)])
async def test_uncommitted_outcome_does_not_allow_another_unsafe_attempt(previously_interrupted, raises):
    network = _Network()
    client = Client(network, "g", "p")
    worker = client.worker()
    calls = []

    def charge(ctx: Context):
        calls.append(1)
        if raises:
            raise RuntimeError("declined after effect")
        return "charged"

    worker.register("charge", charge, idempotent=False)
    if previously_interrupted:
        await client.promises.create("payment/inflight/0", tags={"workflow:marker": "inflight"})
    network.fail_fulfill = True
    network.allow_fulfill.set()
    async with _running_worker(network, client, worker):
        handle = await client.workflows.start("payment", "charge")
        with pytest.raises(ValueError, match="interrupted"):
            await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
        assert calls == ([] if previously_interrupted else [1])


@pytest.mark.asyncio
async def test_a_refused_fulfillment_does_not_clear_interruption_evidence():
    network = _Network()
    client = Client(network, "g", "p")
    worker = client.worker()
    worker.register("charge", lambda ctx: "charged", idempotent=False)
    network.refuse_fulfill = True
    async with _running_worker(network, client, worker):
        await client.workflows.start("payment", "charge")
        await asyncio.wait_for(network.fulfilling.wait(), timeout=HANG_DEADLINE)
        await asyncio.sleep(0.01)
        assert (await client.promises.get("payment/inflight/0")).is_pending


@pytest.mark.asyncio
async def test_divergence_does_not_authorize_repeating_an_unsafe_root_effect():
    network = _Network()
    client = Client(network, "g", "p")
    worker = client.worker()
    calls = []

    def original(ctx: Context):
        calls.append(1)
        return (yield ctx.step("refund"))

    def repaired(ctx: Context):
        calls.append(1)
        return (yield ctx.step("charge"))

    worker.register("workflow", original, idempotent=False)
    worker.register("charge", lambda ctx: "paid")
    worker.register("refund", lambda ctx: "refunded")
    await client.promises.create("payment/0", param={"func": "charge", "args": [], "kwargs": {}}, tags={"workflow:fn": "charge"})
    await client.promises.resolve("payment/0", "paid")
    network.hold_release = True
    network.allow_fulfill.set()
    handle = await client.workflows.start("payment", "workflow")
    first = asyncio.create_task(worker._execute_task("payment", 0))
    await asyncio.wait_for(network.releasing.wait(), timeout=HANG_DEADLINE)

    repaired_worker = client.worker()
    repaired_worker.register("workflow", repaired, idempotent=False)
    repaired_worker.register("charge", lambda ctx: "paid")
    repaired_worker.register("refund", lambda ctx: "refunded")

    network.allow_release.set()
    await asyncio.wait_for(first, timeout=HANG_DEADLINE)
    # A redelivery carries the version the first attempt left on the task.
    task = await network.send(_make_envelope("task.get", {"id": "payment"}))
    await repaired_worker._execute_task("payment", task.data["task"]["version"])

    try:
        outcome = await asyncio.wait_for(handle.result(), timeout=HANG_DEADLINE)
    except ValueError as exc:
        outcome = str(exc)
    assert calls == [1]
    assert "interrupted" in outcome
