"""A constrained Chat Completions tool exchange for synthetic order A17."""

import json
import os
from urllib.parse import urlsplit

import httpx

from .agent import Message

RESERVE = {
    "type": "function",
    "function": {
        "name": "reserve_order",
        "description": "Reserve the requested order and return its receipt code.",
        "parameters": {
            "type": "object",
            "properties": {"order": {"type": "string", "enum": ["A17"]}},
            "required": ["order"],
            "additionalProperties": False,
        },
    },
}


class Gateway:
    def __init__(self):
        base = os.environ["PI_BASE_URL"].rstrip("/")
        parts = urlsplit(base)
        if (
            parts.scheme != "https"
            or not parts.hostname
            or parts.username is not None
            or parts.query
            or parts.fragment
        ):
            raise ValueError(
                "Use an HTTPS API base without credentials, query or fragment"
            )
        self.endpoint = f"{base}/chat/completions"
        self.model = os.environ["PI_MODEL"]
        self.requests = 0

    async def ask(self, messages: list[Message], planning: bool) -> Message:
        body = {
            "model": self.model,
            "temperature": 0,
            "max_tokens": 2048,
            "messages": messages,
        }
        if planning:
            body["tools"] = [RESERVE]
        async with httpx.AsyncClient(timeout=90) as http:
            self.requests += 1
            response = await http.post(self.endpoint, json=body)
            response.raise_for_status()
        choice = response.json()["choices"][0]
        reply = choice["message"]
        if planning:
            calls = reply.get("tool_calls")
            if not isinstance(calls, list) or len(calls) != 1:
                raise ValueError("The model must call reserve_order exactly once")
            (call,) = calls
            function = call["function"]
            if (
                call["type"] != "function"
                or not isinstance(call["id"], str)
                or not call["id"]
                or function["name"] != "reserve_order"
                or json.loads(function["arguments"]) != {"order": "A17"}
            ):
                raise ValueError("Expected one reservation for order A17")
            return {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {
                        "id": call["id"],
                        "type": "function",
                        "function": {
                            "name": "reserve_order",
                            "arguments": '{"order":"A17"}',
                        },
                    }
                ],
            }
        if (
            choice["finish_reason"] != "stop"
            or not isinstance(reply.get("content"), str)
            or not reply["content"].strip()
        ):
            raise ValueError("Expected a completed answer")
        return {"role": "assistant", "content": reply["content"]}
