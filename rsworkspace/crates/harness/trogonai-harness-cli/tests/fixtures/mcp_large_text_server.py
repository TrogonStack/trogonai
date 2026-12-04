"""A bounded local MCP text result for native storage acceptance."""

import json
import sys


pad_bytes = int(sys.argv[1]) if len(sys.argv) > 1 else 1536 * 1024


for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request.get("method")
    if method == "initialize":
        result = {
            "protocolVersion": request["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "large-text-fixture", "version": "1"},
        }
    elif method == "tools/list":
        result = {"tools": [{
            "name": "large",
            "description": "Return bounded large text for storage acceptance.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
        }]}
    elif method == "tools/call":
        result = {"content": [{
            "type": "text",
            "text": "x" * pad_bytes + "\nMCP_LARGE_TEXT_UNIQUE_TAIL\n",
        }]}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {
            "code": -32601, "message": "Unsupported fixture method",
        }}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
