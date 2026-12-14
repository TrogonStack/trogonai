"""Live engine coverage for durable races and timed waits.

The engine is the acceptance gate: settlement order, timeout dispatch and
registration cleanup are only proven here.
"""

from __future__ import annotations

import asyncio
import time
from contextlib import asynccontextmanager
from typing import AsyncIterator

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import CoroutineEngine, _make_envelope
from durable_nats_sdk.errors import RaceRejectedError, StoreUnavailableError
from durable_nats_sdk.network import NatsNetwork, ServerError
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import Completed
from durable_nats_sdk.wire import (
    VERSION,
    DurablePromise,
    Envelope,
    Head,
    PromiseSettleData,
)
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = [pytest.mark.asyncio, pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)]

CODEC = JsonCodec()


@asynccontextmanager
async def _client(engine, group: str) -> AsyncIterator:
    async with await Client.connect(engine.nats_url, engine.http_url, group=group) as r:
        yield r


@asynccontextmanager
async def _running(worker) -> AsyncIterator[None]:
    start_task = asyncio.create_task(worker.start())
    await asyncio.sleep(0.2)
    try:
        yield
    finally:
        start_task.cancel()
        try:
            await start_task
        except (asyncio.CancelledError, Exception):
            pass


async def _wait_until(predicate, timeout: float = 10.0) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.01)

    await asyncio.wait_for(poll(), timeout)


async def _task_state(r, task_id: str) -> str:
    resp = await r._network.send(_make_envelope("task.get", {"id": task_id}))
    return resp.data["task"]["state"]


async def _wait_for_task_state(
    r, task_id: str, state: str, timeout: float = 10.0
) -> str:
    deadline = time.monotonic() + timeout
    current = await _task_state(r, task_id)
    while current != state and time.monotonic() < deadline:
        await asyncio.sleep(0.05)
        current = await _task_state(r, task_id)
    return current


async def _wait_for_promise(r, promise_id: str, timeout: float = 10.0):
    deadline = time.monotonic() + timeout
    promise = None
    while time.monotonic() < deadline:
        try:
            promise = await r.promises.get(promise_id)
        except ServerError as e:
            if e.status != 404:
                raise
            await asyncio.sleep(0.05)
            continue
        if not promise.is_pending:
            return promise
        await asyncio.sleep(0.05)
    if promise is None:
        raise TimeoutError(f"promise {promise_id} was not created")
    return promise


async def _start_with_timeout(
    r, root_id: str, fn_name: str, args: list, timeout_ms: int
) -> DurablePromise:
    return await r.promises.create(
        root_id,
        param={"func": fn_name, "args": args, "kwargs": {}},
        tags={"workflow:fn": fn_name, "workflow:target": r.worker_address},
        timeout_ms=timeout_ms,
    )


async def _debug_tick(nats: NatsNetwork, at_ms: int) -> None:
    env = Envelope(
        kind="debug.tick",
        head=Head(corrId="", version=VERSION, debug_time=at_ms),
        data={"time": at_ms},
    )
    resp = await nats.send(env)
    assert resp.head.status == 200


async def _debug_snap(nats: NatsNetwork) -> dict:
    env = Envelope(
        kind="debug.snap",
        head=Head(corrId="", version=VERSION),
        data={},
    )
    resp = await nats.send(env)
    assert resp.head.status == 200
    return resp.data


async def _resolve_at(
    nats: NatsNetwork, wait_id: str, value, at_ms: int
) -> DurablePromise:
    # Requests carry no time of their own; only an explicit tick moves the
    # engine's work to a chosen instant.
    await _debug_tick(nats, at_ms)
    settle = PromiseSettleData(
        id=wait_id, state="resolved", value=CODEC.encode(value)
    )
    env = Envelope(
        kind="promise.settle",
        head=Head(corrId="", version=VERSION),
        data=settle.to_dict(),
    )
    resp = await nats.send(env)
    return DurablePromise.model_validate(resp.data["promise"])


def _timed_wait(ctx: Context, wait_id: str, timeout: float):
    result = yield ctx.wait_for(ctx.external(wait_id), timeout)
    return {"timed_out": result.timed_out, "value": result.value, "index": result.index}


async def test_live_timed_wait_approval_wins(live_engine):
    group = f"race-live-{time.time_ns()}"
    wait_id = f"{group}/approval"
    async with _client(live_engine, group) as r:
        worker = r.worker()
        worker.register("timed", _timed_wait)
        async with _running(worker):
            handle = await r.workflows.start(f"{group}/wf", "timed", [wait_id, 30.0])
            assert await _wait_for_task_state(
                r, f"{group}/wf", "suspended", timeout=10.0
            ) == "suspended"
            await r.waits.resolve(wait_id, {"approved": True})
            result = await asyncio.wait_for(handle.result(), 20.0)
            assert result == {
                "timed_out": False,
                "value": {"approved": True},
                "index": 0,
            }

            timer = await r.promises.get(f"{group}/wf/0")
            assert timer.is_resolved
            assert timer.settlement_seq is not None
            choice = await r.promises.get(f"{group}/wf/1")
            assert CODEC.decode(choice.value) == {
                "index": 0,
                "promiseId": wait_id,
            }

            report = await replay(r._network, {"timed": _timed_wait}, f"{group}/wf")
            assert isinstance(report.outcome, Completed)
            assert report.outcome.value == result
            assert [call.child_id for call in report.calls] == [
                f"{group}/wf/1",
                wait_id,
                f"{group}/wf/0",
            ]


@pytest.mark.parametrize(
    ("offset", "expected_timed_out"),
    [(-1, False), (0, True), (1, True)],
)
async def test_live_timed_wait_deadline_rule(
    live_engine_factory, offset: int, expected_timed_out: bool
):
    engine = live_engine_factory(extra_args=["--debug"])
    group = f"race-deadline-{offset}-{time.time_ns()}"
    wait_id = f"{group}/approval"
    async with _client(engine, group) as r:
        nats = await NatsNetwork.connect(engine.nats_url, group)
        try:
            worker = r.worker()
            worker.register("timed", _timed_wait)
            async with _running(worker):
                handle = await r.workflows.start(
                    f"{group}/wf", "timed", [wait_id, 60.0]
                )
                assert await _wait_for_task_state(
                    r, f"{group}/wf", "suspended", timeout=10.0
                ) == "suspended"
                timer = await r.promises.get(f"{group}/wf/0")
                deadline = timer.timeout_at

                await _resolve_at(
                    nats, wait_id, {"approved": True}, deadline + offset
                )
                result = await asyncio.wait_for(handle.result(), 20.0)
                assert result["timed_out"] is expected_timed_out
                assert result["index"] == (1 if expected_timed_out else 0)

                timer = await r.promises.get(f"{group}/wf/0")
                external = await r.waits.get(wait_id)
                choice = await r.promises.get(f"{group}/wf/1")
                assert timer.is_resolved
                assert external.is_resolved
                assert CODEC.decode(choice.value)["index"] == (
                    1 if expected_timed_out else 0
                )
        finally:
            await nats.close()


async def test_live_race_settlement_order_beats_branch_order(live_engine):
    group = f"race-order-{time.time_ns()}"
    first_id = f"{group}/first"
    second_id = f"{group}/second"

    def workflow(ctx: Context):
        result = yield ctx.race(
            ctx.external(first_id, timeout_at=2**53 - 2),
            ctx.external(second_id, timeout_at=2**53 - 2),
        )
        return {
            "index": result.index,
            "value": result.value,
            "promise_id": result.promise_id,
        }

    async with _client(live_engine, group) as r:
        # The second branch settles first, so it must win even though the
        # workflow reads the first branch first.
        await r.waits.resolve(second_id, "second")
        await r.waits.resolve(first_id, "first")
        second = await r.waits.get(second_id)
        first = await r.waits.get(first_id)
        assert second.settlement_seq < first.settlement_seq

        worker = r.worker()
        worker.register("workflow", workflow)
        async with _running(worker):
            handle = await r.workflows.start(f"{group}/wf", "workflow")
            result = await asyncio.wait_for(handle.result(), 20.0)
            assert result == {
                "index": 1,
                "value": "second",
                "promise_id": second_id,
            }
            choice = await r.promises.get(f"{group}/wf/0")
            assert CODEC.decode(choice.value) == {
                "index": 1,
                "promiseId": second_id,
            }

            report = await replay(
                r._network, {"workflow": workflow}, f"{group}/wf"
            )
            assert isinstance(report.outcome, Completed)
            assert report.outcome.value == result
            assert [call.child_id for call in report.calls] == [
                f"{group}/wf/0",
                first_id,
                second_id,
            ]


async def test_live_race_two_branches_settled_before_first_suspend(
    live_engine, monkeypatch
):
    group = f"race-300-{time.time_ns()}"
    release_zero = asyncio.Event()
    gate = asyncio.Event()
    original_suspend = CoroutineEngine._suspend_on_many

    async def gated_suspend(self, awaited_ids):
        await gate.wait()
        return await original_suspend(self, awaited_ids)

    monkeypatch.setattr(CoroutineEngine, "_suspend_on_many", gated_suspend)

    async def child_zero(ctx: Context):
        await release_zero.wait()
        return "zero"

    async def child_one(ctx: Context):
        return "one"

    def workflow(ctx: Context):
        result = yield ctx.race(
            ctx.lfc.run("child_zero"), ctx.lfc.run("child_one")
        )
        return {"index": result.index, "value": result.value}

    async with _client(live_engine, group) as r:
        worker = r.worker()
        worker.register("child_zero", child_zero)
        worker.register("child_one", child_one)
        worker.register("workflow", workflow)
        async with _running(worker):
            try:
                handle = await r.workflows.start(f"{group}/wf", "workflow")
                # Let the second branch settle first while the parent is held
                # before its first task.suspend.
                second = await _wait_for_promise(r, f"{group}/wf/1")
                assert second.is_resolved
                release_zero.set()
                first = await _wait_for_promise(r, f"{group}/wf/0")
                assert first.is_resolved
                assert second.settlement_seq < first.settlement_seq
                gate.set()

                result = await asyncio.wait_for(handle.result(), 20.0)
                assert result == {"index": 1, "value": "one"}
                choice = await r.promises.get(f"{group}/wf/2")
                assert CODEC.decode(choice.value) == {
                    "index": 1,
                    "promiseId": f"{group}/wf/1",
                }
            finally:
                release_zero.set()
                gate.set()


async def test_live_error_winner_and_loser_finishes_after_parent(live_engine):
    group = f"race-error-{time.time_ns()}"
    release_loser = asyncio.Event()

    async def fail_first(ctx: Context):
        raise RuntimeError("rejected first")

    async def lose_later(ctx: Context):
        await release_loser.wait()
        return "late"

    def workflow(ctx: Context):
        try:
            yield ctx.race(
                ctx.lfc.run("fail_first"), ctx.lfc.run("lose_later")
            )
        except RaceRejectedError as error:
            return {"index": error.index, "reason": error.reason}
        return {"index": None}

    async with _client(live_engine, group) as r:
        worker = r.worker()
        worker.register("fail_first", fail_first)
        worker.register("lose_later", lose_later)
        worker.register("workflow", workflow)
        async with _running(worker):
            try:
                handle = await r.workflows.start(f"{group}/wf", "workflow")
                result = await asyncio.wait_for(handle.result(), 20.0)
                assert result["index"] == 0
                assert "rejected first" in result["reason"]
                root = await r.workflows.get(f"{group}/wf")
                assert root.is_resolved

                choice = await r.promises.get(f"{group}/wf/2")
                assert CODEC.decode(choice.value) == {
                    "index": 0,
                    "promiseId": f"{group}/wf/0",
                }

                release_loser.set()
                loser = await _wait_for_promise(r, f"{group}/wf/1")
                assert loser.is_resolved
                root_after = await r.workflows.get(f"{group}/wf")
                assert root_after.is_resolved
                assert root_after.value == root.value
                assert root_after.settlement_seq == root.settlement_seq

                report = await replay(
                    r._network, {"workflow": workflow}, f"{group}/wf"
                )
                assert isinstance(report.outcome, Completed)
                assert report.outcome.value == result
                assert [call.child_id for call in report.calls] == [
                    f"{group}/wf/2",
                    f"{group}/wf/0",
                    f"{group}/wf/1",
                ]
            finally:
                release_loser.set()


async def test_live_crash_before_choice_writes_same_winner(
    live_engine, monkeypatch
):
    group = f"race-crash-{time.time_ns()}"
    first_id = f"{group}/first"
    second_id = f"{group}/second"
    calls = {"count": 0}
    original = CoroutineEngine._record_race_choice

    async def flaky(self, effect, winner_index, winner_id):
        calls["count"] += 1
        if calls["count"] == 1:
            raise StoreUnavailableError("simulated crash before choice")
        return await original(self, effect, winner_index, winner_id)

    monkeypatch.setattr(CoroutineEngine, "_record_race_choice", flaky)

    def workflow(ctx: Context):
        result = yield ctx.race(
            ctx.external(first_id, timeout_at=2**53 - 2),
            ctx.external(second_id, timeout_at=2**53 - 2),
        )
        return {"index": result.index, "value": result.value}

    async with _client(live_engine, group) as r:
        await r.waits.resolve(second_id, "second")
        await r.waits.resolve(first_id, "first")
        worker = r.worker()
        worker.register("workflow", workflow)
        async with _running(worker):
            handle = await r.workflows.start(f"{group}/wf", "workflow")
            result = await asyncio.wait_for(handle.result(), 30.0)
            assert result == {"index": 1, "value": "second"}
            assert calls["count"] >= 2
            choice = await r.promises.get(f"{group}/wf/0")
            assert CODEC.decode(choice.value) == {
                "index": 1,
                "promiseId": second_id,
            }


async def test_live_two_timers_due_in_one_dispatch_follow_timeout_then_id(
    live_engine_factory,
):
    engine = live_engine_factory(extra_args=["--debug"])
    group = f"race-timers-{time.time_ns()}"

    def workflow(ctx: Context):
        result = yield ctx.race(ctx.sleep(120.0), ctx.sleep(120.0))
        return {"index": result.index, "seq": result.settlement_seq}

    async with _client(engine, group) as r:
        nats = await NatsNetwork.connect(engine.nats_url, group)
        try:
            worker = r.worker()
            worker.register("workflow", workflow)
            async with _running(worker):
                handle = await r.workflows.start(f"{group}/wf", "workflow")
                assert await _wait_for_task_state(
                    r, f"{group}/wf", "suspended", timeout=10.0
                ) == "suspended"
                first = await r.promises.get(f"{group}/wf/0")
                second = await r.promises.get(f"{group}/wf/1")
                expected_index = (
                    0
                    if (first.timeout_at, first.id)
                    <= (second.timeout_at, second.id)
                    else 1
                )
                await _debug_tick(
                    nats, max(first.timeout_at, second.timeout_at)
                )
                result = await asyncio.wait_for(handle.result(), 20.0)
                assert result["index"] == expected_index

                first_after = await r.promises.get(f"{group}/wf/0")
                second_after = await r.promises.get(f"{group}/wf/1")
                assert first_after.is_resolved
                assert second_after.is_resolved
                ordered = sorted(
                    (first_after, second_after),
                    key=lambda promise: (promise.timeout_at, promise.id),
                )
                assert ordered[0].settlement_seq < ordered[1].settlement_seq
                assert ordered[0].id.endswith(f"/{expected_index}")

                choice = await r.promises.get(f"{group}/wf/2")
                assert CODEC.decode(choice.value)["index"] == expected_index
        finally:
            await nats.close()


async def test_live_root_deadline_during_race_leaves_root_unchanged(
    live_engine_factory,
):
    engine = live_engine_factory(extra_args=["--debug"])
    group = f"race-root-deadline-{time.time_ns()}"
    release = asyncio.Event()

    async def child(ctx: Context):
        await release.wait()
        return "late"

    def workflow(ctx: Context):
        result = yield ctx.race(
            ctx.lfc.run("child"),
            ctx.external(f"{group}/approval", timeout_at=2**53 - 2),
        )
        return result.value

    async with _client(engine, group) as r:
        nats = await NatsNetwork.connect(engine.nats_url, group)
        try:
            worker = r.worker()
            worker.register("child", child)
            worker.register("workflow", workflow)
            async with _running(worker):
                try:
                    root = await _start_with_timeout(
                        r, f"{group}/wf", "workflow", [], 60_000
                    )
                    assert await _wait_for_task_state(
                        r, f"{group}/wf", "suspended", timeout=10.0
                    ) == "suspended"
                    root = await r.promises.get(f"{group}/wf")
                    await _debug_tick(nats, root.timeout_at)
                    root_after_timeout = await r.promises.get(f"{group}/wf")
                    assert root_after_timeout.state == "rejected_timedout"
                    assert root_after_timeout.settlement_seq is not None

                    await r.promises.resolve(f"{group}/wf/0", "late")
                    await r.waits.resolve(f"{group}/approval", "late")
                    await asyncio.sleep(0.2)

                    root_final = await r.promises.get(f"{group}/wf")
                    assert root_final.state == "rejected_timedout"
                    assert root_final.settlement_seq == root_after_timeout.settlement_seq
                    assert root_final.value == root_after_timeout.value

                    snap = await _debug_snap(nats)
                    callbacks = [
                        entry
                        for entry in snap["callbacks"]
                        if entry["origin"] == group
                        and entry["awaiter"] == f"{group}/wf"
                    ]
                    assert callbacks == []
                finally:
                    release.set()
        finally:
            await nats.close()


async def test_live_approval_win_purges_loser_timer_and_callbacks(
    live_engine_factory,
):
    engine = live_engine_factory(extra_args=["--debug"])
    group = f"race-cleanup-{time.time_ns()}"
    wait_id = f"{group}/approval"

    def workflow(ctx: Context):
        result = yield ctx.wait_for(ctx.external(wait_id), 60.0)
        return {"timed_out": result.timed_out}

    async with _client(engine, group) as r:
        nats = await NatsNetwork.connect(engine.nats_url, group)
        try:
            worker = r.worker()
            worker.register("workflow", workflow)
            async with _running(worker):
                handle = await r.workflows.start(f"{group}/wf", "workflow")
                assert await _wait_for_task_state(
                    r, f"{group}/wf", "suspended", timeout=10.0
                ) == "suspended"
                await r.waits.resolve(wait_id, {"approved": True})
                assert await asyncio.wait_for(handle.result(), 20.0) == {
                    "timed_out": False
                }

                timer_id = f"{group}/wf/0"
                timer = await r.promises.get(timer_id)
                assert timer.is_resolved
                assert timer.settlement_seq is not None

                async def cleanup_snap():
                    snap = await _debug_snap(nats)
                    callbacks = [
                        entry
                        for entry in snap["callbacks"]
                        if entry["origin"] == group
                        and entry["awaiter"] == f"{group}/wf"
                    ]
                    timeouts = [
                        entry
                        for entry in snap["promiseTimeouts"]
                        if entry["origin"] == group
                        and entry["id"] == timer_id
                    ]
                    return callbacks, timeouts

                callbacks, timeouts = await cleanup_snap()
                assert callbacks == []
                assert timeouts == []

                before = len((await _debug_snap(nats))["promises"])
                for _ in range(3):
                    report = await replay(
                        r._network, {"workflow": workflow}, f"{group}/wf"
                    )
                    assert isinstance(report.outcome, Completed)
                after = len((await _debug_snap(nats))["promises"])
                assert after == before
                assert await cleanup_snap() == ([], [])
        finally:
            await nats.close()
