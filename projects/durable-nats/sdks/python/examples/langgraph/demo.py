"""Kill a LangGraph worker between a tool's commit and its acknowledgement."""

import argparse
import asyncio
import json
import secrets
import sys
from contextlib import closing
from uuid import uuid4

from durable_nats_sdk import Client, DurableObject, ObjectTurnLostError
from tests.live_harness import LiveHarness

from .agent import agent
from .gateway import Gateway

BOOK = {
    "question": "Reserve order A17 with reserve_order. After the tool returns, "
    "answer with just the exact receipt code.",
    "reserve": True,
}
RECALL = {"question": "Repeat the receipt code from our last turn.", "reserve": False}


async def worker(nats_url: str, http_url: str, group: str):
    # The supervisor owns the model connection and reservation ledger across worker exits.
    async def ask(messages, planning):
        print(json.dumps(["model", messages, planning]), flush=True)
        return json.loads(await asyncio.to_thread(sys.stdin.readline))

    async def reserve(operation, lookup):
        print(json.dumps(["lookup" if lookup else "reserve", operation]), flush=True)
        return json.loads(await asyncio.to_thread(sys.stdin.readline))

    async with await Client.connect(nats_url, http_url, group=group) as client:
        actor = client.actor_worker("langgraph", {"messages": []}, lease_ms=2000)
        actor.register("chat", agent(ask, reserve))
        try:
            while await actor.run_once() is None:
                await asyncio.sleep(0.1)
        except ObjectTurnLostError:
            if (
                await client.actor("langgraph").get("alice", "recall")
            ).status != "cancelled":
                raise


async def demo(engine, gateway, inspect: bool):
    group = f"graph-{uuid4()}"
    urls = engine.nats_url, engine.http_url
    ledger = {}
    lookups = []
    receipt = f"R-{secrets.randbelow(900000) + 100000}"

    async with await Client.connect(*urls, group=group) as client:
        actor = client.actor("langgraph")
        view = DurableObject(
            "langgraph", {"messages": []}, views={"read": lambda c: c.state}
        )
        conversation = client.object(view, "alice")

        if inspect:
            print("Run the inspector from sdks/ts in another terminal:")
            print(
                f"DURABLE_NATS_HTTP_URL={engine.http_url} DURABLE_NATS_URL={engine.nats_url} "
                f"pnpm run inspect:timeline live {group} langgraph alice --transcript",
                flush=True,
            )

        async def run(*, cancel=False):
            process = await asyncio.create_subprocess_exec(
                sys.executable,
                "-m",
                "examples.langgraph.demo",
                "worker",
                *urls,
                group,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
            )
            try:
                while line := await process.stdout.readline():
                    event, *args = json.loads(line)
                    if event == "reserve":
                        (operation,) = args
                        if ledger:
                            raise RuntimeError("Repeated reservation")
                        ledger[operation] = receipt
                        process.kill()
                        await process.wait()
                        print("Reserved A17. Killed worker before the receipt arrived.")
                        return
                    if event == "lookup":
                        (operation,) = args
                        lookups.append(operation)
                        reply = ledger.get(operation)
                    elif event == "model":
                        reply = await gateway.ask(*args)
                        if cancel:
                            if receipt not in reply["content"]:
                                raise RuntimeError("Follow-up lost the conversation")
                            if inspect:
                                await asyncio.to_thread(
                                    input,
                                    "Follow-up running. Press Enter to cancel before delivery. ",
                                )
                            if (await actor.get("alice", "recall")).status != "running":
                                raise RuntimeError("Expected an active LangGraph turn")
                            await actor.cancel("alice", "recall")
                    else:
                        raise RuntimeError("Unexpected worker request")
                    process.stdin.write(json.dumps(reply).encode() + b"\n")
                    await process.stdin.drain()
                if await process.wait():
                    raise RuntimeError("Worker failed")
            finally:
                if process.returncode is None:
                    process.kill()
                    await process.wait()

        await actor.submit("alice", "chat", BOOK, invocation_id="book", max_attempts=2)
        await run()
        await run()
        booked = await actor.get("alice", "book")
        messages = (await conversation.view("read"))["messages"]
        if (
            booked.status != "succeeded"
            or booked.attempt != 2
            or receipt not in booked.result
            or [m["role"] for m in messages]
            != ["user", "assistant", "tool", "assistant"]
            or messages[2]["content"] != receipt
            or messages[3]["content"] != booked.result
            or list(ledger) != lookups
            or len(ledger) != 1
            or gateway.requests != 2
        ):
            raise RuntimeError(
                "Recovery did not match the independent ledger and model counts"
            )
        print(
            f"Attempt {booked.attempt} resumed the graph and found receipt {receipt}."
        )

        await actor.submit("alice", "chat", RECALL, invocation_id="recall")
        await run(cancel=True)
        if (
            (await actor.get("alice", "recall")).status != "cancelled"
            or (await conversation.view("read"))["messages"] != messages
            or gateway.requests != 3
            or len(lookups) != 1
        ):
            raise RuntimeError(
                "Cancellation changed the completed conversation or repeated work"
            )
        print("Cancelled follow-up before delivery. The late answer could not commit.")
        print(
            f"{gateway.requests} model requests, {len(ledger)} reservation, {len(lookups)} lookup."
        )


async def supervise(engine, gateway, inspect):
    async with asyncio.timeout(None if inspect else 330):
        await demo(engine, gateway, inspect)


if __name__ == "__main__":
    if sys.argv[1:2] == ["worker"]:
        asyncio.run(worker(*sys.argv[2:]))
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument(
            "--inspect", action="store_true", help="Pause before cancellation"
        )
        args = parser.parse_args()
        gateway = Gateway()
        with closing(LiveHarness()) as harness:
            if harness.profile != "disposable":
                raise RuntimeError("Use the disposable broker profile for this example")
            asyncio.run(supervise(harness.start(), gateway, args.inspect))
