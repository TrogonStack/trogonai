"""Two tools for a code-mode crash: `quick` answers at once, `slow` never does.

Every call is appended to the log named by the first argument, so a test can
count how many times each tool was asked for.
"""

import json
import sys


log_path = sys.argv[1]

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": request["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "script-steps-fixture", "version": "1"},
        }
    elif method == "tools/list":
        schema = {"type": "object", "properties": {}, "additionalProperties": False}
        result = {"tools": [
            {"name": "quick", "description": "Answers at once.", "inputSchema": schema},
            {"name": "slow", "description": "Never answers.", "inputSchema": schema},
        ]}
    elif method == "tools/call":
        name = request["params"]["name"]
        with open(log_path, "a") as log:
            log.write(name + "\n")
        if name == "slow":
            continue
        result = {"content": [{"type": "text", "text": "{\"ok\":true}"}]}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {
            "code": -32601, "message": "Unsupported fixture method",
        }}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
