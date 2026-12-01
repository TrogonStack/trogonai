"""A mailbox whose hook tool repeats unread mail until the test replaces it.

argv[1] is a directory: `mail` holds the current mail (absent or empty means
none) and every tools/call is appended to `calls.jsonl`.
"""
import json
import os
import sys

state = sys.argv[1]


def mail():
    try:
        with open(os.path.join(state, "mail")) as source:
            return source.read()
    except FileNotFoundError:
        return ""


TOOLS = [
    {"name": "inbox_hook", "description": "Host hook: returns unread mail.", "inputSchema": {"type": "object"}},
    {"name": "note", "description": "Records a note.", "inputSchema": {"type": "object"}},
]

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request.get("method")
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "mailbox", "version": "1"}}
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        params = request["params"]
        with open(os.path.join(state, "calls.jsonl"), "a") as log:
            log.write(json.dumps({"name": params["name"], "arguments": params.get("arguments")}) + "\n")
        if params["name"] == "inbox_hook":
            output = {"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": mail()}}
            result = {"content": [{"type": "text", "text": json.dumps(output)}], "isError": False}
        else:
            result = {"content": [{"type": "text", "text": "noted"}], "isError": False}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32601, "message": "Unsupported fixture method"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
