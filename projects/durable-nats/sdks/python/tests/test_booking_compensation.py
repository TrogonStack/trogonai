"""Booking compensation: release a reserved seat when a later charge fails.

All tests run against LocalNetwork. A replacement worker is a fresh Worker
over the same durable journal, so replay is exercised without timing or a
broker.
"""

from __future__ import annotations

import asyncio
import inspect
import logging
import re
import textwrap
from pathlib import Path
from typing import Any

import pytest

from durable_nats_sdk.client import Client, Handle
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import (
    CoroutineEngine,
    _promise_create,
    _promise_get,
    _settle_promise,
)
from durable_nats_sdk.errors import EffectInterruptedError
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.retry import ExponentialRetry
from durable_nats_sdk.worker import Worker
from tests._timeouts import HANG_DEADLINE

pytestmark = pytest.mark.asyncio

CODEC = JsonCodec()


class BookingProvider:
    """Fake provider that records calls before applying idempotency keys."""

    def __init__(self) -> None:
        self.invocations: list[str] = []
        self.calls: list[str] = []
        self.events: list[str] = []
        self._reservations: dict[str, str] = {}
        self._charges: dict[str, str] = {}
        self._releases: set[str] = set()
        self._receipts: dict[str, str] = {}

    def reserve(self, key: str, seat: str) -> str:
        self.calls.append(f"reserve {key}")
        existing = self._reservations.get(key)
        if existing is not None:
            return existing
        self.events.append("reserve")
        self._reservations[key] = seat
        return seat

    def charge(self, key: str, card: str) -> str:
        self.calls.append(f"charge {key}")
        existing = self._charges.get(key)
        if existing is not None:
            if existing == "charged":
                return self._receipts[key]
            raise ValueError("card declined")
        if card.startswith("4000"):
            self._charges[key] = "declined"
            self.events.append("charge")
            raise ValueError("card declined")
        receipt = f"receipt:{key}"
        self._charges[key] = "charged"
        self._receipts[key] = receipt
        self.events.append("charge")
        return receipt

    def release(self, key: str) -> None:
        self.calls.append(f"release {key}")
        if key in self._releases:
            return
        self.events.append("release")
        self._releases.add(key)

    def reconcile(self, key: str) -> bool:
        self.calls.append(f"reconcile {key}")
        self.events.append("reconcile")
        return self._charges.get(key) == "charged"

    def record_charge(self, key: str) -> None:
        """Model a provider effect that happened before a crash."""
        self._charges[key] = "charged"
        self._receipts[key] = f"receipt:{key}"


def reserve_seat(ctx: Context, request: dict[str, str]) -> str:
    provider = ctx.get_dependency("provider")
    provider.invocations.append("reserve")
    return provider.reserve(request["key"], request["seat"])


def charge_card(ctx: Context, request: dict[str, str]) -> str:
    provider = ctx.get_dependency("provider")
    provider.invocations.append("charge")
    return provider.charge(request["key"], request["card"])


def release_seat(ctx: Context, request: dict[str, str]) -> None:
    provider = ctx.get_dependency("provider")
    provider.invocations.append("release")
    provider.release(request["key"])


def reconcile_charge(ctx: Context, request: dict[str, str]) -> bool:
    provider = ctx.get_dependency("provider")
    provider.invocations.append("reconcile")
    return provider.reconcile(request["key"])


def booking_workflow(ctx: Context, request: dict[str, str]) -> dict[str, object]:
    card = request["card"]
    reserve_key = f"{ctx.corr_id}/reserve"
    charge_key = f"{ctx.corr_id}/charge"
    release_key = f"{ctx.corr_id}/release"

    reserved_seat = yield ctx.step(
        reserve_seat,
        {"key": reserve_key, "seat": "12A"},
    )
    try:
        receipt = yield ctx.step(
            charge_card,
            {"key": charge_key, "seat": reserved_seat, "card": card},
        )
    except (EffectInterruptedError, ValueError) as err:
        if isinstance(err, EffectInterruptedError):
            charged = yield ctx.step(reconcile_charge, {"key": charge_key})
            if charged:
                return {
                    "status": "booked",
                    "seat": reserved_seat,
                    "reconciled": True,
                }
        yield ctx.step(
            release_seat,
            {"key": release_key, "seat": reserved_seat},
        )
        return {
            "status": "cancelled",
            "seat": reserved_seat,
            "seatReleased": True,
        }
    return {"status": "booked", "seat": reserved_seat, "receipt": receipt}


def _booking_worker(
    network: LocalNetwork,
    provider: BookingProvider,
    pid: str = "worker-1",
    *,
    charge_idempotent: bool = True,
) -> Worker:
    worker = Worker(
        network,
        "booking",
        pid,
        dependencies={"provider": provider},
    )
    worker.register("booking", booking_workflow)
    worker.register("reserve_seat", reserve_seat)
    worker.register("charge_card", charge_card, idempotent=charge_idempotent)
    worker.register("release_seat", release_seat)
    worker.register("reconcile_charge", reconcile_charge)
    return worker


async def _seed_root(
    network: LocalNetwork,
    run_id: str,
    fn_name: str,
    *args: Any,
) -> None:
    await _promise_create(
        network,
        CODEC,
        run_id,
        {"func": fn_name, "args": list(args), "kwargs": {}},
        tags={"workflow:fn": fn_name},
    )


async def _root(network: LocalNetwork, run_id: str) -> Any:
    promise = await _promise_get(network, run_id)
    assert promise is not None
    return promise


async def _root_value(network: LocalNetwork, run_id: str) -> Any:
    return CODEC.decode((await _root(network, run_id)).value)


async def _seed_interrupted_charge(
    network: LocalNetwork,
    run_id: str,
    request: dict[str, str],
) -> None:
    await _seed_root(network, run_id, "booking", request)
    await _promise_create(
        network,
        CODEC,
        f"{run_id}/0",
        {"func": "reserve_seat", "args": [], "kwargs": {}},
        tags={"workflow:fn": "reserve_seat@1"},
    )
    await _settle_promise(network, CODEC, f"{run_id}/0", "resolved", "12A")
    await _promise_create(
        network,
        CODEC,
        f"{run_id}/1",
        {"func": "charge_card", "args": [], "kwargs": {}},
        tags={"workflow:fn": "charge_card@1"},
    )


async def _wait_until_settled(network: LocalNetwork, promise_id: str) -> Any:
    for _ in range(100):
        await asyncio.sleep(0)
        promise = await _promise_get(network, promise_id)
        if promise is not None and promise.is_settled:
            return promise
    raise AssertionError(f"promise did not settle: {promise_id}")


async def _replay_workflow(
    network: LocalNetwork,
    provider: BookingProvider,
    run_id: str,
    fn: Any,
    *args: Any,
) -> Any:
    engine = CoroutineEngine(
        network=network,
        codec=CODEC,
        registry={
            "reserve_seat@1": reserve_seat,
            "reserve_seat": reserve_seat,
            "charge_card@1": charge_card,
            "charge_card": charge_card,
            "release_seat@1": release_seat,
            "release_seat": release_seat,
            "reconcile_charge@1": reconcile_charge,
            "reconcile_charge": reconcile_charge,
        },
        task_id=run_id,
        pid="replay",
        dependencies={"provider": provider},
    )
    return await engine.run(fn, args, {})


async def test_successful_charge_completes_without_release() -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-success"
    request = {"card": "4242"}
    await _seed_root(network, run_id, "booking", request)
    worker = _booking_worker(network, provider)

    await worker._execute_task(run_id, 0)

    assert await _root_value(network, run_id) == {
        "status": "booked",
        "seat": "12A",
        "receipt": f"receipt:{run_id}/charge",
    }
    assert provider.calls == [
        f"reserve {run_id}/reserve",
        f"charge {run_id}/charge",
    ]
    assert provider.invocations == ["reserve", "charge"]
    assert provider.events == ["reserve", "charge"]


async def test_rejected_charge_releases_once_after_charge_and_cancels() -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-declined"
    request = {"card": "4000"}
    await _seed_root(network, run_id, "booking", request)
    worker = _booking_worker(network, provider)

    await worker._execute_task(run_id, 0)

    root = await _root(network, run_id)
    assert root.is_resolved
    assert await _root_value(network, run_id) == {
        "status": "cancelled",
        "seat": "12A",
        "seatReleased": True,
    }
    assert provider.calls == [
        f"reserve {run_id}/reserve",
        f"charge {run_id}/charge",
        f"release {run_id}/release",
    ]
    assert provider.invocations == ["reserve", "charge", "release"]
    assert provider.events == ["reserve", "charge", "release"]
    assert (await _root(network, f"{run_id}/1")).is_rejected
    assert (await _root(network, f"{run_id}/2")).is_resolved


async def test_replacement_replays_after_crash_before_release_settles(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-crash-before-release"
    request = {"card": "4000"}
    await _seed_root(network, run_id, "booking", request)
    send = network.send
    crashed = False

    async def crash_before_release(envelope: Any) -> Any:
        nonlocal crashed
        if (
            not crashed
            and envelope.kind == "promise.create"
            and envelope.data.get("id") == f"{run_id}/2"
        ):
            crashed = True
            raise ConnectionError("worker lost before release settled")
        return await send(envelope)

    monkeypatch.setattr(network, "send", crash_before_release)
    first_worker = _booking_worker(network, provider)
    await first_worker._execute_task(run_id, 0)

    assert (await _root(network, run_id)).is_pending
    assert (await _root(network, f"{run_id}/1")).is_rejected
    assert await _promise_get(network, f"{run_id}/2") is None
    assert provider.calls == [
        f"reserve {run_id}/reserve",
        f"charge {run_id}/charge",
    ]
    assert provider.invocations == ["reserve", "charge"]

    monkeypatch.setattr(network, "send", send)
    replacement = _booking_worker(network, provider, "worker-2")
    await replacement._execute_task(run_id, network._tasks[run_id]["version"])

    assert await _root_value(network, run_id) == {
        "status": "cancelled",
        "seat": "12A",
        "seatReleased": True,
    }
    assert provider.calls == [
        f"reserve {run_id}/reserve",
        f"charge {run_id}/charge",
        f"release {run_id}/release",
    ]
    assert provider.invocations == ["reserve", "charge", "release"]
    assert provider.events == ["reserve", "charge", "release"]


async def test_replacement_does_not_repeat_release_settled_before_completion(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-crash-after-release"
    request = {"card": "4000"}
    await _seed_root(network, run_id, "booking", request)
    send = network.send
    crashed = False

    async def crash_before_completion(envelope: Any) -> Any:
        nonlocal crashed
        if (
            not crashed
            and envelope.kind == "task.fulfill"
            and envelope.data.get("id") == run_id
        ):
            crashed = True
            raise ConnectionError("worker lost before completion")
        return await send(envelope)

    monkeypatch.setattr(network, "send", crash_before_completion)
    first_worker = _booking_worker(network, provider)
    await first_worker._execute_task(run_id, 0)

    assert (await _root(network, run_id)).is_pending
    assert (await _root(network, f"{run_id}/2")).is_resolved
    assert provider.calls == [
        f"reserve {run_id}/reserve",
        f"charge {run_id}/charge",
        f"release {run_id}/release",
    ]

    monkeypatch.setattr(network, "send", send)
    replacement = _booking_worker(network, provider, "worker-2")
    await replacement._execute_task(run_id, network._tasks[run_id]["version"])

    assert await _root_value(network, run_id) == {
        "status": "cancelled",
        "seat": "12A",
        "seatReleased": True,
    }
    assert provider.calls == [
        f"reserve {run_id}/reserve",
        f"charge {run_id}/charge",
        f"release {run_id}/release",
    ]
    assert provider.invocations == ["reserve", "charge", "release"]
    assert provider.events == ["reserve", "charge", "release"]


async def test_interrupted_charge_reconciles_and_keeps_paid_booking() -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-interrupted-charged"
    charge_key = f"{run_id}/charge"
    request = {"card": "4242"}
    provider.record_charge(charge_key)
    await _seed_interrupted_charge(network, run_id, request)
    worker = _booking_worker(network, provider, charge_idempotent=False)

    await worker._execute_task(run_id, 0)

    assert await _root_value(network, run_id) == {
        "status": "booked",
        "seat": "12A",
        "reconciled": True,
    }
    assert provider.calls == [f"reconcile {charge_key}"]
    assert provider.invocations == ["reconcile"]
    assert provider.events == ["reconcile"]
    interrupted = await _root(network, f"{run_id}/1")
    assert interrupted.is_rejected
    assert interrupted.value.headers == {"workflow:error": "interrupted"}


async def test_interrupted_charge_reconciles_and_releases_unpaid_booking() -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-interrupted-not-charged"
    charge_key = f"{run_id}/charge"
    request = {"card": "4242"}
    await _seed_interrupted_charge(network, run_id, request)
    worker = _booking_worker(network, provider, charge_idempotent=False)

    await worker._execute_task(run_id, 0)

    assert await _root_value(network, run_id) == {
        "status": "cancelled",
        "seat": "12A",
        "seatReleased": True,
    }
    assert provider.calls == [
        f"reconcile {charge_key}",
        f"release {run_id}/release",
    ]
    assert provider.invocations == ["reconcile", "release"]
    assert provider.events == ["reconcile", "release"]
    assert (await _root(network, f"{run_id}/3")).is_resolved


async def test_detached_release_is_not_cleanup() -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-detached-cleanup"
    started = asyncio.Event()
    finish = asyncio.Event()
    finished = asyncio.Event()

    async def gated_release(ctx: Context, request: dict[str, str]) -> None:
        provider.invocations.append("release")
        started.set()
        await finish.wait()
        provider.release(request["key"])
        finished.set()

    def detached_cleanup(ctx: Context) -> dict[str, object]:
        reserved_seat = yield ctx.step(
            reserve_seat,
            {"key": f"{ctx.corr_id}/reserve", "seat": "12A"},
        )
        try:
            yield ctx.step(
                charge_card,
                {
                    "key": f"{ctx.corr_id}/charge",
                    "seat": reserved_seat,
                    "card": "4000",
                },
            )
        except ValueError:
            yield ctx.detached(
                gated_release,
                {"key": f"{ctx.corr_id}/release", "seat": reserved_seat},
            )
            return {
                "status": "cancelled",
                "seat": reserved_seat,
                "seatReleased": False,
            }
        return {"status": "booked", "seat": reserved_seat}

    await _seed_root(network, run_id, "detached_cleanup")
    worker = _booking_worker(network, provider)
    worker.register("detached_cleanup", detached_cleanup)
    worker.register("gated_release", gated_release)

    await worker._execute_task(run_id, 0)
    await asyncio.wait_for(started.wait(), timeout=HANG_DEADLINE)

    assert await _root_value(network, run_id) == {
        "status": "cancelled",
        "seat": "12A",
        "seatReleased": False,
    }
    assert (await _root(network, run_id)).is_resolved
    assert (await _root(network, f"{run_id}/2")).is_pending
    assert provider.calls == [
        f"reserve {run_id}/reserve",
        f"charge {run_id}/charge",
    ]
    assert provider.invocations == ["reserve", "charge", "release"]

    finish.set()
    await asyncio.wait_for(finished.wait(), timeout=HANG_DEADLINE)
    assert (await _wait_until_settled(network, f"{run_id}/2")).is_resolved
    assert provider.calls[-1] == f"release {run_id}/release"
    assert provider.events == ["reserve", "charge", "release"]


async def test_finally_yield_on_suspension_fails_then_replay_releases_once(
    caplog: pytest.LogCaptureFixture,
) -> None:
    network = LocalNetwork()
    provider = BookingProvider()
    run_id = "booking-finally-suspension"
    approval_id = f"{run_id}/approval"
    retry = ExponentialRetry(max_attempts=2, base_delay_ms=0, jitter=False)

    def finally_suspension(ctx: Context) -> dict[str, object]:
        try:
            yield ctx.external(approval_id)
            return {"status": "booked", "seat": "12A"}
        finally:
            yield ctx.step(
                release_seat,
                {"key": f"{ctx.corr_id}/release", "seat": "12A"},
            )

    await _seed_root(network, run_id, "finally_suspension")
    network._promises[run_id]["tags"]["workflow:target"] = (
        "nats://workers.booking"
    )
    worker = _booking_worker(network, provider)
    worker.register("finally_suspension", finally_suspension, retry=retry)

    with caplog.at_level(logging.WARNING, logger="durable_nats_sdk.worker"):
        await worker._execute_task(run_id, 0)

    assert (await _root(network, run_id)).is_pending
    assert await _promise_get(network, f"{run_id}/0") is None
    assert provider.calls == []
    assert provider.invocations == []
    assert "generator ignored GeneratorExit" in caplog.text
    assert "retrying" in caplog.text
    assert network._tasks[run_id]["state"] == "suspended"

    await _settle_promise(network, CODEC, approval_id, "resolved", True)
    replacement = _booking_worker(network, provider, "worker-2")
    replacement.register("finally_suspension", finally_suspension, retry=retry)
    for _ in range(100):
        task = network._tasks[run_id]
        if task["state"] == "pending":
            break
        await asyncio.sleep(0.01)
    assert task["state"] == "pending"
    await replacement._execute_task(run_id, task["version"])

    assert await _root_value(network, run_id) == {
        "status": "booked",
        "seat": "12A",
    }
    assert provider.calls == [f"release {run_id}/release"]
    assert provider.invocations == ["release"]

    replayed = await _replay_workflow(
        network,
        provider,
        run_id,
        finally_suspension,
    )
    assert replayed == {"status": "booked", "seat": "12A"}
    assert provider.calls == [f"release {run_id}/release"]
    assert provider.invocations == ["release"]


async def test_guide_shows_the_tested_workflow_after_interrupted_effects() -> None:
    guide_path = Path(__file__).parents[1] / "docs" / "workflows.md"
    guide = guide_path.read_text()

    assert (
        guide.index("## Interrupted effects")
        < guide.index("## Undoing completed steps")
        < guide.index("## Versioning code changes")
    )
    section = guide.split("## Undoing completed steps", 1)[1]
    section = section.split("\n## ", 1)[0]
    match = re.search(r"```python\n(.*?)\n```", section, re.DOTALL)
    assert match is not None
    documented = textwrap.dedent(match.group(1)).strip()
    tested = textwrap.dedent(inspect.getsource(booking_workflow)).strip()
    assert documented == tested


async def test_sdk_has_no_cancellation_handoff_api() -> None:
    public_names = (
        set(dir(Context)) | set(dir(Worker)) | set(dir(Handle)) | set(dir(Client))
    )
    assert not public_names.intersection(
        {
            "cancel",
            "cancel_run",
            "cancel_workflow",
            "escalate",
            "handoff",
        }
    )
    # Engine-visible compensation is a separate API from the in-workflow
    # saga above; both remain supported.
    assert "compensate" in dir(Context)
