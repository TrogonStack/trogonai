"""Live acceptance for durable run compensation.

Enable with DURABLE_NATS_E2E=1 and
DURABLE_NATS_E2E_BINARY=/path/to/durable-nats.
"""

from __future__ import annotations

import asyncio
import json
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


async def _start_protected_run(client: Client, run_id: str, fn_name: str) -> None:
    await client.promises.create(
        run_id,
        param={"func": fn_name, "args": [], "kwargs": {}},
        tags={
            "workflow:fn": fn_name,
            "workflow:target": client.worker_address,
        },
    )


def _protected_workflows(
    sentinel: str,
) -> tuple[Any, Any, dict[str, Any]]:
    def reserve(ctx: Context, seat: str) -> str:
        return seat

    def charge(ctx: Context) -> None:
        raise ValueError(sentinel)

    def release(ctx: Context) -> None:
        return None

    def audit(ctx: Context) -> None:
        raise CompensationActionUnknownError(
            "provider timed out", "provider request timed out"
        )

    def completed_booking(ctx: Context) -> Any:
        reserve_child = ctx.next_child_id()
        yield ctx.step(reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(charge)
        except ValueError as failure:
            return (
                yield ctx.compensate(
                    CompensationPlan.empty().add("release", reserve_child, release),
                    failure=failure,
                    failure_child_id=charge_child,
                )
            )

    def unknown_booking(ctx: Context) -> Any:
        reserve_child = ctx.next_child_id()
        yield ctx.step(reserve, "12A")
        charge_child = ctx.next_child_id()
        try:
            yield ctx.step(charge)
        except ValueError as failure:
            return (
                yield ctx.compensate(
                    CompensationPlan.empty().add("audit", reserve_child, audit),
                    failure=failure,
                    failure_child_id=charge_child,
                )
            )

    registrations = {
        "reserve": reserve,
        "charge": charge,
        "release": release,
        "audit": audit,
    }
    return completed_booking, unknown_booking, registrations


async def test_protected_origin_runs_compensation_and_seals_unknown_action(
    engine: Any, caplog: pytest.LogCaptureFixture
) -> None:
    sentinel = "PROTECTED-COMPENSATION-SENTINEL"
    completed_booking, unknown_booking, registrations = _protected_workflows(sentinel)
    protection = _protection(ORIGIN)

    async with await Client.connect(
        engine.nats_url,
        engine.http_url,
        group=ORIGIN,
        payload_protection=protection,
    ) as protected:
        worker = protected.worker(
            required_capabilities=["run.compensation.v1"],
        )
        for name, fn in registrations.items():
            worker.register(name, fn, retry=NeverRetry())
        worker.register("completed-booking", completed_booking, retry=NeverRetry())
        worker.register("unknown-booking", unknown_booking, retry=NeverRetry())

        async with _running(worker):
            completed_run = _run_id("protected-completed")
            await _start_protected_run(protected, completed_run, "completed-booking")
            completed = await _compensation_when(
                protected,
                completed_run,
                lambda result: result.record.outcome == "completed",
            )
            assert completed.record.actions[0].outcome == "completed"
            root = await protected.promises.get(completed_run)
            action = await protected.promises.get(
                completed.record.actions[0].compensation_child_id
            )
            assert root.state == "rejected"
            assert root.value.headers is not None
            assert root.value.headers["durable-nats:key-alias"] == "k2"
            with pytest.raises(ValueError) as caught:
                await protected.promises.handle(completed_run).result(timeout=10)
            assert type(caught.value) is ValueError
            assert str(caught.value) == f"promise rejected: ValueError: {sentinel}"
            assert action.value.headers is not None
            assert action.value.headers["durable-nats:key-alias"] == "k2"
            assert sentinel not in caplog.text
            assert sentinel not in json.dumps(root.model_dump(by_alias=True))
            assert sentinel not in json.dumps(action.model_dump(by_alias=True))

            unknown_run = _run_id("protected-unknown")
            await _start_protected_run(protected, unknown_run, "unknown-booking")
            unknown = await _compensation_when(
                protected,
                unknown_run,
                lambda result: (
                    result.record.actions
                    and result.record.actions[0].outcome == "unknown"
                ),
            )
            unknown_action = unknown.record.actions[0]
            assert unknown_action.evidence == "provider request timed out"
            unknown_child = await protected.promises.get(
                unknown_action.compensation_child_id
            )
            assert unknown_child.value.headers is not None
            assert unknown_child.value.headers["workflow:error"] == "application"
            assert "workflow:compensation-outcome" not in unknown_child.value.headers
            assert "workflow:compensation-evidence" not in unknown_child.value.headers
            decoded = protected._codec.decode(
                unknown_child.value,
                promise_id=unknown_child.id,
                field="value",
                outcome="rejected",
            )
            assert decoded["name"] == "CompensationActionUnknownError"
            assert decoded["detail"] == {
                "compensationOutcome": "unknown",
                "evidence": "provider request timed out",
            }
            assert sentinel not in caplog.text
            assert sentinel not in json.dumps(unknown_child.model_dump(by_alias=True))

            resolved = await protected.compensations.resolve(
                unknown_run,
                action_id=unknown_action.action_id,
                resolution="mark_completed",
                action_outcome="completed",
                evidence="operator confirmed the release",
            )
            assert resolved.record.outcome == "completed"
            assert resolved.intervention.resolution_evidence == (
                "operator confirmed the release"
            )
