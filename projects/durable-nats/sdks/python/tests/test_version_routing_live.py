"""Live acceptance for function-version admission, routing, and parking.

Requires DURABLE_NATS_E2E=1, Docker, and the engine binary named by
DURABLE_NATS_E2E_BINARY.
"""

from __future__ import annotations

import asyncio
import time
from contextlib import asynccontextmanager
from typing import AsyncIterator, Callable

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.context import Context
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.network import NatsNetwork, ServerError
from durable_nats_sdk.worker import WorkerSubscription

from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


async def _wait_until(predicate, timeout: float = 10.0) -> None:
    async def poll() -> None:
        while not predicate():
            await asyncio.sleep(0.01)

    await asyncio.wait_for(poll(), timeout)


async def _wait_for_task(client: Client, task_id: str, predicate, timeout: float = 10.0):
    async def poll():
        try:
            response = await client._network.send(
                _make_envelope("task.get", {"id": task_id})
            )
        except ServerError as exc:
            if exc.status == 404:
                return None
            raise
        task = response.data["task"]
        if predicate(task):
            return task
        return None

    deadline = time.monotonic() + timeout
    while True:
        task = await poll()
        if task is not None:
            return task
        if time.monotonic() >= deadline:
            raise AssertionError(f"task {task_id} did not reach the expected state")
        await asyncio.sleep(0.02)


@asynccontextmanager
async def _running(
    engine,
    group: str,
    register: Callable[[object], None],
) -> AsyncIterator[tuple[Client, object]]:
    client = await Client.connect(engine.nats_url, engine.http_url, group=group)
    worker = client.worker()
    register(worker)
    task = asyncio.create_task(worker.start())
    try:
        await _wait_until(lambda: bool(worker.subscriptions))
        yield client, worker
    finally:
        await worker.stop()
        if not task.done():
            task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await client.close()


@asynccontextmanager
async def _nats_client(engine, group: str) -> AsyncIterator[Client]:
    network = await NatsNetwork.connect(engine.nats_url, group)
    client = Client(network, group, "nats-starter")
    try:
        yield client
    finally:
        await client.close()


async def _start_nats(client: Client, run_id: str, function: str, version: str | None = None):
    return await client.workflows.start(run_id, function, version=version)


async def test_v1_resume_in_a_mixed_fleet(live_engine) -> None:
    group = "version-live-mixed"
    wait_id = f"{group}-approval"
    run_id = f"{group}-run"
    ledger: list[str] = []

    def root_v1(ctx: Context):
        yield ctx.external(wait_id)
        ledger.append("v1")
        return "v1-result"

    def root_v2(ctx: Context):
        yield ctx.external(wait_id)
        ledger.append("v2")
        return "v2-result"

    async with _nats_client(live_engine, group) as starter:
        async with _running(
            live_engine, group, lambda w: w.register("root", root_v1, version="v1")
        ):
            await _start_nats(starter, run_id, "root", "v1")
            await _wait_for_task(
                starter, run_id, lambda task: task["state"] == "suspended"
            )

        async with _running(
            live_engine, group, lambda w: w.register("root", root_v1, version="v1")
        ) as (client, _):
            async with _running(
                live_engine, group, lambda w: w.register("root", root_v2, version="v2")
            ):
                await client.waits.resolve(wait_id, {"approved": True})
                result = await asyncio.wait_for(
                    client.promises.handle(
                        run_id, reregister_interval=1.0
                    ).result(),
                    timeout=15.0,
                )

    assert result == "v1-result"
    assert ledger == ["v1"]


async def test_connect_start_resumes_v1_in_a_mixed_fleet(live_engine) -> None:
    group = "version-live-connect-mixed"
    wait_id = f"{group}-approval"
    run_id = f"{group}-run"
    ledger: list[str] = []

    def root_v1(ctx: Context):
        yield ctx.external(wait_id)
        ledger.append("v1")
        return "v1-result"

    def root_v2(ctx: Context):
        yield ctx.external(wait_id)
        ledger.append("v2")
        return "v2-result"

    async with _running(
        live_engine, group, lambda w: w.register("root", root_v1, version="v1")
    ) as (first_client, _):
        await first_client.workflows.start(run_id, "root", version="v1")
        await _wait_for_task(
            first_client, run_id, lambda task: task["state"] == "suspended"
        )

    async with _running(
        live_engine, group, lambda w: w.register("root", root_v1, version="v1")
    ) as (client, _):
        async with _running(
            live_engine, group, lambda w: w.register("root", root_v2, version="v2")
        ):
            await client.waits.resolve(wait_id, {"approved": True})
            result = await asyncio.wait_for(
                client.promises.handle(
                    run_id, reregister_interval=1.0
                ).result(),
                timeout=15.0,
            )

    assert result == "v1-result"
    assert ledger == ["v1"]


async def test_version_refusal_preserves_offer_on_both_transports(live_engine) -> None:
    group = "version-live-refusal"
    run_id = f"{group}-run"
    async with _nats_client(live_engine, group) as starter:
        await _start_nats(starter, run_id, "work", "v2")
        task = await _wait_for_task(starter, run_id, lambda t: bool(t.get("parked")))
        connect = await Client.connect(live_engine.nats_url, live_engine.http_url, group=group)
        try:
            offer = {"id": run_id, "version": task["version"], "pid": "worker", "ttl": 30000}
            for client in (starter, connect):
                request = {**offer, "declaration": [{"function": "work", "version": "v1"}]}
                with pytest.raises(ServerError) as refused:
                    await client._network.send(_make_envelope("task.acquire", request))
                assert refused.value.status == 409
                assert isinstance(refused.value.data, dict)
                assert refused.value.data["reason"] == "version_mismatch"
                current = await _wait_for_task(starter, run_id, lambda t: True)
                assert current["state"] == "pending"
                assert current["version"] == task["version"]

            compatible = {**offer, "declaration": [{"function": "work", "version": "v2"}]}
            acquired = await connect._network.send(_make_envelope("task.acquire", compatible))
            assert acquired.data["task"]["state"] == "acquired"
        finally:
            await connect.close()


async def test_announce_distinguishes_slash_from_literal_escape(live_engine) -> None:
    async with _nats_client(live_engine, "ops/east") as starter:
        await _start_nats(starter, "encoded-group", "work", "v2")
        for group, expected in [("ops%2Feast", 0), ("ops/east", 1)]:
            reply = await starter._network.send(
                _make_envelope(
                    "worker.announce",
                    {
                        "group": group,
                        "declaration": [{"function": "work", "version": "v2"}],
                    },
                )
            )
            assert reply.data["reoffered"] == expected, group


async def test_v2_child_parks_and_wakes_on_announce(live_engine) -> None:
    group = "version-live-child-park"
    run_id = f"{group}-run"
    ledger: list[str] = []

    def root(ctx: Context):
        return (yield ctx.lfc.run("child", version="v2"))

    def child_v2(ctx: Context) -> str:
        ledger.append("v2")
        return "child-result"

    async with _running(
        live_engine, group, lambda w: w.register("root", root, version="v1")
    ) as (client, _):
        await client.workflows.start(run_id, "root", version="v1")
        child_id = f"{run_id}/0"
        parked = await _wait_for_task(
            client,
            child_id,
            lambda task: bool(task.get("parked")),
        )
        assert parked["state"] == "pending"
        assert parked["version"] == 0
        assert parked["parked"]["reason"] == "version_unavailable"
        assert parked["parked"]["function"] == "child"
        assert parked["parked"]["version"] == "v2"
        assert parked["parked"]["subject"] == f"nats://workers.{group}.v2"

        started = time.monotonic()
        async with _running(
            live_engine, group, lambda w: w.register("child", child_v2, version="v2")
        ) as (v2_client, _):
            result = await asyncio.wait_for(
                v2_client.promises.handle(
                    run_id, reregister_interval=1.0
                ).result(),
                timeout=15.0,
            )
        elapsed = time.monotonic() - started

    assert result == "child-result"
    assert ledger == ["v2"]
    assert elapsed < 10.0


async def test_incompatible_worker_does_not_consume(live_engine) -> None:
    group = "version-live-incompatible"
    run_id = f"{group}-run"
    ledger: list[str] = []

    def work_v2(ctx: Context) -> str:
        ledger.append("v2")
        return "v2"

    def work_v1(ctx: Context) -> str:
        ledger.append("v1")
        return "v1"

    async with _running(
        live_engine, group, lambda w: w.register("work", work_v2, version="v2")
    ) as (client, _):
        await client.workflows.start(run_id, "work", version="v1")
        parked = await _wait_for_task(
            client,
            run_id,
            lambda task: bool(task.get("parked")),
        )
        assert parked["state"] == "pending"
        assert parked["version"] == 0
        await asyncio.sleep(0.5)
        assert ledger == []

        async with _running(
            live_engine, group, lambda w: w.register("work", work_v1, version="v1")
        ) as (v1_client, _):
            result = await asyncio.wait_for(
                v1_client.promises.handle(
                    run_id, reregister_interval=1.0
                ).result(),
                timeout=15.0,
            )

    assert result == "v1"
    assert ledger == ["v1"]


async def test_legacy_worker_and_version_only_worker_are_isolated(
    live_engine,
) -> None:
    group = "version-live-legacy"
    legacy_id = f"{group}-legacy"
    versioned_id = f"{group}-versioned"
    ledger: list[str] = []

    def legacy_work(ctx: Context) -> str:
        ledger.append("legacy")
        return "legacy-result"

    def versioned_work(ctx: Context) -> str:
        ledger.append("v2")
        return "v2-result"

    async with _running(
        live_engine, group, lambda w: w.register("work", legacy_work)
    ) as (legacy_client, _):
        async with _running(
            live_engine,
            group,
            lambda w: w.register("work", versioned_work, version="v2"),
        ) as (version_client, _):
            legacy_result = await asyncio.wait_for(
                (
                    await legacy_client.workflows.start(legacy_id, "work")
                ).result(),
                timeout=15.0,
            )
            versioned_result = await asyncio.wait_for(
                (
                    await version_client.workflows.start(
                        versioned_id, "work", version="v2"
                    )
                ).result(),
                timeout=15.0,
            )

    assert legacy_result == "legacy-result"
    assert versioned_result == "v2-result"
    assert ledger == ["legacy", "v2"]


async def test_version_only_worker_never_subscribes_legacy(live_engine) -> None:
    group = "version-live-subscription"
    run_id = f"{group}-run"
    ledger: list[str] = []

    def work_v2(ctx: Context) -> str:
        ledger.append("v2")
        return "v2"

    def legacy_work(ctx: Context) -> str:
        ledger.append("legacy")
        return "legacy"

    async with _running(
        live_engine, group, lambda w: w.register("work", work_v2, version="v2")
    ) as (client, worker):
        assert worker.subscriptions == (
            WorkerSubscription(f"workers.{group}.v2", "work.v2"),
        )
        await client.workflows.start(run_id, "work")
        await asyncio.sleep(1.0)
        assert ledger == []
        task = await _wait_for_task(client, run_id, lambda task: True)
        assert task["state"] == "pending"

        async with _running(
            live_engine, group, lambda w: w.register("work", legacy_work)
        ) as (legacy_client, _):
            result = await asyncio.wait_for(
                legacy_client.promises.handle(
                    run_id, reregister_interval=1.0
                ).result(),
                timeout=15.0,
            )

    assert result == "legacy"
    assert ledger == ["legacy"]
