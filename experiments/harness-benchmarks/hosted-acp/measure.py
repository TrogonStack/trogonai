"""Measure fresh hosted ACP turns with a deterministic loopback model."""

import argparse
import hashlib
import json
import os
import platform
import secrets
import select
import signal
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from time import monotonic, time


def check(condition, reason):
    if not condition:
        raise RuntimeError(reason)


class Loopback(HTTPServer):
    def handle_error(self, request, client_address):
        # A deadline during the model request must also stop the trial.
        raise RuntimeError("loopback model request failed") from sys.exception()


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        check(self.path == "/v1/chat/completions", "unexpected provider route")
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append((monotonic(), body))
        calls = [
            {
                "index": index,
                "id": name,
                "type": "function",
                "function": {"name": "lookup", "arguments": json.dumps({"key": name})},
            }
            for index, name in enumerate(("one", "two"))
        ]
        first = len(self.server.requests) == 1
        update = {"tool_calls": calls} if first else {"content": "Done."}
        finish = "tool_calls" if first else "stop"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for delta, reason in [(update, None), ({}, finish)]:
            event = {"choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
            self.wfile.write(f"data: {json.dumps(event)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")


def exercise(agent, model, concurrency, delay):
    def send(**fields):
        agent.stdin.write((json.dumps({"jsonrpc": "2.0", **fields}) + "\n").encode())
        agent.stdin.flush()

    policy = {"effect": "read_only", "replay": "never", "concurrency": concurrency}
    tool = {
        "name": "lookup",
        "description": "Read one value.",
        "executionPolicy": policy,
        "inputSchema": {"type": "object", "properties": {"key": {"type": "string"}}},
    }
    manifest = {
        "tools": [tool],
        "instructions": "Read two values.",
        "hosted": {"version": 1, "maxSteps": 2, "reconcileTools": True},
    }
    send(
        id=1,
        method="initialize",
        params={
            "protocolVersion": 1,
            "clientCapabilities": {"_meta": {"libtrogonai": manifest}},
        },
    )
    ready = json.loads(agent.stdout.readline())
    check(
        ready["result"]["_meta"]["libtrogonai"]["hosted"]["version"] == 1,
        "missing hosted ACP",
    )
    initialized = monotonic()
    send(id=2, method="session/new", params={"cwd": "/", "mcpServers": []})
    session = json.loads(agent.stdout.readline())["result"]["sessionId"]
    send(
        id=3,
        method="session/prompt",
        params={
            "sessionId": session,
            "prompt": [{"type": "text", "text": "Read both."}],
        },
    )
    pending = []
    dispatched = set()
    first_text = None
    answer = ""
    peak = 0
    while True:
        if pending:
            remaining = max(0, pending[0][0] - monotonic())
            if not remaining or not select.select([agent.stdout], [], [], remaining)[0]:
                _, request, key = pending.pop(0)
                send(id=request, result={"toolCallId": key, "content": key})
                continue
        frame = json.loads(agent.stdout.readline())
        method = frame.get("method")
        params = frame.get("params", {})
        if method == "session/update":
            if params["update"]["sessionUpdate"] == "agent_message_chunk":
                answer += params["update"]["content"]["text"]
                if answer and first_text is None:
                    first_text = monotonic()
        elif method == "_libtrogonai/before_model_call":
            send(id=frame["id"], result={"messages": []})
            model.handle_request()
        elif method == "session/request_permission":
            (option,) = [o for o in params["options"] if o["kind"] == "allow_once"]
            send(
                id=frame["id"],
                result={"outcome": {"outcome": "selected", "optionId": option["optionId"]}},
            )
        elif method == "_libtrogonai/before_tool_call":
            send(id=frame["id"], result={"messages": []})
        elif method == "_libtrogonai/tool_call":
            key = params["toolCallId"]
            check(
                params["name"] == "lookup"
                and params["input"] == {"key": key}
                and key in ("one", "two")
                and key not in dispatched,
                "unexpected dispatch",
            )
            dispatched.add(key)
            pending.append((monotonic() + delay, frame["id"], key))
            peak = max(peak, len(pending))
        else:
            check(
                frame.get("id") == 3 and frame["result"]["stopReason"] == "end_turn",
                "unexpected ending",
            )
            break
    check(not pending and answer == "Done." and len(dispatched) == 2, "incomplete turn")
    check(peak <= (1 if concurrency == "serial" else 2), "read limit exceeded")
    (first_request, opening), (_, followup) = model.requests
    check(
        followup["messages"][: len(opening["messages"])] == opening["messages"],
        "opening changed",
    )
    results = [m["content"] for m in followup["messages"] if m["role"] == "tool"]
    check(results == ["one", "two"], "missing or reordered results")
    return initialized, first_request, first_text, peak


def timeout(*_):
    raise TimeoutError("hosted turn exceeded its deadline")


def measure(agent_path, component, concurrency, delay):
    with (
        tempfile.TemporaryDirectory() as home,
        Loopback(("127.0.0.1", 0), Model) as model,
    ):
        model.requests = []
        provider = {
            "protocol": "openai-chat-completions",
            "base_url": f"http://127.0.0.1:{model.server_port}/v1",
            "auth": {"type": "bearer", "env": "TROGONAI_HOSTED_PROXY_KEY"},
            "model_metadata": {
                "fixture": {
                    "context_window": 128000,
                    "max_output_tokens": 4096,
                    "supports_tool_use": True,
                }
            },
        }
        environment = {
            "HOME": home,
            "TROGONAI_HOSTED_PROXY_KEY": secrets.token_hex(),
            "TROGONAI_HOSTED_PROVIDER": json.dumps({"localproxy": provider}),
        }
        if component:
            environment["TROGONAI_HOSTED_COMPONENT"] = str(component)
        started = monotonic()
        # select must see every queued frame, including the next read in a batch.
        with subprocess.Popen(
            [agent_path, "hosted-acp"],
            bufsize=0,
            cwd=home,
            env=environment,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
        ) as agent:
            signal.alarm(60)
            try:
                ready, model_call, text, peak = exercise(agent, model, concurrency, delay)
                agent.stdin.close()
                _, status, usage = os.wait4(agent.pid, 0)
                agent.returncode = os.waitstatus_to_exitcode(status)
                finished = monotonic()
                check(agent.returncode == 0, "unsuccessful shutdown")
            finally:
                signal.alarm(0)
                if agent.returncode is None:
                    agent.kill()
    return {
        "initialized_ms": (ready - started) * 1000,
        "first_request_ms": (model_call - started) * 1000,
        "first_text_ms": (text - started) * 1000,
        "exit_ms": (finished - started) * 1000,
        "cpu_ms": (usage.ru_utime + usage.ru_stime) * 1000,
        "peak_reads": peak,
        "peak_rss_bytes": usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024),
    }


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("agent", type=Path)
    parser.add_argument("--revision", required=True, help="source revision of the supplied artifacts")
    parser.add_argument("--component", type=Path)
    parser.add_argument("--rounds", type=int, default=10)
    parser.add_argument("--delay-ms", type=int, default=50)
    args = parser.parse_args()
    if args.rounds < 1 or not 0 <= args.delay_ms <= 10000:
        parser.error("use positive rounds and a delay from 0 through 10000 ms")
    signal.signal(signal.SIGALRM, timeout)
    modes = [None]
    settings = {
        "revision": args.revision,
        "driver": digest(Path(__file__)),
        "platform": platform.platform(),
        "agent": digest(args.agent),
        "delay_ms": args.delay_ms,
    }
    if args.component:
        modes.append(args.component.resolve(strict=True))
        settings["guest"] = digest(args.component)
    trials = [(component, limit) for component in modes for limit in ("serial", {"boundedRead": 2})]
    for index in range(args.rounds):
        for component, limit in trials if index % 2 == 0 else reversed(trials):
            record = {
                **settings,
                "round": index,
                "time": time(),
                "mode": "wasm" if component else "native",
                "concurrency": limit,
            }
            try:
                record.update(
                    measure(
                        args.agent.resolve(strict=True),
                        component,
                        limit,
                        args.delay_ms / 1000,
                    )
                )
            except Exception as error:
                print(json.dumps({**record, "failure": type(error).__name__}), flush=True)
                raise
            print(json.dumps(record), flush=True)


if __name__ == "__main__":
    main()
