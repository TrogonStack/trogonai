"""FIFO admission, execution exclusion, cancellation, lease loss and receipt replay."""

from __future__ import annotations

import asyncio
from typing import Any
from unittest.mock import AsyncMock

import pytest

from durable_nats_sdk import (
    OBJECT_TURN_CAPABILITY,
    OBJECT_TURN_FIFO_CAPABILITY,
    DurableObject,
    ObjectCommandConflictError,
    ObjectContext,
    ObjectHandle,
    ObjectTurnBusyError,
    ObjectTurnLostError,
)
from durable_nats_sdk.connect_network import _build_http_body, _reconstruct_response
from durable_nats_sdk.errors import PayloadTooLargeError
from durable_nats_sdk.local_network import LocalNetwork, ManualClock
from durable_nats_sdk.network import MalformedReplyError, ServerError, discover_engine
from durable_nats_sdk.wire import (
    Envelope,
    Head,
    ResponseEnvelope,
    ResponseHead,
    VERSION,
)
from tests._timeouts import HANG_DEADLINE


def _add(ctx: ObjectContext[int], number: int) -> int:
    ctx.state += number
    return ctx.state


def _counter(**exclusive: Any) -> DurableObject[int]:
    return DurableObject(
        name="counter",
        initial_state=0,
        handlers={"add": _add},
        views={"read": lambda ctx: ctx.state},
        exclusive_handlers=exclusive,
    )


async def _turn(network: LocalNetwork, action: str, **fields: Any) -> dict[str, Any]:
    reply = await network.send(
        Envelope(
            head=Head(corrId=""),
            kind="object.turn",
            data={"name": "counter", "key": "a", "action": action, **fields},
        )
    )
    return reply.data


async def test_same_key_waits_before_entry_while_views_and_other_keys_progress() -> (
    None
):
    network = LocalNetwork()
    capabilities = (await discover_engine(network)).capabilities
    assert {OBJECT_TURN_CAPABILITY, OBJECT_TURN_FIFO_CAPABILITY} <= capabilities
    entered = asyncio.Event()
    resume = asyncio.Event()
    snapshots = []

    async def pause(ctx, n):
        snapshots.append((ctx.key, ctx.state))
        _add(ctx, n)
        if ctx.key == "a" and n == 1:
            entered.set()
            await resume.wait()
        return ctx.state

    definition = _counter(pause=pause)
    a = ObjectHandle(network, definition, "a")
    other = ObjectHandle(network, definition, "a")
    b = ObjectHandle(network, definition, "b")
    async with asyncio.timeout(HANG_DEADLINE), asyncio.TaskGroup() as tasks:
        first = tasks.create_task(a.call_exclusive("pause", 1, command_id="one"))
        await entered.wait()
        second = tasks.create_task(other.call_exclusive("pause", 2))
        with pytest.raises(TimeoutError):
            await a.call_exclusive("pause", 99, wait_timeout=0.08)
        with pytest.raises(ObjectTurnBusyError):
            await a.call("add", 3)
        assert await other.view("read") == 0
        assert await b.call_exclusive("pause", 10) == 10
        assert snapshots == [("a", 0), ("b", 0)]
        resume.set()
    assert first.result() == 1
    assert second.result() == 3
    assert await other.call_exclusive("pause", 1, command_id="one") == 1
    with pytest.raises(ObjectCommandConflictError):
        await a.call_exclusive("pause", 99, command_id="one")
    assert snapshots == [("a", 0), ("b", 0), ("a", 1)]
    assert await a.call("add", 10) == 13


async def test_fifo_order_survives_reverse_polls_and_duplicate_requests() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    owner = await _turn(network, "enqueue", waiterId="owner", leaseMs=1000)
    first = {"waiterId": "first", "leaseMs": 1000}
    second = {"waiterId": "second", "leaseMs": 1000}
    for fields, position in [(first, 1), (second, 2), (first, 1)]:
        assert await _turn(network, "enqueue", **fields) == {
            "granted": False,
            "position": position,
        }
    clock.advance_by_ms(900)
    assert await _turn(network, "poll", waiterId="owner", leaseMs=1000) == owner
    clock.advance_by_ms(100)
    assert await _turn(network, "withdraw", waiterId="owner") == {"granted": False}
    assert (await _turn(network, "poll", **first))["position"] == 1
    assert (await _turn(network, "release", turnToken=owner["turnToken"]))["granted"]
    assert (await _turn(network, "poll", **second))["position"] == 2
    assert not (await _turn(network, "acquire", leaseMs=1000))["granted"]
    a = ObjectHandle(network, _counter(), "a")
    with pytest.raises(ObjectTurnBusyError):
        await a.call("add", 1)
    winner = await _turn(network, "poll", **first)
    assert winner["granted"] and winner["turnToken"] != owner["turnToken"]
    assert await _turn(network, "enqueue", **first) == winner
    assert (await _turn(network, "poll", **second))["position"] == 1
    clock.advance_by_ms(1000)
    assert (await _turn(network, "poll", **second))["granted"]


async def test_stale_waiters_expire_and_poll_cannot_rejoin_the_queue() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    await _turn(network, "acquire", leaseMs=5000)
    stale = {"waiterId": "stale", "leaseMs": 1000}
    live = {"waiterId": "live", "leaseMs": 1000}
    await _turn(network, "enqueue", **stale)
    await _turn(network, "enqueue", **live)
    clock.advance_by_ms(2499)
    assert (await _turn(network, "poll", **stale))["position"] == 1
    clock.advance_by_ms(1)
    assert (await _turn(network, "poll", **live))["position"] == 2
    clock.advance_by_ms(2500)
    assert await _turn(network, "poll", **stale) == {"granted": False}
    assert (await _turn(network, "poll", **live))["granted"]


@pytest.mark.parametrize("waiter", [None, "", "x\0y", 42, "w" * 129])
async def test_queue_rejects_invalid_waiter_ids(waiter) -> None:
    network = LocalNetwork()
    with pytest.raises(ServerError) as exc:
        await _turn(network, "enqueue", waiterId=waiter, leaseMs=1000)
    assert exc.value.status == 400


async def test_oversized_enqueue_preserves_only_previous_waiters() -> None:
    network = LocalNetwork(payload_limit=512)
    await _turn(network, "acquire", leaseMs=1000)
    await _turn(network, "enqueue", waiterId="first", leaseMs=1000)
    oversized = {"waiterId": "界" * 128, "leaseMs": 1000}
    with pytest.raises(PayloadTooLargeError):
        await _turn(network, "enqueue", **oversized)
    assert await _turn(network, "poll", **oversized) == {"granted": False}
    assert (await _turn(network, "poll", waiterId="first", leaseMs=1000))[
        "position"
    ] == 1


@pytest.mark.parametrize("reason", ["cancel", "timeout", "expired", "lost_reply"])
async def test_interrupted_wait_withdraws_without_running_or_rejoining(reason) -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    original = network.send
    owner = await _turn(network, "acquire", leaseMs=10000)
    queued = asyncio.Event()
    calls = []

    async def send(env):
        calls.append(env.data)
        reply = await original(env)
        if env.data.get("action") == "enqueue":
            queued.set()
            if reason == "expired":
                clock.advance_by_ms(5000)
            elif reason == "lost_reply":
                raise TimeoutError("lost enqueue reply")
            else:
                await asyncio.Event().wait()
        return reply

    network.send = send
    handler = AsyncMock()
    a = ObjectHandle(network, _counter(take=handler), "a")
    async with asyncio.timeout(HANG_DEADLINE):
        waiting = asyncio.create_task(
            a.call_exclusive(
                "take", command_id="one", wait_timeout=0.1 if reason == "timeout" else 2
            )
        )
        await queued.wait()
        if reason == "cancel":
            waiting.cancel()
        error = {"cancel": asyncio.CancelledError, "expired": ObjectTurnLostError}
        with pytest.raises(error.get(reason, TimeoutError)):
            await waiting
    handler.assert_not_called()
    expected = ["enqueue", "poll"] if reason == "expired" else ["enqueue"]
    assert [call["action"] for call in calls] == [*expected, "withdraw"]
    waiter_id = calls[0]["waiterId"]
    assert waiter_id != "one"
    assert all(call["waiterId"] == waiter_id for call in calls)
    assert "leaseMs" not in calls[-1]
    await _turn(network, "release", turnToken=owner["turnToken"])
    assert (await _turn(network, "acquire", leaseMs=1000))["granted"]


async def test_release_on_handler_error_and_on_caller_cancellation() -> None:
    network = LocalNetwork()
    entered = asyncio.Event()
    cancelled = asyncio.Event()

    async def block(ctx):
        ctx.state = 123
        entered.set()
        try:
            await asyncio.Event().wait()
        finally:
            cancelled.set()

    def fail(ctx):
        ctx.state = 456
        raise RuntimeError("stop")

    a = ObjectHandle(network, _counter(block=block, fail=fail), "a")
    task = asyncio.create_task(a.call_exclusive("block"))
    await asyncio.wait_for(entered.wait(), HANG_DEADLINE)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert cancelled.is_set()
    with pytest.raises(RuntimeError, match="stop"):
        await a.call_exclusive("fail", wait_timeout=1)
    assert await a.call_exclusive("add", 2, wait_timeout=1) == 2


async def test_expiry_fences_stale_commit_renew_and_release_after_takeover() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    token = (await _turn(network, "acquire", leaseMs=1000))["turnToken"]
    clock.advance_by_ms(1000)
    successor = (await _turn(network, "acquire", leaseMs=1000))["turnToken"]
    assert token != successor
    assert not (await _turn(network, "renew", turnToken=token, leaseMs=1000))["granted"]
    assert not (await _turn(network, "release", turnToken=token))["granted"]
    with pytest.raises(ServerError) as exc:
        await network.send(
            Envelope(
                head=Head(corrId=""),
                kind="object.turn.commit",
                data={
                    "name": "counter",
                    "key": "a",
                    "turnToken": token,
                    "state": {"data": "MQ"},
                    "expectedVersion": 0,
                },
            )
        )
    assert exc.value.status == 409 and exc.value.data["code"] == "turn_lost"
    assert not (await _turn(network, "acquire", leaseMs=1000))["granted"]
    assert (await _turn(network, "release", turnToken=successor))["granted"]
    assert await ObjectHandle(network, _counter(), "a").view("read") == 0


async def test_renew_then_cancel_handler_when_renewal_fails() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    original = network.send
    renewals = 0
    cancelled = asyncio.Event()

    async def send(env):
        nonlocal renewals
        if env.data.get("action") == "renew":
            renewals += 1
            clock.advance_by_ms(900 if renewals == 1 else 1000)
        return await original(env)

    async def hold(ctx):
        ctx.state = 11
        try:
            await asyncio.Event().wait()
        finally:
            cancelled.set()

    network.send = send
    a = ObjectHandle(network, _counter(hold=hold), "a")
    with pytest.raises(ObjectTurnLostError):
        await asyncio.wait_for(a.call_exclusive("hold", lease_ms=1000), HANG_DEADLINE)
    assert renewals == 2 and cancelled.is_set()
    assert await a.call("add", 3) == 3


async def test_expired_commit_never_replays_handler_or_loses_successor() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    calls = 0

    async def overrun(ctx):
        nonlocal calls
        calls += 1
        ctx.state = 88
        clock.advance_by_ms(1001)
        assert (await _turn(network, "acquire", leaseMs=1000))["granted"]

    a = ObjectHandle(network, _counter(overrun=overrun), "a")
    with pytest.raises(ObjectTurnLostError):
        await a.call_exclusive("overrun", lease_ms=1000)
    assert calls == 1
    assert await a.view("read") == 0
    assert not (await _turn(network, "acquire", leaseMs=1000))["granted"]


async def test_lost_commit_reply_and_cross_mode_receipt_replay() -> None:
    network = LocalNetwork()
    original = network.send

    async def lose(env):
        reply = await original(env)
        if env.kind == "object.turn.commit":
            raise TimeoutError("lost reply")
        return reply

    network.send = lose
    a = ObjectHandle(network, _counter(), "a")
    with pytest.raises(TimeoutError, match="lost reply"):
        await a.call_exclusive("add", 3, command_id="one")
    assert await a.call("add", 2, command_id="two") == 5
    assert await a.call_exclusive("add", 3, command_id="one") == 3
    assert await a.call("add", 3, command_id="one") == 3
    assert await a.call_exclusive("add", 2, command_id="two") == 5
    assert await a.view("read") == 5


@pytest.mark.parametrize(
    "reply",
    [
        {},
        {"granted": True},
        {"granted": 1, "turnToken": "a"},
        {"granted": False, "turnToken": "a"},
        {"granted": True, "turnToken": "a", "position": 1},
        {"granted": False},
        {"granted": False, "position": True},
        {"granted": False, "position": 0},
        {"granted": False, "position": 2**32},
    ],
)
async def test_malformed_turn_replies_do_not_invoke_handler(
    reply: dict[str, Any],
) -> None:
    network = LocalNetwork()
    network.send = AsyncMock(
        return_value=ResponseEnvelope(
            kind="object.turn",
            head=ResponseHead(corrId="", status=200, version=VERSION),
            data=reply,
        )
    )
    handler = AsyncMock()
    a = ObjectHandle(network, _counter(take=handler), "a")
    with pytest.raises(MalformedReplyError):
        await a.call_exclusive("take")
    handler.assert_not_called()
    assert [call.args[0].data["action"] for call in network.send.await_args_list] == [
        "enqueue",
        "withdraw",
    ]


@pytest.mark.parametrize(
    "options",
    [
        {"lease_ms": 999},
        {"lease_ms": 300_001},
        {"lease_ms": True},
        {"wait_timeout": 0},
        {"wait_timeout": float("nan")},
    ],
)
async def test_reject_invalid_turn_options(options) -> None:
    a = ObjectHandle(LocalNetwork(), _counter(), "a")
    with pytest.raises(ValueError):
        await a.call_exclusive("add", 1, **options)


def test_connect_passes_fencing_token_and_keeps_granted_false() -> None:
    identity = {"name": "counter", "key": "a", "turnToken": "10"}
    for kind, fields in [
        ("object.turn", {"action": "renew", "leaseMs": 1000}),
        ("object.turn.commit", {"state": {"data": "MQ"}, "expectedVersion": 0}),
    ]:
        assert _build_http_body(kind, {**identity, **fields}, "o") == {
            **identity,
            **fields,
            "origin": "o",
        }
    waiting = {
        "name": "counter",
        "key": "a",
        "action": "enqueue",
        "waiterId": "w",
        "leaseMs": 1000,
    }
    assert _build_http_body("object.turn", waiting, "o") == {**waiting, "origin": "o"}
    reply = {"granted": False, "position": 3}
    assert _reconstruct_response("object.turn", "c", reply, {}).data == reply


async def test_concurrent_duplicate_commands_enter_handler_once() -> None:
    network = LocalNetwork()
    calls = 0

    async def deposit(ctx, value):
        nonlocal calls
        calls += 1
        await asyncio.sleep(0)
        return _add(ctx, value)

    account = ObjectHandle(network, _counter(deposit=deposit), "a")
    assert await asyncio.gather(
        account.call_exclusive("deposit", 10, command_id="one"),
        account.call_exclusive("deposit", 10, command_id="one"),
    ) == [10, 10]
    assert calls == 1
    assert await account.view("read") == 10


async def test_oversized_result_rolls_back_state_and_releases_turn() -> None:
    def too_big(ctx):
        ctx.state = 1
        return "x" * 1024

    account = ObjectHandle(
        LocalNetwork(payload_limit=512), _counter(large=too_big), "a"
    )
    with pytest.raises(PayloadTooLargeError):
        await account.call_exclusive("large", command_id="one")
    assert await account.call("add", 5, command_id="one") == 5


async def test_unknown_renewal_outcome_cancels_handler_without_commit() -> None:
    network = LocalNetwork()
    original = network.send
    calls = []

    async def send(env):
        calls.append(env.data.get("action", env.kind))
        result = await original(env)
        if env.data.get("action") == "renew":
            raise TimeoutError("renewal response was lost")
        return result

    async def hold(ctx):
        ctx.state += 5
        await asyncio.Event().wait()

    network.send = send
    a = ObjectHandle(network, _counter(hold=hold), "a")
    with pytest.raises(ObjectTurnLostError):
        await asyncio.wait_for(a.call_exclusive("hold", lease_ms=1000), HANG_DEADLINE)
    assert calls == ["enqueue", "object.get", "renew", "release"]
    assert await a.call("add", 11) == 11
