"""Transport-level read-only replay and its ambient-authority boundary."""

from __future__ import annotations

from collections import Counter
from typing import Any

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope, _promise_create, _settle_promise
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.replay import (
    REPLAY_READ_KINDS,
    ReadOnlyNetwork,
    ReplayWriteError,
    replay,
)
from durable_nats_sdk.report import Completed

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()

_WRITE_KINDS = [
    "promise.create",
    "promise.settle",
    "promise.register_listener",
    "promise.register_callback",
    "task.create",
    "task.acquire",
    "task.release",
    "task.suspend",
    "task.fulfill",
    "task.heartbeat",
    "schedule.create",
    "schedule.delete",
]


@pytest.mark.parametrize("kind", _WRITE_KINDS)
async def test_replay_wrapper_rejects_every_write_kind(kind: str) -> None:
    network = LocalNetwork()
    guarded = ReadOnlyNetwork(network)

    with pytest.raises(ReplayWriteError) as caught:
        await guarded.send(_make_envelope(kind, {}))

    assert caught.value.operation == kind
    assert guarded.calls == {kind: 1}
    assert network._promises == {}
    assert network._tasks == {}


async def test_replay_wrapper_rejects_subscribe() -> None:
    guarded = ReadOnlyNetwork(LocalNetwork())
    with pytest.raises(ReplayWriteError):
        await guarded.subscribe("workers.group")
    assert guarded.calls == {"subscribe": 1}


async def test_replay_call_counter_is_bounded_for_unknown_operations() -> None:
    guarded = ReadOnlyNetwork(LocalNetwork())
    for index in range(100):
        with pytest.raises(ReplayWriteError):
            await guarded.send(_make_envelope(f"future.{index}", {}))

    assert guarded.calls == {"other": 100}


async def test_replay_wrapper_close_leaves_the_inner_transport_open() -> None:
    network = LocalNetwork()
    guarded = ReadOnlyNetwork(network)
    await guarded.close()
    assert network.delivery_state == "connected"


class _CountingNetwork(LocalNetwork):
    def __init__(self) -> None:
        super().__init__()
        self.provider_calls: Counter[str] = Counter()

    async def send(self, envelope: Any) -> Any:
        self.provider_calls[envelope.kind] += 1
        return await super().send(envelope)


async def _stored_run(network: LocalNetwork) -> None:
    await _promise_create(
        network,
        CODEC,
        "root",
        {"func": "workflow", "args": [], "kwargs": {}},
        tags={"workflow:fn": "workflow"},
    )

    def a(ctx: Context) -> int:
        return 1

    def workflow(ctx: Context) -> Any:
        return (yield ctx.step("a"))

    from durable_nats_sdk.durable import CoroutineEngine

    engine = CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"a": a},
        task_id="root",
        pid="p",
    )
    assert await engine.run(workflow, (), {}) == 1
    await _settle_promise(network, CODEC, "root", "resolved", 1)


async def test_replay_spy_counts_provider_calls() -> None:
    network = _CountingNetwork()
    await _stored_run(network)
    network.provider_calls.clear()
    spy_calls: Counter[str] = Counter()
    guarded = ReadOnlyNetwork(network, spy=lambda kind: spy_calls.update((kind,)))

    def a(ctx: Context) -> int:
        return 1

    def workflow(ctx: Context) -> Any:
        return (yield ctx.step("a"))

    report = await replay(guarded, {"workflow": workflow, "a": a}, "root")

    assert report.outcome == Completed(1, True)
    assert dict(guarded.calls) == dict(network.provider_calls)
    assert dict(spy_calls) == dict(network.provider_calls)
    assert set(guarded.calls) <= REPLAY_READ_KINDS
    assert guarded.calls["promise.get"] >= 2


async def test_replay_does_not_sandbox_workflow_code() -> None:
    network = LocalNetwork()
    await _promise_create(
        network,
        CODEC,
        "root",
        {"func": "workflow", "args": [], "kwargs": {}},
        tags={"workflow:fn": "workflow"},
    )
    await _promise_create(
        network,
        CODEC,
        "root/0",
        None,
        tags={"workflow:fn": "a"},
    )
    await _settle_promise(network, CODEC, "root/0", "resolved", 1)
    await _settle_promise(network, CODEC, "root", "resolved", 1)
    observed: list[str] = []

    def a(ctx: Context) -> int:
        return 1

    def workflow(ctx: Context) -> Any:
        observed.append("workflow code ran")
        return (yield ctx.step("a"))

    report = await replay(network, {"workflow": workflow, "a": a}, "root")

    assert report.outcome == Completed(1, True)
    assert observed == ["workflow code ran"]
