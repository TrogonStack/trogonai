"""Strict replay checks: argument digest and unconsumed journal."""

from __future__ import annotations

import hashlib
import asyncio
import json
import logging
from typing import Any

import httpx
import nats.errors
import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _promise_create,
    _promise_get,
    _settle_promise,
)
from durable_nats_sdk.errors import AttemptAbortedError, NondeterminismError
from durable_nats_sdk.journal import DivergenceKind
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.network import MalformedReplyError, ServerError, is_infrastructure_error
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import Completed, Diverged
from durable_nats_sdk.retry import ExponentialRetry
from durable_nats_sdk.worker import Worker

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()


def a(ctx: Context, x: int = 0) -> int:
    return x + 1


def b(ctx: Context, x: int = 0) -> int:
    return x + 2


def _digest(args: list[Any], kwargs: dict[str, Any] | None = None) -> str:
    raw = json.dumps({"args": args, "kwargs": kwargs or {}}, separators=(",", ":"), sort_keys=True)
    return hashlib.sha256(raw.encode()).hexdigest()


async def _root(network: LocalNetwork, task_id: str = "root") -> None:
    await _promise_create(
        network, CODEC, task_id, {"func": "wf", "args": [], "kwargs": {}}, tags={"workflow:fn": "wf"}
    )


async def _run(network: LocalNetwork, fn: Any, task_id: str = "root") -> Any:
    if await _promise_get(network, task_id) is None:
        await _root(network, task_id)
    engine = CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={"a": a, "b": b},
        task_id=task_id,
        pid="p",
    )
    return await engine.run(fn, (), {})


async def _seed(network: LocalNetwork, child_id: str, tags: dict[str, str]) -> None:
    await _promise_create(network, CODEC, child_id, None, tags=tags)
    await _settle_promise(network, CODEC, child_id, "resolved", 1)


def _step_with(x: int):
    def wf(ctx: Context):
        return (yield ctx.step(a, x))

    return wf


class TestArgs:
    async def test_tag_written(self):
        network = LocalNetwork()
        await _run(network, _step_with(1))
        child = await _promise_get(network, "root/0")
        assert child.tags["workflow:args"] == _digest([1])

    async def test_changed_args_diverge(self):
        network = LocalNetwork()
        await _run(network, _step_with(1))

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _step_with(2))

        assert err.value.kind is DivergenceKind.ARGS
        assert err.value.child_id == "root/0"
        assert err.value.expected == _digest([1])
        assert err.value.found == _digest([2])

    async def test_equal_args_pass(self):
        network = LocalNetwork()
        await _run(network, _step_with(1))
        assert await _run(network, _step_with(1)) == 2

    async def test_kwarg_order_is_canonical(self):
        network = LocalNetwork()

        def a_kw(ctx: Context, x: int = 0, y: int = 0) -> int:
            return x + y

        def first(ctx: Context):
            return (yield ctx.step(a_kw, x=1, y=2))

        def second(ctx: Context):
            return (yield ctx.step(a_kw, y=2, x=1))

        network_engine_registry = {"a_kw": a_kw}
        await _root(network)
        for fn in (first, second):
            engine = CoroutineEngine(
                network=network, codec=CODEC, registry=network_engine_registry, task_id="root", pid="p"
            )
            assert await engine.run(fn, (), {}) == 3

    async def test_missing_tag_is_skipped(self):
        network = LocalNetwork()
        await _root(network)
        await _seed(network, "root/0", {"workflow:fn": "a"})
        assert await _run(network, _step_with(99)) == 1

    async def test_identity_checked_first(self):
        network = LocalNetwork()
        await _run(network, _step_with(1))

        def wf(ctx: Context):
            return (yield ctx.step(b, 2))

        with pytest.raises(NondeterminismError) as err:
            await _run(network, wf)
        assert err.value.kind is DivergenceKind.IDENTITY

    async def test_markers_carry_no_digest(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            yield ctx.now()
            yield ctx.sleep(0.001)
            return (yield ctx.random())

        await _run(network, wf)
        for i in range(3):
            assert "workflow:args" not in (await _promise_get(network, f"root/{i}")).tags


class TestUnconsumed:
    async def _stored(self, network: LocalNetwork) -> None:
        def wf(ctx: Context):
            yield ctx.step(a, 1)
            yield ctx.step(b, 1)
            return "done"

        await _run(network, wf)

    async def test_early_return_diverges(self):
        network = LocalNetwork()
        await self._stored(network)

        def early(ctx: Context):
            yield ctx.step(a, 1)
            return "early"

        with pytest.raises(NondeterminismError) as err:
            await _run(network, early)

        assert err.value.kind is DivergenceKind.UNCONSUMED
        assert err.value.child_id == "root/1"
        assert "fn:b" in err.value.expected
        assert err.value.found == "returned"
        assert (await _promise_get(network, "root/1")).is_resolved

    async def test_early_error_diverges(self):
        network = LocalNetwork()
        await self._stored(network)

        def early(ctx: Context):
            yield ctx.step(a, 1)
            raise ValueError("boom")

        with pytest.raises(NondeterminismError) as err:
            await _run(network, early)
        assert err.value.kind is DivergenceKind.UNCONSUMED

    async def test_full_path_passes(self):
        network = LocalNetwork()
        await self._stored(network)

        def same(ctx: Context):
            yield ctx.step(a, 1)
            yield ctx.step(b, 1)
            return "done"

        assert await _run(network, same) == "done"

    async def test_markers_never_trigger(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            v = yield ctx.version("change", 1)
            yield ctx.step(a, 1)
            return v

        assert await _run(network, wf) == 1
        assert await _run(network, wf) == 1
        await _promise_create(network, CODEC, "root/inflight/0", None, tags={"workflow:marker": "inflight"})
        assert await _run(network, wf) == 1


class TestReplayAndWorker:
    async def test_replay_reports_args(self):
        network = LocalNetwork()
        await _run(network, _step_with(1))
        report = await replay(network, {"wf": _step_with(2), "a": a}, "root")
        assert isinstance(report.outcome, Diverged)
        assert report.outcome.kind is DivergenceKind.ARGS
        assert report.outcome.expected == _digest([1])

    async def test_replay_reports_unconsumed(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            yield ctx.step(a, 1)
            yield ctx.step(b, 1)

        await _run(network, wf)

        def early(ctx: Context):
            yield ctx.step(a, 1)
            return "x"

        report = await replay(network, {"wf": early, "a": a, "b": b}, "root")
        assert isinstance(report.outcome, Diverged)
        assert report.outcome.kind is DivergenceKind.UNCONSUMED
        assert report.outcome.child_id == "root/1"

    async def test_replay_matching_completes(self):
        network = LocalNetwork()
        await _run(network, _step_with(1))
        report = await replay(network, {"wf": _step_with(1), "a": a}, "root")
        assert isinstance(report.outcome, Completed)

    @pytest.mark.parametrize("early", [False, True])
    async def test_worker_releases(self, early, caplog):
        network = LocalNetwork()
        attempts: list[int] = []

        def stored(ctx: Context):
            yield ctx.step(a, 1)
            yield ctx.step(b, 1)

        await _run(network, stored)

        def wf(ctx: Context):
            attempts.append(1)
            yield ctx.step(a, 1)
            if early:
                return "early"
            return (yield ctx.step(b, 2))

        worker = Worker(network, "g", "p")
        worker.register("wf", wf, retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False))
        worker.register("a", a)
        worker.register("b", b)

        with caplog.at_level(logging.ERROR, logger="durable_nats_sdk.worker"):
            await worker._execute_task("root", 0)

        assert len(attempts) == 1
        assert (await _promise_get(network, "root")).is_pending
        assert network._tasks["root"]["state"] == "pending"
        assert any("nondeterminism" in r.getMessage() for r in caplog.records)


class FaultyNetwork(LocalNetwork):
    def __init__(self, error: Exception) -> None:
        super().__init__()
        self.error = error
        self.armed = False
        self.armed_reads = 0

    async def send(self, envelope: Any):
        if self.armed:
            if envelope.kind == "promise.get":
                if envelope.data.get("id") == "root/0":
                    # The journal load reads root/0 first; the durable timer
                    # wait reads it again. Fail the wait, not the journal.
                    self.armed_reads += 1
                    if self.armed_reads >= 2:
                        raise self.error
        return await super().send(envelope)


class TestAbortedEffect:
    @pytest.mark.parametrize(
        "error",
        [ServerError(503, "promise.settle", {}), ConnectionError("injected"), TimeoutError("injected")],
    )
    async def test_infrastructure_error_in_sleep_is_not_unconsumed(self, error):
        network = FaultyNetwork(error)
        await _root(network)
        for child_id in ("root/0", "root/1"):
            await _promise_create(network, CODEC, child_id, {"sleep": 0}, tags={"workflow:timer": "true"})

        def wf(ctx: Context):
            yield ctx.sleep(0)
            return "done"

        network.armed = True
        with pytest.raises(type(error)):
            await _run(network, wf)

    async def test_returning_early_is_still_unconsumed(self):
        network = FaultyNetwork(ConnectionError("injected"))

        def wf(ctx: Context):
            yield ctx.step(a, 1)
            yield ctx.step(b, 1)

        await _run(network, wf)

        def early(ctx: Context):
            yield ctx.step(a, 1)
            raise ValueError("early")

        with pytest.raises(NondeterminismError) as caught:
            await _run(network, early)
        assert caught.value.kind is DivergenceKind.UNCONSUMED


async def _sleeping_root(network: FaultyNetwork) -> None:
    await _root(network)
    for child_id in ("root/0", "root/1"):
        await _promise_create(network, CODEC, child_id, {"sleep": 0}, tags={"workflow:timer": "true"})


class TestInfrastructureFailureReleasesTheAttempt:
    async def test_swallowed_failure_is_not_returned(self):
        network = FaultyNetwork(ConnectionError("injected"))
        await _sleeping_root(network)

        def wf(ctx: Context):
            try:
                yield ctx.sleep(0)
            except ConnectionError:
                return "early"
            return "done"

        network.armed = True
        with pytest.raises(AttemptAbortedError):
            await CoroutineEngine(
                network=network, codec=CODEC, registry={}, task_id="root", pid="p"
            ).run_unless_aborted(wf, (), {})

    async def test_other_error_after_failure_is_not_raised_as_the_function_failure(self):
        network = FaultyNetwork(ConnectionError("injected"))
        await _sleeping_root(network)

        def wf(ctx: Context):
            try:
                yield ctx.sleep(0)
            except ConnectionError:
                raise ValueError("user") from None

        network.armed = True
        with pytest.raises(AttemptAbortedError):
            await CoroutineEngine(
                network=network, codec=CODEC, registry={}, task_id="root", pid="p"
            ).run_unless_aborted(wf, (), {})

    @pytest.mark.parametrize("swallow", [True, False])
    async def test_worker_releases_without_settling_or_consuming_a_retry(self, swallow):
        network = FaultyNetwork(ServerError(503, "promise.settle", {}))
        await _sleeping_root(network)
        attempts = []

        def wf(ctx: Context):
            attempts.append(1)
            if swallow:
                try:
                    yield ctx.sleep(0)
                except ServerError:
                    return "early"
            else:
                yield ctx.sleep(0)
            return "done"

        worker = Worker(network, "g", "p")
        worker.register("wf", wf, retry=ExponentialRetry(max_attempts=1, base_delay_ms=1, jitter=False))

        network.armed = True
        await worker._execute_task("root", 0)

        assert len(attempts) == 1
        assert (await _promise_get(network, "root")).is_pending
        assert network._tasks["root"]["state"] == "pending"


class TestInfrastructureErrorClassification:
    @pytest.mark.parametrize(
        "error",
        [
            ServerError(503, "promise.settle", {}),
            ServerError(500, "promise.settle", {}),
            ServerError(0, "promise.settle", {}),
            ConnectionResetError("reset"),
            ConnectionError("down"),
            TimeoutError("slow"),
            asyncio.TimeoutError(),
            nats.errors.TimeoutError(),
            nats.errors.NoServersError(),
            httpx.ConnectError("refused"),
            httpx.ReadTimeout("slow"),
            httpx.RemoteProtocolError("closed"),
            MalformedReplyError("truncated"),
        ],
    )
    def test_transport_failures_are_infrastructure(self, error):
        assert is_infrastructure_error(error)

    @pytest.mark.parametrize(
        "error",
        [
            FileNotFoundError("missing"),
            PermissionError("denied"),
            OSError("disk"),
            ValueError("bad"),
            ServerError(400, "promise.create", {}),
            ServerError(404, "promise.get", {}),
            ServerError(409, "task.fulfill", {}),
            ServerError(422, "task.suspend", {}),
        ],
    )
    def test_user_errors_are_not_infrastructure(self, error):
        assert not is_infrastructure_error(error)
