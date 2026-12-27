"""Exercise real graph checkpoints and actor fencing without a model or broker."""

import asyncio

import pytest
from durable_nats_sdk import Client, DurableObject, ObjectTurnLostError

from examples.langgraph.agent import agent


async def transcript(client):
    obj = DurableObject(
        "langgraph", {"messages": []}, views={"read": lambda c: c.state}
    )
    return (await client.object(obj, "alice").view("read"))["messages"]


async def test_lost_receipt_waits_for_reconciliation_and_never_redispatches():
    calls = []
    actions = []
    call = {"role": "assistant", "content": "", "tool_calls": [{"id": "call-1"}]}

    async def model(messages, planning):
        calls.append(messages)
        return call if planning else {"role": "assistant", "content": "Booked R41"}

    async def reserve(operation, lookup):
        actions.append((operation, lookup))
        if not lookup:
            raise ConnectionError("lost reply")
        return None if len(actions) == 2 else "R41"

    async with Client.local() as client:
        actor = client.actor("langgraph")
        request = {"question": "Book A17", "reserve": True}
        await actor.submit("alice", "chat", request, invocation_id="one")

        async def attempt():
            worker = client.actor_worker("langgraph", {"messages": []})
            worker.register("chat", agent(model, reserve))
            return await worker.run_once()

        assert (await attempt()).status == "queued"
        waiting = await attempt()
        assert (waiting.status, waiting.wait_id) == ("suspended", "verify-receipt")
        assert await attempt() is None
        assert await transcript(client) == []
        await actor.resume("alice", "one", wait_id="verify-receipt")
        done = await attempt()
        assert (done.attempt, done.status, done.result) == (
            2,
            "succeeded",
            "Booked R41",
        )
        assert await actor.submit("alice", "chat", request, invocation_id="one") == done
        assert await attempt() is None
        assert [lookup for _, lookup in actions] == [False, True, True]
        assert len({operation for operation, _ in actions}) == 1
        assert len(calls) == 2
        assert calls[1] == [
            *calls[0],
            call,
            {"role": "tool", "tool_call_id": "call-1", "content": "R41"},
        ]
        assert await transcript(client) == [
            *calls[1],
            {"role": "assistant", "content": "Booked R41"},
        ]


async def test_cancelled_turn_cannot_commit_a_late_answer():
    entered = asyncio.Event()
    release = asyncio.Event()

    async def model(messages, planning):
        if messages[-1]["content"] == "Cancel this":
            entered.set()
            await release.wait()
        return {"role": "assistant", "content": "Ready"}

    async def no_reservation(*args):
        raise AssertionError("unexpected reservation")

    async with Client.local() as client, asyncio.timeout(5):
        actor = client.actor("langgraph")
        worker = client.actor_worker("langgraph", {"messages": []})
        worker.register("chat", agent(model, no_reservation))
        for key, text in [("one", "Hi"), ("two", "Cancel this")]:
            await actor.submit(
                "alice", "chat", {"question": text, "reserve": False}, invocation_id=key
            )
        assert (await worker.run_once()).result == "Ready"
        before = await transcript(client)
        stale = asyncio.create_task(worker.run_once())
        await entered.wait()
        await actor.cancel("alice", "two")
        release.set()
        with pytest.raises(ObjectTurnLostError):
            await stale
        assert (await actor.get("alice", "two")).status == "cancelled"
        assert await transcript(client) == before
        assert await worker.run_once() is None


async def test_crash_after_final_checkpoint_recovers_answer_without_calling_model():
    calls = []

    async def answer(messages, planning):
        calls.append(messages)
        return {"role": "assistant", "content": "Ready"}

    async def no_reservation(*args):
        raise AssertionError("unexpected reservation")

    handler = agent(answer, no_reservation)

    async def lose_completion(ctx, request):
        await handler(ctx, request)
        raise ConnectionError("lost before actor completion")

    async with Client.local() as client:
        actor = client.actor("langgraph")
        await actor.submit(
            "alice",
            "chat",
            {"question": "Hello", "reserve": False},
            invocation_id="one",
        )
        original = client.actor_worker("langgraph", {"messages": []})
        original.register("chat", lose_completion)
        assert (await original.run_once()).status == "queued"
        assert await transcript(client) == []
        replacement = client.actor_worker("langgraph", {"messages": []})
        replacement.register("chat", handler)
        done = await replacement.run_once()
        assert (done.attempt, done.status, done.result) == (2, "succeeded", "Ready")
        assert len(calls) == 1
        assert [m["content"] for m in await transcript(client)] == ["Hello", "Ready"]
