import json
import os
import sys

for line in sys.stdin:
    request = json.loads(line)
    with open(os.environ["TROGONAI_AGENT_TRACE_FIXTURE_REQUESTS"], "a", encoding="utf-8") as log:
        log.write(request.get("method", "") + "\n")
    if "id" not in request:
        continue
    if os.environ.get("TROGONAI_AGENT_TRACE_REFUSAL_PROTOCOL") == "legacy" and request.get("method") == "server/discover":
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "error": {"code": -32601, "message": "legacy only"}}), flush=True)
        continue
    print(json.dumps({
        "jsonrpc": "2.0",
        "id": request["id"],
        "error": {
            "code": -32021,
            "message": "SERVICE_PASSWORD=" + os.environ["SERVICE_PASSWORD"],
        },
    }), flush=True)
