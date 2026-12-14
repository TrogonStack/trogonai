"""Live durable signal inbox coverage against the real engine.

Run with DURABLE_NATS_E2E=1 and, to require the harness instead of skipping,
DURABLE_NATS_LIVE_REQUIRED=1. The engine binary defaults to
``<repo>/target/debug/durable-nats`` and can be overridden with
DURABLE_NATS_E2E_BINARY.
"""

from __future__ import annotations

import asyncio
import time
import uuid
from contextlib import asynccontextmanager
from typing import Any, AsyncIterator

import pytest

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.durable import _make_envelope
from durable_nats_sdk.errors import signal_error_code
from durable_nats_sdk.network import NatsNetwork, ServerError
from durable_nats_sdk.signals import Signals
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG),
]


@asynccontextmanager
async def _signals_for(
    engine: Any, transport: str, group: str
) -> AsyncIterator[Signals]:
    if transport == "nats":
        network = await NatsNetwork.connect(engine.nats_url, origin=group)
        try:
            yield Signals(network, JsonCodec())
        finally:
            await network.close()
        return

    client = await Client.connect(
        engine.nats_url,
        engine.http_url,
        group=group,
        pid=f"pid-{uuid.uuid4()}",
    )
    try:
        yield client.signals
    finally:
        await client.close()


def _identity(inbox: str) -> dict[str, str]:
    return {"inbox": inbox, "signal": "approval", "message_id": "m-1"}


@pytest.mark.parametrize("transport", ["nats", "connect"])
async def test_signal_send_receipt_bind_receive_replay_duplicate_close(
    live_engine: Any, transport: str
) -> None:
    group = f"signal-round-trip-{uuid.uuid4()}"
    inbox = f"order-{uuid.uuid4()}"
    async with _signals_for(live_engine, transport, group) as signals:
        sent = await signals.send(
            **_identity(inbox), payload={"decision": "approved"}
        )
        assert sent.duplicate is False
        assert sent.receipt.sequence == 1
        assert sent.receipt.state == "accepted"

        receipt = await signals.receipt(**_identity(inbox))
        assert receipt.receipt.sequence == 1
        assert receipt.receipt.delivery_count == 0

        bound = await signals.bind(
            inbox=inbox, generation=1, task_id=f"task-{uuid.uuid4()}"
        )
        assert bound.active_generation == 1

        received = await signals.receive(
            inbox=inbox, signal="approval", generation=1, cursor=0
        )
        assert received.message is not None
        assert received.message.payload == {"decision": "approved"}
        assert received.message.receipt.delivery_count == 1
        assert received.replay is False

        replay = await signals.receive(
            inbox=inbox, signal="approval", generation=1, cursor=0
        )
        assert replay.message is not None
        assert replay.replay is True
        assert replay.message.receipt.delivery_count == 1

        duplicate = await signals.send(
            **_identity(inbox), payload={"decision": "approved"}
        )
        assert duplicate.duplicate is True
        assert duplicate.receipt.sequence == 1
        assert duplicate.receipt.delivery_count == 1

        closed = await signals.close(inbox=inbox)
        assert closed.state == "terminal"
        closed_again = await signals.close(inbox=inbox)
        assert closed_again.state == "terminal"


@pytest.mark.parametrize("transport", ["nats", "connect"])
async def test_signal_expired_and_conflict_refusals(
    live_engine: Any, transport: str
) -> None:
    group = f"signal-refusals-{uuid.uuid4()}"
    async with _signals_for(live_engine, transport, group) as signals:
        expired_inbox = f"expired-{uuid.uuid4()}"
        with pytest.raises(ServerError) as expired:
            await signals.send(
                inbox=expired_inbox,
                signal="approval",
                message_id="m-1",
                timeout_at=1,
            )
        assert expired.value.status == 410
        assert signal_error_code(expired.value) == "expired"

        conflict_inbox = f"conflict-{uuid.uuid4()}"
        identity = _identity(conflict_inbox)
        accepted = await signals.send(
            **identity, payload={"version": 1}, inbox_capacity=1, generation=3
        )
        with pytest.raises(ServerError) as conflict:
            await signals.send(**identity, payload={"version": 2})
        assert conflict.value.status == 409
        assert signal_error_code(conflict.value) == "conflict"
        assert isinstance(conflict.value.data, dict)
        original = conflict.value.data["receipt"]
        assert original["messageId"] == identity["message_id"]
        assert original["sequence"] == accepted.receipt.sequence
        assert original["payloadHash"] == accepted.receipt.payload_hash

        with pytest.raises(ServerError) as full:
            await signals.send(inbox=conflict_inbox, signal="approval", message_id="m-2")
        assert full.value.status == 429
        assert isinstance(full.value.data, dict)
        assert full.value.data["code"] == "inbox_full"
        assert full.value.data["retryable"] is True
        assert full.value.data["activeGeneration"] == 3

        receipt = await signals.receipt(**identity)
        assert receipt.receipt.sequence == 1


async def _wait_for_task_state(
    client: Client, task_id: str, state: str, timeout: float = 20.0
) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            response = await client._network.send(
                _make_envelope("task.get", {"id": task_id})
            )
        except ServerError as exc:
            if exc.status != 404:
                raise
        else:
            task = response.data.get("task", {})
            if task.get("state") == state:
                return
        await asyncio.sleep(0.05)
    raise AssertionError(f"task {task_id} did not reach {state}")


async def test_waiting_receive_is_woken_by_a_send(live_engine: Any) -> None:
    group = f"signal-wait-{uuid.uuid4()}"
    inbox = f"waiting-{uuid.uuid4()}"
    client = await Client.connect(
        live_engine.nats_url,
        live_engine.http_url,
        group=group,
        pid=f"pid-{uuid.uuid4()}",
    )
    worker = client.worker()

    def waiting(ctx: Any) -> Any:
        yield ctx.signal_bind(inbox, 1)
        delivery = yield ctx.signal_receive(
            inbox, "approval", generation=1, cursor=0, wait=True
        )
        return delivery.message.payload

    worker.register("waitingSignal", waiting)
    worker_task = asyncio.create_task(worker.start())
    try:
        await asyncio.sleep(0.2)
        handle = await client.workflows.start(inbox, "waitingSignal", [])
        await _wait_for_task_state(client, inbox, "suspended")

        await client.signals.send(
            inbox=inbox,
            signal="approval",
            message_id="m-1",
            payload={"decision": "approved"},
        )

        result = await asyncio.wait_for(handle.result(), timeout=20.0)
        assert result == {"decision": "approved"}
    finally:
        worker_task.cancel()
        try:
            await worker_task
        except (asyncio.CancelledError, Exception):
            pass
        await client.close()
