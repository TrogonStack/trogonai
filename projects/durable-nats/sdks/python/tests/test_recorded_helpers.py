"""ctx.now, ctx.random, and ctx.uuid: recording and replay."""

from __future__ import annotations

import uuid

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine, _promise_create, _promise_get, _settle_promise
from durable_nats_sdk.errors import NondeterminismError
from durable_nats_sdk.journal import UUID_FN, CallIdentity
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import CallKind, Completed, Diverged, NewEffect
from durable_nats_sdk.worker import Worker

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()


def a(ctx: Context, x: int = 0) -> int:
    return x + 1


def _now_wf(ctx: Context):
    return (yield ctx.now())


def _random_wf(ctx: Context):
    return (yield ctx.random())


def _uuid_wf(ctx: Context):
    return (yield ctx.uuid())


def _step_wf(ctx: Context):
    return (yield ctx.step(a))


async def _run(network: LocalNetwork, fn, task_id: str = "root"):
    if await _promise_get(network, task_id) is None:
        await _promise_create(
            network, CODEC, task_id, {"func": "wf", "args": [], "kwargs": {}}, tags={"workflow:fn": "wf"}
        )
    engine = CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"a": a},
        task_id=task_id,
        pid="p",
    )
    return await engine.run(fn, (), {})


class TestRecord:
    async def test_now_is_integer_millis_and_journaled(self):
        network = LocalNetwork()
        value = await _run(network, _now_wf)

        assert isinstance(value, int) and value > 1_600_000_000_000
        child = await _promise_get(network, "root/0")
        assert child is not None and child.is_resolved
        assert child.tags["workflow:fn"] == "durable-nats:now"
        assert CODEC.decode(child.value) == value

    async def test_random_in_unit_interval_and_journaled(self):
        network = LocalNetwork()
        value = await _run(network, _random_wf)

        assert 0 <= value < 1
        child = await _promise_get(network, "root/0")
        assert child is not None
        assert child.tags["workflow:fn"] == "durable-nats:random"
        assert CODEC.decode(child.value) == value

    async def test_uuid_is_rfc4122_v4_and_journaled(self):
        network = LocalNetwork()
        value = await _run(network, _uuid_wf)

        parsed = uuid.UUID(value)
        assert str(parsed) == value
        assert parsed.version == 4
        assert parsed.variant == uuid.RFC_4122
        child = await _promise_get(network, "root/0")
        assert child is not None
        assert child.tags["workflow:fn"] == "durable-nats:uuid"
        assert CODEC.decode(child.value) == value

    async def test_uuid_calls_differ_within_one_run_and_across_runs(self):
        def two_uuids(ctx: Context):
            first = yield ctx.uuid()
            second = yield ctx.uuid()
            return first, second

        first, second = await _run(LocalNetwork(), two_uuids)
        other_run, _ = await _run(LocalNetwork(), two_uuids)

        assert first != second
        assert other_run != first
        assert len({first, second, other_run}) == 3

    async def test_claims_sequence_numbers(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            t = yield ctx.now()
            r = yield ctx.random()
            s = yield ctx.step(a)
            return t, r, s

        await _run(network, wf)
        assert (await _promise_get(network, "root/2")).tags["workflow:fn"] == "a"

    async def test_uuid_claims_a_sequence_number(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            yield ctx.uuid()
            yield ctx.random()

        await _run(network, wf)
        assert (await _promise_get(network, "root/0")).tags["workflow:fn"] == "durable-nats:uuid"
        assert (await _promise_get(network, "root/1")).tags["workflow:fn"] == "durable-nats:random"


class TestReplay:
    async def test_replay_returns_stored_value(self, monkeypatch):
        network = LocalNetwork()
        first_now = await _run(network, _now_wf)
        monkeypatch.setattr("durable_nats_sdk.durable.time.time", lambda: 1.0)
        assert await _run(network, _now_wf) == first_now

    async def test_random_replay_returns_stored_value(self, monkeypatch):
        network = LocalNetwork()
        first = await _run(network, _random_wf)
        monkeypatch.setattr("durable_nats_sdk.durable.random.random", lambda: 0.123456)
        assert await _run(network, _random_wf) == first

    async def test_uuid_replay_after_interrupted_attempt_uses_fresh_engine(self, monkeypatch):
        network = LocalNetwork()
        crash = True
        seen: list[str] = []

        def wf(ctx: Context):
            value = yield ctx.uuid()
            seen.append(value)
            if crash:
                raise RuntimeError("simulated crash after UUID recording")
            return value

        with pytest.raises(RuntimeError, match="simulated crash"):
            await _run(network, wf)

        child = await _promise_get(network, "root/0")
        recorded = CODEC.decode(child.value)
        monkeypatch.setattr(
            "durable_nats_sdk.durable.uuid.uuid4",
            lambda: uuid.UUID("11111111-1111-4111-8111-111111111111"),
        )
        crash = False

        assert await _run(network, wf) == recorded
        assert seen == [recorded, recorded]

    async def test_uuid_adopts_the_value_another_attempt_recorded_first(self, monkeypatch):
        network = LocalNetwork()
        winner = "22222222-2222-4222-8222-222222222222"
        loser = uuid.UUID("11111111-1111-4111-8111-111111111111")
        monkeypatch.setattr("durable_nats_sdk.durable.uuid.uuid4", lambda: loser)
        forward = network.send
        raced = False

        async def send(envelope):
            nonlocal raced
            if envelope.kind == "promise.settle" and envelope.data.get("id") == "root/0" and not raced:
                raced = True
                await _settle_promise(network, CODEC, "root/0", "resolved", winner)
            return await forward(envelope)

        monkeypatch.setattr(network, "send", send)

        assert await _run(network, _uuid_wf) == winner
        assert raced
        child = await _promise_get(network, "root/0")
        assert CODEC.decode(child.value) == winner

    async def test_uuid_replaced_by_step_diverges(self):
        network = LocalNetwork()
        await _run(network, _uuid_wf)

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _step_wf)

        assert err.value.child_id == "root/0"
        assert err.value.expected == CallIdentity.function(UUID_FN)
        assert err.value.found == CallIdentity.function("a")

    async def test_now_replaced_by_step_diverges(self):
        network = LocalNetwork()
        await _run(network, _now_wf)

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _step_wf)

        assert err.value.child_id == "root/0"
        assert err.value.expected == CallIdentity.function("durable-nats:now")
        assert err.value.found == CallIdentity.function("a")

    async def test_step_replaced_by_random_diverges(self):
        network = LocalNetwork()
        await _run(network, _step_wf)

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _random_wf)

        assert err.value.expected == CallIdentity.function("a")
        assert err.value.found == CallIdentity.function("durable-nats:random")

    async def test_now_replaced_by_random_diverges(self):
        network = LocalNetwork()
        await _run(network, _now_wf)
        with pytest.raises(NondeterminismError):
            await _run(network, _random_wf)


class TestDebugger:
    async def test_stored_calls_are_returned(self):
        network = LocalNetwork()
        value = await _run(network, _now_wf)

        report = await replay(network, {"wf": _now_wf}, "root")

        assert isinstance(report.outcome, Completed)
        assert report.outcome.value == value
        assert report.outcome.matches_stored is None
        assert [(c.kind, c.fn) for c in report.calls] == [(CallKind.NOW, "durable-nats:now")]

    async def test_uuid_stored_call_is_returned(self):
        network = LocalNetwork()
        value = await _run(network, _uuid_wf)

        report = await replay(network, {"wf": _uuid_wf}, "root")

        assert isinstance(report.outcome, Completed)
        assert report.outcome.value == value
        assert [(c.kind, c.fn, c.outcome.value) for c in report.calls] == [
            (CallKind.UUID, "durable-nats:uuid", value)
        ]

    async def test_missing_call_is_new_effect(self):
        network = LocalNetwork()
        await _run(network, _now_wf)

        def patched(ctx: Context):
            yield ctx.now()
            return (yield ctx.random())

        report = await replay(network, {"wf": patched}, "root")

        assert report.outcome == NewEffect("root/1", CallKind.RANDOM, "durable-nats:random")

    async def test_replay_writes_nothing(self):
        network = LocalNetwork()
        await _run(network, _now_wf)
        report = await replay(network, {"wf": _random_wf}, "root")

        assert isinstance(report.outcome, Diverged)
        child = await _promise_get(network, "root/0")
        assert child.tags["workflow:fn"] == "durable-nats:now"


class TestReservedNames:
    @pytest.mark.parametrize("name", ["durable-nats:now", "durable-nats:uuid", "durable-nats:custom"])
    async def test_register_rejects_prefix(self, name):
        worker = Worker(LocalNetwork(), "g", "p")
        with pytest.raises(ValueError):
            worker.register(name, a)
