"""Shared process and loopback helpers for the verification dashboard."""

import contextlib
import json
import signal
import subprocess
import time
from http.client import HTTPConnection, HTTPException
from pathlib import Path
from urllib.parse import urlsplit

CLI = (
    Path(__file__).resolve().parents[2] / "rsworkspace/target/debug/trogon-verification"
)


@contextlib.contextmanager
def child(argv, env):
    proc = subprocess.Popen(argv, env=env, start_new_session=True)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def broker_url(proc, directory):
    deadline = time.monotonic() + 10
    while proc.poll() is None and time.monotonic() < deadline:
        for path in directory.glob(f"*_{proc.pid}.ports"):
            try:
                url = json.loads(path.read_bytes())["nats"][0]
            except (ValueError, IndexError, KeyError):
                continue
            parsed = urlsplit(url)
            if (
                parsed.scheme == "nats"
                and parsed.hostname == "127.0.0.1"
                and parsed.port
            ):
                return f"nats://127.0.0.1:{parsed.port}"
            raise SystemExit("Expected a private loopback broker")
        time.sleep(0.05)
    raise SystemExit("Local JetStream did not start")


def request(port, action=None):
    """Only the local reconciliation command is automated. Reviews always need a decision."""
    conn = HTTPConnection("127.0.0.1", port, timeout=60)
    try:
        if action is None:
            conn.request("GET", "/api/project")
        else:
            conn.request(
                "POST",
                "/api/action",
                json.dumps(
                    {
                        "intent": "resume",
                        "project": action["project"],
                        "incarnation": action["incarnation"],
                        "stage": action["progress"]["stage"],
                        "position": action["position"],
                    }
                ),
                {
                    "Content-Type": "application/json",
                    "Origin": f"http://127.0.0.1:{port}",
                    "X-Verification-Action": "review",
                },
            )
        response = conn.getresponse()
        if action is not None:
            return response.status == 204
        if response.status == 200:
            return json.load(response)
        return None
    except (HTTPException, OSError, ValueError):
        return None
    finally:
        conn.close()


def stop(*_):
    raise KeyboardInterrupt
