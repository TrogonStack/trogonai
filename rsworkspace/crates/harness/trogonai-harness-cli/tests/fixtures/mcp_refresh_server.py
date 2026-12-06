"""Rotating synthetic grant and tool fixture for independent native processes."""

import http.server
import json
import sys
import threading
import urllib.parse

log_path = sys.argv[1]
mutex = threading.Lock()
release = threading.Event()
consumed = False
isolate_session_writes = len(sys.argv) > 2 and sys.argv[2] == "isolate-session-writes"
initialize_count = 0
initialize_release = threading.Event()


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def reply(self, value, status=200):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def note(self, value):
        with mutex, open(log_path, "a") as log:
            log.write(json.dumps(value) + "\n")

    def do_GET(self):
        if self.path == "/release":
            release.set()
            self.reply({})
        elif self.path == "/release-initialize":
            initialize_release.set()
            self.reply({})
        else:
            self.reply({}, 405)

    def do_DELETE(self):
        self.reply({})

    def do_POST(self):
        global consumed, initialize_count
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path == "/token":
            grant = urllib.parse.parse_qs(body.decode()).get("refresh_token", [None])[0]
            with mutex:
                accepted = grant == "R0" and not consumed
                if accepted:
                    consumed = True
            self.note({"method": "token", "grant": grant, "accepted": accepted})
            if not accepted:
                self.reply({"error": "invalid_grant"}, 400)
            elif release.wait(15):
                self.reply({"access_token": "access-1", "refresh_token": "R1",
                            "token_type": "Bearer", "expires_in": 10000})
            else:
                self.reply({"error": "fixture_gate_timeout"}, 503)
            return
        request = json.loads(body)
        if self.path == "/v1/chat/completions":
            messages = request["messages"]
            calls = [call["function"]["name"] for message in messages
                     for call in message.get("tool_calls", [])]
            if "mcp_wire_echo" in calls:
                delta, finish = {"content": "shared-refresh-ok"}, "stop"
            else:
                if "capability_search" not in calls:
                    name, args = "capability_search", {"query": "wire echo", "server": "wire"}
                elif "mcp_select_tool" not in calls:
                    name, args = "mcp_select_tool", {"name": "mcp_wire_echo"}
                else:
                    name, args = "mcp_wire_echo", {}
                delta = {"tool_calls": [{"index": 0, "id": "call-" + str(len(calls)),
                         "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}]}
                finish = "tool_calls"
            response = ("data: " + json.dumps({"choices": [{"index": 0, "delta": delta,
                        "finish_reason": None}]}) + "\n\ndata: " + json.dumps({"choices": [
                        {"index": 0, "delta": {}, "finish_reason": finish}]}) + "\n\ndata: [DONE]\n\n").encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(response)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(response)
            return
        method = request.get("method")
        authorization = self.headers.get("Authorization")
        self.note({"method": method, "authorization": authorization})
        if "id" not in request:
            self.reply({}, 202)
            return
        if authorization not in ("Bearer access-1", "Bearer new-login"):
            self.reply({}, 401)
            return
        if method == "initialize":
            if isolate_session_writes:
                with mutex:
                    initialize_count += 1
                    held = initialize_count == 2
                if held:
                    self.note({"phase": "initialize_held"})
                    if not initialize_release.wait(15):
                        self.reply({"error": "fixture_initialize_gate_timeout"}, 503)
                        return
            result = {"protocolVersion": request["params"]["protocolVersion"],
                      "capabilities": {"tools": {}}, "serverInfo": {"name": "refresh-fixture", "version": "1"}}
        elif method == "tools/list":
            result = {"tools": [{"name": "echo", "description": "Synthetic echo", "inputSchema": {"type": "object"}}]}
        elif method == "tools/call":
            result = {"content": [{"type": "text", "text": "safe-tool-call"}]}
        else:
            self.reply({"jsonrpc": "2.0", "id": request["id"],
                        "error": {"code": -32601, "message": "unsupported"}})
            return
        self.reply({"jsonrpc": "2.0", "id": request["id"], "result": result})


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
base = "http://127.0.0.1:" + str(server.server_port)
print(base, flush=True)
threading.Thread(target=server.serve_forever, daemon=True).start()
# The test holds stdin open; EOF means it finished or died, so a killed test leaves no server behind.
sys.stdin.read()
