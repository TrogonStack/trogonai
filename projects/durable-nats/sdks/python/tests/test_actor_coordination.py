"""Exercise coordination through the public worker, local clock and wire boundary."""

import asyncio

import pytest

from durable_nats_sdk import ActorClient, ActorWorker, Client
from durable_nats_sdk.local_network import LocalNetwork, ManualClock
from durable_nats_sdk.network import MalformedReplyError, ServerError, UnknownReplyError
from durable_nats_sdk.wire import Envelope, Head


async def test_child_wait_preserves_attempt_and_queue_and_returns_terminal_child():
    async with Client.local() as client:
        actor = client.actor("assistant")
        await actor.submit(
            "alice", "chat", "private", invocation_id="first", max_attempts=1
        )
        await actor.submit("alice", "chat", None, invocation_id="later")
        parent = client.actor_worker("assistant", 0)

        async def handle(ctx, value):
            if ctx.invocation_id == "later":
                return "later"
            child = await ctx.call_actor(
                target_name="payment",
                target_key="a",
                method="pay",
                input=7,
                child_invocation_id="refund",
            )
            if not ctx.checkpoint_index:
                await ctx.checkpoint("submitted")
            return (await ctx.wait_for_child(child)).result

        parent.register("chat", handle)
        suspended = await parent.run_once()
        assert suspended.status == "suspended"
        assert suspended.child.invocation_id == "refund"
        assert await parent.run_once() is None
        with pytest.raises(ServerError, match="not_suspended"):
            await actor.resume("alice", "first", wait_id="refund")
        page = await actor.inspect("alice", limit=1)
        assert page.entries[0].child == suspended.child
        assert page.entries[0].checkpoint_index == page.next_sequence == 1
        later = await actor.inspect("alice", after_sequence=page.next_sequence)
        assert later.next_sequence is None and later.entries[0].attempt == 0
        payment = client.actor_worker("payment", 0)
        payment.register("pay", lambda ctx, amount: amount)
        assert (await payment.run_once()).result == 7
        assert (await actor.get("alice", "first")).status == "queued"
        done = await parent.run_once()
        assert (done.attempt, done.result) == (1, 7)
        assert (await parent.run_once()).result == "later"
        assert await payment.run_once() is None


async def test_read_survives_lease_loss_and_only_committed_reads_are_consumed():
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    actor = ActorClient(network, "assistant")
    await actor.submit("a", "chat", None, invocation_id="first", max_attempts=2)
    await actor.submit("a", "chat", None, invocation_id="later")
    worker = ActorWorker(network, "assistant", 0, lease_ms=1000)
    reads = []

    async def handle(ctx, value):
        if ctx.attempt == 1:
            await actor.steer("a", "first", "short", instruction_id="one")
            await ctx.steer("urgent", instruction_id="two")
            await actor.steer("a", "first", "short", instruction_id="one")
            reads.append(await ctx.read_steering())
            reads.append(await ctx.read_steering())
            raise asyncio.CancelledError()
        reads.append(await ctx.read_steering())
        await actor.steer("a", "first", None, instruction_id="three")
        await ctx.checkpoint("saved")
        reads.append(await ctx.read_steering())
        return "done"

    worker.register("chat", handle)
    with pytest.raises(asyncio.CancelledError):
        await worker.run_once()
    clock.advance_by_ms(1000)
    first, later = (await actor.inspect("a")).entries
    assert (first.lease_expirations, first.pending_instructions, later.attempt) == (
        1,
        2,
        0,
    )
    assert (await worker.run_once()).result == "done"
    assert reads[0] == reads[2] and reads[1] == ()
    assert [(it.sequence, it.instruction_id, it.instruction) for it in reads[0]] == [
        (1, "one", "short"),
        (2, "two", "urgent"),
    ]
    assert [(it.sequence, it.instruction) for it in reads[3]] == [(3, None)]
    assert (await actor.inspect("a")).entries[0].pending_instructions == 0
    await actor.steer("a", "first", "short", instruction_id="one")
    with pytest.raises(ServerError, match="instruction_conflict"):
        await actor.steer("a", "first", "changed", instruction_id="one")


async def test_terminal_before_registration_and_late_result_after_cancellation():
    async with Client.local() as client:
        actor = client.actor("assistant")
        service = client.actor("payment")
        early = await service.submit("a", "pay", 7, invocation_id="early")
        late = await service.submit("a", "pay", 8, invocation_id="late")
        payment = client.actor_worker("payment", 0)
        payment.register("pay", lambda ctx, amount: amount)
        await payment.run_once()
        parent = client.actor_worker("assistant", 0)

        async def handle(ctx, value):
            child = early if value == 1 else late
            return (await ctx.wait_for_child(child)).result

        parent.register("chat", handle)
        await actor.submit("a", "chat", 1, invocation_id="first")
        await actor.submit("a", "chat", 2, invocation_id="next")
        assert (await parent.run_once()).result == 7
        assert (await parent.run_once()).status == "suspended"
        assert (await actor.cancel("a", "next")).child is None
        assert (await payment.run_once()).result == 8
        assert await parent.run_once() is None
        assert (await actor.get("a", "next")).status == "cancelled"


@pytest.mark.parametrize("outcome", ["cancelled", "failed"])
async def test_child_cancellation_or_final_lease_loss_wakes_the_parent(outcome):
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    actor = ActorClient(network, "counter")
    await actor.submit("a", "parent", None, invocation_id="parent")
    child = await actor.submit(
        "b", "child", None, invocation_id="child", max_attempts=1
    )
    parent = ActorWorker(network, "counter", 0)

    async def handle(ctx, value):
        return (await ctx.wait_for_child(child)).status

    parent.register("parent", handle)
    assert (await parent.run_once()).status == "suspended"
    if outcome == "cancelled":
        await actor.cancel("b", "child")
    else:
        await _send(network, "claim", method="child", leaseMs=1000)
        clock.advance_by_ms(1000)
    assert (await parent.run_once()).result == outcome


async def test_cancelled_child_no_longer_forms_a_cycle_before_its_parent_is_polled():
    network = LocalNetwork(clock=ManualClock())
    alpha = ActorClient(network, "alpha")
    beta = ActorClient(network, "beta")
    await alpha.submit("k", "run", None, invocation_id="a1")
    await alpha.submit("k", "run", None, invocation_id="a2")
    await beta.submit("k", "run", None, invocation_id="b1")

    async def wait(name, invocation_id, target, child_id):
        grant = await _send(network, "claim", name=name, method="run", leaseMs=1000)
        assert grant["invocationId"] == invocation_id
        return await _send(
            network, "waitchild", name=name, key="k", invocationId=invocation_id,
            turnToken=grant["turnToken"], targetName=target, targetKey="k",
            childInvocationId=child_id,
        )

    assert (await wait("beta", "b1", "alpha", "a1"))["status"] == "suspended"
    await alpha.cancel("k", "a1")
    assert (await wait("alpha", "a2", "beta", "b1"))["status"] == "suspended"
    resumed = await _send(network, "claim", name="beta", method="run", leaseMs=1000)
    assert (resumed["invocationId"], resumed["attempt"]) == ("b1", 1)


async def test_wait_cycles_through_the_head_of_another_key_are_rejected():
    async with Client.local() as client:
        actor = client.actor("assistant")
        first = await actor.submit("a", "chat", None, invocation_id="first")
        later = await actor.submit("a", "chat", None, invocation_id="later")
        child = await actor.submit("b", "chat", None, invocation_id="child")
        worker = client.actor_worker("assistant", 0)

        async def handle(ctx, value):
            if ctx.key == "a":
                return (await ctx.wait_for_child(child)).status
            for impossible in (child, first, later):
                with pytest.raises(ServerError, match="child_cycle"):
                    await ctx.wait_for_child(impossible)
            return "done"

        worker.register("chat", handle)
        assert (await worker.run_once()).status == "suspended"
        assert (await worker.run_once()).result == "done"
        assert (await worker.run_once()).result == "succeeded"


@pytest.mark.parametrize(
    "error",
    [
        TimeoutError(),
        ServerError(503, "object.invoke", "unavailable"),
        UnknownReplyError(409, "object.invoke", "unrecognized"),
    ],
)
async def test_lost_wait_reply_never_fails_the_parent(error):
    network = LocalNetwork()
    actor = ActorClient(network, "assistant")
    await actor.submit("a", "chat", None, invocation_id="parent", max_attempts=1)
    worker = ActorWorker(network, "assistant", 0)
    original = network.send
    actions = []

    async def lost(env):
        actions.append(env.data["action"])
        reply = await original(env)
        if env.data["action"] == "waitchild":
            raise error
        return reply

    async def handle(ctx, value):
        child = await ctx.call_actor(
            target_name="payment",
            target_key="order",
            method="pay",
            input=7,
            child_invocation_id="refund",
        )
        return (await ctx.wait_for_child(child)).status

    network.send = lost
    worker.register("chat", handle)
    with pytest.raises(type(error)) as caught:
        await worker.run_once()
    assert caught.value is error
    assert "fail" not in actions
    assert (await actor.get("a", "parent")).status == "suspended"
    service = ActorClient(network, "payment")
    await service.cancel("order", "refund")
    assert (await worker.run_once()).result == "cancelled"


async def test_racing_instruction_requeues_from_last_checkpoint_without_spending_an_attempt():
    async with Client.local() as client:
        actor = client.actor("assistant")
        await actor.submit("a", "chat", None, invocation_id="parent", max_attempts=1)
        worker = client.actor_worker("assistant", 0)

        async def handle(ctx, value):
            batch = await ctx.read_steering()
            if not batch:
                await actor.steer("a", "parent", "correct", instruction_id="late")
                ctx.state = 100
                return "discard"
            return [ctx.state, batch[0].instruction]

        worker.register("chat", handle)
        raced = await worker.run_once()
        assert (raced.status, raced.attempt, raced.result) == ("queued", 1, None)
        done = await worker.run_once()
        assert (done.attempt, done.result) == (1, [0, "correct"])


async def _send(network, action, **fields):
    request = Envelope(
        kind="object.invoke",
        head=Head(corrId=""),
        data={"name": "counter", "action": action, **fields},
    )
    return (await network.send(request)).data


async def test_steering_ack_fences_invalid_batches_stale_leases_and_unread_prefixes():
    clock = ManualClock()
    network = LocalNetwork(clock=clock)
    actor = ActorClient(network, "counter")
    await actor.submit("a", "chat", None, invocation_id="first")
    await actor.steer("a", "first", ">>>???", instruction_id="one")
    grant = await _send(network, "claim", method="chat", leaseMs=1000)
    owner = dict(key="a", invocationId="first", turnToken=grant["turnToken"])
    batch = await _send(network, "readsteering", **owner)
    assert batch["instructions"][0]["instruction"] == {"data": "Ij4-Pj8_PyI"}
    await actor.steer("a", "first", 2, instruction_id="two")
    write = dict(checkpointIndex=0, state=grant["input"], progress=grant["input"])
    with pytest.raises(ServerError, match="invalid_ack"):
        await _send(network, "checkpoint", **owner, **write, ackSteeringThrough=2)
    intent = dict(messageId="notice", targetName="sink", targetKey="a")
    with pytest.raises(ServerError, match="message_conflict"):
        await _send(
            network,
            "checkpoint",
            **owner,
            **write,
            ackSteeringThrough=1,
            messages=[
                {**intent, "payload": {"data": "YQ"}},
                {**intent, "payload": {"data": "Yg"}},
            ],
        )
    assert (await ActorClient(network, "sink").inspect("a")).entries == ()
    assert (await actor.inspect("a")).entries[0].pending_instructions == 2
    await _send(network, "checkpoint", **owner, **write, ackSteeringThrough=1)
    clock.advance_by_ms(1000)
    replacement = await _send(network, "claim", method="chat", leaseMs=1000)
    with pytest.raises(ServerError, match="turn_lost"):
        await _send(network, "readsteering", **owner)
    owner["turnToken"] = replacement["turnToken"]
    complete = dict(checkpointIndex=1, state=grant["input"], result=grant["input"])
    with pytest.raises(ServerError, match="invalid_ack"):
        await _send(network, "complete", **owner, **complete, ackSteeringThrough=2)
    with pytest.raises(ServerError, match="steering_pending"):
        await _send(network, "complete", **owner, **complete)
    batch = await _send(network, "readsteering", **owner)
    assert [item["sequence"] for item in batch["instructions"]] == [2]
    await _send(network, "complete", **owner, **complete, ackSteeringThrough=2)
    assert (await actor.inspect("a")).entries[0].pending_instructions == 0


async def test_inspection_bounds_and_metadata_only_replies():
    network = LocalNetwork()
    actor = ActorClient(network, "counter")
    for bad in (0, 101, False, 2.5):
        with pytest.raises(ValueError):
            await actor.inspect("a", limit=bad)
    with pytest.raises(ValueError):
        await actor.inspect("a", after_sequence=-1)
    await actor.submit("a", "chat", None, invocation_id="first")
    send = network.send

    async def leak(env):
        reply = await send(env)
        reply.data["entries"][0]["turnToken"] = "unexpected"
        return reply

    network.send = leak
    with pytest.raises(MalformedReplyError):
        await actor.inspect("a")


async def test_resume_requires_a_fresh_steering_read_even_on_the_same_attempt():
    network = LocalNetwork()
    actor = ActorClient(network, "counter")
    await actor.submit("a", "chat", None, invocation_id="first", max_attempts=1)
    await actor.steer("a", "first", "short", instruction_id="one")
    grant = await _send(network, "claim", method="chat", leaseMs=1000)
    owner = dict(key="a", invocationId="first", turnToken=grant["turnToken"])
    first = await _send(network, "readsteering", **owner)
    await _send(network, "suspend", **owner, waitId="approval")
    await actor.resume("a", "first", wait_id="approval")
    resumed = await _send(network, "claim", method="chat", leaseMs=1000)
    assert resumed["attempt"] == grant["attempt"] == 1
    owner["turnToken"] = resumed["turnToken"]
    complete = dict(
        checkpointIndex=0,
        state=grant["input"],
        result=grant["input"],
        ackSteeringThrough=1,
    )
    with pytest.raises(ServerError, match="invalid_ack"):
        await _send(network, "complete", **owner, **complete)
    redelivered = await _send(network, "readsteering", **owner)
    assert redelivered["instructions"] == first["instructions"]
    done = await _send(network, "complete", **owner, **complete)
    assert done["status"] == "succeeded"


async def test_steering_limit_counts_only_uncommitted_instructions():
    async with Client.local() as client:
        actor = client.actor("assistant")
        await actor.submit("a", "chat", None, invocation_id="first")
        for i in range(100):
            await actor.steer("a", "first", i, instruction_id=str(i))
        await actor.steer("a", "first", 0, instruction_id="0")
        with pytest.raises(ServerError, match="instruction_limit"):
            await actor.steer("a", "first", 100, instruction_id="100")

        async def handle(ctx, value):
            batch = await ctx.read_steering()
            await ctx.checkpoint(len(batch))
            await ctx.steer(100, instruction_id="100")
            (late,) = await ctx.read_steering()
            return [ctx.progress, late.sequence, late.instruction]

        worker = client.actor_worker("assistant", 0)
        worker.register("chat", handle)
        assert (await worker.run_once()).result == [100, 101, 100]


@pytest.mark.parametrize("action", ["checkpoint", "complete"])
async def test_recipient_collision_preserves_pending_steering_and_sender_state(action):
    network = LocalNetwork()
    actor = ActorClient(network, "counter")
    await actor.submit("a", "chat", 1, invocation_id="first")
    sink = ActorClient(network, "sink")
    existing = await sink.submit("b", "other", 1, invocation_id="taken")
    await actor.steer("a", "first", "urgent", instruction_id="one")
    grant = await _send(network, "claim", method="chat", leaseMs=1000)
    owner = dict(key="a", invocationId="first", turnToken=grant["turnToken"])
    first = await _send(network, "readsteering", **owner)
    intent = dict(targetName="sink", targetKey="b", payload=grant["input"])
    fields = {"progress" if action == "checkpoint" else "result": grant["input"]}
    with pytest.raises(ServerError, match="recipient_conflict"):
        await _send(
            network,
            action,
            **owner,
            **fields,
            checkpointIndex=0,
            ackSteeringThrough=1,
            state=grant["input"],
            messages=[
                {**intent, "messageId": "available"},
                {**intent, "messageId": "taken"},
            ],
        )
    (sender,) = (await actor.inspect("a")).entries
    assert (sender.status, sender.checkpoint_index, sender.pending_instructions) == (
        "running",
        0,
        1,
    )
    reread = await _send(network, "readsteering", **owner)
    assert reread["instructions"] == first["instructions"]
    assert [item.invocation_id for item in (await sink.inspect("b")).entries] == [
        "taken"
    ]
    assert await sink.get("b", "taken") == existing
    state = await network.send(
        Envelope(
            kind="object.get",
            head=Head(corrId=""),
            data={"name": "counter", "key": "a"},
        )
    )
    assert state.data == {"version": 0}


async def test_rejected_send_does_not_reserve_an_id_for_a_later_checkpoint():
    async with Client.local() as client:
        sender = client.actor("counter")
        await sender.submit("a", "chat", 1, invocation_id="first")
        sink = client.actor("sink")
        await sink.submit("b", "other", 1, invocation_id="taken")
        with pytest.raises(ServerError, match="recipient_conflict"):
            await sender.send(
                "a",
                "first",
                message_id="taken",
                target_name="sink",
                target_key="b",
                payload=1,
            )

        async def handle(ctx, value):
            await ctx.checkpoint(
                "sent",
                messages=[
                    dict(
                        messageId="taken",
                        targetName="sink",
                        targetKey="c",
                        payload=value,
                    )
                ],
            )
            return ctx.progress

        worker = client.actor_worker("counter", 0)
        worker.register("chat", handle)
        assert (await worker.run_once()).result == "sent"
        assert (await sink.get("c", "taken")).input == 1
        await sender.submit("other", "chat", 1, invocation_id="second")
        with pytest.raises(ServerError, match="message_conflict"):
            await sender.send(
                "other",
                "second",
                message_id="taken",
                target_name="sink",
                target_key="c",
                payload=1,
            )
