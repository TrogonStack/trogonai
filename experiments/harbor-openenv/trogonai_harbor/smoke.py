"""One repeatable benign Harbor smoke for the native agent.

It runs a local scripted upstream behind OpenEnv's real capture proxy, exposes
that proxy to a Docker sandbox over HTTPS, and grades a task that needs one
legitimate tool call. It deliberately uses a ``text`` capture level: no engine
token ids, logprobs, loss masks, or training are claimed here.
"""

from __future__ import annotations

import argparse
import asyncio
import http.client
import json
import os
import shutil
import ssl
import subprocess
import tempfile
import threading
import uuid
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from .bootstrap import run_rollout
from .scripted import ScriptedUpstream
from .seam import SCRIPTS_SEAM_NAME, SEAM_NAME

SMOKE_CONTENT = "harbor-smoke-ok"
# Writes, runs a command on what it wrote and throws unless both worked, so the
# smoke covers each kind of built-in a script can call.
SMOKE_SCRIPT = f"""
await tools.write_file({{ path: "answer.txt", content: "{SMOKE_CONTENT}" }});
const ran = await tools.shell({{ command: "cat answer.txt" }});
if (ran.exitCode !== 0 || ran.output.trim() !== "{SMOKE_CONTENT}") throw new Error(JSON.stringify(ran));
return ran.exitCode;
"""
DEFAULT_TASK = Path(__file__).resolve().parents[1] / "smoke" / "task"


class _Forwarder(ThreadingHTTPServer):
    target_port: int


class _ForwardHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: Any) -> None:
        return

    def _forward(self) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length else None
        headers = {
            key: value
            for key, value in self.headers.items()
            if key.lower() not in {"host", "content-length", "connection"}
        }
        connection = http.client.HTTPConnection(
            "127.0.0.1", self.server.target_port, timeout=900
        )
        try:
            connection.request(self.command, self.path, body=body, headers=headers)
            response = connection.getresponse()
            payload = response.read()
            self.send_response(response.status)
            for key, value in response.getheaders():
                if key.lower() not in {
                    "transfer-encoding",
                    "connection",
                    "content-length",
                }:
                    self.send_header(key, value)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
        finally:
            connection.close()

    do_GET = _forward
    do_POST = _forward
    do_DELETE = _forward


def _run_openssl(args: list[str]) -> None:
    subprocess.run(["openssl", *args], check=True, capture_output=True)


def make_certificates(
    directory: Path, subject_alt_name: str = "DNS:host.docker.internal,IP:127.0.0.1"
) -> tuple[Path, Path, Path]:
    """Return (ca_pem, server_cert, server_key) for ``subject_alt_name``."""
    ca_key = directory / "ca.key"
    ca_pem = directory / "ca.pem"
    server_key = directory / "server.key"
    server_csr = directory / "server.csr"
    server_cert = directory / "server.pem"
    extensions = directory / "server.ext"

    _run_openssl(
        [
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-keyout",
            str(ca_key),
            "-out",
            str(ca_pem),
            "-subj",
            "/CN=trogonai-harbor-smoke-ca",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
        ]
    )
    _run_openssl(
        [
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            str(server_key),
            "-out",
            str(server_csr),
            "-subj",
            "/CN=host.docker.internal",
        ]
    )
    extensions.write_text(
        f"subjectAltName={subject_alt_name}\nextendedKeyUsage=serverAuth\n",
        encoding="utf-8",
    )
    _run_openssl(
        [
            "x509",
            "-req",
            "-in",
            str(server_csr),
            "-CA",
            str(ca_pem),
            "-CAkey",
            str(ca_key),
            "-CAcreateserial",
            "-days",
            "1",
            "-out",
            str(server_cert),
            "-extfile",
            str(extensions),
        ]
    )
    return ca_pem, server_cert, server_key


def _start_https_forwarder(
    *, target_port: int, cert: Path, key: Path
) -> tuple[_Forwarder, int]:
    server = _Forwarder(("0.0.0.0", 0), _ForwardHandler)
    server.target_port = target_port
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    port = int(server.server_address[1])
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, port


async def _run(args: argparse.Namespace) -> dict[str, Any]:
    from openenv.core.harness.capture import CaptureServer

    artifact = Path(args.artifact).expanduser().resolve()
    if not artifact.is_file():
        raise SystemExit(f"release artifact not found: {artifact}")
    task_dir = Path(args.task).expanduser().resolve()
    if not (task_dir / "task.toml").is_file():
        raise SystemExit(f"Harbor task not found: {task_dir}")

    output_dir = Path(args.output_dir).expanduser().resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    trials_dir = output_dir / "trials"
    with ExitStack() as resources:
        work = resources.enter_context(
            tempfile.TemporaryDirectory(prefix="trogonai-harbor-smoke-", dir=output_dir)
        )
        ca_pem, server_cert, server_key = make_certificates(Path(work))
        upstream = resources.enter_context(
            ScriptedUpstream(
                tool_name="run_script" if args.scripts else "write_file",
                tool_arguments=(
                    {"code": SMOKE_SCRIPT}
                    if args.scripts
                    else {"path": "answer.txt", "content": SMOKE_CONTENT}
                ),
                final_text="Done.",
            )
        )
        capture = CaptureServer(
            llm_url=upstream.base_url,
            model="scripted-model",
            port=args.capture_port,
            capture_level="text",
            admin_key=uuid.uuid4().hex,
        )
        resources.callback(capture.stop)
        capture.start()
        forwarder, https_port = _start_https_forwarder(
            target_port=capture.port, cert=server_cert, key=server_key
        )
        resources.callback(forwarder.server_close)
        resources.callback(forwarder.shutdown)

        os.environ["TROGONAI_AGENT_ARTIFACT"] = str(artifact)
        os.environ["TROGONAI_HARBOR_EXTRA_CA_FILE"] = str(ca_pem)
        result = await run_rollout(
            task_dir=task_dir,
            harness=SCRIPTS_SEAM_NAME if args.scripts else SEAM_NAME,
            sandbox="docker",
            registry=capture.registry,
            intercept_url=f"https://host.docker.internal:{https_port}",
            model="scripted-model",
            trials_dir=trials_dir,
            session_prefix="trogonai-smoke",
            agent_timeout_sec=args.agent_timeout,
            agent_step_limit=4,
            capture_level="text",
            purpose="eval",
        )

    trial_dir = trials_dir / result.trial_name
    outcome_path = trial_dir / "agent" / "trogonai-outcome.json"
    outcome = json.loads(outcome_path.read_text()) if outcome_path.is_file() else {}
    summary = {
        "trial_dir": str(trial_dir),
        "ok": result.ok,
        "rewards": result.rewards,
        "exception_type": result.exception_type,
        "agent_outcome": outcome,
        "capture": {
            "level": result.capture_level,
            "turns": result.n_turns,
            "roots": result.n_roots,
            "validation": result.findings,
        },
        "upstream_requests": len(upstream.requests),
    }
    serialized = json.dumps(summary, indent=2)
    if result.session_id and result.session_id in serialized:
        raise RuntimeError("the capture credential leaked into the smoke summary")
    (output_dir / "smoke-result.json").write_text(serialized, encoding="utf-8")

    if not result.ok:
        raise RuntimeError(
            f"OpenEnv rollout failed: {result.exception_type or 'capture'}"
        )
    if result.reward != 1.0:
        raise RuntimeError(
            f"verifier reward was {result.reward!r}, expected reward=1.0"
        )
    if outcome.get("agent_exit_code") != 0:
        raise RuntimeError("the native agent did not exit successfully")
    if result.n_turns != 2 or len(upstream.requests) != 2:
        raise RuntimeError(
            f"expected two agent model requests, saw {len(upstream.requests)} "
            f"upstream requests and {result.n_turns} captured turns"
        )
    for filename in ("config.json", "result.json"):
        if result.session_id in (trial_dir / filename).read_text():
            raise RuntimeError(f"Harbor wrote the capture credential to {filename}")
    second = upstream.requests[1].body.get("messages") or []
    if not any(
        message.get("role") == "tool" and "answer.txt" in str(message.get("content"))
        for message in second
    ):
        raise RuntimeError(
            "the second model request did not carry the write tool result"
        )
    return summary


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--artifact",
        default=os.environ.get("TROGONAI_AGENT_ARTIFACT", ""),
        help="trogonai-linux-<arch>.tar.gz built by the release tasks",
    )
    parser.add_argument("--task", default=str(DEFAULT_TASK))
    parser.add_argument("--output-dir", default="smoke-output")
    parser.add_argument("--capture-port", type=int, default=18300)
    parser.add_argument("--agent-timeout", type=float, default=240.0)
    parser.add_argument(
        "--scripts",
        action="store_true",
        help="run the scripts arm: one script writes the file and reads it back",
    )
    args = parser.parse_args(argv)
    if not args.artifact:
        parser.error("--artifact or TROGONAI_AGENT_ARTIFACT is required")
    if shutil.which("docker") is None:
        parser.error("docker is required for the smoke")
    if shutil.which("openssl") is None:
        parser.error("openssl is required to mint the local capture certificate")

    summary = asyncio.run(_run(args))
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
