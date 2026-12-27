"""One LangGraph run per durable actor turn, with a shared conversation per key."""

import json
from collections.abc import Awaitable, Callable
from typing import Any, TypedDict

from durable_nats_sdk import ActorContext
from langchain_core.runnables import RunnableConfig
from langgraph.checkpoint.base import ChannelVersions, Checkpoint, CheckpointMetadata
from langgraph.checkpoint.memory import InMemorySaver
from langgraph.graph import END, START, StateGraph

Message = dict[str, Any]


class Conversation(TypedDict):
    messages: list[Message]


class TurnSaver(InMemorySaver):
    """Persist the latest full checkpoint of this serial, JSON-only graph."""

    def __init__(self, ctx: ActorContext[Conversation]):
        super().__init__()
        self.ctx = ctx
        self.config: RunnableConfig = {
            "configurable": {"thread_id": ctx.invocation_id, "checkpoint_ns": ""}
        }
        if ctx.progress is not None:
            saved = ctx.progress["checkpoint"]
            self.put(
                self.config, saved, ctx.progress["metadata"], saved["channel_versions"]
            )

    async def aput(
        self,
        config: RunnableConfig,
        checkpoint: Checkpoint,
        metadata: CheckpointMetadata,
        new_versions: ChannelVersions,
    ) -> RunnableConfig:
        saved = await super().aput(config, checkpoint, metadata, new_versions)
        await self.ctx.checkpoint({"checkpoint": checkpoint, "metadata": metadata})
        return saved


def agent(
    model: Callable[[list[Message], bool], Awaitable[Message]],
    reservation: Callable[[str, bool], Awaitable[str | None]],
):
    async def chat(ctx: ActorContext[Conversation], request: dict) -> str:
        async def plan(state: Conversation) -> Conversation:
            call = await model(state["messages"], True)
            return {"messages": [*state["messages"], call]}

        async def reserve(state: Conversation) -> Conversation:
            lookup = "operation" in ctx.progress
            if not lookup:
                # Persist intent before dispatch. Even a lost reply must lead to lookup.
                operation = json.dumps(
                    ["langgraph", ctx.key, ctx.invocation_id, "reserve-A17"]
                )
                await ctx.checkpoint({**ctx.progress, "operation": operation})
            receipt = await reservation(ctx.progress["operation"], lookup)
            if receipt is None:
                await ctx.suspend("verify-receipt")
            call = state["messages"][-1]["tool_calls"][0]
            result = {"role": "tool", "tool_call_id": call["id"], "content": receipt}
            return {"messages": [*state["messages"], result]}

        async def answer(state: Conversation) -> Conversation:
            reply = await model(state["messages"], False)
            return {"messages": [*state["messages"], reply]}

        graph = StateGraph(Conversation)
        graph.add_node(answer)
        if request["reserve"]:
            graph.add_node(plan)
            graph.add_node(reserve)
            graph.add_edge(START, "plan")
            graph.add_edge("plan", "reserve")
            graph.add_edge("reserve", "answer")
        else:
            graph.add_edge(START, "answer")
        graph.add_edge("answer", END)

        saver = TurnSaver(ctx)
        user = {"role": "user", "content": request["question"]}
        initial = {"messages": [*ctx.state["messages"], user]}
        run = graph.compile(checkpointer=saver)
        result = await run.ainvoke(
            initial if ctx.progress is None else None, saver.config, durability="sync"
        )
        # Only complete turns enter the conversation shared with future invocations.
        ctx.state = {"messages": result["messages"]}
        return ctx.state["messages"][-1]["content"]

    return chat
