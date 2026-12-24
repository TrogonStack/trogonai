"""Replay safety: divergence, interrupted effects, versioning, replay debugger.

All tests use LocalNetwork (no Docker required).
"""

from __future__ import annotations

import copy
import logging
from typing import Any, Callable

import pytest

from durable_nats_sdk import durable
from durable_nats_sdk.client import Handle, Promises
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine, _promise_create, _promise_get, _settle_promise
from durable_nats_sdk.errors import EffectInterruptedError, NondeterminismError
from durable_nats_sdk.journal import CallIdentity, Journal
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import (
    CallKind,
    Corrupt,
    Completed,
    Diverged,
    Failed,
    Frontier,
    NewEffect,
    OutcomeState,
)
from durable_nats_sdk.retry import ExponentialRetry
from durable_nats_sdk.wire import DurablePromise
from durable_nats_sdk.worker import Worker

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()


@pytest.mark.parametrize("value", [None, "interrupted"])
async def test_handle_preserves_interrupted_effect_identity(value: str | None) -> None:
    network = LocalNetwork()
    promises = Promises(network, CODEC)
    await promises.create("interrupted-run")
    await _settle_promise(
        network, CODEC, "interrupted-run", "rejected", value,
        headers={"workflow:error": "interrupted"},
    )

    with pytest.raises(EffectInterruptedError) as error:
        await Handle("interrupted-run", promises).result()
    assert error.value.child_id == "interrupted-run"


async def test_handle_preserves_ordinary_rejection() -> None:
    network = LocalNetwork()
    promises = Promises(network, CODEC)
    await promises.create("rejected-run")
    await promises.reject("rejected-run", "declined")

    with pytest.raises(ValueError, match="promise rejected: declined"):
        await Handle("rejected-run", promises).result()


def a(ctx: Context, x: int = 0) -> int:
    return x + 1


def b(ctx: Context, x: int = 0) -> int:
    return x + 2


async def _root(network: LocalNetwork, task_id: str, fn_name: str = "wf") -> None:
    await _promise_create(
        network,
        CODEC,
        task_id,
        {"func": fn_name, "args": [], "kwargs": {}},
        tags={"workflow:fn": fn_name},
    )


async def _run(
    network: LocalNetwork,
    fn: Callable[..., Any],
    task_id: str = "root",
    registry: dict[str, Callable[..., Any]] | None = None,
    non_idempotent: frozenset[str] = frozenset(),
) -> Any:
    if await _promise_get(network, task_id) is None:
        await _root(network, task_id)
    engine = CoroutineEngine(
        network=network,
        codec=CODEC,
        registry=registry if registry is not None else {"a": a, "b": b},
        task_id=task_id,
        pid="p",
        non_idempotent=non_idempotent,
    )
    return await engine.run(fn, (), {})


async def _seed(
    network: LocalNetwork,
    child_id: str,
    *,
    fn: str | None = None,
    timer: bool = False,
    resolved: Any = None,
    pending: bool = False,
) -> None:
    tags = {"workflow:timer": "true"} if timer else {"workflow:fn": fn} if fn else {}
    await _promise_create(network, CODEC, child_id, {"func": fn, "args": [], "kwargs": {}}, tags=tags)
    if not pending:
        await _settle_promise(network, CODEC, child_id, "resolved", resolved)


async def _get(network: LocalNetwork, promise_id: str) -> DurablePromise:
    promise = await _promise_get(network, promise_id)
    assert promise is not None
    return promise


def _step_a(ctx: Context):
    return (yield ctx.step(a))


def _sleep_then_nothing(ctx: Context):
    yield ctx.sleep(0.01)
    return "done"


def _step_b(ctx: Context):
    return (yield ctx.step(b))


class TestDivergence:
    async def test_step_replaced_by_sleep(self):
        network = LocalNetwork()
        assert await _run(network, _step_a) == 1

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _sleep_then_nothing)

        assert err.value.child_id == "root/0"
        assert err.value.expected == CallIdentity.function("a")
        assert err.value.found == CallIdentity.timer()
        assert (await _get(network, "root/0")).is_resolved

    async def test_sleep_replaced_by_step(self):
        network = LocalNetwork()
        await _run(network, _sleep_then_nothing)

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _step_a)

        assert err.value.expected == CallIdentity.timer()
        assert err.value.found == CallIdentity.function("a")

    async def test_renamed_function(self):
        network = LocalNetwork()
        await _run(network, _step_a)

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _step_b)

        assert err.value.child_id == "root/0"
        assert err.value.expected == CallIdentity.function("a")
        assert err.value.found == CallIdentity.function("b")

    async def test_matching_calls_replay(self):
        network = LocalNetwork()
        await _run(network, _step_a)
        assert await _run(network, _step_a) == 1

    async def test_previous_release_version_one_child_replays_as_plain_call(self):
        network = LocalNetwork()
        await _root(network, "root")
        await _seed(network, "root/0", fn="a@1", resolved=41)

        assert await _run(network, _step_a) == 41

    async def test_previous_release_other_version_child_still_diverges(self):
        network = LocalNetwork()
        await _root(network, "root")
        await _seed(network, "root/0", fn="a@2", resolved=41)

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _step_a)

        assert err.value.child_id == "root/0"

    async def test_workflow_cannot_swallow_it(self):
        network = LocalNetwork()
        await _run(network, _step_a)

        def swallowing(ctx: Context):
            try:
                return (yield ctx.step(b))
            except Exception:
                return "swallowed"

        with pytest.raises(NondeterminismError):
            await _run(network, swallowing)

    async def test_inline_child_divergence_reaches_parent_unchanged(self):
        network = LocalNetwork()
        await _root(network, "root")
        await _seed(network, "root/0", fn="inner", pending=True)
        await _seed(network, "root/0/0", fn="a", resolved=1)

        def inner(ctx: Context):
            return (yield ctx.step(b))

        def parent(ctx: Context):
            return (yield ctx.step(inner))

        with pytest.raises(NondeterminismError) as err:
            await _run(network, parent, registry={"a": a, "b": b, "inner": inner})

        assert err.value.child_id == "root/0/0"
        assert (await _get(network, "root/0")).is_pending

    async def test_identity_checked_when_create_returns_existing(self, monkeypatch):
        network = LocalNetwork()
        await _run(network, _step_a)

        async def empty_journal(network, parent_id):
            return Journal()

        monkeypatch.setattr(durable, "load_journal", empty_journal)

        with pytest.raises(NondeterminismError) as err:
            await _run(network, _step_b)

        assert err.value.child_id == "root/0"

    async def test_tags_kept_on_cached_inline_results(self):
        network = LocalNetwork()
        await _run(network, _step_a)
        assert (await _get(network, "root/0")).tags["workflow:fn"] == "a"

        await _run(network, _sleep_then_nothing, task_id="other")
        assert (await _get(network, "other/0")).tags["workflow:timer"] == "true"

    async def test_worker_releases_without_consuming_retries(self, caplog):
        network = LocalNetwork()
        attempts: list[int] = []

        def wf(ctx: Context):
            attempts.append(1)
            return (yield ctx.step(b))

        worker = Worker(network, "g", "p")
        worker.register("wf", wf, retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False))
        worker.register("b", b)

        await _root(network, "root")
        await _seed(network, "root/0", fn="a", resolved=1)

        with caplog.at_level(logging.ERROR, logger="durable_nats_sdk.worker"):
            await worker._execute_task("root", 0)

        assert len(attempts) == 1
        assert (await _get(network, "root")).is_pending
        assert (await _get(network, "root/0")).is_resolved
        assert network._tasks["root"]["state"] == "pending"
        message = " ".join(r.getMessage() for r in caplog.records if r.levelno == logging.ERROR)
        assert "root/0" in message and "fn:a" in message and "fn:b" in message and "root" in message


class TestInterrupted:
    @staticmethod
    def _workflow(charge: Callable[..., Any]):
        def wf(ctx: Context):
            try:
                return (yield ctx.step(charge))
            except EffectInterruptedError as err:
                return f"interrupted:{err.child_id}"

        return wf

    async def test_inline_pending_child_is_interrupted(self):
        network = LocalNetwork()
        calls: list[int] = []

        def charge(ctx: Context):
            calls.append(1)
            return "charged"

        await _root(network, "root")
        await _seed(network, "root/0", fn="charge", pending=True)

        result = await _run(
            network,
            self._workflow(charge),
            registry={"charge": charge},
            non_idempotent=frozenset({"charge"}),
        )

        assert result == "interrupted:root/0"
        assert calls == []
        child = await _get(network, "root/0")
        assert child.is_rejected
        assert child.value.headers == {"workflow:error": "interrupted"}

    async def test_interrupted_is_stable_on_later_attempts(self):
        network = LocalNetwork()

        def charge(ctx: Context):
            return "charged"

        await _root(network, "root")
        await _seed(network, "root/0", fn="charge", pending=True)
        kwargs = {"registry": {"charge": charge}, "non_idempotent": frozenset({"charge"})}
        wf = self._workflow(charge)

        await _run(network, wf, **kwargs)
        assert await _run(network, wf, **kwargs) == "interrupted:root/0"

    async def test_idempotent_default_runs_again(self):
        network = LocalNetwork()
        calls: list[int] = []

        def charge(ctx: Context):
            calls.append(1)
            return "charged"

        await _root(network, "root")
        await _seed(network, "root/0", fn="charge", pending=True)

        result = await _run(network, self._workflow(charge), registry={"charge": charge})

        assert result == "charged"
        assert calls == [1]

    async def test_fresh_non_idempotent_child_runs(self):
        network = LocalNetwork()

        def charge(ctx: Context):
            return "charged"

        result = await _run(
            network,
            self._workflow(charge),
            registry={"charge": charge},
            non_idempotent=frozenset({"charge"}),
        )

        assert result == "charged"

    async def test_worker_marks_non_idempotent_names(self):
        network = LocalNetwork()
        worker = Worker(network, "g", "p")
        worker.register("charge", lambda ctx: 1, idempotent=False)
        worker.register("other", lambda ctx: 1)
        assert worker._non_idempotent_refs() == frozenset({"charge"})
        worker.register("charge", lambda ctx: 1, version="1", idempotent=False)
        assert worker._non_idempotent_refs() == frozenset({"charge", "charge@1"})

    async def test_task_path_crashed_attempt_is_interrupted(self):
        network = LocalNetwork()
        calls: list[int] = []

        def charge(ctx: Context):
            calls.append(1)
            return "charged"

        worker = Worker(network, "g", "p")
        worker.register("charge", charge, idempotent=False)
        await _root(network, "root", "charge")
        await _promise_create(network, CODEC, "root/inflight/0", None, tags={"workflow:marker": "inflight"})

        await worker._execute_task("root", 0)

        assert calls == []
        root = await _get(network, "root")
        assert root.is_rejected
        assert root.value.headers == {"workflow:error": "interrupted"}
        assert (await _get(network, "root/inflight/0")).is_resolved

    async def test_task_path_marks_and_resolves_inflight(self):
        network = LocalNetwork()
        worker = Worker(network, "g", "p")
        worker.register("charge", lambda ctx: "charged", idempotent=False)
        await _root(network, "root", "charge")

        await worker._execute_task("root", 0)

        root = await _get(network, "root")
        assert root.is_resolved and CODEC.decode(root.value) == "charged"
        marker = await _get(network, "root/inflight/0")
        assert marker.is_resolved
        assert marker.tags == {"workflow:marker": "inflight"}
        assert await _promise_get(network, "root/inflight/1") is None

    async def test_task_path_next_marker_follows_resolved_ones(self):
        network = LocalNetwork()
        worker = Worker(network, "g", "p")
        worker.register("charge", lambda ctx: "charged", idempotent=False)
        await _root(network, "root", "charge")
        await _promise_create(network, CODEC, "root/inflight/0", None, tags={"workflow:marker": "inflight"})
        await _settle_promise(network, CODEC, "root/inflight/0", "resolved", None)

        await worker._execute_task("root", 0)

        assert (await _get(network, "root")).is_resolved
        assert (await _get(network, "root/inflight/1")).is_resolved

    async def test_task_path_idempotent_writes_no_markers(self):
        network = LocalNetwork()
        worker = Worker(network, "g", "p")
        worker.register("charge", lambda ctx: "charged")
        await _root(network, "root", "charge")

        await worker._execute_task("root", 0)

        assert (await _get(network, "root")).is_resolved
        assert await _promise_get(network, "root/inflight/0") is None


class TestVersion:
    @staticmethod
    def _workflow(seen: list[int]):
        def wf(ctx: Context):
            v = yield ctx.version("add-b", 1)
            seen.append(v)
            return (yield ctx.step(a))

        return wf

    async def test_fresh_run_gets_latest_and_persists(self):
        network = LocalNetwork()
        seen: list[int] = []

        await _run(network, self._workflow(seen))

        assert seen == [1]
        marker = await _get(network, "root/version/add-b")
        assert marker.is_resolved
        assert CODEC.decode(marker.value) == 1
        assert marker.tags == {"workflow:version": "add-b"}

    async def test_marker_does_not_consume_a_sequence_number(self):
        network = LocalNetwork()
        await _run(network, self._workflow([]))
        assert (await _get(network, "root/0")).tags["workflow:fn"] == "a"
        assert await _promise_get(network, "root/1") is None

    async def test_run_past_the_point_under_old_code_gets_zero(self):
        network = LocalNetwork()
        await _run(network, _step_a)
        seen: list[int] = []

        await _run(network, self._workflow(seen))

        assert seen == [0]
        assert CODEC.decode((await _get(network, "root/version/add-b")).value) == 0

    async def test_stored_value_wins_on_later_attempts(self):
        network = LocalNetwork()
        seen: list[int] = []
        await _run(network, self._workflow(seen))
        await _run(network, self._workflow(seen))
        assert seen == [1, 1]

    async def test_zero_is_stable_after_journal_grows(self):
        network = LocalNetwork()
        await _run(network, _step_a)
        seen: list[int] = []
        await _run(network, self._workflow(seen))
        await _run(network, self._workflow(seen))
        assert seen == [0, 0]

    async def test_position_equal_to_journal_length_gets_latest(self):
        network = LocalNetwork()
        seen: list[int] = []

        def wf(ctx: Context):
            yield ctx.step(a)
            v = yield ctx.version("later", 3)
            seen.append(v)
            return v

        await _root(network, "root")
        await _seed(network, "root/0", fn="a", resolved=1)

        assert await _run(network, wf) == 3

    async def test_position_inside_journal_gets_zero(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            yield ctx.step(a)
            version = yield ctx.version("later", 3)
            yield ctx.step(b)
            return version

        await _root(network, "root")
        await _seed(network, "root/0", fn="a", resolved=1)
        await _seed(network, "root/1", fn="b", resolved=1)

        assert await _run(network, wf) == 0

    async def test_latest_must_be_positive(self):
        ctx = Context("root")
        for bad in (0, -1, True, 1.5):
            with pytest.raises(ValueError):
                ctx.version("x", bad)
        with pytest.raises(ValueError):
            ctx.version("", 1)


class TestReplay:
    @staticmethod
    def _snapshot(network: LocalNetwork) -> tuple[Any, Any]:
        return copy.deepcopy(network._promises), copy.deepcopy(network._tasks)

    @staticmethod
    def _wf(ctx: Context):
        x = yield ctx.step(a, 1)
        y = yield ctx.step(b, x)
        return y

    async def _stored_run(self, network: LocalNetwork) -> None:
        await _root(network, "root", "wf")
        assert await _run(network, self._wf, registry={"wf": self._wf, "a": a, "b": b}) == 4
        await _settle_promise(network, CODEC, "root", "resolved", 4)

    async def test_completed_matching_stored(self):
        network = LocalNetwork()
        await self._stored_run(network)

        report = await replay(network, {"wf": self._wf, "a": a, "b": b}, "root")

        assert report.outcome == Completed(4, True)
        assert [(c.seq, c.child_id, c.kind, c.fn, c.outcome.state) for c in report.calls] == [
            (0, "root/0", CallKind.STEP, "a", OutcomeState.RESOLVED),
            (1, "root/1", CallKind.STEP, "b", OutcomeState.RESOLVED),
        ]
        assert report.calls[0].outcome.value == 2

    async def test_external_wait_and_timer_replay_labels(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        await _promise_create(
            network,
            CODEC,
            "approval",
            {},
            tags={"workflow:external": "true"},
        )
        await _settle_promise(
            network, CODEC, "approval", "resolved", {"approved": True}
        )
        await _seed(network, "root/0", timer=True, pending=True)

        def wf(ctx: Context):
            yield ctx.external("approval")
            yield ctx.sleep(60.0)
            return "done"

        report = await replay(network, {"wf": wf}, "root")

        assert [(call.seq, call.kind, call.child_id) for call in report.calls] == [
            (None, CallKind.EXTERNAL, "approval"),
            (0, CallKind.SLEEP, "root/0"),
        ]
        assert [call.outcome.state for call in report.calls] == [
            OutcomeState.RESOLVED,
            OutcomeState.PENDING,
        ]
        assert report.outcome == Frontier("root/0")

    async def test_malformed_root_param_returns_corrupt_outcome(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        network._promises["root"]["param"] = {"data": "not-base64"}

        def wf(ctx: Context):
            return 7

        report = await replay(network, {"wf": wf}, "root")
        assert isinstance(report.outcome, Corrupt)

    async def test_malformed_stored_root_value_returns_corrupt_outcome(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        await _settle_promise(network, CODEC, "root", "resolved", 7)
        network._promises["root"]["value"] = {"data": "not-base64"}

        def wf(ctx: Context):
            return 7

        report = await replay(network, {"wf": wf}, "root")
        assert isinstance(report.outcome, Corrupt)

    async def test_completed_differing_from_stored(self):
        network = LocalNetwork()
        await self._stored_run(network)

        def patched(ctx: Context):
            x = yield ctx.step(a, 1)
            y = yield ctx.step(b, x)
            return y + 100

        report = await replay(network, {"wf": patched, "a": a, "b": b}, "root")

        assert report.outcome == Completed(104, False)

    async def test_completed_with_unsettled_root_has_no_comparison(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        await _run(network, self._wf, registry={"wf": self._wf, "a": a, "b": b})

        report = await replay(network, {"wf": self._wf, "a": a, "b": b}, "root")

        assert report.outcome == Completed(4, None)

    async def test_failed(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")

        def boom(ctx: Context):
            raise ValueError("nope")
            yield

        await _settle_promise(network, CODEC, "root", "rejected", "nope")
        report = await replay(network, {"wf": boom}, "root")

        assert report.outcome == Failed("nope", True)

    async def test_diverged(self):
        network = LocalNetwork()
        await self._stored_run(network)

        def patched(ctx: Context):
            yield ctx.step(a, 1)
            return (yield ctx.sleep(1))

        report = await replay(network, {"wf": patched, "a": a, "b": b}, "root")

        assert report.outcome == Diverged("root/1", CallIdentity.function("b"), CallIdentity.timer())
        assert [c.child_id for c in report.calls] == ["root/0"]

    async def test_new_effect_past_end_of_journal(self):
        network = LocalNetwork()
        await self._stored_run(network)

        def patched(ctx: Context):
            yield ctx.step(a, 1)
            yield ctx.step(b, 2)
            return (yield ctx.step(a, 9))

        report = await replay(network, {"wf": patched, "a": a, "b": b}, "root")

        assert report.outcome == NewEffect("root/2", CallKind.STEP, "a")

    async def test_frontier_on_pending_child(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        await _seed(network, "root/0", fn="a", resolved=2)
        await _seed(network, "root/1", fn="b", pending=True)

        report = await replay(network, {"wf": self._wf, "a": a, "b": b}, "root")

        assert report.outcome == Frontier("root/1")
        assert report.calls[-1].outcome.state is OutcomeState.PENDING

    async def test_replay_writes_nothing(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        await _seed(network, "root/0", fn="a", resolved=2)
        await _seed(network, "root/1", fn="b", pending=True)

        def with_version(ctx: Context):
            yield ctx.version("c", 2)
            x = yield ctx.step(a, 1)
            return (yield ctx.step(b, x))

        before = self._snapshot(network)
        for fn in (self._wf, with_version):
            await replay(network, {"wf": fn, "a": a, "b": b}, "root")

        def new_effects(ctx: Context):
            yield ctx.step(a, 1)
            yield ctx.step(b, 1)
            yield ctx.sleep(5)

        await replay(network, {"wf": new_effects, "a": a, "b": b}, "root")

        assert self._snapshot(network) == before

    async def test_version_in_replay_reads_without_writing(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        await _seed(network, "root/0", fn="a", resolved=2)

        def wf(ctx: Context):
            v = yield ctx.version("c", 2)
            yield ctx.step(a, 1)
            return v

        before = self._snapshot(network)
        report = await replay(network, {"wf": wf, "a": a}, "root")

        assert report.outcome == Completed(0, None)
        assert self._snapshot(network) == before

    async def test_unknown_root_and_unregistered_function(self):
        network = LocalNetwork()
        with pytest.raises(LookupError):
            await replay(network, {}, "missing")
        await _root(network, "root", "wf")
        with pytest.raises(LookupError):
            await replay(network, {}, "root")


class TestStoreFailures:
    async def test_inflight_marker_never_expires(self):
        network = LocalNetwork()
        worker = Worker(network, "g", "p")
        worker.register("charge", lambda ctx: "charged", idempotent=False)
        await _root(network, "root", "charge")

        await worker._execute_task("root", 0)

        assert (await _get(network, "root/inflight/0")).timeout_at == 2**63 - 1

    async def test_version_marker_failure_releases_task_without_retry(self):
        network = LocalNetwork()
        attempts: list[int] = []

        def wf(ctx: Context):
            attempts.append(1)
            return (yield ctx.version("c", 1))

        worker = Worker(network, "g", "p")
        worker.register("wf", wf, retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False))
        await _root(network, "root", "wf")

        send = network.send

        async def flaky(envelope):
            if envelope.kind == "promise.get" and "version" in envelope.data.get("id", ""):
                raise ConnectionError("down")
            return await send(envelope)

        network.send = flaky
        await worker._execute_task("root", 0)

        assert len(attempts) == 1
        assert (await _get(network, "root")).is_pending
        assert network._tasks["root"]["state"] == "pending"

    async def test_version_marker_never_expires(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            return (yield ctx.version("c", 1))

        await _run(network, wf)

        assert (await _get(network, "root/version/c")).timeout_at == 2**63 - 1

    @pytest.mark.parametrize(
        "fails, idempotent",
        [
            (lambda e: e.kind == "promise.get" and e.data.get("id") == "root/0", True),
            (lambda e: e.kind == "promise.get" and "inflight" in e.data.get("id", ""), False),
            (lambda e: e.kind == "promise.create" and "inflight" in e.data.get("id", ""), False),
            (lambda e: e.kind == "promise.create" and "version" in e.data.get("id", ""), True),
        ],
        ids=["journal-load", "inflight-probe", "inflight-write", "version-write"],
    )
    async def test_transient_failures_release_without_fulfill(self, fails, idempotent):
        network = LocalNetwork()

        def wf(ctx: Context):
            return (yield ctx.version("c", 1))

        worker = Worker(network, "g", "p")
        worker.register("wf", wf, retry=ExponentialRetry(max_attempts=3, base_delay_ms=1, jitter=False), idempotent=idempotent)
        await _root(network, "root", "wf")

        send = network.send
        kinds: list[str] = []

        async def flaky(envelope):
            kinds.append(envelope.kind)
            if fails(envelope):
                raise ConnectionError("down")
            return await send(envelope)

        network.send = flaky
        await worker._execute_task("root", 0)

        assert "task.fulfill" not in kinds
        assert "task.release" in kinds
        assert (await _get(network, "root")).is_pending
        assert network._tasks["root"]["state"] == "pending"


class TestVersionMarkerRecovery:
    async def test_marker_carries_decided_version_as_param(self):
        network = LocalNetwork()

        def wf(ctx: Context):
            return (yield ctx.version("c", 3))

        await _run(network, wf)

        marker = await _get(network, "root/version/c")
        assert CODEC.decode(marker.param) == 3
        assert CODEC.decode(marker.value) == 3

    async def test_pending_marker_is_resolved_from_its_param(self):
        network = LocalNetwork()
        await _promise_create(
            network, CODEC, "root/version/c", 0, tags={"workflow:version": "c"}, never_expires=True
        )

        def wf(ctx: Context):
            return (yield ctx.version("c", 5))

        assert await _run(network, wf) == 0
        marker = await _get(network, "root/version/c")
        assert marker.is_resolved
        assert CODEC.decode(marker.value) == 0

    async def test_replay_reads_pending_marker_without_resolving(self):
        network = LocalNetwork()
        await _root(network, "root", "wf")
        await _promise_create(network, CODEC, "root/version/c", 2, tags={"workflow:version": "c"})

        def wf(ctx: Context):
            return (yield ctx.version("c", 5))

        report = await replay(network, {"wf": wf}, "root")

        assert report.outcome == Completed(2, None)
        assert (await _get(network, "root/version/c")).is_pending
