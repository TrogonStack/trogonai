"""Live acceptance for durable run compensation.

Enable with DURABLE_NATS_E2E=1 and
DURABLE_NATS_E2E_BINARY=/path/to/durable-nats.
"""

from __future__ import annotations

import asyncio
import time
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager, suppress
from typing import Any

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.compensation import (
    CompensationActionUnknownError,
    CompensationPlan,
)
from durable_nats_sdk.context import Context
from durable_nats_sdk.errors import CompensationNotFoundError
from durable_nats_sdk.network import NatsNetwork
from durable_nats_sdk.protection import KeyEntry, PayloadProtection
from durable_nats_sdk.retry import NeverRetry
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, live_engine  # noqa: F401

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


@pytest.fixture
def engine(live_engine: Any) -> Any:  # noqa: F811
    return live_engine


ORIGIN = "compensation-e2e-origin"


def _run_id(prefix: str) -> str:
    return f"{prefix}-{time.time_ns()}"


@asynccontextmanager
async def _client(engine: Any, group: str) -> AsyncIterator[Client]:
    async with await Client.connect(
        engine.nats_url, engine.http_url, group=group
    ) as client:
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
        with suppress(asyncio.CancelledError, Exception):
            await task


async def _wait_for(predicate: Any, timeout: float = 30.0) -> Any:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if hasattr(value, "__await__"):
            value = await value
        if value:
            return value
        await asyncio.sleep(0.05)
    raise AssertionError("condition did not become true before timeout")


async def _compensation_when(
    client: Client, run_id: str, predicate: Any, timeout: float = 30.0
) -> Any:
    async def poll() -> Any:
        try:
            current = await client.compensations.get(run_id)
        except CompensationNotFoundError:
            return None
        return current if predicate(current) else None

    return await _wait_for(poll, timeout)


async def _exercise_booking(client: Client, prefix: str) -> None:
    calls: list[str] = []

    def reserve(ctx: Context, seat: str) -> str:
        calls.append("reserve")
        return seat

    def charge(ctx: Context) -> str:
        calls.append("charge")
        raise ValueError("billing failed")

    def release(ctx: Context) -> None:
        calls.append("release")

    def audit(ctx: Context) -> None:
        calls.append("audit")
        raise CompensationActionUnknownError(
            "provider outcome unknown", "provider could not confirm release"
        )

    def booking(ctx: Context) -> Any:
        reserve_child = ctx.next_child_id()
        seat = yield ctx.step(reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(charge)
            return {"status": "booked", "seat": seat}
        except ValueError as failure:
            plan = (
                CompensationPlan.empty()
                .add(
                    "release",
                    reserve_child,
                    release,
                    order=0,
                    evidence="reservation released",
                )
                .add(
                    "audit",
                    reserve_child,
                    audit,
                    order=1,
                    evidence="release audit started",
                )
            )
            return (
                yield ctx.compensate(
                    plan, failure=failure, failure_child_id=charge_child
                )
            )

    worker = client.worker(
        required_capabilities=["run.compensation.v1"],
    )
    worker.register("reserve", reserve, retry=NeverRetry())
    worker.register("charge", charge, retry=NeverRetry())
    worker.register("release", release, retry=NeverRetry())
    worker.register("audit", audit, retry=NeverRetry())
    worker.register("booking", booking, retry=NeverRetry())

    async with _running(worker):
        run_id = _run_id(prefix)
        await client.promises.create(
            run_id,
            param={"func": "booking", "args": [], "kwargs": {}},
            tags={
                "workflow:fn": "booking",
                "workflow:target": client.worker_address,
            },
        )
        current = await _compensation_when(
            client,
            run_id,
            lambda result: result.record.phase == "needs_intervention",
        )
        intervention = current.record.intervention
        assert intervention is not None
        action = next(
            item
            for item in current.record.actions
            if item.action_id == intervention.action_id
        )
        assert action.outcome == "unknown"

        resolved = await client.compensations.resolve(
            run_id,
            action_id=intervention.action_id,
            resolution="mark_completed",
            action_outcome="completed",
            evidence="operator confirmed the release",
        )
        assert resolved.record.outcome == "completed"

        terminal = await _compensation_when(
            client,
            run_id,
            lambda result: result.record.outcome == "completed",
        )
        assert [item.outcome for item in terminal.record.actions] == [
            "completed",
            "completed",
        ]
        root = await client.promises.get(run_id)
        assert root.state == "rejected"
        assert client._codec.decode(root.value) == "billing failed"
        assert calls.count("reserve") == 1
        assert calls.count("charge") == 1
        assert calls.count("release") == 1
        assert calls.count("audit") == 1


async def test_compensation_unknown_outcome_operator_resolution_connect(
    engine: Any,
) -> None:
    async with _client(engine, "compensation-connect") as client:
        await _exercise_booking(client, "connect")


async def test_compensation_unknown_outcome_operator_resolution_nats(
    engine: Any,
) -> None:
    async with _nats_client(engine, "compensation-nats") as client:
        await _exercise_booking(client, "nats")


def _protection(origin: str) -> PayloadProtection:
    return PayloadProtection(
        {
            origin: {
                "current": "k2",
                "keys": {
                    "k1": KeyEntry(bytes([1]) * 32, bytes([2]) * 32, read_only=True),
                    "k2": KeyEntry(bytes([3]) * 32, bytes([4]) * 32),
                },
            }
        }
    )


async def test_protected_origin_refuses_compensation_before_write(
    engine: Any, caplog: pytest.LogCaptureFixture
) -> None:
    sentinel = "PROTECTED-COMPENSATION-SENTINEL"
    reached_compensation: list[bool] = []

    def reserve(ctx: Context, seat: str) -> str:
        return seat

    def charge(ctx: Context) -> str:
        raise ValueError(sentinel)

    def release(ctx: Context) -> None:
        return None

    def booking(ctx: Context) -> Any:
        reserve_child = ctx.next_child_id()
        yield ctx.step(reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(charge)
        except ValueError as failure:
            reached_compensation.append(True)
            return (
                yield ctx.compensate(
                    CompensationPlan.empty().add("release", reserve_child, release),
                    failure=failure,
                    failure_child_id=charge_child,
                )
            )

    async with _client(engine, ORIGIN) as client:
        protected = Client(
            client._network,
            ORIGIN,
            "protected-pid",
            payload_protection=_protection(ORIGIN),
        )
        worker = protected.worker()
        worker.register("reserve", reserve, retry=NeverRetry())
        worker.register("charge", charge, retry=NeverRetry())
        worker.register("release", release, retry=NeverRetry())
        worker.register("booking", booking, retry=NeverRetry())
        run_id = _run_id("protected")
        async with _running(worker):
            await protected.promises.create(
                run_id,
                param={"func": "booking", "args": [], "kwargs": {}},
                tags={
                    "workflow:fn": "booking",
                    "workflow:target": protected.worker_address,
                },
            )
            await _wait_for(lambda: run_id in worker._parked_tasks, timeout=30)
            assert reached_compensation == [True]
            assert worker._parked_tasks.get(run_id) == "forbidden_clear_metadata"

            with pytest.raises(CompensationNotFoundError):
                await protected.compensations.get(run_id)
            root = await protected.promises.get(run_id)
            assert root.state == "pending"
            assert sentinel not in caplog.text
            assert sentinel not in repr(root)
            assert sentinel not in str(root.value)
