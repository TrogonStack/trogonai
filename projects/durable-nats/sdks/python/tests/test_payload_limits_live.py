"""Live payload-limit checks against a real engine and a small broker."""

from __future__ import annotations

import asyncio
import json
import time
from typing import Any

import pytest

from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.errors import PAYLOAD_TOO_LARGE_CODE, PayloadTooLargeError
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG, engine_context

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]

CODEC = JsonCodec()
SMALL_MAX_PAYLOAD = 32_768
SMALL_STATE_LIMIT = SMALL_MAX_PAYLOAD - 256


@pytest.fixture
def small_engine() -> Any:
    with engine_context(broker_max_payload=SMALL_MAX_PAYLOAD) as engine:
        if engine.profile == "existing":
            pytest.skip("small broker requires a disposable live profile")
        yield engine


async def _new_nats_client(engine: Any, group: str) -> Any:
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.network import NatsNetwork

    network = await NatsNetwork.connect(engine.nats_url, group)
    return Client(network, group, "payload-live")


async def test_nats_oversized_start_raises_typed_error_without_waiting(
    small_engine: Any,
) -> None:
    client = await _new_nats_client(small_engine, "payload-nats-transport")
    promise_id = f"payload-nats-{time.time_ns()}"
    try:
        started = time.monotonic()
        with pytest.raises(PayloadTooLargeError) as caught:
            await client.promises.create(
                promise_id, param={"blob": "x" * 40_000}
            )
        elapsed = time.monotonic() - started

        assert elapsed < 5.0
        assert caught.value.operation == "promise.create"
        assert caught.value.limit_kind == "transport"
        assert caught.value.limit == SMALL_MAX_PAYLOAD
        assert caught.value.size is not None
        assert caught.value.size > SMALL_MAX_PAYLOAD

        from durable_nats_sdk.network import ServerError

        with pytest.raises(ServerError) as missing:
            await client.promises.get(promise_id)
        assert missing.value.status == 404
    finally:
        await client.close()


async def test_connect_oversized_start_raises_typed_error_without_waiting(
    small_engine: Any,
) -> None:
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.network import ServerError

    async with await Client.connect(
        small_engine.nats_url,
        small_engine.http_url,
        group="payload-http-transport",
    ) as client:
        promise_id = f"payload-http-{time.time_ns()}"
        started = time.monotonic()
        with pytest.raises(PayloadTooLargeError) as caught:
            await client.promises.create(
                promise_id, param={"blob": "x" * 3_150_000}
            )
        elapsed = time.monotonic() - started

        assert elapsed < 5.0
        assert caught.value.operation == "promise.create"
        assert caught.value.limit_kind == "transport"
        assert caught.value.limit == 4_194_304
        assert caught.value.size is not None
        assert caught.value.size > 4_194_304

        with pytest.raises(ServerError) as missing:
            await client.promises.get(promise_id)
        assert missing.value.status == 404


async def test_nats_state_budget_refusal_is_typed(small_engine: Any) -> None:
    from durable_nats_sdk.network import ServerError

    client = await _new_nats_client(small_engine, "payload-nats-state")
    promise_id = f"payload-nats-state-{time.time_ns()}"
    try:
        with pytest.raises(PayloadTooLargeError) as caught:
            await client.promises.create(
                promise_id, param={"blob": "x" * 24_000}
            )

        assert caught.value.operation == "promise.create"
        assert caught.value.limit_kind == "state"
        assert caught.value.size is not None
        assert caught.value.size > SMALL_STATE_LIMIT
        assert caught.value.limit == SMALL_STATE_LIMIT

        with pytest.raises(ServerError) as missing:
            await client.promises.get(promise_id)
        assert missing.value.status == 404
    finally:
        await client.close()


async def test_connect_state_budget_refusal_is_typed(small_engine: Any) -> None:
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.network import ServerError

    async with await Client.connect(
        small_engine.nats_url,
        small_engine.http_url,
        group="payload-http-state",
    ) as client:
        promise_id = f"payload-http-state-{time.time_ns()}"
        with pytest.raises(PayloadTooLargeError) as caught:
            await client.promises.create(
                promise_id, param={"blob": "x" * 24_000}
            )

        assert caught.value.operation == "promise.create"
        assert caught.value.limit_kind == "state"
        assert caught.value.size is not None
        assert caught.value.size > SMALL_STATE_LIMIT
        assert caught.value.limit == SMALL_STATE_LIMIT

        with pytest.raises(ServerError) as missing:
            await client.promises.get(promise_id)
        assert missing.value.status == 404


async def test_worker_result_over_transport_limit_is_rejected(
    small_engine: Any,
) -> None:
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.network import NatsNetwork

    group = "payload-worker-transport"
    network = await NatsNetwork.connect(small_engine.nats_url, group)
    client = Client(network, group, "payload-worker")
    calls: list[int] = []

    def big(ctx: Any) -> str:
        calls.append(1)
        return "x" * 40_000

    worker = client.worker()
    worker.register("big", big)
    start_task = asyncio.create_task(worker.start())
    try:
        await asyncio.sleep(0.2)
        promise_id = f"payload-worker-transport-{time.time_ns()}"
        await client.promises.create(
            promise_id,
            param={"func": "big", "args": [], "kwargs": {}},
            tags={
                "workflow:fn": "big",
                "workflow:target": client.worker_address,
            },
        )
        handle = client.promises.handle(promise_id, reregister_interval=1.0)

        with pytest.raises(ValueError, match="promise rejected"):
            await asyncio.wait_for(handle.result(), timeout=20.0)

        promise = await client.promises.get(promise_id)
        value = CODEC.decode(promise.value)
        assert value["code"] == PAYLOAD_TOO_LARGE_CODE
        assert value["operation"] == "task.fulfill"
        assert value["limitKind"] == "transport"
        assert value["limit"] == SMALL_MAX_PAYLOAD
        assert value["size"] > SMALL_MAX_PAYLOAD
        assert "x" * 40_000 not in json.dumps(value)
        assert calls == [1]
    finally:
        start_task.cancel()
        try:
            await start_task
        except (asyncio.CancelledError, Exception):
            pass
        await client.close()


async def test_worker_result_over_state_budget_is_rejected(
    small_engine: Any,
) -> None:
    from durable_nats_sdk.client import Client

    calls: list[int] = []

    def big(ctx: Any) -> str:
        calls.append(1)
        return "x" * 24_000

    async with await Client.connect(
        small_engine.nats_url,
        small_engine.http_url,
        group="payload-worker-state",
    ) as client:
        worker = client.worker()
        worker.register("big-state", big)
        start_task = asyncio.create_task(worker.start())
        try:
            await asyncio.sleep(0.2)
            promise_id = f"payload-worker-state-{time.time_ns()}"
            await client.promises.create(
                promise_id,
                param={"func": "big-state", "args": [], "kwargs": {}},
                tags={
                    "workflow:fn": "big-state",
                    "workflow:target": client.worker_address,
                },
            )
            handle = client.promises.handle(
                promise_id, reregister_interval=1.0
            )

            with pytest.raises(ValueError, match="promise rejected"):
                await asyncio.wait_for(handle.result(), timeout=20.0)

            promise = await client.promises.get(promise_id)
            value = CODEC.decode(promise.value)
            assert value["code"] == PAYLOAD_TOO_LARGE_CODE
            assert value["operation"] == "task.fulfill"
            assert value["limitKind"] == "state"
            assert value["limit"] == SMALL_STATE_LIMIT
            assert value["size"] > SMALL_STATE_LIMIT
            assert "x" * 24_000 not in json.dumps(value)
            assert calls == [1]
        finally:
            start_task.cancel()
            try:
                await start_task
            except (asyncio.CancelledError, Exception):
                pass
