"""Durable acceptance, ordering, progress and lease fencing in the local actor inbox."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
from typing import Any
from unittest.mock import Mock

import pytest

from durable_nats_sdk import (
    ActorClient,
    ActorContext,
    ActorInvocationConflictError,
    ActorWorkflowHandle,
    ActorTerminalError,
    ActorWorker,
    Client,
    DurableObject,
    ObjectHandle,
    ObjectTurnBusyError,
    ObjectTurnLostError,
    PayloadProtection,
)
from durable_nats_sdk.codec import JsonCodec, ProtectedCodec
from durable_nats_sdk.connect_network import _build_http_body, _reconstruct_response
from durable_nats_sdk.errors import AuthenticationFailed, PayloadTooLargeError
from durable_nats_sdk.local_network import LocalNetwork, ManualClock
from durable_nats_sdk.network import MalformedReplyError, ServerError
from durable_nats_sdk.wire import Envelope, Head, Value
from tests._timeouts import HANG_DEADLINE


async def _send(
    network: LocalNetwork, action: str, *, kind: str = "object.invoke", **fields: Any
) -> dict[str, Any]:
    data = {"name": "counter", "action": action, **fields}
    reply = await network.send(Envelope(head=Head(corrId=""), kind=kind, data=data))
    return reply.data


def _add(ctx: ActorContext[int], amount: int) -> int:
    ctx.state += amount
    return ctx.state


def _counter(network: LocalNetwork) -> ObjectHandle[int]:
    return ObjectHandle(
        network,
        DurableObject(
            "counter", 0, handlers={"add": _add}, views={"read": lambda ctx: ctx.state}
        ),
        "a",
    )


async def test_submission_identity_and_retained_result() -> None:
    async with Client.local() as client:
        actor = client.actor("counter")
        values = {"z": [{"b": "π", "a": None}], "a": 1}
        queued = await actor.submit("a", "echo", values, invocation_id="one")
        assert (queued.status, queued.attempt, queued.sequence) == ("queued", 0, 1)
        reordered = {"a": 1, "z": [{"a": None, "b": "π"}]}
        assert await actor.submit("a", "echo", reordered, invocation_id="one") == queued
        for method, value, attempts in [
            ("other", values, 3),
            ("echo", None, 3),
            ("echo", values, 2),
        ]:
            with pytest.raises(ActorInvocationConflictError):
                await actor.submit(
                    "a", method, value, invocation_id="one", max_attempts=attempts
                )
        values.clear()
        assert (await actor.get("a", "one")).input == reordered
        worker = client.actor_worker("counter", None)
        worker.register("echo", lambda ctx, value: value)
        done = await worker.run_once()
        assert (done.status, done.attempt, done.result) == ("succeeded", 1, reordered)
        assert await actor.submit("a", "echo", reordered, invocation_id="one") == done
        assert await actor.cancel("a", "one") == done
        assert await worker.run_once() is None
        assert (
            await actor.submit("b", "echo", None, invocation_id="one")
        ).sequence == 1
        assert (await worker.run_once()).result is None
        with pytest.raises(ServerError) as missing:
            await client.actor("other").get("a", "one")
        assert missing.value.status == 404


async def test_worker_dispatch_preserves_fifo_during_checkpoint_retry() -> None:
    network = LocalNetwork()
    actor = ActorClient(network, "counter")
    await actor.submit("a", "transfer", 5, invocation_id="one")
    await actor.submit("a", "add", 2, invocation_id="two")
    await actor.submit("b", "add", 10, invocation_id="other")
    worker = ActorWorker(network, "counter", 0)
    worker.register("add", _add)
    assert (await worker.run_once()).result == 10
    assert await worker.run_once() is None

    async def transfer(ctx, amount):
        if ctx.checkpoint_index == 0:
            ctx.state += amount
            await ctx.checkpoint({"stage": "applied"})
            ctx.state = 100
            raise RuntimeError("private error detail")
        assert (ctx.attempt, ctx.progress, ctx.state) == (2, {"stage": "applied"}, 5)
        await ctx.checkpoint(None)
        return ctx.state

    worker.register("transfer", transfer)
    retried = await worker.run_once()
    assert (retried.status, retried.attempt, retried.checkpoint_index) == (
        "queued",
        1,
        1,
    )
    assert await _counter(network).view("read") == 5
    assert (await actor.get("a", "two")).attempt == 0
    recovered = await worker.run_once()
    assert (recovered.status, recovered.result, recovered.checkpoint_index) == (
        "succeeded",
        5,
        2,
    )
    assert (await worker.run_once()).result == 7


async def test_clear_message_retries_preserve_legacy_json_key_order() -> None:
    network = LocalNetwork()
    sender = ActorClient(network, "counter")
    await sender.submit("a", "run", None, invocation_id="job")
    target = {"messageId": "m1", "targetName": "receiver", "targetKey": "b"}
    # The earlier SDK persisted {"z":1,"a":2} in insertion order.
    await _send(
        network, "send", key="a", invocationId="job", **target,
        payload={"data": "eyJ6IjoxLCJhIjoyfQ"},
    )
    payload = {"z": 1, "a": 2}
    address = {"message_id": "m1", "target_name": "receiver", "target_key": "b"}
    await sender.send("a", "job", **address, payload=payload)
    with pytest.raises(ServerError) as conflict:
        await sender.send("a", "job", **address, payload={"z": 1, "a": 3})
    assert conflict.value.status == 409

    async def retry(ctx, _value):
        await ctx.send(**address, payload=payload)
        await ctx.checkpoint("sent", messages=[{**target, "payload": payload}])
        return "done"

    worker = ActorWorker(network, "counter", 0)
    worker.register("run", retry)
    assert (await worker.run_once()).status == "succeeded"
    receiver = ActorWorker(network, "receiver", 0)
    receiver.register("message", lambda ctx, value: value)
    assert (await receiver.run_once()).result == payload
    assert await receiver.run_once() is None


async def test_local_actor_messages_dispatch_to_recipient_and_deduplicate() -> None:
    network = LocalNetwork()
    sender = ActorClient(network, "sender")
    receiver = ActorWorker(network, "receiver", 0)
    received: list[tuple[str, Any]] = []

    def receive(ctx, value):
        received.append((ctx.invocation_id, value))
        return value

    receiver.register("message", receive)
    await sender.submit("source", "checkpoint", None, invocation_id="checkpoint")
    checkpoint_worker = ActorWorker(network, "sender", 0)

    async def checkpoint(ctx, _value):
        await ctx.checkpoint(
            {"sent": True},
            messages=[
                {
                    "messageId": "message-1",
                    "targetName": "receiver",
                    "targetKey": "target",
                    "payload": {"value": 7},
                }
            ],
        )
        return "checkpointed"

    checkpoint_worker.register("checkpoint", checkpoint)
    assert (await checkpoint_worker.run_once()).status == "succeeded"
    assert (await receiver.run_once()).result == {"value": 7}
    assert received == [("message-1", {"value": 7})]

    await sender.submit("source", "retry", None, invocation_id="retry")
    retry_worker = ActorWorker(network, "sender", 0)

    async def retry(ctx, _value):
        await ctx.send(
            message_id="message-2",
            target_name="receiver",
            target_key="target",
            payload={"value": 8},
        )
        if ctx.attempt == 1:
            raise RuntimeError("retry")
        return "retried"

    retry_worker.register("retry", retry)
    assert (await retry_worker.run_once()).status == "queued"
    assert (await retry_worker.run_once()).status == "succeeded"
    assert (await receiver.run_once()).result == {"value": 8}
    assert await receiver.run_once() is None
    assert received == [
        ("message-1", {"value": 7}),
        ("message-2", {"value": 8}),
    ]


async def test_live_turns_and_actor_submissions_keep_interleaved_fifo_order() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    actor = ActorClient(network, "counter")
    obj = _counter(network)
    assert await obj.call("add", 3, command_id="zero") == 3

    async def turn(action, **fields):
        return await _send(network, action, kind="object.turn", key="a", **fields)

    owner = await turn("acquire", leaseMs=5000)
    early = {"waiterId": "early", "leaseMs": 1000}
    late = {"waiterId": "late", "leaseMs": 1000}
    assert not (await turn("enqueue", **early))["granted"]
    await actor.submit("a", "add", 1, invocation_id="one")
    assert not (await turn("enqueue", **late))["granted"]
    await actor.submit("a", "add", 2, invocation_id="two")
    worker = ActorWorker(network, "counter", 0)
    worker.register("add", _add)
    assert await worker.run_once() is None
    clock.advance_by_ms(2600)
    assert not (await turn("poll", **early))["granted"]
    assert (await turn("release", turnToken=owner["turnToken"]))["granted"]
    assert await worker.run_once() is None
    before = await turn("poll", **early)
    assert before["granted"]
    assert (await turn("release", turnToken=before["turnToken"]))["granted"]
    assert not (await turn("poll", **late))["granted"]
    assert not (await turn("acquire", leaseMs=1000))["granted"]
    assert (await worker.run_once()).result == 4
    assert await worker.run_once() is None
    middle = await turn("poll", **late)
    assert middle["granted"]
    await turn("release", turnToken=middle["turnToken"])
    assert not (await turn("acquire", leaseMs=1000))["granted"]
    with pytest.raises(ObjectTurnBusyError):
        await obj.call("add", 4)
    assert await obj.call("add", 3, command_id="zero") == 3
    assert (await worker.run_once()).result == 6
    assert await obj.call("add", 3, command_id="zero") == 3
    assert await obj.view("read") == 6


async def test_expiry_and_checkpoint_index_fence_stale_mutations() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    actor = ActorClient(network, "counter")
    await actor.submit("a", "add", 1, invocation_id="one", max_attempts=2)
    claim = await _send(network, "claim", method="add", leaseMs=1000)
    owner = dict(key="a", invocationId="one", turnToken=claim["turnToken"])
    value = {"data": "MQ"}
    write = dict(checkpointIndex=0, state=value, progress=value)
    checkpoint = await _send(network, "checkpoint", **owner, **write)
    assert "turnToken" not in checkpoint and "state" not in checkpoint
    with pytest.raises(ServerError) as stale:
        await _send(network, "checkpoint", **owner, **write)
    assert stale.value.data["code"] == "turn_lost"
    clock.advance_by_ms(1000)
    for action, fields in [
        ("renew", {"leaseMs": 1000}),
        ("fail", {"retryable": False}),
        ("checkpoint", {**write, "checkpointIndex": 1}),
        ("complete", {"state": value, "result": value, "checkpointIndex": 1}),
    ]:
        with pytest.raises(ServerError) as lost:
            await _send(network, action, **owner, **fields)
        assert lost.value.data["code"] == "turn_lost"
    assert (await actor.get("a", "one")).status == "queued"
    replacement = await _send(network, "claim", method="add", leaseMs=1000)
    assert replacement["turnToken"] != owner["turnToken"]
    assert replacement["attempt"] == 2
    assert replacement["state"] == replacement["progress"] == value
    clock.advance_by_ms(1000)
    assert (await actor.get("a", "one")).status == "failed"
    assert await _counter(network).call("add", 1) == 2


async def test_cancel_queued_or_running_and_fail_terminally() -> None:
    network = LocalNetwork()
    actor = ActorClient(network, "counter")
    worker = ActorWorker(network, "counter", 0)
    for key in ("active", "skip", "terminal", "retry"):
        await actor.submit("a", "do", key, invocation_id=key, max_attempts=2)
    assert (await actor.cancel("a", "skip")).status == "cancelled"

    async def handle(ctx, action):
        if action == "active":
            ctx.state = 5
            await ctx.checkpoint("saved")
            ctx.state = 99
            await actor.cancel(ctx.key, ctx.invocation_id)
            return
        if action == "terminal":
            raise ActorTerminalError("decline")
        raise RuntimeError("try again")

    worker.register("do", handle)
    with pytest.raises(ObjectTurnLostError):
        await worker.run_once()
    cancelled = await actor.get("a", "active")
    assert (cancelled.status, cancelled.progress) == ("cancelled", "saved")
    assert await _counter(network).view("read") == 5
    assert (await worker.run_once()).status == "failed"
    assert (await worker.run_once()).status == "queued"
    final = await worker.run_once()
    assert (final.invocation_id, final.status, final.attempt) == ("retry", "failed", 2)
    assert await worker.run_once() is None


@pytest.mark.parametrize("action", ["submit", "checkpoint", "complete"])
async def test_ambiguous_reply_preserves_identity_and_committed_state(action) -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    original = network.send
    calls = []

    async def lost(env):
        reply = await original(env)
        calls.append(env.data.get("action"))
        if calls.count(action) == 1 and calls[-1] == action:
            raise TimeoutError()
        return reply

    network.send = lost
    actor = ActorClient(network, "counter")
    worker = ActorWorker(network, "counter", 0, lease_ms=1000)

    async def perform(ctx, value):
        if not ctx.checkpoint_index:
            ctx.state += value
            await ctx.checkpoint(1)
        return ctx.state

    worker.register("add", perform)
    with pytest.raises(TimeoutError):
        await actor.submit("a", "add", 1, invocation_id="one")
        await worker.run_once()
    assert "fail" not in calls
    clock.advance_by_ms(1000)
    record = await actor.submit("a", "add", 1, invocation_id="one")
    if action == "complete":
        assert record.status == "succeeded"
        assert await worker.run_once() is None
    else:
        assert (await worker.run_once()).result == 1
    assert await _counter(network).view("read") == 1


async def test_lost_renewal_fences_cleanup_and_prevents_completion() -> None:
    network = LocalNetwork()
    original = network.send
    actions = []

    async def fail_renewal(env):
        actions.append(env.data["action"])
        if actions[-1] == "renew":
            raise TimeoutError()
        return await original(env)

    network.send = fail_renewal

    async def block(ctx, value):
        try:
            await asyncio.Event().wait()
        finally:
            await ctx.checkpoint("cleanup")

    worker = ActorWorker(network, "counter", 0, lease_ms=1000)
    worker.register("block", block)
    await ActorClient(network, "counter").submit("a", "block", 1, invocation_id="one")
    with pytest.raises(ObjectTurnLostError):
        await asyncio.wait_for(worker.run_once(), HANG_DEADLINE)
    assert actions == ["submit", "claim", "renew"]


async def test_payload_limit_rolls_back_acceptance_and_completion() -> None:
    network = LocalNetwork(payload_limit=1024)
    actor = ActorClient(network, "counter")
    with pytest.raises(PayloadTooLargeError):
        await actor.submit("a", "add", "x" * 1024, invocation_id="one")
    queued = await actor.submit("a", "add", 1, invocation_id="one")
    assert queued.sequence == 1
    worker = ActorWorker(network, "counter", 0)

    def overflow(ctx, value):
        ctx.state = value
        return "x" * 1024

    worker.register("add", overflow)
    with pytest.raises(PayloadTooLargeError):
        await worker.run_once()
    assert (await actor.get("a", "one")).status == "running"
    assert await _counter(network).view("read") == 0


@pytest.mark.parametrize(
    "bad",
    [
        {"maxAttempts": True},
        {"maxAttempts": 0},
        {"maxAttempts": 101},
        {"method": "a\0b"},
        {"input": None},
        {"input": {}},
        {"input": {"data": ""}},
        {"turnToken": "forged"},
        {"key": ""},
        {"invocationId": None},
    ],
)
async def test_local_rejects_malformed_submissions(bad) -> None:
    fields = {
        "key": "a",
        "invocationId": "one",
        "input": {"data": "MQ"},
        "method": "add",
        **bad,
    }
    with pytest.raises(ServerError) as exc:
        await _send(LocalNetwork(), "submit", **fields)
    assert exc.value.status == 400


async def test_connect_preserves_invocation_status_and_rejects_invalid_record() -> None:
    data = {"action": "claim", "method": "add", "name": "counter", "leaseMs": 1000}
    assert _build_http_body("object.invoke", data, "account") == {
        **data,
        "origin": "account",
    }
    idle = _reconstruct_response("object.invoke", "", {"status": "idle"}, data)
    assert idle.head.status == 200 and idle.data == {"status": "idle"}
    network = LocalNetwork()
    original = network.send

    async def malformed(env):
        response = await original(env)
        response.data["name"] = "unrelated"
        return response

    network.send = malformed
    with pytest.raises(MalformedReplyError):
        await ActorClient(network, "counter").submit("a", "add", 1, invocation_id="one")


async def test_worker_registration_and_validation() -> None:
    network = LocalNetwork()
    ActorClient(network, "counter", codec=Mock(protected=True))
    with pytest.raises(ValueError, match="lease_ms"):
        ActorWorker(network, "counter", 0, lease_ms=999)
    with pytest.raises(ValueError, match="max_attempts"):
        await ActorClient(network, "counter").submit(
            "a", "add", 1, invocation_id="one", max_attempts=True
        )
    worker = ActorWorker(network, "counter", 0)
    with pytest.raises(ValueError, match="register"):
        await worker.run_once()
    worker.register("add", _add)
    with pytest.raises(ValueError, match="duplicate"):
        worker.register("add", _add)
    with pytest.raises(ValueError, match="poll_interval"):
        await worker.run(poll_interval=0)


def _actor_codecs() -> tuple[ProtectedCodec, ProtectedCodec]:
    def config(current: str, rotated: bool = False) -> PayloadProtection:
        keys: dict[str, dict[str, object]] = {
            "k1": {"encryption_key": bytes([1]) * 32, "fingerprint_key": bytes([2]) * 32}
        }
        if rotated:
            keys["k1"]["read_only"] = True
            keys["k2"] = {"encryption_key": bytes([3]) * 32, "fingerprint_key": bytes([4]) * 32}
        return PayloadProtection.from_mapping({"origins": {"actors": {"current": current, "keys": keys}}})

    return ProtectedCodec("actors", config("k1")), ProtectedCodec("actors", config("k2", True))


@pytest.mark.parametrize(
    "vector",
    json.loads(
        (Path(__file__).resolve().parents[3] / "conformance" / "actor_state_ids.json").read_text()
    ),
)
async def test_protected_actor_state_binding(vector: dict[str, str]) -> None:
    network = LocalNetwork()
    old, rotated = _actor_codecs()
    name, key = vector["name"], vector["key"]
    actor = ActorClient(network, name, codec=old)
    worker = ActorWorker(network, name, 0, codec=old)
    worker.register("add", _add)
    await actor.submit(key, "add", 2, invocation_id="one")
    assert (await worker.run_once()).result == 2
    await actor.submit(key, "add", 3, invocation_id="two")
    claim = await _send(network, "claim", name=name, method="add", leaseMs=1000)
    state = Value.model_validate(claim["state"])
    assert rotated.decode(state, promise_id=vector["stateId"], field="value") == 2
    with pytest.raises(AuthenticationFailed):
        rotated.decode(state, promise_id=vector["wrongId"], field="value")


async def test_protected_actor_payloads_survive_key_rotation() -> None:
    network = LocalNetwork()
    old, rotated = _actor_codecs()
    actor = ActorClient(network, "counter", codec=old)
    worker = ActorWorker(network, "counter", 0, codec=old)

    async def add(ctx: ActorContext[int], value: int) -> int:
        ctx.state += value
        await ctx.checkpoint(value)
        return ctx.state

    worker.register("add", add)
    await actor.submit("a", "add", 2, invocation_id="one")
    assert (await worker.run_once()).result == 2

    rotated_actor = ActorClient(network, "counter", codec=rotated)
    assert (await rotated_actor.get("a", "one")).result == 2
    await rotated_actor.submit("a", "add", 3, invocation_id="two")
    rotated_worker = ActorWorker(network, "counter", 0, codec=rotated)
    rotated_worker.register("add", lambda ctx, value: ctx.state + value)
    assert (await rotated_worker.run_once()).result == 5


async def test_protected_actor_retries_across_rotation_and_recipient_delivery() -> None:
    network = LocalNetwork()
    old, rotated = _actor_codecs()
    sender = ActorClient(network, "sender", codec=old)
    replacement = ActorClient(network, "sender", codec=rotated)
    first = await sender.submit("a", "run", {"z": 1, "a": None}, invocation_id="job")
    assert await replacement.submit("a", "run", {"a": None, "z": 1}, invocation_id="job") == first
    with pytest.raises(ActorInvocationConflictError):
        await replacement.submit("a", "run", {"z": 2}, invocation_id="job")
    with pytest.raises(ActorInvocationConflictError):
        await replacement.submit("a", "other", first.input, invocation_id="job")
    with pytest.raises(ActorInvocationConflictError):
        await replacement.submit("a", "run", first.input, invocation_id="job", max_attempts=2)

    message = dict(message_id="m1", target_name="receiver", target_key="b", payload=None)
    await sender.send("a", "job", **message)
    await replacement.send("a", "job", **message)
    with pytest.raises(ServerError) as changed:
        await replacement.send("a", "job", **{**message, "payload": False})
    assert changed.value.status == 409
    with pytest.raises(ServerError) as moved:
        await replacement.send("a", "job", **{**message, "target_key": "other"})
    assert moved.value.status == 409
    await replacement.submit("other", "run", None, invocation_id="job")
    with pytest.raises(ServerError) as different_sender:
        await replacement.send("other", "job", **message)
    assert different_sender.value.status == 409
    await replacement.cancel("other", "job")

    async def handle(ctx, _value):
        await ctx.send(message_id="m2", target_name="receiver", target_key="b", payload=2)
        if ctx.attempt == 1:
            raise RuntimeError("restart")
        instructions = await ctx.read_steering()
        fresh = {"messageId": "m3", "targetName": "receiver", "targetKey": "b", "payload": 3}
        await ctx.checkpoint("sent", messages=[
            {"messageId": "m1", "targetName": "receiver", "targetKey": "b", "payload": None},
            fresh, fresh.copy(),
        ])
        return [item.instruction for item in instructions]

    worker = ActorWorker(network, "sender", 0, codec=old)
    worker.register("run", handle)
    assert (await worker.run_once()).status == "queued"
    await sender.steer("a", "job", False, instruction_id="i1")
    replacement_worker = ActorWorker(network, "sender", 0, codec=rotated)
    replacement_worker.register("run", handle)
    result = await replacement_worker.run_once()
    assert (result.status, result.progress, result.result) == ("succeeded", "sent", [False])
    receiver = ActorWorker(network, "receiver", 0, codec=rotated)
    receiver.register("message", lambda _ctx, value: value)
    for mid, value in [("m1", None), ("m2", 2), ("m3", 3)]:
        record = await receiver.run_once()
        assert (record.invocation_id, record.status, record.result) == (mid, "succeeded", value)
    assert await receiver.run_once() is None


async def test_custom_actor_codec_handles_input_progress_state_and_result() -> None:
    class Wrapped(JsonCodec):
        def encode(self, value, **kwargs):
            return super().encode({"wrapped": value}, **kwargs)

        def decode(self, value, **kwargs):
            return super().decode(value, **kwargs)["wrapped"]

    network = LocalNetwork()
    codec = Wrapped()
    actor = ActorClient(network, "counter", codec=codec)
    worker = ActorWorker(network, "counter", 0, codec=codec)

    async def add(ctx, value):
        ctx.state += value
        await ctx.checkpoint({"count": ctx.state})
        return ctx.state

    worker.register("add", add)
    for index in (1, 2):
        submitted = await actor.submit("a", "add", 3, invocation_id=str(index))
        assert submitted.input == 3
        record = await worker.run_once()
        assert record.progress == {"count": 3 * index}
        assert record.result == 3 * index


async def test_run_polls_registered_handlers_and_stops_on_cancellation() -> None:
    async with Client.local() as client:
        worker = client.actor_worker("counter", 0)
        actor = client.actor("counter")
        worker.register("add", _add)
        async with asyncio.timeout(HANG_DEADLINE), asyncio.TaskGroup() as tasks:
            loop = tasks.create_task(worker.run(poll_interval=0.005))
            await asyncio.sleep(0)
            await actor.submit("a", "add", 1, invocation_id="first")
            await actor.submit("a", "add", 5, invocation_id="next")
            while (await actor.get("a", "next")).status != "succeeded":
                await asyncio.sleep(0.005)
            loop.cancel()
        assert loop.cancelled()
        assert (await actor.get("a", "next")).result == 6


async def test_p1_suspend_resume_steering_child_call_and_outbox_intent() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    actor = ActorClient(network, "counter")
    await actor.submit("a", "wait", 3, invocation_id="parent", max_attempts=1)
    await actor.submit("a", "add", 4, invocation_id="child")
    worker = ActorWorker(network, "counter", 0)

    async def wait(ctx, value):
        if ctx.progress is None:
            await ctx.checkpoint("waiting")
            await ctx.suspend("approval")
        assert ctx.steering == {"approved": True}
        assert ctx.resume_value == {"approved": True}
        return ctx.state + value

    worker.register("wait", wait)
    worker.register("add", _add)
    suspended = await worker.run_once()
    assert suspended.status == "suspended"
    clock.advance_by_ms(86_400_000)
    assert await worker.run_once() is None
    assert (await actor.get("a", "parent")).wait_id == "approval"
    await actor.steer("a", "parent", {"approved": True})
    resumed = await actor.resume("a", "parent", wait_id="approval", value={"approved": True})
    assert resumed.status == "queued"
    completed = await worker.run_once()
    assert (completed.attempt, completed.result) == (1, 3)
    assert (await worker.run_once()).result == 4
    await actor.submit("a", "add", 1, invocation_id="send-parent")
    sent = await actor.send(
        "a", "send-parent", message_id="m1", target_name="counter", target_key="b", payload={"ok": True}
    )
    assert sent.status == "queued"
    assert (await actor.send(
        "a", "send-parent", message_id="m1", target_name="counter", target_key="b", payload={"ok": True}
    )).status == "queued"
    with pytest.raises(ServerError, match="recipient_conflict"):
        await actor.send(
            "a", "send-parent", message_id="m1", target_name="counter", target_key="b", payload={"ok": False}
        )


async def test_local_actor_actions_match_server_status_and_wait_fences() -> None:
    network = LocalNetwork()
    actor = ActorClient(network, "counter")

    await actor.submit("a", "wait", 1, invocation_id="one")
    with pytest.raises(ServerError) as not_suspended:
        await _send(network, "resume", key="a", invocationId="one", value={"data": "eA"})
    assert not_suspended.value.data["code"] == "not_suspended"

    suspended = await _send(network, "suspend", key="a", invocationId="one", waitId="approval")
    assert suspended["status"] == "suspended"
    with pytest.raises(TypeError, match="wait_id"):
        await actor.resume("a", "one", value=True)
    with pytest.raises(ValueError, match="wait ID"):
        await actor.resume("a", "one", wait_id="")
    with pytest.raises(ServerError, match="not_suspended"):
        await _send(network, "resume", key="a", invocationId="one")
    with pytest.raises(ServerError) as wrong_wait:
        await _send(
            network,
            "resume",
            key="a",
            invocationId="one",
            waitId="other",
            value={"data": "eA"},
        )
    assert wrong_wait.value.data["code"] == "not_suspended"
    resumed = await _send(
        network,
        "resume",
        key="a",
        invocationId="one",
        waitId="approval",
        value={"data": "eA"},
    )
    assert resumed["status"] == "queued" and "waitId" not in resumed
    with pytest.raises(ServerError, match="not_suspended"):
        await actor.resume("a", "one", wait_id="approval")
    await actor.suspend("a", "one", "review")
    with pytest.raises(ServerError, match="not_suspended"):
        await actor.resume("a", "one", wait_id="approval")
    assert (await actor.get("a", "one")).wait_id == "review"
    await actor.resume("a", "one", wait_id="review")

    claimed = await _send(network, "claim", method="wait", leaseMs=1000)
    owner = {"key": "a", "invocationId": "one", "turnToken": claimed["turnToken"]}
    with pytest.raises(ServerError) as running_suspend:
        await _send(
            network,
            "suspend",
            key=owner["key"],
            invocationId=owner["invocationId"],
            waitId="running",
        )
    assert running_suspend.value.data["code"] == "turn_lost"

    await actor.cancel("a", "one")
    sent = await actor.send(
        "a", "one", message_id="terminal-send", target_name="counter", target_key="b", payload={"ok": True}
    )
    assert sent.status == "cancelled"

    await actor.submit("a", "wait", None, invocation_id="two")
    await actor.suspend("a", "two", "review")
    cancelled = await actor.cancel("a", "two")
    assert (cancelled.status, cancelled.wait_id) == ("cancelled", None)
    with pytest.raises(ServerError, match="not_suspended"):
        await actor.resume("a", "two", wait_id="review")


async def test_resume_value_survives_repark_and_lease_loss_until_checkpoint() -> None:
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    actor = ActorClient(network, "counter")
    await actor.submit("a", "add", None, invocation_id="one")
    await actor.suspend("a", "one", "approval")
    await actor.resume("a", "one", wait_id="approval", value=None)
    await actor.suspend("a", "one", "maintenance")
    with pytest.raises(ServerError, match="resume_pending"):
        await actor.resume("a", "one", wait_id="maintenance", value=False)
    await actor.resume("a", "one", wait_id="maintenance")
    assert "resumeValue" not in await _send(network, "get", key="a", invocationId="one")

    first = await _send(network, "claim", method="add", leaseMs=1000)
    assert first["resumeValue"]["data"] == "bnVsbA"
    clock.advance_by_ms(1000)
    next_claim = await _send(network, "claim", method="add", leaseMs=1000)
    assert next_claim["attempt"] == 2
    assert next_claim["resumeValue"] == first["resumeValue"]
    await _send(
        network,
        "checkpoint",
        key="a",
        invocationId="one",
        turnToken=next_claim["turnToken"],
        checkpointIndex=0,
        state=first["input"],
        progress=first["input"],
    )
    clock.advance_by_ms(1000)
    after_checkpoint = await _send(network, "claim", method="add", leaseMs=1000)
    assert (after_checkpoint["attempt"], after_checkpoint["checkpointIndex"]) == (3, 1)
    assert "resumeValue" not in after_checkpoint


async def test_actor_to_workflow_start_uses_stable_root_id() -> None:
    network = LocalNetwork()
    actor = ActorClient(network, "counter", workflow_target="nats://workers.actor-workers")
    assert await actor.start_workflow("refund-1", "refund", [{"amount": 3}]) == ActorWorkflowHandle("refund-1")
    assert await actor.call_workflow("refund-1", "refund", [{"amount": 3}]) == ActorWorkflowHandle("refund-1")
    workflow = await network.send(
        Envelope(head=Head(corrId=""), kind="promise.get", data={"id": "refund-1"})
    )
    assert workflow.data["promise"]["tags"] == {
        "workflow:fn": "refund", "workflow:target": "nats://workers.actor-workers"
    }


async def test_checkpoint_must_finish_before_next_and_context_closes() -> None:
    network = LocalNetwork()
    original = network.send
    entered = asyncio.Event()
    resume = asyncio.Event()
    saved = []

    async def delayed(env):
        if env.data["action"] == "checkpoint":
            entered.set()
            await resume.wait()
        return await original(env)

    async def perform(ctx, value):
        saved.append(ctx)
        async with asyncio.TaskGroup() as tasks:
            tasks.create_task(ctx.checkpoint("one"))
            await entered.wait()
            with pytest.raises(RuntimeError, match="await each checkpoint"):
                await ctx.checkpoint("two")
            resume.set()
        return value

    network.send = delayed
    worker = ActorWorker(network, "counter", 0)
    worker.register("perform", perform)
    await ActorClient(network, "counter").submit("a", "perform", 1, invocation_id="one")
    record = await asyncio.wait_for(worker.run_once(), HANG_DEADLINE)
    assert (record.status, record.result, record.checkpoint_index) == (
        "succeeded",
        1,
        1,
    )
    with pytest.raises(ObjectTurnLostError):
        await saved[0].checkpoint("late")
