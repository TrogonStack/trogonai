"""Exercise the durable actor inbox through independent Connect and NATS clients."""

from __future__ import annotations

import asyncio
from pathlib import Path
from typing import Any
from uuid import uuid4

import pytest

from durable_nats_sdk import (
    OBJECT_COORDINATION_CAPABILITY,
    OBJECT_INVOKE_CAPABILITY,
    ActorAddress,
    ActorClient,
    ActorContext,
    ActorInvocationConflictError,
    ActorTerminalError,
    ActorWorker,
    Client,
    DurableObject,
    ObjectTurnLostError,
)
from durable_nats_sdk.network import NatsNetwork, ServerError, discover_engine
from tests.live_harness import _E2E_ENABLED, _SKIP_MSG

pytestmark = pytest.mark.skipif(not _E2E_ENABLED, reason=_SKIP_MSG)


async def test_parent_wakes_and_inspection_agrees_over_both_transports(live_engine: Any) -> None:
    origin = f"coordination-{uuid4()}"
    network = await NatsNetwork.connect(live_engine.nats_url, origin=origin)
    try:
        assert OBJECT_COORDINATION_CAPABILITY in (await discover_engine(network)).capabilities
        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin
        ) as client:
            native = ActorClient(network, "assistant")
            actor = client.actor("assistant")
            for key in ("connect", "nats"):
                parent = client.actor_worker("assistant", 0)
                payment = ActorWorker(network, "payment", 0)
                if key == "nats":
                    parent = ActorWorker(network, "assistant", 0)
                    payment = client.actor_worker("payment", 0)

                async def handle(ctx: ActorContext[int], _value: Any) -> Any:
                    if ctx.invocation_id == "later":
                        return "next"
                    child = await ctx.call_actor(
                        target_name="payment", target_key=ctx.key, method="pay",
                        input=7, child_invocation_id="refund",
                    )
                    if not ctx.checkpoint_index:
                        await ctx.checkpoint("submitted")
                        await ctx.steer("receipt requested")
                    settled = await ctx.wait_for_child(child)
                    return [settled.status, settled.result, ctx.steering]

                parent.register("chat", handle)
                payment.register("pay", lambda ctx, amount: amount)
                assert (await actor.inspect(key)).entries == ()
                await native.submit(key, "chat", "private", invocation_id="first", max_attempts=1)
                await actor.submit(key, "chat", None, invocation_id="later")
                waiting = await parent.run_once()
                assert waiting.child == ActorAddress("payment", key, "refund")
                assert await parent.run_once() is None
                with pytest.raises(ServerError, match="not_suspended"):
                    await native.resume(key, "first", wait_id="refund")
                page = await actor.inspect(key, limit=1)
                assert page == await native.inspect(key, limit=1)
                assert page.entries[0].child == waiting.child
                assert page.entries[0].status == "suspended" and page.next_sequence == 1
                rest = await native.inspect(key, after_sequence=page.next_sequence)
                assert rest.entries[0].attempt == 0 and rest.next_sequence is None
                assert (await payment.run_once()).status == "succeeded"
                completed = await parent.run_once()
                assert completed.attempt == 1
                assert completed.result == ["succeeded", 7, "receipt requested"]
                assert (await parent.run_once()).result == "next"
                assert await payment.run_once() is None
    finally:
        await network.close()


async def test_steering_redelivery_over_nats_and_connect(live_engine: Any) -> None:
    origin = f"steering-{uuid4()}"
    network = await NatsNetwork.connect(live_engine.nats_url, origin=origin)
    try:
        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin
        ) as client:
            native = ActorClient(network, "assistant")
            actor = client.actor("assistant")
            await actor.submit("a", "chat", None, invocation_id="first", max_attempts=2)
            await native.submit("a", "chat", None, invocation_id="later")
            reads = []

            async def interrupted(ctx: ActorContext[int], _value: Any) -> None:
                await actor.steer("a", "first", "short", instruction_id="one")
                await ctx.steer("urgent", instruction_id="two")
                reads.append(await ctx.read_steering())
                raise asyncio.CancelledError()

            async def recover(ctx: ActorContext[int], _value: Any) -> str:
                if ctx.invocation_id == "later":
                    return "next"
                if not ctx.checkpoint_index:
                    await native.steer("a", "first", "short", instruction_id="one")
                    reads.append(await ctx.read_steering())
                    await ctx.steer("confirm", instruction_id="three")
                    await ctx.checkpoint("saved")
                    reads.append(await ctx.read_steering())
                    await native.steer("a", "first", "correct", instruction_id="four")
                    return "discard"
                reads.append(await ctx.read_steering())
                await ctx.checkpoint("committed")
                reads.append(await ctx.read_steering())
                return ctx.progress

            first = ActorWorker(network, "assistant", 0, lease_ms=1000)
            first.register("chat", interrupted)
            with pytest.raises(asyncio.CancelledError):
                await first.run_once()
            async with asyncio.timeout(10):
                while (await actor.get("a", "first")).status == "running":
                    await asyncio.sleep(0.05)
            current, later = (await actor.inspect("a")).entries
            assert (current.lease_expirations, current.pending_instructions, later.attempt) == (1, 2, 0)
            worker = client.actor_worker("assistant", 0)
            worker.register("chat", recover)
            raced = await worker.run_once()
            assert (raced.status, raced.attempt, raced.checkpoint_index) == ("queued", 2, 1)
            assert (await native.inspect("a")).entries[0].pending_instructions == 2
            done = await worker.run_once()
            assert (done.attempt, done.result) == (2, "committed")
            assert reads[0] == reads[1] and reads[-1] == ()
            assert [[item.sequence for item in batch] for batch in reads] == [
                [1, 2], [1, 2], [3], [3, 4], [],
            ]
            assert [item.instruction for item in reads[3]] == ["confirm", "correct"]
            assert (await actor.inspect("a")).entries[0].pending_instructions == 0
            assert (await worker.run_once()).result == "next"
    finally:
        await network.close()


async def test_named_wait_resume_over_connect_and_nats(live_engine: Any) -> None:
    origin = f"approval-{uuid4()}"
    network = await NatsNetwork.connect(live_engine.nats_url, origin=origin)

    async def review(ctx: ActorContext[int], _value: Any) -> list[Any]:
        if ctx.progress is None:
            await ctx.checkpoint("submitted")
            await ctx.suspend("approval")
        if ctx.progress == "submitted":
            await ctx.checkpoint(ctx.resume_value)
            await ctx.suspend("release")
        return [ctx.progress, ctx.resume_value]

    try:
        native = ActorClient(network, "orders")
        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin
        ) as client:
            actor = client.actor("orders")
            worker = client.actor_worker("orders", 0)
            worker.register("review", review)
            await actor.submit("a", "review", None, invocation_id="one", max_attempts=1)
            assert (await worker.run_once()).wait_id == "approval"
            with pytest.raises(ServerError, match="not_suspended"):
                await native.resume("a", "one", wait_id="release")
            await actor.resume("a", "one", wait_id="approval", value="approved")
            assert (await worker.run_once()).wait_id == "release"
            with pytest.raises(ServerError, match="not_suspended"):
                await actor.resume("a", "one", wait_id="approval")
            await native.resume("a", "one", wait_id="release", value=False)
            with pytest.raises(ServerError, match="not_suspended"):
                await native.resume("a", "one", wait_id="release")
            completed = await worker.run_once()
            assert (completed.attempt, completed.result) == (1, ["approved", False])
    finally:
        await network.close()


async def test_resume_after_submitter_exit_and_worker_loss(
    live_engine: Any, tmp_path: Path
) -> None:
    origin = f"actor-{uuid4()}"
    urls = (live_engine.nats_url, live_engine.http_url)
    async with await Client.connect(*urls, group=origin) as caller:
        actor = caller.actor("counter")
        first = await actor.submit("a", "add", 3, invocation_id="one")
        assert first.status == "queued"
        await actor.submit("a", "add", 4, invocation_id="two")
        with pytest.raises(ActorInvocationConflictError):
            await actor.submit("a", "add", 99, invocation_id="one")

    entered = asyncio.Event()
    attempts = []
    ledger = tmp_path / "effects"

    async def add(ctx: ActorContext[int], amount: int) -> int:
        attempts.append((ctx.key, ctx.invocation_id, ctx.attempt, ctx.progress))
        for step in range((ctx.progress or 0) + 1, 5):
            if step == 1:
                ctx.state += amount
            # Count attempts to run each effect independently from engine state.
            if ctx.invocation_id == "one":
                with ledger.open("a") as sink:
                    print(ctx.attempt, step, file=sink)
            await ctx.checkpoint(step)
            if ctx.invocation_id == "one" and step == 3:
                entered.set()
                await asyncio.Event().wait()
        return ctx.state

    network = await NatsNetwork.connect(urls[0], origin=origin)
    try:
        assert OBJECT_INVOKE_CAPABILITY in (await discover_engine(network)).capabilities
        native = ActorClient(network, "counter")
        worker = ActorWorker(network, "counter", 0, lease_ms=1000)
        worker.register("add", add)
        async with asyncio.timeout(15), asyncio.TaskGroup() as tasks:
            stalled = tasks.create_task(worker.run_once())
            await entered.wait()
            async with await Client.connect(*urls, group=origin) as replacement:
                actor = replacement.actor("counter")
                other = replacement.actor_worker("counter", 0)
                other.register("add", add)
                assert await other.run_once() is None
                await native.submit("b", "add", 10, invocation_id="other")
                assert (await other.run_once()).result == 10
                # Renewal protects the first key beyond the original lease.
                await asyncio.sleep(1.2)
                assert await other.run_once() is None
                assert (await actor.get("a", "one")).checkpoint_index == 3
                stalled.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await stalled
                while (await native.get("a", "one")).status == "running":
                    await asyncio.sleep(0.05)
                recovered = await other.run_once()
                assert (recovered.attempt, recovered.result) == (2, 3)
                assert (await worker.run_once()).result == 7
                assert (
                    await native.submit("a", "add", 3, invocation_id="one") == recovered
                )
                account = DurableObject("counter", 0, views={"read": lambda c: c.state})
                assert await replacement.object(account, "a").view("read") == 7
                assert await other.run_once() is None
        assert attempts == [
            ("a", "one", 1, None),
            ("b", "other", 1, None),
            ("a", "one", 2, 3),
            ("a", "two", 1, None),
        ]
        assert ledger.read_text().splitlines() == ["1 1", "1 2", "1 3", "2 4"]
    finally:
        await network.close()


async def test_cancel_running_and_fail_without_retry(live_engine: Any) -> None:
    origin = f"cancel-actor-{uuid4()}"
    network = await NatsNetwork.connect(live_engine.nats_url, origin=origin)
    try:
        native = ActorClient(network, "counter")

        async def handle(ctx: ActorContext[int], value: Any) -> None:
            if value is None:
                raise ActorTerminalError()
            ctx.state += value
            await ctx.checkpoint(None)
            await native.cancel(ctx.key, ctx.invocation_id)

        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin
        ) as client:
            worker = client.actor_worker("counter", 0)
            worker.register("add", handle)
            await native.submit("a", "add", 3, invocation_id="one")
            await native.submit("a", "add", None, invocation_id="two")
            with pytest.raises(ObjectTurnLostError):
                await worker.run_once()
            cancelled = await client.actor("counter").get("a", "one")
            assert (cancelled.status, cancelled.checkpoint_index) == ("cancelled", 1)
            failed = await worker.run_once()
            assert (failed.status, failed.attempt) == ("failed", 1)
            assert await native.cancel("a", "two") == failed
    finally:
        await network.close()


async def test_checkpoint_message_delivers_once_between_nats_and_connect(
    live_engine: Any,
) -> None:
    origin = f"message-actor-{uuid4()}"
    network = await NatsNetwork.connect(live_engine.nats_url, origin=origin)
    try:
        source = ActorClient(network, "sender")
        await source.submit("one", "produce", None, invocation_id="source-1")
        producer = ActorWorker(network, "sender", 0)

        async def produce(ctx: ActorContext[int], _value: Any) -> None:
            await ctx.checkpoint(
                "sent",
                messages=[
                    {
                        "messageId": "message-1",
                        "targetName": "receiver",
                        "targetKey": "alice",
                        "payload": {"amount": 7},
                    }
                ],
            )

        producer.register("produce", produce)
        produced = await producer.run_once()
        assert produced is not None and produced.status == "succeeded"

        async with await Client.connect(
            live_engine.nats_url, live_engine.http_url, group=origin
        ) as replacement:
            worker = replacement.actor_worker("receiver", 0)

            async def receive(ctx: ActorContext[int], payload: Any) -> int:
                assert payload == {"amount": 7}
                ctx.state += payload["amount"]
                return ctx.state

            worker.register("message", receive)
            delivered = await worker.run_once()
            assert delivered is not None
            assert (delivered.invocation_id, delivered.result) == ("message-1", 7)
            assert await worker.run_once() is None

        # Replaying the source intent is idempotent after recipient settlement.
        duplicate = await source.send(
            "one",
            "source-1",
            message_id="message-1",
            target_name="receiver",
            target_key="alice",
            payload={"amount": 7},
        )
        assert duplicate.invocation_id == "source-1"
    finally:
        await network.close()
