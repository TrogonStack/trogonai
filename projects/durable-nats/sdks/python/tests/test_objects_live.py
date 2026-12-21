"""Exercise one account through independent NATS and Connect callers."""

from __future__ import annotations

import asyncio
from typing import Any
from uuid import uuid4

import pytest

from durable_nats_sdk import (
    OBJECT_STATE_CAPABILITY,
    OBJECT_TURN_CAPABILITY,
    OBJECT_TURN_FIFO_CAPABILITY,
    Client,
    DurableObject,
    ObjectCommandConflictError,
    ObjectContext,
    ObjectHandle,
    ObjectTurnBusyError,
)
from durable_nats_sdk.network import NatsNetwork, discover_engine
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)


async def test_cross_transport_concurrent_commit_and_receipts(live_engine: Any) -> None:
    def deposit(ctx: ObjectContext[dict[str, int]], amount: int) -> int:
        ctx.state["balance"] += amount
        return ctx.state["balance"]

    account = DurableObject(
        name="account",
        initial_state={"balance": 0},
        handlers={"deposit": deposit},
        views={"balance": lambda ctx: ctx.state["balance"]},
    )
    origin = f"account-{uuid4()}"
    network = await NatsNetwork.connect(live_engine.nats_url, origin=origin)
    try:
        assert OBJECT_STATE_CAPABILITY in (await discover_engine(network)).capabilities
        native = ObjectHandle(network, account, "alice")
        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin
        ) as client:
            http = client.object(account, "alice")
            assert await http.view("balance") == 0
            assert await asyncio.gather(
                native.call("deposit", 10, command_id="p1"),
                http.call("deposit", 10, command_id="p1"),
            ) == [10, 10]
            values = await asyncio.gather(
                native.call("deposit", 5), http.call("deposit", 5)
            )
            assert sorted(values) == [15, 20]
            for handle in (native, http):
                assert await handle.call("deposit", 10, command_id="p1") == 10
                with pytest.raises(ObjectCommandConflictError):
                    await handle.call("deposit", 20, command_id="p1")
                assert await handle.view("balance") == 20
            assert await client.object(account, "bob").view("balance") == 0
        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin + "-other"
        ) as other:
            assert await other.object(account, "alice").view("balance") == 0
        assert await native.view("balance") == 20
    finally:
        await network.close()


async def test_exclusive_turn_renews_and_queued_transports_enter_in_fifo_order(
    live_engine: Any,
) -> None:
    entered = asyncio.Event()
    resume = asyncio.Event()
    starts = []

    async def deposit(ctx: ObjectContext[int], amount: int) -> int:
        starts.append((ctx.key, ctx.state))
        ctx.state += amount
        if amount == 10:
            entered.set()
            await resume.wait()
        return ctx.state

    account = DurableObject(
        "account",
        0,
        handlers={"replace": lambda ctx, amount: setattr(ctx, "state", amount)},
        views={"balance": lambda ctx: ctx.state},
        exclusive_handlers={"deposit": deposit},
    )
    origin = f"turn-{uuid4()}"
    network = await NatsNetwork.connect(live_engine.nats_url, origin=origin)
    try:
        capabilities = (await discover_engine(network)).capabilities
        assert {OBJECT_TURN_CAPABILITY, OBJECT_TURN_FIFO_CAPABILITY} <= capabilities
        native = ObjectHandle(network, account, "alice")
        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin
        ) as client:
            http = client.object(account, "alice")
            http_queued = asyncio.Event()
            allow_http_poll = asyncio.Event()
            http_send = client._network.send

            async def queue_first(env):
                if env.data.get("action") == "poll":
                    await allow_http_poll.wait()
                reply = await http_send(env)
                if env.data.get("action") == "enqueue" and env.data["key"] == "alice":
                    if not http_queued.is_set():
                        assert reply.data["position"] == 1
                        http_queued.set()
                return reply

            client._network.send = queue_first
            native_queued = asyncio.Event()
            native_send = network.send

            async def poll_out_of_order(env):
                if env.data.get("action") == "poll":
                    await first
                reply = await native_send(env)
                if env.data.get("action") == "enqueue" and http_queued.is_set():
                    assert reply.data["position"] == 2
                    native_queued.set()
                if env.data.get("action") == "poll" and not allow_http_poll.is_set():
                    # The holder committed, but this poll still cannot skip HTTP.
                    assert reply.data == {"granted": False, "position": 2}
                    allow_http_poll.set()
                return reply

            network.send = poll_out_of_order
            async with asyncio.timeout(20), asyncio.TaskGroup() as tasks:
                first = tasks.create_task(
                    native.call_exclusive("deposit", 10, command_id="a", lease_ms=1000)
                )
                await entered.wait()
                second = tasks.create_task(
                    http.call_exclusive("deposit", 5, command_id="b")
                )
                await http_queued.wait()
                third = tasks.create_task(
                    native.call_exclusive("deposit", 3, command_id="c")
                )
                await native_queued.wait()
                assert (
                    await client.object(account, "bob").call_exclusive("deposit", 2)
                    == 2
                )
                # Keep the handler open past its initial lease to require renewal.
                await asyncio.sleep(1.25)
                assert starts == [("alice", 0), ("bob", 0)]
                assert await http.view("balance") == 0
                with pytest.raises(ObjectTurnBusyError):
                    await http.call("replace", 200)
                resume.set()
            client._network.send = http_send
            network.send = native_send
            assert (first.result(), second.result(), third.result()) == (10, 15, 18)
            assert await http.call_exclusive("deposit", 10, command_id="a") == 10
            assert await native.call_exclusive("deposit", 5, command_id="b") == 15
            assert starts == [("alice", 0), ("bob", 0), ("alice", 10), ("alice", 15)]
            assert await native.view("balance") == 18
    finally:
        await network.close()
