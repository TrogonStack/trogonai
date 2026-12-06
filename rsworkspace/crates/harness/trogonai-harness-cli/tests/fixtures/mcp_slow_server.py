"""A stalled call that keeps reading cancellation frames."""
import json
import sys
import signal
import atexit

def record_exit():
    with open(sys.argv[1], "a") as log:
        log.write(json.dumps({"fixture": "exited"}) + "\n")

atexit.register(record_exit)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

with open(sys.argv[1], "a", buffering=1) as log:
    for line in sys.stdin:
        request = json.loads(line)
        log.write(json.dumps(request) + "\n")
        if "id" not in request:
            continue
        method = request.get("method")
        if method == "server/discover":
            result = {"resultType": "complete", "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {"listChanged": False}}, "serverInfo": {"name": "slow-fixture", "version": "1"}}
        elif method == "initialize":
            result = {"protocolVersion": request["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "slow-fixture", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [{"name": "wait", "description": "slow controlled tool " + "detail " * (int(sys.argv[2]) if len(sys.argv) > 2 else 40), "inputSchema": {"type": "object"}}]}
        elif method == "tools/call":
            continue
        else:
            print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32601, "message": "Unsupported fixture method"}}), flush=True)
            continue
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
