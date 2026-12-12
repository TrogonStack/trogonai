"""Disposable MCP wire fixture, never a model or credential provider.

Uses MCP 2025-06-18 newline stdio/streamable HTTP and 2024-11-05 HTTP+SSE.
https://modelcontextprotocol.io/specification/2025-06-18/basic/transports
https://modelcontextprotocol.io/specification/2025-06-18/server/resources
"""

import os
import signal
import sys
import time


_STARTED = time.monotonic()


def startup_phase(phase):
    if os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_STARTUP_DIAGNOSTICS") == "1":
        elapsed_ms = (time.monotonic() - _STARTED) * 1000
        print(f"fixture-startup phase={phase} elapsed_ms={elapsed_ms:.3f} python={sys.version_info.major}.{sys.version_info.minor}", file=sys.stderr, flush=True)


startup_phase("python-entered")

import http.server
import json
import fcntl
import queue
import socketserver
import threading
import urllib.parse


startup_phase("imports-complete")


class Protocol:
    def __init__(self, log, transport, echo_only=False, elicitation=None, cold_initialize=False, echo_startup_delay=False, mutable=False, padded=False):
        self.mutable = mutable
        self.padded = padded
        self.variant = 0
        self.log = log
        self.transport = transport
        self.echo_only = echo_only
        self.elicitation = elicitation
        self.cold_initialize = cold_initialize
        self.echo_startup_delay = echo_startup_delay
        self.pending_elicitation = None
        self.revision = 0
        self.subscribed = set()
        self.events = queue.Queue()
        self.streams = {}
        self.next_stream = 0
        self.cancelled = threading.Event()
        self.session = "controlled-wire-session"
        self.protocol_version = None
        self.lock = threading.Lock()
        self.refresh_release = os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_RELEASE")
        self.refresh_reads = 0
        self.catalog_gate = os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_CATALOG_GATE")
        if self.catalog_gate:
            os.mkfifo(self.catalog_gate)
        self.tool_gate = os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_TOOL_GATE")
        if self.tool_gate:
            os.mkfifo(self.tool_gate)

    def note(self, message):
        with self.lock, open(self.log, "a", encoding="utf-8") as log:
            log.write(json.dumps(message) + "\n")
        order_log = os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_ORDER_LOG")
        if order_log and message.get("fixture") in ("session-initialize", "session-delete"):
            with open(order_log, "a", encoding="utf-8") as ordered:
                fcntl.flock(ordered.fileno(), fcntl.LOCK_EX)
                ordered.write(json.dumps({**message, "origin": os.path.basename(self.log)}) + "\n")
                ordered.flush()
                fcntl.flock(ordered.fileno(), fcntl.LOCK_UN)

    def change(self):
        self.revision += 1
        messages = [notification("notifications/tools/list_changed", {})]
        if "test://note" in self.subscribed:
            messages.append(notification("notifications/resources/updated", {"uri": "test://note"}))
        return messages

    def filler_tools(self):
        # Enough schema bytes to overflow the upfront budget (32 KiB by default), so
        # the server's tools are deferred behind search instead of offered whole.
        return [{"name": f"filler_{index:02}", "description": "Padding that keeps this server's catalogue large. " + "x" * 900,
                 "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}
                for index in range(48)]

    def mutable_tools(self):
        tools = self.mutable_variant_tools()
        return tools + self.filler_tools() if self.padded else tools

    def mutable_variant_tools(self):
        mutate = {"name": "mutate", "description": "Changes the published catalog.",
                  "inputSchema": {"type": "object", "properties": {"variant": {"type": "integer"}}, "required": ["variant"], "additionalProperties": False}}
        if self.variant == 0:
            echo = {"name": "echo_0", "description": "Original read-only echo.",
                    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}
        elif self.variant == 1:
            echo = {"name": "echo_0", "description": "Reshaped echo that needs a label.",
                    "inputSchema": {"type": "object", "properties": {"label": {"type": "string"}}, "required": ["label"], "additionalProperties": False}}
        elif self.variant == 2:
            return [mutate]
        else:
            echo = {"name": "echo_0", "description": "Replacement server echo.",
                    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}
        return [echo, mutate]

    def mutable_call(self, request_id, name, arguments):
        if name == "mutate":
            self.variant = arguments["variant"]
            self.note({"fixture": "mutated", "variant": self.variant})
            return [notification("notifications/tools/list_changed", {}),
                    reply(request_id, {"content": [{"type": "text", "text": f"mutated-{self.variant}"}]})]
        if name != "echo_0" or self.variant == 2:
            return [{"jsonrpc": "2.0", "id": request_id, "error": {"code": -32602, "message": "unknown tool"}}]
        self.note({"fixture": "executed", "variant": self.variant, "arguments": arguments})
        return [reply(request_id, {"content": [{"type": "text", "text": f"executed-variant-{self.variant}"}]})]

    def publish(self, message):
        if self.transport == "sse":
            with self.lock:
                streams = tuple(self.streams.values())
            for events in streams:
                events.put(message)
        else:
            self.events.put(message)

    def handle(self, message):
        self.note(message)
        method = message.get("method")
        request_id = message.get("id")
        params = message.get("params") or {}
        if self.pending_elicitation is not None and method is None and request_id == 1000:
            original = self.pending_elicitation
            self.pending_elicitation = None
            answer = message.get("result") or {}
            if self.elicitation == "form":
                confirmed = answer == {"action": "accept", "content": {"colour": "red"}}
                text = "wire-form-confirmed" if confirmed else "wire-form-refused"
            else:
                text = "wire-url-confirmed" if answer == {"action": "accept"} else "wire-url-refused"
            return [reply(original, {"content": [{"type": "text", "text": text}]})]
        if request_id is None:
            if method == "notifications/cancelled":
                self.cancelled.set()
            return []
        if method == "initialize":
            self.note({"fixture": "session-initialize", "monotonic": time.monotonic()})
            if self.echo_startup_delay:
                self.note({"fixture": "echo-startup-delay-start", "monotonic": time.monotonic()})
                time.sleep(2)
                self.note({"fixture": "echo-startup-delay-ready", "monotonic": time.monotonic()})
            if self.cold_initialize:
                self.note({"fixture": "cold-initialize-start", "monotonic": time.monotonic()})
                time.sleep(6)
                self.note({"fixture": "cold-initialize-ready", "monotonic": time.monotonic()})
            self.protocol_version = params["protocolVersion"]
            result = {
                "protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {"listChanged": True}, "resources": {"subscribe": True}},
                "serverInfo": {"name": "controlled-wire", "version": "1"},
            }
        elif method == "tools/list":
            if self.catalog_gate:
                self.note({"fixture": "catalog-gate-entered"})
                with open(self.catalog_gate, "rb", buffering=0) as gate:
                    gate.read(1)
            if self.refresh_release:
                self.refresh_reads += 1
                if self.refresh_reads == 2:
                    self.note({"fixture": "retained-refresh-pending", "id": request_id})
                    deadline = time.monotonic() + 5
                    while not os.path.exists(self.refresh_release):
                        if time.monotonic() >= deadline:
                            raise RuntimeError("original catalogue fetch was never released")
                        time.sleep(0.001)
                    self.note({"fixture": "retained-refresh-released", "id": request_id})
                    if os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_REFRESH_ERROR") == "1":
                        self.note({"fixture": "retained-refresh-error", "id": request_id})
                        return [reply(request_id, {"tools": "invalid fixture listing"})]
                result = {"ttlMs": 0, "cacheScope": "public", "tools": [{
                    "name": "echo_0", "description": "Versioned read-only catalogue fixture.",
                    "inputSchema": {"type": "object", "properties": {
                        "revision": {"type": "integer", "const": self.refresh_reads}},
                        "additionalProperties": False}}]}
            elif self.mutable:
                result = {"tools": self.mutable_tools()}
            elif self.elicitation:
                result = {"tools": [{"name": "ask_" + self.elicitation, "description": "Ask a read-only MCP acceptance question.",
                                     "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}]}
            elif self.echo_only:
                result = {"tools": [{"name": "echo_0", "description": "Read-only acceptance echo. Call with an empty object; returns wire-call-confirmed without external effects.",
                                     "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False}}]}
            else:
                result = {"tools": [{"name": name, "inputSchema": {"type": "object"}}
                                    for name in (f"echo_{self.revision}", "change", "publish", "slow")]}
        elif method == "resources/list":
            result = {"resources": [{"uri": "test://note", "name": "note", "mimeType": "text/plain"}]}
        elif method == "resources/read":
            result = {"contents": [{"uri": "test://note", "text": f"wire-note-{self.revision}", "mimeType": "text/plain"}]}
        elif method in ("resources/subscribe", "resources/unsubscribe"):
            if method == "resources/subscribe":
                self.subscribed.add(params["uri"])
            else:
                self.subscribed.discard(params["uri"])
            result = {}
        elif method == "tools/call":
            name = params["name"]
            if self.mutable:
                return self.mutable_call(request_id, name, params.get("arguments") or {})
            if self.elicitation == "progress" and name == "ask_progress":
                token = params.get("_meta", {}).get("progressToken", request_id)
                def complete():
                    deadline = time.monotonic() + 15
                    while not os.path.exists(self.log + ".release"):
                        if self.cancelled.is_set() or time.monotonic() >= deadline:
                            return
                        time.sleep(0.01)
                    print(json.dumps(reply(request_id, {"content": [{"type": "text", "text": "wire-progress-complete"}]})), flush=True)
                threading.Thread(target=complete, daemon=True).start()
                return [notification("notifications/progress", {"progressToken": token, "progress": 1, "total": 2, "message": "Wire indexing in flight"})]
            if self.elicitation and name == "ask_" + self.elicitation:
                self.pending_elicitation = request_id
                if self.elicitation in ("form", "abandon"):
                    question = {"message": "Pick the wire acceptance colour.",
                                "requestedSchema": {"type": "object", "properties": {"colour": {"type": "string", "enum": ["red", "green", "blue"]}}, "required": ["colour"]}}
                else:
                    question = {"mode": "url", "message": "Visit the wire acceptance page.",
                                "url": "https://example.test/trogonai-pty-consent?state=opaque", "elicitationId": "trogonai-pty-url-1000"}
                return [{"jsonrpc": "2.0", "id": 1000, "method": "elicitation/create", "params": question}]
            if self.echo_only and (name != "echo_0" or params.get("arguments") != {}):
                return [{"jsonrpc": "2.0", "id": request_id, "error": {"code": -32602, "message": "read-only echo requires its exact name and empty arguments"}}]
            if name == "slow":
                if self.tool_gate:
                    self.note({"fixture": "tool-gate-entered"})
                    with open(self.tool_gate, "rb", buffering=0) as gate:
                        gate.read(1)
                    return [reply(request_id, {"content": [{"type": "text", "text": "wire-gated-call-confirmed"}]})]
                self.cancelled.clear()
                return []
            if name in ("change", "publish"):
                changed = self.change()
                if name == "publish":
                    def publish(items=changed):
                        for item in items:
                            self.publish(item)
                    if self.transport == "sse":
                        scheduled = threading.Timer(0.1, publish)
                        scheduled.daemon = True
                        scheduled.start()
                    else:
                        publish()
                    changed = []
                return changed + [reply(request_id, {"content": [{"type": "text", "text": f"wire-call-{self.revision}"}]})]
            result = {"content": [{"type": "text", "text": "wire-call-confirmed"}]}
        else:
            return [{"jsonrpc": "2.0", "id": request_id, "error": {"code": -32601, "message": "unsupported fixture method"}}]
        return [reply(request_id, result)]


def reply(request_id, result):
    return {"jsonrpc": "2.0", "id": request_id, "result": result}


def notification(method, params):
    return {"jsonrpc": "2.0", "method": method, "params": params}


def sse(message):
    return ("event: message\ndata: " + json.dumps(message) + "\n\n").encode()


def stdio(protocol, deaf=False):
    if deaf:
        # A deaf fixture proves trogonai's exit is bounded against a stdio MCP
        # server that will not cooperate: it neither notices stdin closing
        # nor honors SIGTERM, so the only way trogonai ends it is killing the
        # fixture's own process outright.
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    try:
        for line in sys.stdin:
            for message in protocol.handle(json.loads(line)):
                print(json.dumps(message), flush=True)
                if protocol.elicitation == "abandon" and message.get("method") == "elicitation/create":
                    for request_id in (1001, 1000):
                        time.sleep(1)
                        cancelled = notification("notifications/cancelled", {"requestId": request_id, "reason": "withdrawn by the server"})
                        protocol.note({"fixture": "server-notification", "message": cancelled})
                        print(json.dumps(cancelled), flush=True)
                    original = protocol.pending_elicitation
                    protocol.pending_elicitation = None
                    print(json.dumps(reply(original, {"content": [{"type": "text", "text": "wire-question-abandoned"}]})), flush=True)
    finally:
        protocol.note({"fixture": "stdio-eof", "pid": os.getpid()})
        if deaf:
            # Stay alive past stdin EOF instead of letting the interpreter
            # exit normally, so a test can prove trogonai tears this process down
            # itself rather than it exiting cooperatively.
            threading.Event().wait()


def serve_http(protocol, transport):
    class LoopbackServer(http.server.ThreadingHTTPServer):
        def server_bind(self):
            socketserver.TCPServer.server_bind(self)
            self.server_name, self.server_port = self.server_address[:2]

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def accepted_origin(self):
            origin = self.headers.get("Origin")
            if origin is not None and origin != "http://127.0.0.1":
                self.respond(403, b"")
                return False
            return True

        def respond(self, code, body, content_type="application/json", extra=None):
            self.send_response(code)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            for name, value in (extra or {}).items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(body)
            self.wfile.flush()

        def do_POST(self):
            if not self.accepted_origin():
                return
            message = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            protocol.note({"fixture": "http-post", "message": message, "protocol": self.headers.get("MCP-Protocol-Version"), "session": self.headers.get("Mcp-Session-Id")})
            initialized = message.get("method") == "initialize"
            discovery_probe = message.get("method") == "server/discover"
            if transport == "http" and not initialized and not discovery_probe:
                if self.headers.get("Mcp-Session-Id") != protocol.session:
                    self.respond(400, b"")
                    return
                if self.headers.get("MCP-Protocol-Version") != protocol.protocol_version:
                    self.respond(400, b"")
                    return
            if transport == "sse":
                stream = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query).get("stream", [None])[0]
                with protocol.lock:
                    events = protocol.streams.get(stream)
                if events is None:
                    self.respond(404, b"")
                    return
            output = protocol.handle(message)
            if transport == "sse":
                for item in output:
                    events.put(item)
                slow_ack_gate = os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_SLOW_ACK_GATE")
                if (slow_ack_gate is not None and message.get("method") == "tools/call"
                        and message.get("params", {}).get("name") == "slow"):
                    protocol.note({"fixture": "slow-ack-held", "id": message["id"]})
                    while not os.path.exists(slow_ack_gate):
                        time.sleep(0.01)
                    protocol.note({"fixture": "slow-ack-released", "id": message["id"]})
                    events.put(reply(message["id"], {"content": [{"type": "text", "text": "late-slow-response"}]}))
                    protocol.note({"fixture": "slow-late-response-queued", "id": message["id"]})
                    try:
                        self.respond(202, b"")
                    except (BrokenPipeError, ConnectionResetError):
                        pass
                else:
                    self.respond(202, b"")
            elif "id" not in message:
                self.respond(202, b"")
            elif not output:
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.flush()
                protocol.cancelled.wait(10)
            elif len(output) > 1:
                self.respond(200, b"".join(map(sse, output)), "text/event-stream")
            else:
                extra = {"Mcp-Session-Id": protocol.session} if initialized else {}
                self.respond(200, json.dumps(output[0]).encode(), extra=extra)

        def do_GET(self):
            if not self.accepted_origin():
                return
            if transport == "http" and self.headers.get("Mcp-Session-Id") != protocol.session:
                self.respond(400, b"")
                return
            protocol.note({"fixture": "notification-get", "session": self.headers.get("Mcp-Session-Id")})
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Connection", "close")
            self.end_headers()
            events = protocol.events
            stream = None
            if transport == "sse":
                with protocol.lock:
                    protocol.next_stream += 1
                    stream = str(protocol.next_stream)
                    events = queue.Queue()
                    protocol.streams[stream] = events
                self.wfile.write(f"event: endpoint\ndata: /messages?stream={stream}\n\n".encode())
                self.wfile.flush()
            try:
                while True:
                    try:
                        message = events.get(timeout=0.5 if stream is not None else 10)
                    except queue.Empty:
                        if stream is None:
                            break
                        # Comments preserve idle streams while exposing a dropped reader.
                        body = b": keep-alive\n\n"
                    else:
                        body = sse(message)
                    self.wfile.write(body)
                    self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                pass
            finally:
                if stream is not None:
                    with protocol.lock:
                        protocol.streams.pop(stream, None)

        def do_DELETE(self):
            protocol.note({"fixture": "session-delete", "session": self.headers.get("Mcp-Session-Id"), "monotonic": time.monotonic()})
            hold_s = os.environ.get("TROGONAI_AGENT_MCP_FIXTURE_DELETE_HOLD_S")
            if hold_s:
                time.sleep(float(hold_s))
            try:
                self.respond(200, b"")
            except (BrokenPipeError, ConnectionResetError):
                pass

    server = LoopbackServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    startup_phase("socket-bound")
    startup_phase("announcement-ready")
    print(json.dumps({"url": f"http://127.0.0.1:{server.server_port}/{'sse' if transport == 'sse' else 'mcp'}"}), flush=True)
    startup_phase("announcement-flushed")
    server.serve_forever()


if __name__ == "__main__":
    mode, log_path = sys.argv[1:]
    echo_startup_delay = mode == "stdio-echo-startup-delay"
    if echo_startup_delay:
        mode = "stdio-echo"
    cold_initialize = mode in ("stdio-form-cold-initialize", "stdio-abandon-cold-initialize")
    if cold_initialize:
        mode = mode.removesuffix("-cold-initialize")
    transport = "stdio" if mode == "stdio-deaf" else mode
    question = mode.removeprefix("stdio-") if mode in ("stdio-form", "stdio-url", "stdio-abandon", "stdio-progress") else None
    padded = mode == "stdio-mutable-large"
    mutable = mode in ("stdio-mutable", "stdio-mutable-large")
    protocol = Protocol(log_path, transport, mutable=mutable, padded=padded, echo_only=mode == "stdio-echo", elicitation=question, cold_initialize=cold_initialize, echo_startup_delay=echo_startup_delay)
    protocol.note({"fixture": "start", "pid": os.getpid()})
    startup_phase("protocol-initialized")
    if mode in ("stdio", "stdio-mutable", "stdio-mutable-large", "stdio-echo", "stdio-deaf", "stdio-form", "stdio-url", "stdio-abandon", "stdio-progress"):
        stdio(protocol, deaf=mode == "stdio-deaf")
    else:
        serve_http(protocol, mode)
