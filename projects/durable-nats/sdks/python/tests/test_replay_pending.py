"""Batch replay of pending runs before a deploy."""

from __future__ import annotations

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine, _promise_create
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.replay import replay_pending

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()


class UnstableSearchNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.searches = 0
        self.first_page: dict | None = None

    async def send(self, envelope):
        response = await super().send(envelope)
        if envelope.kind == "promise.search":
            self.searches += 1
            if self.searches == 1:
                self.first_page = dict(response.data)
            elif self.searches == 2 and self.first_page is not None:
                response.data = {
                    "promises": self.first_page["promises"][:1],
                }
        return response


class RecordingSearchNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.search_requests: list[dict] = []

    async def send(self, envelope):
        if envelope.kind == "promise.search":
            self.search_requests.append(dict(envelope.data))
        return await super().send(envelope)


def a(ctx: Context, x: int = 0) -> int:
    return x + 1


def b(ctx: Context, x: int = 0) -> int:
    return x + 2


def old(ctx: Context):
    yield ctx.step(a, 1)
    yield ctx.version("v", 1)
    return (yield ctx.step(a, 2))


def same(ctx: Context):
    yield ctx.step(a, 1)
    yield ctx.version("v", 1)
    return (yield ctx.step(a, 2))


def renamed(ctx: Context):
    yield ctx.step(b, 1)
    return 0


def extended(ctx: Context):
    yield ctx.step(a, 1)
    yield ctx.version("v", 1)
    yield ctx.step(a, 2)
    return (yield ctx.step(a, 3))


async def _start(network: LocalNetwork, root_id: str, steps: int, fn: str = "wf") -> None:
    await _promise_create(
        network, CODEC, root_id, {"func": fn, "args": [], "kwargs": {}}, tags={"workflow:fn": fn}
    )
    engine = CoroutineEngine(
        network=network, codec=CODEC, registry={"a": a, "b": b}, task_id=root_id, pid="p"
    )

    def partial(ctx: Context):
        yield ctx.step(a, 1)
        yield ctx.version("v", 1)
        if steps > 1:
            yield ctx.step(a, 2)

    await engine.run(partial, (), {})


class TestReplayPending:
    async def test_all_safe(self):
        network = LocalNetwork()
        for i in range(3):
            await _start(network, f"run-{i}", steps=2)

        summary = await replay_pending(network, {"wf": same, "a": a}, "wf")

        assert len(summary.reports) == 3
        assert summary.counts == {"Completed": 3}
        assert summary.safe_to_deploy

    async def test_corrupt_root_is_not_safe_to_deploy(self):
        network = LocalNetwork()
        await _start(network, "run-0", steps=1)
        network._promises["run-0"]["param"] = {"data": "not-base64"}

        summary = await replay_pending(network, {"wf": same, "a": a}, "wf")

        assert summary.counts == {"Corrupt": 1}
        assert not summary.safe_to_deploy

    async def test_diverged_makes_unsafe(self):
        network = LocalNetwork()
        await _start(network, "run-0", steps=2)

        summary = await replay_pending(network, {"wf": renamed, "a": a, "b": b}, "wf")

        assert summary.counts == {"Diverged": 1}
        assert not summary.safe_to_deploy

    async def test_new_effect_makes_unsafe(self):
        network = LocalNetwork()
        await _start(network, "run-0", steps=2)

        summary = await replay_pending(network, {"wf": extended, "a": a}, "wf")

        assert summary.counts == {"NewEffect": 1}
        assert not summary.safe_to_deploy

    async def test_mixed_outcomes(self):
        network = LocalNetwork()
        await _start(network, "run-0", steps=2)
        await _start(network, "run-1", steps=1)

        summary = await replay_pending(network, {"wf": same, "a": a}, "wf")

        assert summary.counts == {"Completed": 1, "NewEffect": 1}
        assert not summary.safe_to_deploy

    async def test_pagination_across_pages(self):
        network = RecordingSearchNetwork()
        for i in range(7):
            await _start(network, f"run-{i}", steps=2)

        summary = await replay_pending(network, {"wf": same, "a": a}, "wf", page_size=2)

        assert sorted(r.root_id for r in summary.reports) == [f"run-{i}" for i in range(7)]
        assert network.search_requests[1]["inventoryToken"]

    async def test_limit(self):
        network = LocalNetwork()
        for i in range(5):
            await _start(network, f"run-{i}", steps=2)

        summary = await replay_pending(network, {"wf": same, "a": a}, "wf", page_size=2, limit=3)

        assert len(summary.reports) == 3
        assert summary.truncated
        assert not summary.safe_to_deploy

    async def test_zero_limit_fails_closed_when_roots_exist(self):
        network = LocalNetwork()
        await _start(network, "run-0", steps=2)

        summary = await replay_pending(network, {"wf": same, "a": a}, "wf", limit=0)

        assert summary.reports == ()
        assert summary.truncated
        assert not summary.safe_to_deploy

    async def test_inventory_instability_fails_closed(self):
        network = UnstableSearchNetwork()
        await _start(network, "run-0", steps=2)
        await _start(network, "run-1", steps=2)

        summary = await replay_pending(
            network, {"wf": same, "a": a}, "wf", page_size=1
        )

        assert summary.inventory_uncertain
        assert not summary.safe_to_deploy

    async def test_children_and_other_functions_excluded(self):
        network = LocalNetwork()
        await _start(network, "run-0", steps=2)
        await _start(network, "other", steps=2, fn="other")
        await _promise_create(network, CODEC, "run-0/9", None, tags={"workflow:fn": "wf"})

        summary = await replay_pending(network, {"wf": same, "a": a}, "wf")

        assert [r.root_id for r in summary.reports] == ["run-0"]

    async def test_settled_runs_excluded_and_empty_is_safe(self):
        network = LocalNetwork()
        summary = await replay_pending(network, {"wf": same, "a": a}, "wf")
        assert summary.reports == ()
        assert summary.safe_to_deploy

    async def test_never_writes(self):
        network = LocalNetwork()
        await _start(network, "run-0", steps=1)
        before = {k: dict(v) for k, v in network._promises.items()}

        await replay_pending(network, {"wf": extended, "a": a}, "wf")

        assert network._promises == before
