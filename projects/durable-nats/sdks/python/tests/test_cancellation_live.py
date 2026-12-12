"""Live acceptance for durable run cancellation."""

from __future__ import annotations

import asyncio
import inspect
import time
from contextlib import asynccontextmanager
from typing import Any, AsyncIterator

import pytest

from durable_nats_sdk.cancellation import (
    CancelEffect,
    CancellationRecord,
)
from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from durable_nats_sdk.errors import (
    CancelIdConflictError,
    ParentCanceledError,
    ReconcileConflictError,
    RunCanceledError,
)
from durable_nats_sdk.network import NatsNetwork
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


def _run_id(prefix: str) -> str:
    return f"{prefix}-{time.time_ns()}"


@asynccontextmanager
async def _client(engine: Any, group: str) -> AsyncIterator[Client]:
    async with await Client.connect(engine.nats_url, engine.http_url, group=group) as client:
        yield client


@asynccontextmanager
async def _nats_client(engine: Any, group: str) -> AsyncIterator[Client]:
    network = await NatsNetwork.connect(engine.nats_url, group)
    client = Client(network, group, f"{group}-pid")
    try:
        yield client
    finally:
        await client.close()


@asynccontextmanager
async def _running(worker: Any) -> AsyncIterator[None]:
    task = asyncio.create_task(worker.start())
    await asyncio.sleep(0.2)
    try:
        yield
    finally:
        task.cancel()
        try:
            await task
        except (asyncio.CancelledError, Exception):
            pass


async def _wait_for(predicate: Any, timeout: float = 15.0) -> Any:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if inspect.isawaitable(value):
            value = await value
        if value:
            return value
        await asyncio.sleep(0.05)
    raise AssertionError("condition did not become true before timeout")


async def _wait_for_stage(
    client: Client, run_id: str, stage: str, timeout: float = 30.0
) -> CancellationRecord:
    async def poll() -> CancellationRecord | None:
        result = await client.cancellations.get(run_id)
        return result.cancellation if result.cancellation.stage == stage else None

    return await _wait_for(poll, timeout)


async def _exercise_never_acquired(client: Client, prefix: str) -> None:
    run_id = _run_id(prefix)
    await client.promises.create(
        run_id,
        param={},
        tags={"workflow:target": client.worker_address},
    )

    first = await client.cancellations.cancel(
        run_id, "user", "stop", "alice", "cancel-1"
    )
    assert first.created is True
    assert first.cancellation.winner == "canceled"
    assert first.cancellation.stage == "accepted"
    assert first.cancellation.effect.certainty == "none"
    assert first.promise.state == "rejected_canceled"

    retry = await client.cancellations.cancel(
        run_id, "user", "stop", "alice", "cancel-1"
    )
    assert retry.created is False
    assert retry.cancellation.accepted_at == first.cancellation.accepted_at

    with pytest.raises(CancelIdConflictError) as caught:
        await client.cancellations.cancel(
            run_id, "other", "different", "alice", "cancel-1"
        )
    assert isinstance(caught.value.record, CancellationRecord)
    assert caught.value.record.reason.code == "user"

    read = await client.cancellations.get(run_id)
    assert read.created is None
    assert read.cancellation.cancel_id == "cancel-1"
    assert read.promise.state == "rejected_canceled"


async def test_cancel_never_acquired_round_trip_nats(live_engine: Any) -> None:
    async with _nats_client(live_engine, "cancel-never-acquired") as client:
        await _exercise_never_acquired(client, "cancel-nats")


async def test_cancel_never_acquired_round_trip_connect(live_engine: Any) -> None:
    async with _client(live_engine, "cancel-connect-never") as client:
        await _exercise_never_acquired(client, "cancel-connect")


async def _exercise_reconcile(client: Client, prefix: str) -> None:
    for outcome, certainty in (
        ("no_effect", "none"),
        ("effect_kept", "completed"),
        ("effect_reverted", "completed"),
    ):
        run_id = _run_id(f"{prefix}-{outcome}")
        await client.promises.create(
            run_id,
            param={},
            tags={"workflow:target": client.worker_address},
        )
        await client.cancellations.cancel(run_id, "user", "stop")
        reconciled = await client.cancellations.reconcile(
            run_id, outcome, f"evidence for {outcome}"
        )
        assert reconciled.cancellation.stage == "reconciled"
        assert reconciled.cancellation.effect.certainty == certainty
        assert reconciled.cancellation.reconciliation is not None
        assert reconciled.cancellation.reconciliation.outcome == outcome

        with pytest.raises(ReconcileConflictError) as caught:
            await client.cancellations.reconcile(
                run_id, "no_effect", "different evidence"
            )
        assert isinstance(caught.value.record, CancellationRecord)
        assert caught.value.record.reconciliation is not None
        assert caught.value.record.reconciliation.outcome == outcome


async def test_reconcile_outcomes_nats(live_engine: Any) -> None:
    async with _nats_client(live_engine, "cancel-reconcile-nats") as client:
        await _exercise_reconcile(client, "reconcile-nats")


async def test_reconcile_outcomes_connect(live_engine: Any) -> None:
    async with _client(live_engine, "cancel-reconcile-connect") as client:
        await _exercise_reconcile(client, "reconcile-connect")


async def test_canceled_run_with_pending_effect_needs_reconciliation(
    live_engine: Any,
) -> None:
    async with _client(live_engine, "cancel-effect-unknown") as client:
        run_id = _run_id("pending-effect")
        await client.promises.create(
            run_id,
            param={},
            tags={"workflow:target": client.worker_address},
        )
        await client.promises.create(
            f"{run_id}/inflight/0",
            tags={"workflow:marker": "inflight", "workflow:fn": "charge"},
        )

        canceled = await client.cancellations.cancel(run_id, "user", "stop")
        assert canceled.promise.state == "rejected_canceled"
        assert canceled.cancellation.effect.certainty == "unknown"

        reconciled = await client.cancellations.reconcile(
            run_id, "effect_kept", "provider shows the charge"
        )
        assert reconciled.cancellation.stage == "reconciled"
        assert reconciled.cancellation.effect.certainty == "completed"


async def test_running_handler_observes_cancellation_and_acknowledges(
    live_engine: Any, monkeypatch: Any
) -> None:
    ledger: list[int] = []
    cleanup_calls: list[int] = []
    observed_at: list[int] = []
    second_step_started = asyncio.Event()
    release_second_step = asyncio.Event()

    async def slow_step(ctx: Context, value: int) -> int:
        if value == 0:
            ledger.append(value)
            return value
        second_step_started.set()
        await release_second_step.wait()
        if not ctx.canceled:
            ledger.append(value)
        return value

    def looping(ctx: Context) -> Any:
        ctx.on_cancel(
            lambda: (
                cleanup_calls.append(1)
                or CancelEffect(certainty="completed", evidence="cleanup-ran")
            )
        )
        try:
            for index in range(10_000):
                yield ctx.step(slow_step, index)
        except RunCanceledError:
            observed_at.append(len(ledger))
            raise

    async with _client(live_engine, "cancel-running") as client:
        monkeypatch.setattr("durable_nats_sdk.worker._TASK_TTL_MS", 1000)
        worker = client.worker(cleanup_timeout=1.0)
        worker.register("slow_step", slow_step)
        worker.register("looping", looping)
        async with _running(worker):
            run_id = _run_id("cancel-running")
            await client.promises.create(
                run_id,
                param={"func": "looping", "args": [], "kwargs": {}},
                tags={"workflow:fn": "looping", "workflow:target": client.worker_address},
            )
            try:
                await asyncio.wait_for(second_step_started.wait(), timeout=10)
                canceled = await client.cancellations.cancel(
                    run_id, "user", "stop", cancel_id="running-cancel"
                )
                assert canceled.created is True
                assert canceled.cancellation.lease is not None

                async def heartbeat_observed() -> bool:
                    current = await client.cancellations.get(run_id)
                    return current.cancellation.worker_observed_at is not None

                await _wait_for(heartbeat_observed)
                release_second_step.set()

                record = await _wait_for_stage(client, run_id, "acknowledged")
                await _wait_for(lambda: bool(observed_at), timeout=5)
                assert cleanup_calls == [1]
                assert observed_at
                assert record.worker is not None
                assert record.worker.cleanup.outcome == "completed", record.worker
                assert record.worker.effect.certainty == "completed"
                assert record.worker.effect.evidence == "cleanup-ran"

                settled = len(ledger)
                await asyncio.sleep(0.2)
                assert len(ledger) == settled
                assert settled == observed_at[0]
                assert ledger == [0]

                promise = await client.promises.get(run_id)
                assert promise.state == "rejected_canceled"
            finally:
                release_second_step.set()


async def _exercise_cleanup_case(
    engine: Any,
    name: str,
    register_hook: Any,
    cleanup_timeout: float,
    expected_outcome: str,
) -> None:
    started = asyncio.Event()
    release_step = asyncio.Event()

    async def slow_step(ctx: Context) -> None:
        started.set()
        await release_step.wait()

    def handler(ctx: Context) -> Any:
        if register_hook is not None:
            ctx.on_cancel(register_hook)
        yield ctx.step(slow_step)

    async with _client(engine, f"cancel-cleanup-{name}") as client:
        worker = client.worker(cleanup_timeout=cleanup_timeout)
        worker.register("slow_step", slow_step)
        worker.register("handler", handler)
        async with _running(worker):
            run_id = _run_id(f"cleanup-{name}")
            await client.promises.create(
                run_id,
                param={"func": "handler", "args": [], "kwargs": {}},
                tags={"workflow:fn": "handler", "workflow:target": client.worker_address},
            )
            try:
                await asyncio.wait_for(started.wait(), timeout=10)
                await client.cancellations.cancel(run_id, "user", "stop")
                record = await _wait_for_stage(client, run_id, "acknowledged")
                assert record.worker is not None
                assert record.worker.cleanup.outcome == expected_outcome
                if expected_outcome == "skipped":
                    assert record.worker.effect.certainty == "unknown"
                promise = await client.promises.get(run_id)
                assert promise.state == "rejected_canceled"
            finally:
                release_step.set()


async def test_cleanup_outcomes_are_acknowledged(live_engine: Any) -> None:
    def throws() -> None:
        raise RuntimeError("cleanup failed")

    async def times_out() -> None:
        await asyncio.sleep(1)

    await _exercise_cleanup_case(live_engine, "failed", throws, 1.0, "failed")
    await _exercise_cleanup_case(live_engine, "timed-out", times_out, 0.02, "timed_out")
    await _exercise_cleanup_case(live_engine, "skipped", None, 1.0, "skipped")


async def test_cancel_propagates_to_normal_child_only(live_engine: Any) -> None:
    async def detached_child(ctx: Context) -> int:
        return 42

    async with _client(live_engine, "cancel-propagation") as client:
        parent_id = _run_id("parent")
        normal_id = f"{parent_id}/0"
        detached_id = f"{parent_id}/d0"
        await client.promises.create(parent_id)
        await client.promises.create(
            normal_id,
            param={},
            tags={
                "workflow:parent": parent_id,
                "workflow:target": client.worker_address,
            },
        )
        await client.promises.create(
            detached_id,
            param={"func": "detached_child", "args": [], "kwargs": {}},
            tags={
                "workflow:scope": "global",
                "workflow:fn": "detached_child",
                "workflow:target": client.worker_address,
            },
        )

        await client.cancellations.cancel(
            parent_id, "user", "stop", cancel_id="root-cancel"
        )

        normal = await client.promises.get(normal_id)
        assert normal.state == "rejected_canceled"
        child_record = await client.cancellations.get(normal_id)
        assert child_record.cancellation.root_id == parent_id
        assert child_record.cancellation.root_cancel_id == "root-cancel"

        detached = await client.promises.get(detached_id)
        assert detached.state == "pending"

        worker = client.worker()
        worker.register("detached_child", detached_child)
        async with _running(worker):
            result = await asyncio.wait_for(
                client.promises.handle(
                    detached_id, reregister_interval=1.0
                ).result(),
                timeout=20,
            )
            assert result == 42


async def test_late_child_create_is_fenced(live_engine: Any) -> None:
    async with _client(live_engine, "cancel-fence") as client:
        parent_id = _run_id("fence-parent")
        child_id = f"{parent_id}/0"
        await client.promises.create(
            parent_id,
            param={},
            tags={"workflow:target": client.worker_address},
        )
        await client.cancellations.cancel(parent_id, "user", "stop")

        with pytest.raises(ParentCanceledError) as caught:
            await client.promises.create(
                child_id,
                param={},
                tags={
                    "workflow:parent": parent_id,
                    "workflow:target": client.worker_address,
                },
            )
        assert caught.value.parent == parent_id

        with pytest.raises(Exception) as missing:
            await client.promises.get(child_id)
        assert getattr(missing.value, "status", None) == 404


async def test_late_discovery_acknowledges_once(live_engine: Any) -> None:
    started = asyncio.Event()
    release = asyncio.Event()
    done = asyncio.Event()

    async def finishing(ctx: Context) -> str:
        ctx.on_cancel(
            lambda: CancelEffect(certainty="completed", evidence="late-cleanup")
        )
        started.set()
        await release.wait()
        done.set()
        return "finished"

    async with _client(live_engine, "cancel-late-discovery") as client:
        ack_bodies: list[dict[str, Any]] = []
        original_send = client._network.send

        async def counting_send(envelope: Any) -> Any:
            if envelope.kind == "cancel.ack":
                ack_bodies.append(envelope.data)
            return await original_send(envelope)

        client._network.send = counting_send  # type: ignore[method-assign]
        worker = client.worker()
        worker.register("finishing", finishing)
        async with _running(worker):
            run_id = _run_id("late-discovery")
            await client.promises.create(
                run_id,
                param={"func": "finishing", "args": [], "kwargs": {}},
                tags={"workflow:fn": "finishing", "workflow:target": client.worker_address},
            )
            try:
                await asyncio.wait_for(started.wait(), timeout=10)
                await client.cancellations.cancel(run_id, "user", "stop")
                release.set()
                await asyncio.wait_for(done.wait(), timeout=10)

                record = await _wait_for_stage(client, run_id, "acknowledged")
                assert record.worker is not None
                assert record.worker.cleanup.outcome == "completed"
                assert record.worker.effect.evidence == "late-cleanup"
                assert len(ack_bodies) == 1
            finally:
                release.set()
