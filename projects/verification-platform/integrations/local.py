"""Private, loopback-only subprocesses for a single verification project."""

import hashlib
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
RUST = ROOT / "rsworkspace"
BIN = RUST / "target/debug"


class Rejected(ValueError):
    """Safe diagnostic for the operator. Never forward child output."""


def require(condition, message):
    if not condition:
        raise Rejected(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def ref(value):
    return "sha256:" + digest(encode(value))


def save(path, data):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as output:
        output.write(data)
        output.flush()
        os.fsync(output.fileno())
    os.replace(output.name, path)


def write(path, value):
    save(path, encode(value))


def read(path):
    return json.loads(path.read_bytes())


def run(argv, *, cwd=ROOT, env=None, data=None, timeout=45):
    result = subprocess.run(argv, cwd=cwd, env=env, input=data, capture_output=True, check=False, timeout=timeout)
    require(result.returncode == 0, f"{Path(argv[0]).name} exited {result.returncode}")
    return result.stdout


def environment(home, **values):
    return {
        "PATH": "/usr/bin:/bin", "HOME": str(home), "SHELL": "/bin/sh",
        "NO_PROXY": "127.0.0.1,localhost", "TOKIO_WORKER_THREADS": "2", **values,
    }


@contextmanager
def service(argv, home, **env):
    with subprocess.Popen(argv, cwd=home, env=environment(home, **env), stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
        try:
            yield process
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def ready(process, number):
    for _ in range(200):
        require(process.poll() is None, f"{Path(process.args[0]).name} could not start")
        try:
            with socket.create_connection(("127.0.0.1", number), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)
    raise Rejected(f"{Path(process.args[0]).name} did not become ready")


@contextmanager
def broker(state):
    server = shutil.which("nats-server")
    require(server, "nats-server is required on PATH")
    number = port()
    config = state / "broker.conf"
    save(config, b"max_payload: 8388608\n")
    with service([server, "-c", config, "-a", "127.0.0.1", "-p", str(number), "-js",
                  "-sd", state / "jetstream"], state) as process:
        ready(process, number)
        yield f"nats://127.0.0.1:{number}"
