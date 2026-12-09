"""A deterministic OpenAI-compatible upstream for fixture checks and smoke.

The first agent request gets a tool call. The next request that carries a
``tool`` message gets the final answer. Requests are recorded so a test can
assert that the agent really sent the tool result back to the model.
"""

from __future__ import annotations

import json
import ssl
import threading
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Self


@dataclass
class RecordedRequest:
    path: str
    headers: dict[str, str]
    body: dict[str, Any]


@dataclass
class ScriptedUpstream:
    tool_name: str = "write_file"
    tool_arguments: dict[str, Any] = field(
        default_factory=lambda: {"path": "answer.txt", "content": "harbor-smoke-ok"}
    )
    final_text: str = "Done."
    host: str = "127.0.0.1"
    port: int = 0
    tls_cert: str | None = None
    tls_key: str | None = None
    requests: list[RecordedRequest] = field(default_factory=list)
    _server: ThreadingHTTPServer | None = None
    _thread: threading.Thread | None = None

    @property
    def base_url(self) -> str:
        assert self._server is not None
        scheme = "https" if self.tls_cert else "http"
        return f"{scheme}://{self.host}:{self.port}/v1"

    def start(self) -> str:
        upstream = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:
                return

            def _reply(self, payload: dict[str, Any], status: int = 200) -> None:
                body = json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def _reply_stream(self, chunks: list[dict[str, Any]]) -> None:
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "close")
                self.end_headers()
                for chunk in chunks:
                    self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()
                self.close_connection = True

            def do_GET(self) -> None:
                if self.path.endswith("/models"):
                    self._reply({"object": "list", "data": [{"id": "scripted-model"}]})
                    return
                self._reply({"error": {"message": "not found"}}, status=404)

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length)
                try:
                    body = json.loads(raw or b"{}")
                except ValueError:
                    body = {}
                upstream.requests.append(
                    RecordedRequest(
                        path=self.path,
                        headers=dict(self.headers),
                        body=body,
                    )
                )
                if not self.path.endswith("/chat/completions"):
                    self._reply({"error": {"message": "not found"}}, status=404)
                    return

                messages = body.get("messages") or []
                tool_result = next(
                    (
                        message
                        for message in messages
                        if isinstance(message, dict) and message.get("role") == "tool"
                    ),
                    None,
                )
                if tool_result is None:
                    message = {
                        "role": "assistant",
                        "content": None,
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": "call_scripted_1",
                                "type": "function",
                                "function": {
                                    "name": upstream.tool_name,
                                    "arguments": json.dumps(upstream.tool_arguments),
                                },
                            }
                        ],
                    }
                    finish_reason = "tool_calls"
                else:
                    message = {
                        "role": "assistant",
                        "content": upstream.final_text,
                    }
                    finish_reason = "stop"

                response_id = f"chatcmpl-scripted-{len(upstream.requests)}"
                model_name = body.get("model", "scripted-model")
                usage = {
                    "prompt_tokens": 16,
                    "completion_tokens": 4,
                    "total_tokens": 20,
                }
                if body.get("stream"):
                    base = {
                        "id": response_id,
                        "object": "chat.completion.chunk",
                        "created": 1_700_000_000,
                        "model": model_name,
                    }
                    self._reply_stream(
                        [
                            {
                                **base,
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": message,
                                        "finish_reason": None,
                                    }
                                ],
                            },
                            {
                                **base,
                                "choices": [
                                    {
                                        "index": 0,
                                        "delta": {},
                                        "finish_reason": finish_reason,
                                    }
                                ],
                                "usage": usage,
                            },
                        ]
                    )
                    return
                self._reply(
                    {
                        "id": response_id,
                        "object": "chat.completion",
                        "created": 1_700_000_000,
                        "model": model_name,
                        "choices": [
                            {
                                "index": 0,
                                "message": message,
                                "finish_reason": finish_reason,
                            }
                        ],
                        "usage": usage,
                    }
                )

        self._server = ThreadingHTTPServer((self.host, self.port), Handler)
        self.port = int(self._server.server_address[1])
        if self.tls_cert and self.tls_key:
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(self.tls_cert, self.tls_key)
            self._server.socket = context.wrap_socket(
                self._server.socket, server_side=True
            )
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self.base_url

    def stop(self) -> None:
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
            self._server = None
        if self._thread is not None:
            self._thread.join(timeout=10)
            self._thread = None

    def __enter__(self) -> Self:
        self.start()
        return self

    def __exit__(self, *exc: object) -> None:
        self.stop()
