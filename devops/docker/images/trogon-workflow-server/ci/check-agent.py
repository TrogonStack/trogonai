"""Exercise the staged workflow runner and its embedded file tools against a loopback fixture."""

import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


def read_call(index, path):
    return {
        "tool_calls": [
            {
                "index": 0,
                "id": f"read-{index}",
                "type": "function",
                "function": {"name": "read_file", "arguments": json.dumps({"path": str(path)})},
            }
        ]
    }


def check(binaries, root):
    home = root / "home"
    profile = home / ".trogonai-agent"
    home.mkdir(mode=0o700)
    profile.mkdir(mode=0o700)
    outside = home / "private.txt"
    outside.write_text("outside-marker")
    requests = []

    class Model(BaseHTTPRequestHandler):
        def do_POST(self):
            if self.path != "/v1/chat/completions" or len(requests) >= 3:
                self.send_error(400)
                return
            requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            delta = [read_call(1, "note.txt"), read_call(2, outside), {"content": "verified"}][
                len(requests) - 1
            ]
            finish = "tool_calls" if "tool_calls" in delta else "stop"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for part, reason in ((delta, None), ({}, finish)):
                choice = {"index": 0, "delta": part, "finish_reason": reason}
                chunk = json.dumps({"id": "wire", "choices": [choice]})
                self.wfile.write(f"data: {chunk}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")

    with HTTPServer(("127.0.0.1", 0), Model) as server:
        settings = profile / "settings.json"
        settings.write_text(
            json.dumps(
                {
                    "provider": "wire",
                    "models": {"wire": "wire/model"},
                    "session_titles": False,
                    "providers": {
                        "wire": {
                            "protocol": "openai-chat-completions",
                            "auth": {"type": "none"},
                            "base_url": f"http://127.0.0.1:{server.server_port}/v1",
                            "tool_choice_mode": "send",
                        }
                    },
                }
            )
        )
        settings.chmod(0o600)
        (root / "agents.json").write_text(
            json.dumps(
                {
                    "reviewer": {
                        "system": "Read the supplied note.",
                        "model": "wire/model",
                        "tools": ["read_file"],
                        "workspace_files": {"note.txt": "inside-marker"},
                    }
                }
            )
        )
        (root / "case.workflow.yaml").write_text(
            json.dumps(
                {
                    "name": "fixture",
                    "steps": [{"type": "step", "id": "read", "agent": "reviewer", "prompt": "Read note.txt"}],
                }
            )
        )
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            result = subprocess.run(
                [
                    binaries / "trogon-workflows",
                    "run",
                    "case.workflow.yaml",
                    "--id",
                    "fixture",
                    "--agents",
                    "agents.json",
                    "--journal",
                    root / "runs.sqlite",
                ],
                cwd=root,
                env={"HOME": str(home), "PATH": f"{binaries}:{os.defpath}"},
                check=True,
                timeout=120,
                stdout=subprocess.PIPE,
            )
        finally:
            server.shutdown()

    if len(requests) != 3 or json.loads(result.stdout)["output"].strip() != "verified":
        raise RuntimeError("workflow did not complete both tool calls")
    for request in requests:
        if [tool["function"]["name"] for tool in request["tools"]] != ["read_file"]:
            raise RuntimeError("workflow exposed unexpected tools")
    first, second = (request["messages"][-1] for request in requests[1:])
    if first["role"] != "tool" or "inside-marker" not in str(first["content"]):
        raise RuntimeError("agent could not read the seeded file")
    if (
        second["role"] != "tool"
        or "tool_permission_denied" not in str(second["content"])
        or "outside-marker" in str(requests)
    ):
        raise RuntimeError("agent failed to confine the external read")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        check(Path(sys.argv[1]).resolve(), Path(directory).resolve())
