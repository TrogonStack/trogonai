"""Loopback OpenAI Responses fake that records ordered request and response bodies."""

from __future__ import annotations

import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

from privacy import audited_body

LOOPBACK_HOSTS = frozenset({"127.0.0.1", "::1", "localhost"})
RESPONSE_PATHS = frozenset({"/v1/responses", "/responses"})
SERVER_POLL_INTERVAL = 0.02
CREATED_AT = 0
SECRET_KEYS = frozenset(
    {"authorization", "api_key", "api-key", "token", "access_token", "refresh_token"}
)


class RecordingProvider:
    def __init__(
        self,
        *,
        case_id: str,
        script: list,
        log_path: Path,
        host: str = "127.0.0.1",
        model: str | None = None,
        audit: bool = False,
        audit_markers: tuple[str, ...] = (),
    ) -> None:
        if host not in LOOPBACK_HOSTS:
            raise ValueError("recording provider binds loopback only")
        self.case_id = case_id
        self.script = list(script)
        self.log_path = Path(log_path)
        self.host = host
        self.model = model
        self._audit = audit
        self._markers = tuple(audit_markers)
        self._checked = self._blocked = 0
        self._lock = threading.Lock()
        self._recorded_ns: list[int] = []
        self._seq = 0
        self._index = 0
        self._httpd: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self.log_path.write_text("")

    def start(self) -> str:
        if self._httpd is not None:
            raise RuntimeError("recording provider is already running")
        handler = _handler_for(self)
        bind_host = "127.0.0.1" if self.host == "localhost" else self.host
        self._httpd = ThreadingHTTPServer((bind_host, 0), handler)
        self._thread = threading.Thread(
            target=self._httpd.serve_forever,
            kwargs={"poll_interval": SERVER_POLL_INTERVAL},
            daemon=True,
        )
        self._thread.start()
        port = self._httpd.server_address[1]
        display_host = "[::1]" if bind_host == "::1" else bind_host
        return f"http://{display_host}:{port}"

    def stop(self) -> None:
        if self._httpd is None:
            return
        self._httpd.shutdown()
        self._httpd.server_close()
        if self._thread is not None:
            self._thread.join(timeout=2)
        self._httpd = None
        self._thread = None

    def reset(self, *, case_id: str | None = None, script: list | None = None) -> None:
        with self._lock:
            if case_id is not None:
                self.case_id = case_id
            if script is not None:
                self.script = list(script)
            self._checked = self._blocked = 0
            self._recorded_ns.clear()
            self._seq = 0
            self._index = 0
            self.log_path.write_text("")

    def exchange_elapsed_ns(self) -> list[int]:
        """Bounds from handing out a reply to receiving the next request."""
        with self._lock:
            return [
                self._recorded_ns[i] - self._recorded_ns[i - 1]
                for i in range(2, len(self._recorded_ns), 2)
            ]

    def audit_counts(self) -> dict[str, int]:
        with self._lock:
            return {"checked": self._checked, "blocked": self._blocked}

    def events(self) -> list[dict[str, Any]]:
        if not self.log_path.exists():
            return []
        return [
            json.loads(line) for line in self.log_path.read_text().splitlines() if line
        ]

    def handle(self, method: str, path: str, raw_body: bytes) -> tuple[int, str, bytes]:
        with self._lock:
            return self._handle_locked(method, path, raw_body)

    def _handle_locked(
        self, method: str, path: str, raw_body: bytes
    ) -> tuple[int, str, bytes]:
        route = path if self._audit else urlparse(path).path
        if method == "GET" and route == "/v1/models" and self.model and not raw_body:
            return (
                200,
                "application/json",
                _json_bytes(
                    {"object": "list", "data": [{"id": self.model, "object": "model"}]}
                ),
            )
        if self._audit:
            self._checked += 1
            try:
                if self._blocked or method != "POST" or route not in RESPONSE_PATHS:
                    raise ValueError("request withheld")
                body = audited_body(raw_body, (*self._markers, self.case_id))
            except (TypeError, ValueError, RecursionError):
                self._blocked += 1
                return (
                    400,
                    "application/json",
                    _json_bytes({"error": {"message": "request withheld by audit"}}),
                )
        else:
            if method != "POST":
                return self._fail(
                    route, None, 405, "method_not_allowed", "POST required"
                )
            if route not in RESPONSE_PATHS:
                return self._fail(route, None, 404, "not_found", "unknown path")
            try:
                body = json.loads(raw_body.decode() or "null")
            except (UnicodeDecodeError, json.JSONDecodeError):
                return self._fail(
                    route, None, 400, "invalid_json", "request body is not JSON"
                )
            if not isinstance(body, dict):
                return self._fail(
                    route,
                    body,
                    400,
                    "invalid_request",
                    "request body must be an object",
                )

        recorded_body = _redact(body)
        self._record("request", {"path": route, "body": recorded_body})
        stream = bool(body.get("stream"))
        if self._index >= len(self.script):
            payload = {
                "error": {
                    "code": "script_exhausted",
                    "message": "no scripted reply remains",
                }
            }
            self._record("response", {"status": 409, "stream": stream, "body": payload})
            return 409, "application/json", _json_bytes(payload)

        reply = dict(self.script[self._index])
        index = self._index
        self._index += 1
        reply_type = str(reply.get("type") or "message")
        match reply_type:
            case "error" | "http_error":
                status = int(reply.get("status") or 500)
                payload = {
                    "error": {
                        "code": str(reply.get("code") or "server_error"),
                        "message": str(
                            reply.get("message") or "synthetic provider failure"
                        ),
                        "type": str(reply.get("error_type") or "server_error"),
                    }
                }
                if stream and reply_type != "http_error":
                    events = _failed_stream_events(index, payload)
                    self._record(
                        "response",
                        {
                            "status": 200,
                            "stream": True,
                            "body": payload,
                            "events": events,
                        },
                    )
                    return 200, "text/event-stream", _sse_bytes(events)
                self._record(
                    "response", {"status": status, "stream": False, "body": payload}
                )
                return status, "application/json", _json_bytes(payload)
            case "function_call" | "function_calls" | "message" | "empty" | "cutoff":
                response_body = _completed_response(
                    index, reply, str(body.get("model") or "synthetic-fidelity")
                )
                if stream:
                    events = _stream_events(response_body)
                    self._record(
                        "response",
                        {
                            "status": 200,
                            "stream": True,
                            "body": response_body,
                            "events": events,
                        },
                    )
                    return 200, "text/event-stream", _sse_bytes(events)
                self._record(
                    "response", {"status": 200, "stream": False, "body": response_body}
                )
                return 200, "application/json", _json_bytes(response_body)
            case _:
                payload = {
                    "error": {
                        "code": "invalid_script",
                        "message": f"unsupported reply type: {reply_type}",
                    }
                }
                self._record(
                    "response", {"status": 500, "stream": stream, "body": payload}
                )
                return 500, "application/json", _json_bytes(payload)

    def _fail(
        self,
        route: str,
        body: Any,
        status: int,
        code: str,
        message: str,
    ) -> tuple[int, str, bytes]:
        payload = {"error": {"code": code, "message": message}}
        self._record("request", {"path": route, "body": _redact(body)})
        self._record("response", {"status": status, "stream": False, "body": payload})
        return status, "application/json", _json_bytes(payload)

    def _record(self, kind: str, payload: dict[str, Any]) -> None:
        self._recorded_ns.append(time.monotonic_ns())
        event = {
            "case_id": self.case_id,
            "seq": self._seq,
            "kind": kind,
            "payload": payload,
        }
        self._seq += 1
        with self.log_path.open("a", encoding="utf-8") as handle:
            handle.write(
                json.dumps(event, separators=(",", ":"), sort_keys=True) + "\n"
            )


def _handler_for(provider: RecordingProvider) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            return None

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length") or 0)
            raw = self.rfile.read(length) if length else b""
            status, content_type, body = provider.handle("POST", self.path, raw)
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:
            status, content_type, body = provider.handle("GET", self.path, b"")
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    return Handler


def _completed_response(
    index: int, reply: dict[str, Any], model: str
) -> dict[str, Any]:
    kind = reply.get("type")
    if kind == "function_calls":
        output = [
            _output_item(f"{index}_{n}", call) for n, call in enumerate(reply["calls"])
        ]
    elif kind == "empty":
        output = []
    elif kind == "cutoff":
        output = [_output_item(index, {"type": "message", "text": reply["text"]})]
        output[0]["status"] = "incomplete"
    else:
        output = [_output_item(index, reply)]
        if kind == "function_call" and "prefix" in reply:
            output.insert(
                0, _output_item(index, {"type": "message", "text": reply["prefix"]})
            )
    tokens = int(reply.get("input_tokens", 8))
    return {
        "id": f"resp_{index}",
        "object": "response",
        "created_at": CREATED_AT,
        "status": "incomplete" if kind == "cutoff" else "completed",
        "model": model,
        "output": output,
        "usage": {
            "input_tokens": tokens,
            "output_tokens": 2,
            "total_tokens": tokens + 2,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens_details": {"reasoning_tokens": 0},
        },
        "error": None,
        "incomplete_details": {"reason": "max_output_tokens"}
        if kind == "cutoff"
        else None,
    }


def _output_item(index: int | str, reply: dict[str, Any]) -> dict[str, Any]:
    reply_type = str(reply.get("type") or "message")
    match reply_type:
        case "function_call":
            arguments = reply.get("arguments") or {}
            if not isinstance(arguments, str):
                arguments = json.dumps(arguments, separators=(",", ":"), sort_keys=True)
            return {
                "type": "function_call",
                "id": f"fc_{index}",
                "call_id": f"call_{index}",
                "name": str(reply.get("name") or "bash"),
                "arguments": arguments,
                "status": "completed",
            }
        case "message":
            text = str(reply.get("text") or "")
            return {
                "type": "message",
                "id": f"msg_{index}",
                "role": "assistant",
                "status": "completed",
                "content": [{"type": "output_text", "text": text, "annotations": []}],
            }
        case _:
            raise ValueError(f"unsupported reply type: {reply_type}")


def _stream_events(response: dict[str, Any]) -> list[dict[str, Any]]:
    events: list[dict[str, Any]] = []
    sequence = 0

    def emit(payload: dict[str, Any]) -> None:
        nonlocal sequence
        events.append({**payload, "sequence_number": sequence})
        sequence += 1

    created = {**response, "status": "in_progress", "output": [], "usage": None}
    emit({"type": "response.created", "response": created})
    emit({"type": "response.in_progress", "response": created})
    for index, item in enumerate(response["output"]):
        added = dict(item)
        added["status"] = "in_progress"
        if added.get("type") == "function_call":
            added["arguments"] = ""
        if added.get("type") == "message":
            added["content"] = []
        emit(
            {"type": "response.output_item.added", "output_index": index, "item": added}
        )
        if item.get("type") == "function_call":
            emit(
                {
                    "type": "response.function_call_arguments.delta",
                    "output_index": index,
                    "item_id": item["id"],
                    "delta": item["arguments"],
                }
            )
            emit(
                {
                    "type": "response.function_call_arguments.done",
                    "output_index": index,
                    "item_id": item["id"],
                    "arguments": item["arguments"],
                }
            )
        if item.get("type") == "message":
            text = item["content"][0]["text"]
            emit(
                {
                    "type": "response.output_text.delta",
                    "output_index": index,
                    "item_id": item["id"],
                    "content_index": 0,
                    "delta": text,
                }
            )
        emit({"type": "response.output_item.done", "output_index": index, "item": item})
    emit({"type": "response." + response["status"], "response": response})
    return events


def _failed_stream_events(index: int, payload: dict[str, Any]) -> list[dict[str, Any]]:
    response = {
        "id": f"resp_{index}",
        "object": "response",
        "created_at": CREATED_AT,
        "status": "failed",
        "output": [],
        "error": payload["error"],
        "usage": None,
    }
    return [
        {
            "type": "response.created",
            "sequence_number": 0,
            "response": {**response, "status": "in_progress", "error": None},
        },
        {"type": "response.failed", "sequence_number": 1, "response": response},
    ]


def _sse_bytes(events: list[dict[str, Any]]) -> bytes:
    chunks = [
        f"event: {event['type']}\ndata: {json.dumps(event, separators=(',', ':'), sort_keys=True)}\n\n"
        for event in events
    ]
    return "".join(chunks).encode()


def _redact(value: Any) -> Any:
    if isinstance(value, dict):
        redacted = {}
        for key, item in value.items():
            if str(key).lower() in SECRET_KEYS:
                redacted[key] = "[redacted]"
            else:
                redacted[key] = _redact(item)
        return redacted
    if isinstance(value, list):
        return [_redact(item) for item in value]
    return value


def _json_bytes(payload: dict[str, Any]) -> bytes:
    return json.dumps(payload, separators=(",", ":"), sort_keys=True).encode()
