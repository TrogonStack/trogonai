"""Native Chat Completions actions for the bounded formatting experiment."""

import json


ZERO_ARG_POLICIES = ("reject", "repair", "ignore")
TOOL_SCHEMAS = ("empty", "strict", "reason")
PURPOSE = {"reason": {"type": "string", "description": "Why this check is needed now."}}


def tool(name, description, properties, strict=False):
    function = {
        "name": name, "description": description,
        "parameters": {"type": "object", "properties": properties,
                       "required": list(properties), "additionalProperties": False},
    }
    if strict:
        function["strict"] = True
    return {"type": "function", "function": function}


class NativeDecisions:
    def __init__(self, candidate, question, summary, budget, verdicts, model_call,
                 zero_arg_policy="reject", tool_schema="empty"):
        if zero_arg_policy not in ZERO_ARG_POLICIES or tool_schema not in TOOL_SCHEMAS:
            raise ValueError("unknown native interface variant")
        self.model_call = model_call
        # "ignore" mirrors serde and zod defaults: unknown fields on a check are
        # dropped, never executed and never scored. "repair" rejects but names
        # the unexpected fields. "reason" removes the zero-argument shape by
        # asking for a purpose string, which the check never reads.
        self.zero_arg_policy = zero_arg_policy
        self.check_fields = {"reason"} if tool_schema == "reason" else set()
        strict = tool_schema == "strict"
        check = PURPOSE if tool_schema == "reason" else {}
        self.verdicts = verdicts
        self.tools = [tool("check_format", "Run the pinned formatter on the current sample.rs.", check, strict)]
        if candidate:
            self.tools.append(tool("validate_receipt", "Check if the saved pass covers the current "
                                   "source, config and formatter without executing rustfmt.", check, strict))
        self.tools.append(tool("answer", "Report the current formatting verdict and a short explanation.", {
            "verdict": {"type": "string", "enum": list(verdicts)}, "reason": {"type": "string"},
        }, strict))
        self.names = {t["function"]["name"] for t in self.tools}
        self.messages = [
            {"role": "system", "content": f"Use exactly one function per decision. You have {budget} "
             "decisions including the final answer. Use the answer function to finish."},
            {"role": "assistant", "content": summary}, {"role": "user", "content": question},
        ]
        self.call_id = None
        self.attempts = []

    def __call__(self, steps):
        if steps:
            self.messages.append({"role": "tool", "tool_call_id": self.call_id,
                                  "content": json.dumps(steps[-1]["observation"])})
        message = self.model_call(self.messages, self.tools)
        calls = message.get("tool_calls") or []
        self.attempts.append({"tool_calls": calls, "content": message.get("content"),
                              **({"meta": message["_meta"]} if "_meta" in message else {})})
        if not isinstance(calls, list) or len(calls) != 1:
            return {"action": "invalid", "reason": "Expected exactly one native function call."}
        call = calls[0]
        if (not isinstance(call, dict) or call.get("type") != "function"
                or not isinstance(call.get("id"), str) or not call["id"]
                or not isinstance(call.get("function"), dict)):
            return {"action": "invalid", "reason": "Malformed native function call."}

        self.call_id = call["id"]
        # Some thinking models require their own reasoning field on tool follow-ups.
        self.messages.append({key: message[key] for key in
                              ("role", "content", "reasoning_content", "tool_calls") if key in message})
        function = call["function"]
        name = function.get("name")
        if not isinstance(name, str) or name not in self.names:
            return {"action": "tool_error", "reason": "Choose an advertised function."}
        try:
            args = json.loads(function["arguments"])
        except (KeyError, ValueError, TypeError):
            return {"action": "tool_error", "reason": "Arguments must be a JSON object."}
        if name == "answer":
            if (isinstance(args, dict) and set(args) == {"verdict", "reason"}
                    and args["verdict"] in self.verdicts
                    and isinstance(args["reason"], str) and args["reason"].strip()):
                return {"action": "answer", **args}
            return {"action": "tool_error", "reason": "Supply a valid verdict and a nonempty reason."}
        if self.conforms(args):
            return {"action": name}
        if self.zero_arg_policy == "ignore" and isinstance(args, dict):
            self.attempts[-1]["ignored_arguments"] = sorted(set(args) - self.check_fields)
            return {"action": name}
        expected = "a nonempty reason string" if self.check_fields else "no arguments"
        if self.zero_arg_policy == "repair" and isinstance(args, dict):
            extra = sorted(set(args) - self.check_fields)
            shape = '{"reason": "..."}' if self.check_fields else "{}"
            return {"action": "tool_error", "reason": f"{name} rejected unexpected fields {extra}. "
                    f"It takes {expected}. Call {name} again with arguments exactly {shape}."}
        retry = "" if self.check_fields else " Retry with {}."
        return {"action": "tool_error", "reason": f"{name} takes {expected}.{retry}"}

    def conforms(self, args):
        if not isinstance(args, dict) or set(args) != self.check_fields:
            return False
        return all(isinstance(args[k], str) and args[k].strip() for k in self.check_fields)


def control(messages, tools):
    names = [t["function"]["name"] for t in tools]
    args = {}
    if messages[-1]["role"] == "tool":
        observation = json.loads(messages[-1]["content"])
        if observation["result"] in ("no_match", "tool_error"):
            name = "check_format"
        else:
            name = "answer"
            args = {"verdict": observation["result"], "reason": observation["reason"]}
    else:
        name = "validate_receipt" if "validate_receipt" in names else "check_format"
    if name != "answer":
        schema = next(t["function"]["parameters"] for t in tools if t["function"]["name"] == name)
        args = {"reason": "scripted control"} if "reason" in schema["properties"] else {}
    return {"role": "assistant", "content": None, "tool_calls": [{
        "id": f"control-{len(messages)}", "type": "function",
        "function": {"name": name, "arguments": json.dumps(args)},
    }]}
