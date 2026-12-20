"""Deterministic races and timed waits on the local backend."""

from __future__ import annotations

import asyncio
import json
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _make_envelope,
    _promise_create,
    _settle_promise,
)
from durable_nats_sdk.errors import (
    EngineIncompatibleError,
    NondeterminismError,
    NotExternalError,
    RaceBranchTimeoutError,
    RaceRejectedError,
)
from durable_nats_sdk.journal import ARGS_TAG, FN_TAG, RACE_FN, DivergenceKind
from durable_nats_sdk.local_network import LocalNetwork, ManualClock
from durable_nats_sdk.replay import replay
from durable_nats_sdk.report import CallKind, Completed
from durable_nats_sdk.waits import (
    EXTERNAL_WAIT_TIMEOUT_AT,
    ExternalWaitId,
    external_wait_create_data,
)
from durable_nats_sdk.wire import (
    ENGINE_INFO_CAPABILITY,
    ENGINE_INFO_SCOPE,
    SETTLEMENT_SEQUENCE_CAPABILITY,
    VERSION,
    ResponseEnvelope,
    ResponseHead,
)
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio

FINITE_WAIT_TIMEOUT = EXTERNAL_WAIT_TIMEOUT_AT - 1


async def _wait_until(predicate, timeout: float = HANG_DEADLINE) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.005)

    await asyncio.wait_for(poll(), timeout)


async def _start_worker(client: Client, name: str, fn) -> tuple:
    worker = client.worker()
    worker.register(name, fn)
    task = asyncio.create_task(worker.start())
    await _wait_until(
        lambda: any(
            not getattr(sub, "_closed", False)
            for sub in client._network._subs.get(client.worker_subject, ())
        )
    )
    return worker, task


async def _stop_worker(worker, task: asyncio.Task) -> None:
    await worker.stop()
    await asyncio.wait_for(task, timeout=HANG_DEADLINE)


async def _run_with_network(network: LocalNetwork, fn, task_id: str, args=()):
    param = json.dumps(
        {"func": fn.__name__, "args": list(args), "kwargs": {}},
        separators=(",", ":"),
    ).encode()
    import base64

    encoded = base64.urlsafe_b64encode(param).rstrip(b"=").decode()
    now = network.clock.now_ms()
    await network.send(
        _make_envelope(
            "promise.create",
            {
                "id": task_id,
                "timeoutAt": now + 3_600_000,
                "param": {"data": encoded},
                "tags": {"workflow:target": "workers.test-group"},
            },
        )
    )
    await network.send(
        _make_envelope(
            "task.create",
            {
                "pid": "test-pid",
                "ttl": 30_000,
                "action": {
                    "id": task_id,
                    "timeoutAt": now + 3_600_000,
                    "param": {"data": encoded},
                    "tags": {"workflow:target": "workers.test-group"},
                },
            },
        )
    )
    engine = CoroutineEngine(
        network=network,
        codec=JsonCodec(),
        registry={fn.__name__: fn},
        task_id=task_id,
        pid="test-pid",
    )
    return await engine.run(fn, tuple(args), {})


async def test_race_uses_settlement_order_not_branch_or_observation_order() -> None:
    async with Client.local(group="race-order") as client:
        # Settle B first, then A. The race reads A first.
        await client.waits.resolve("race-order/b", "B")
        await client.waits.resolve("race-order/a", "A")
        first = await client.waits.get("race-order/b")
        second = await client.waits.get("race-order/a")
        assert first.settlement_seq is not None
        assert second.settlement_seq is not None
        assert first.settlement_seq < second.settlement_seq

        def workflow(ctx: Context):
            result = yield ctx.race(
                ctx.external("race-order/a", timeout_at=FINITE_WAIT_TIMEOUT),
                ctx.external("race-order/b", timeout_at=FINITE_WAIT_TIMEOUT),
            )
            return {
                "index": result.index,
                "value": result.value,
                "promise_id": result.promise_id,
                "settlement_seq": result.settlement_seq,
            }

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start("race-order-root", "workflow")
            result = await asyncio.wait_for(handle.result(), HANG_DEADLINE)
            assert result["index"] == 1
            assert result["value"] == "B"
            assert result["promise_id"] == "race-order/b"

            choice = await client.promises.get("race-order-root/0")
            assert JsonCodec().decode(choice.value) == {
                "index": 1,
                "promiseId": "race-order/b",
            }

            report = await replay(
                client._network, {"workflow": workflow}, "race-order-root"
            )
            assert isinstance(report.outcome, Completed)
            assert report.outcome.value == result
            assert [(call.kind, call.child_id) for call in report.calls] == [
                (CallKind.RACE, "race-order-root/0"),
                (CallKind.EXTERNAL, "race-order/a"),
                (CallKind.EXTERNAL, "race-order/b"),
            ]
        finally:
            await _stop_worker(worker, task)


async def test_race_uses_settlement_order_when_the_first_branch_settles_first() -> None:
    async with Client.local(group="race-forward") as client:
        await client.waits.resolve("race-forward/a", "A")
        await client.waits.resolve("race-forward/b", "B")
        first = await client.waits.get("race-forward/a")
        second = await client.waits.get("race-forward/b")
        assert first.settlement_seq < second.settlement_seq

        def workflow(ctx: Context):
            result = yield ctx.race(
                ctx.external("race-forward/a", timeout_at=FINITE_WAIT_TIMEOUT),
                ctx.external("race-forward/b", timeout_at=FINITE_WAIT_TIMEOUT),
            )
            return {"index": result.index, "value": result.value}

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start("race-forward-root", "workflow")
            result = await asyncio.wait_for(handle.result(), HANG_DEADLINE)
            assert result == {"index": 0, "value": "A"}
            choice = await client.promises.get("race-forward-root/0")
            assert JsonCodec().decode(choice.value) == {
                "index": 0,
                "promiseId": "race-forward/a",
            }
        finally:
            await _stop_worker(worker, task)


async def test_error_branch_can_win_and_replay_returns_the_same_failure() -> None:
    async with Client.local(group="race-error") as client:
        await client.waits.reject("race-error/first", "nope")
        await client.waits.resolve("race-error/second", "ok")

        def workflow(ctx: Context):
            try:
                yield ctx.race(
                    ctx.external(
                        "race-error/first", timeout_at=FINITE_WAIT_TIMEOUT
                    ),
                    ctx.external(
                        "race-error/second", timeout_at=FINITE_WAIT_TIMEOUT
                    ),
                )
            except RaceRejectedError as error:
                return {
                    "index": error.index,
                    "reason": error.reason,
                    "state": error.state,
                }
            return {"index": None}

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start("race-error-root", "workflow")
            result = await asyncio.wait_for(handle.result(), HANG_DEADLINE)
            assert result["index"] == 0
            assert "nope" in result["reason"]
            assert result["state"] == "rejected"

            choice = await client.promises.get("race-error-root/0")
            assert JsonCodec().decode(choice.value) == {
                "index": 0,
                "promiseId": "race-error/first",
            }

            report = await replay(
                client._network, {"workflow": workflow}, "race-error-root"
            )
            assert isinstance(report.outcome, Completed)
            assert report.outcome.value == result
            assert [call.child_id for call in report.calls] == [
                "race-error-root/0",
                "race-error/first",
                "race-error/second",
            ]
        finally:
            await _stop_worker(worker, task)


async def test_child_call_race_starts_branches_concurrently() -> None:
    async with Client.local(group="race-lfi") as client:
        release_zero = asyncio.Event()

        async def child_zero(ctx: Context):
            await release_zero.wait()
            return "zero"

        async def child_one(ctx: Context):
            return "one"

        def workflow(ctx: Context):
            result = yield ctx.race(
                ctx.step(child_zero), ctx.step(child_one)
            )
            return {"index": result.index, "value": result.value}

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start("race-lfi-root", "workflow")
            result = await asyncio.wait_for(handle.result(), HANG_DEADLINE)
            assert result == {"index": 1, "value": "one"}

            root = await client.workflows.get("race-lfi-root")
            assert root.is_resolved
            release_zero.set()
            loser = await client.promises.get("race-lfi-root/0")
            for _ in range(500):
                if not loser.is_pending:
                    break
                await asyncio.sleep(0.01)
                loser = await client.promises.get("race-lfi-root/0")
            assert loser.is_resolved
            assert (await client.workflows.get("race-lfi-root")).value == root.value
        finally:
            release_zero.set()
            await _stop_worker(worker, task)


async def test_timed_wait_approval_before_deadline_wins_and_timer_is_cleaned() -> None:
    clock = ManualClock(1_000)
    async with Client.local(group="wait-approval", clock=clock) as client:

        def workflow(ctx: Context):
            result = yield ctx.wait_for(ctx.external("wait-approval/decision"), 5.0)
            return {"timed_out": result.timed_out, "value": result.value}

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start("wait-approval-root", "workflow")
            await _wait_until(
                lambda: client._network._tasks.get(
                    "wait-approval-root", {}
                ).get("state")
                == "suspended"
            )
            timer = await client.promises.get("wait-approval-root/0")
            assert timer.is_pending
            deadline = timer.timeout_at

            clock.advance_to_ms(deadline - 1)
            await client.waits.resolve("wait-approval/decision", {"approved": True})
            result = await asyncio.wait_for(handle.result(), HANG_DEADLINE)
            assert result == {"timed_out": False, "value": {"approved": True}}

            timer = await client.promises.get("wait-approval-root/0")
            assert timer.is_resolved
            assert timer.settlement_seq is not None
            assert "wait-approval-root/0" not in client._network._timer_tasks

            choice = await client.promises.get("wait-approval-root/1")
            assert JsonCodec().decode(choice.value) == {
                "index": 0,
                "promiseId": "wait-approval/decision",
            }
            assert (await client.waits.get("wait-approval/decision")).is_resolved

            before = len(client._network._promises)
            for _ in range(3):
                report = await replay(
                    client._network, {"workflow": workflow}, "wait-approval-root"
                )
                assert isinstance(report.outcome, Completed)
                assert report.outcome.value == result
            assert len(client._network._promises) == before
        finally:
            await _stop_worker(worker, task)


@pytest.mark.parametrize(
    ("offset", "expected_timed_out"),
    [(-1, False), (0, True), (1, True)],
)
async def test_timed_wait_deadline_rule(
    offset: int, expected_timed_out: bool
) -> None:
    clock = ManualClock(1_000)
    async with Client.local(group=f"wait-deadline-{offset}", clock=clock) as client:
        wait_id = f"wait-deadline-{offset}/decision"

        def workflow(ctx: Context):
            result = yield ctx.wait_for(ctx.external(wait_id), 5.0)
            return {
                "timed_out": result.timed_out,
                "index": result.index,
            }

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start(
                f"wait-deadline-{offset}-root", "workflow"
            )
            await _wait_until(
                lambda: client._network._tasks.get(
                    f"wait-deadline-{offset}-root", {}
                ).get("state")
                == "suspended"
            )
            timer = await client.promises.get(
                f"wait-deadline-{offset}-root/0"
            )
            deadline = timer.timeout_at

            clock.advance_to_ms(deadline + offset)
            await client.waits.resolve(wait_id, {"approved": True})
            result = await asyncio.wait_for(handle.result(), HANG_DEADLINE)
            assert result == {
                "timed_out": expected_timed_out,
                "index": 1 if expected_timed_out else 0,
            }

            external = await client.waits.get(wait_id)
            timer = await client.promises.get(
                f"wait-deadline-{offset}-root/0"
            )
            choice = await client.promises.get(
                f"wait-deadline-{offset}-root/1"
            )
            assert external.is_resolved
            assert timer.is_resolved
            assert JsonCodec().decode(choice.value)["index"] == (
                1 if expected_timed_out else 0
            )
        finally:
            await _stop_worker(worker, task)


async def test_timeout_wins_then_loser_external_settles_after_parent() -> None:
    clock = ManualClock(1_000)
    async with Client.local(group="wait-late-loser", clock=clock) as client:
        wait_id = "wait-late-loser/decision"

        def workflow(ctx: Context):
            result = yield ctx.wait_for(ctx.external(wait_id), 1.0)
            return {"timed_out": result.timed_out}

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start("wait-late-loser-root", "workflow")
            await _wait_until(
                lambda: client._network._tasks.get(
                    "wait-late-loser-root", {}
                ).get("state")
                == "suspended"
            )
            timer = await client.promises.get("wait-late-loser-root/0")
            clock.advance_to_ms(timer.timeout_at)
            assert await asyncio.wait_for(handle.result(), HANG_DEADLINE) == {
                "timed_out": True
            }
            root = await client.workflows.get("wait-late-loser-root")
            assert root.is_resolved
            stored_value = root.value

            await client.waits.resolve(wait_id, {"approved": True})
            assert (await client.waits.get(wait_id)).is_resolved

            root_after = await client.workflows.get("wait-late-loser-root")
            assert root_after.is_resolved
            assert root_after.value == stored_value
            assert root_after.settlement_seq == root.settlement_seq
        finally:
            await _stop_worker(worker, task)


async def test_two_timers_due_in_one_dispatch_follow_timeout_then_id() -> None:
    clock = ManualClock(1_000)
    async with Client.local(group="race-timers", clock=clock) as client:

        def workflow(ctx: Context):
            result = yield ctx.race(ctx.sleep(2.0), ctx.sleep(1.0))
            return {"index": result.index, "seq": result.settlement_seq}

        worker, task = await _start_worker(client, "workflow", workflow)
        try:
            handle = await client.workflows.start("race-timers-root", "workflow")
            await _wait_until(
                lambda: client._network._tasks.get(
                    "race-timers-root", {}
                ).get("state")
                == "suspended"
            )
            first = await client.promises.get("race-timers-root/0")
            second = await client.promises.get("race-timers-root/1")
            assert second.timeout_at < first.timeout_at

            clock.advance_to_ms(first.timeout_at)
            result = await asyncio.wait_for(handle.result(), HANG_DEADLINE)
            assert result["index"] == 1

            choice = await client.promises.get("race-timers-root/2")
            assert JsonCodec().decode(choice.value) == {
                "index": 1,
                "promiseId": "race-timers-root/1",
            }
            assert (await client.promises.get("race-timers-root/0")).is_resolved
            assert (await client.promises.get("race-timers-root/1")).is_resolved
        finally:
            await _stop_worker(worker, task)


async def test_race_rejects_a_branch_without_a_finite_timeout() -> None:
    ctx = Context("root")
    with pytest.raises(RaceBranchTimeoutError):
        ctx.race(ctx.external("unbounded"))
    with pytest.raises(RaceBranchTimeoutError):
        ctx.race(ctx.sleep(float("inf")))
    with pytest.raises(ValueError):
        ctx.race()


async def test_race_rejects_a_pending_external_with_a_far_future_timeout() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    wait_id = "far-future-approval"
    await network.send(
        _make_envelope(
            "promise.create",
            external_wait_create_data(
                ExternalWaitId.parse(wait_id), EXTERNAL_WAIT_TIMEOUT_AT
            ).to_dict(),
        )
    )

    def workflow(ctx: Context):
        yield ctx.race(
            ctx.external(wait_id, timeout_at=FINITE_WAIT_TIMEOUT)
        )

    with pytest.raises(RaceBranchTimeoutError):
        await _run_with_network(network, workflow, "far-future-root")
    assert "far-future-root/0" not in network._promises


async def test_race_rejects_an_existing_plain_promise_as_an_external_branch() -> None:
    network = LocalNetwork(clock=ManualClock(1_000))
    wait_id = "plain-approval"
    await _promise_create(network, JsonCodec(), wait_id, None)

    def workflow(ctx: Context):
        yield ctx.race(ctx.external(wait_id, timeout_at=FINITE_WAIT_TIMEOUT))

    with pytest.raises(NotExternalError, match="not an external wait"):
        await _run_with_network(network, workflow, "plain-read-root")


async def test_race_rejects_a_plain_promise_created_before_the_external_branch() -> None:
    wait_id = "plain-approval"

    class LateCreateNetwork(LocalNetwork):
        async def send(self, envelope):
            if envelope.kind == "promise.get" and envelope.data.get("id") == wait_id:
                return await super().send(
                    _make_envelope("promise.get", {"id": "never-created"})
                )
            return await super().send(envelope)

    network = LateCreateNetwork(clock=ManualClock(1_000))
    await _promise_create(network, JsonCodec(), wait_id, None)

    def workflow(ctx: Context):
        yield ctx.race(ctx.external(wait_id, timeout_at=FINITE_WAIT_TIMEOUT))

    with pytest.raises(NotExternalError, match="not an external wait"):
        await _run_with_network(network, workflow, "plain-create-root")


async def test_race_requires_the_settlement_sequence_capability_first() -> None:
    class NoSequenceNetwork(LocalNetwork):
        async def send(self, envelope):
            if envelope.kind == "engine.info":
                return ResponseEnvelope(
                    kind="engine.info",
                    head=ResponseHead(
                        corrId=envelope.head.corr_id,
                        status=200,
                        version=VERSION,
                    ),
                    data={
                        "protocolVersion": VERSION,
                        "engineVersion": "old",
                        "instanceId": "old",
                        "capabilities": [ENGINE_INFO_CAPABILITY],
                        "scope": ENGINE_INFO_SCOPE,
                    },
                )
            return await super().send(envelope)

    network = NoSequenceNetwork(clock=ManualClock(1_000))

    def child(ctx: Context):
        return 1

    def workflow(ctx: Context):
        yield ctx.race(ctx.step(child))

    with pytest.raises(EngineIncompatibleError) as exc_info:
        await _run_with_network(network, workflow, "no-capability-root")
    assert exc_info.value.missing_capabilities == frozenset(
        {SETTLEMENT_SEQUENCE_CAPABILITY}
    )
    assert "no-capability-root/0" not in network._promises
    assert "no-capability-root/1" not in network._promises


async def _run_with_recorded_choice(
    root: str,
    record: dict[str, Any],
    settled: tuple[str, ...] = ("a", "b"),
    tags: dict[str, str] | None = None,
) -> NondeterminismError:
    network = LocalNetwork(clock=ManualClock(1_000))
    codec = JsonCodec()
    for name in ("a", "b"):
        wait_id = f"{root}-{name}"
        await network.send(
            _make_envelope(
                "promise.create",
                external_wait_create_data(
                    ExternalWaitId.parse(wait_id), FINITE_WAIT_TIMEOUT
                ).to_dict(),
            )
        )
        if name in settled:
            await _settle_promise(network, codec, wait_id, "resolved", name)
    choice_id = f"{root}/0"
    await _promise_create(
        network, codec, choice_id, None, tags=tags, never_expires=True
    )
    await _settle_promise(network, codec, choice_id, "resolved", record)

    def workflow(ctx: Context):
        result = yield ctx.race(
            ctx.external(f"{root}-a", timeout_at=FINITE_WAIT_TIMEOUT),
            ctx.external(f"{root}-b", timeout_at=FINITE_WAIT_TIMEOUT),
        )
        return result.index

    with pytest.raises(NondeterminismError) as exc_info:
        await _run_with_network(network, workflow, root)
    assert exc_info.value.child_id == choice_id
    return exc_info.value


async def test_recorded_choice_with_an_out_of_range_index_is_nondeterminism() -> None:
    error = await _run_with_recorded_choice(
        "choice-range", {"index": 2, "promiseId": "choice-range-a"}
    )
    assert error.kind == DivergenceKind.CHOICE
    assert error.expected == "a branch index below 2"
    assert error.found == "2"


async def test_recorded_choice_naming_another_branch_is_nondeterminism() -> None:
    error = await _run_with_recorded_choice(
        "choice-id", {"index": 1, "promiseId": "choice-id-a"}
    )
    assert error.kind == DivergenceKind.CHOICE
    assert error.expected == "choice-id-a at index 1"
    assert error.found == "choice-id-b"


async def test_recorded_choice_naming_a_pending_branch_is_nondeterminism() -> None:
    error = await _run_with_recorded_choice(
        "choice-pending",
        {"index": 0, "promiseId": "choice-pending-a"},
        settled=("b",),
    )
    assert error.kind == DivergenceKind.CHOICE
    assert error.expected == "choice-pending-a to be settled"
    assert error.found == "choice-pending-a is pending"


async def test_recorded_choice_for_different_race_branches_is_nondeterminism() -> None:
    error = await _run_with_recorded_choice(
        "choice-args",
        {"index": 0, "promiseId": "choice-args-a"},
        tags={FN_TAG: RACE_FN, ARGS_TAG: "0" * 64},
    )
    assert error.kind == DivergenceKind.ARGS
    assert error.expected == "0" * 64
