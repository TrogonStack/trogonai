#!/usr/bin/env python3
"""Run the interoperability qualification matrix against a real engine.

Starts a disposable NATS broker and engine unless --nats-url/--engine-url are
provided, runs every client/worker combination for the resolve and external
settlement scenarios, adds rejection and unknown outcomes on the same-SDK
diagonal, drives cross-SDK object and signal inbox scenarios, probes replay
across every writer/reader pair, and writes conformance/interop/observed.json.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import select
import signal
import socket
import subprocess
import sys
import time
import urllib.request
import uuid
from collections.abc import Callable
from itertools import product
from pathlib import Path

HARNESS = Path(__file__).resolve().parent
ROOT = HARNESS.parents[2]
INTEROP = ROOT / "conformance" / "interop"
SDKS = ["rust", "python", "typescript", "elixir"]
OBJECT_TRANSPORTS = [("nats", "connect"), ("connect", "nats")]
NATIVE = {("rust", "rust")} | {
    (client, worker)
    for client in ("python", "typescript", "elixir")
    for worker in ("python", "typescript", "elixir")
}
EXPECTED = {
    "resolve": "resolved",
    "reject": "rejected",
    "unknown": "unknown",
    "external": "resolved",
}
SIGNAL_SCENARIOS = (
    "sendReceive",
    "roundRobin",
    "rollover",
    "dedupe",
    "receiptClose",
)
# Encodes to standard base64 containing "+" and "/" at any byte alignment, so
# a payload sent in the wrong alphabet is visible to a strict receiver.
SIGNAL_CODEC_PROBE = ">>>???"

SIGNAL_EXPECTED = {
    "sendReceive": "received",
    "roundRobin": "chained-across-four-sdks",
    "rollover": "rolled-over",
    "dedupe": "duplicate-and-conflict",
    "receiptClose": "closed",
}


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def wait_tcp(host: str, port: int, timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.1)
    raise TimeoutError(f"{host}:{port} did not open")


def wait_nats(host: str, port: int, timeout: float = 30.0) -> None:
    # A published container port accepts connections before the server inside
    # is listening, so a bare TCP accept is not readiness. Wait for INFO.
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.5) as sock:
                sock.settimeout(1.0)
                if sock.recv(4).startswith(b"INFO"):
                    return
        except OSError:
            pass
        time.sleep(0.1)
    raise TimeoutError(f"NATS at {host}:{port} did not send INFO")


def run(cmd: list[str], cwd: Path, log: Path | None = None, timeout: int = 600) -> str:
    if log is None:
        completed = subprocess.run(
            cmd, cwd=cwd, check=True, text=True, capture_output=True, timeout=timeout
        )
        return completed.stdout
    with log.open("w") as handle:
        completed = subprocess.run(
            cmd,
            cwd=cwd,
            check=True,
            text=True,
            stdout=handle,
            stderr=subprocess.STDOUT,
            timeout=timeout,
        )
    return ""


def parse_json_lines(text: str) -> dict:
    for line in reversed(text.splitlines()):
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            return json.loads(line)
        except json.JSONDecodeError:
            continue
    raise ValueError(f"no JSON result in output: {text[-2000:]}")


def portable_command(cmd: list[str]) -> str:
    prefix = f"{ROOT}/"
    return " ".join(part.replace(prefix, "") for part in cmd)


class ManagedProcess:
    def __init__(
        self, name: str, cmd: list[str], cwd: Path, log_dir: Path, *, own_session: bool = False
    ):
        self.name = name
        self.log_path = log_dir / f"{name}.log"
        self.log = self.log_path.open("w")
        self.proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            stdout=subprocess.PIPE,
            stderr=self.log,
            start_new_session=own_session,
        )
        self.pending = b""

    def read_json_line(self, timeout: float = 45.0, *, ready_only: bool = True) -> dict:
        # Reads the raw descriptor and splits lines here. A buffered readline
        # can pull several lines out of the pipe at once and return only the
        # first, leaving the ready line where select never reports it.
        assert self.proc.stdout is not None
        fd = self.proc.stdout.fileno()
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            while b"\n" in self.pending:
                line, self.pending = self.pending.split(b"\n", 1)
                try:
                    payload = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(payload, dict) and (
                    not ready_only or payload.get("event") == "ready"
                ):
                    return payload
            ready, _, _ = select.select([fd], [], [], 0.5)
            if not ready:
                if self.proc.poll() is not None:
                    raise RuntimeError(
                        f"{self.name} exited early with {self.proc.returncode}; "
                        f"see {self.log_path}"
                    )
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                raise RuntimeError(
                    f"{self.name} closed stdout before becoming ready; "
                    f"see {self.log_path}"
                )
            self.pending += chunk
        raise TimeoutError(f"{self.name} did not become ready; see {self.log_path}")

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self.log.close()


def revision() -> dict:
    head = run(["git", "rev-parse", "HEAD"], ROOT).strip()
    status = run(["git", "status", "--porcelain"], ROOT)
    digest = hashlib.sha256()
    diff = subprocess.run(
        ["git", "diff", "--binary"], cwd=ROOT, capture_output=True, check=True
    ).stdout
    digest.update(diff)
    for relative in run(["git", "ls-files", "--others", "--exclude-standard"], ROOT).splitlines():
        path = ROOT / relative
        if path.is_file():
            digest.update(relative.encode())
            digest.update(path.read_bytes())
    constants = (ROOT / "src" / "constants.rs").read_text()
    protocol = re.search(r'pub const VERSION: &str = "([^"]+)"', constants)
    retry_ttl = re.search(r"pub const TASK_RETRY_TTL: i64 = ([\d_]+)", constants)
    return {
        "commit": head,
        "dirty": bool(status.strip()),
        "workingTreeSha256": digest.hexdigest(),
        "protocol": protocol.group(1) if protocol else "unknown",
        "taskRetryTtlMs": (
            int(retry_ttl.group(1).replace("_", "")) if retry_ttl else None
        ),
    }


def sdk_versions() -> dict:
    versions = {}
    cargo = (ROOT / "sdks/rust/durable-nats-sdk/Cargo.toml").read_text()
    match = re.search(r'^version = "([^"]+)"', cargo, re.MULTILINE)
    versions["rust"] = match.group(1) if match else "unknown"
    package = json.loads((ROOT / "sdks/ts/package.json").read_text())
    versions["typescript"] = package.get("version", "unknown")
    pyproject = (ROOT / "sdks/python/pyproject.toml").read_text()
    match = re.search(r'^version = "([^"]+)"', pyproject, re.MULTILINE)
    versions["python"] = match.group(1) if match else "unknown"
    mix = (ROOT / "sdks/elixir/durable_nats_sdk/mix.exs").read_text()
    match = re.search(r'version: "([^"]+)"', mix)
    versions["elixir"] = match.group(1) if match else "unknown"
    return versions


def artifact_hashes() -> dict:
    paths = {
        "engineBinary": ROOT / "target/debug/durable-nats",
        "rustHarnessBinary": ROOT
        / "sdks/rust/durable-nats-sdk/target/debug/examples/interop_harness",
        "typescriptDist": ROOT / "sdks/ts/dist/index.js",
        "pythonHarness": HARNESS / "python_harness.py",
        "typescriptHarness": HARNESS / "ts/ts_harness.mjs",
        "typescriptActorSteps": ROOT / "sdks/ts/test/helpers/actorInterop.ts",
        "elixirHarness": HARNESS / "elixir/elixir_harness.exs",
        "rustHarnessSource": ROOT
        / "sdks/rust/durable-nats-sdk/examples/interop_harness.rs",
        "orchestrator": HARNESS / "run_matrix.py",
    }
    hashes = {}
    for name, path in paths.items():
        data = path.read_bytes()
        hashes[name] = {
            "path": str(path.relative_to(ROOT)),
            "sha256": hashlib.sha256(data).hexdigest(),
            "bytes": len(data),
        }
    return hashes


def worker_command(sdk: str, nats: str, http: str, group: str) -> tuple[list[str], Path]:
    common = ["--nats", nats, "--http", http, "--group", group]
    if sdk == "python":
        return (
            [
                "uv",
                "run",
                "--directory",
                str(ROOT / "sdks/python"),
                "python",
                str(HARNESS / "python_harness.py"),
                "worker",
                *common,
            ],
            ROOT,
        )
    if sdk == "typescript":
        return (
            ["node", str(HARNESS / "ts/ts_harness.mjs"), "worker", *common],
            ROOT,
        )
    if sdk == "elixir":
        return (
            [
                "mix",
                "run",
                str(HARNESS / "elixir/elixir_harness.exs"),
                "--",
                "worker",
                *common,
            ],
            ROOT / "sdks/elixir/durable_nats_sdk",
        )
    if sdk == "rust":
        return (
            [
                str(
                    ROOT
                    / "sdks/rust/durable-nats-sdk/target/debug/examples/interop_harness"
                ),
                "worker",
                *common,
            ],
            ROOT,
        )
    raise ValueError(sdk)


def client_command(
    client: str,
    worker: str,
    scenario: str,
    root_id: str,
    nats: str,
    http: str,
    group: str,
    codec: str,
    request_transport: str = "connect",
) -> tuple[list[str], Path]:
    common = [
        "--nats",
        nats,
        "--http",
        http,
        "--group",
        group,
        "--worker-sdk",
        worker,
        "--scenario",
        scenario,
        "--id",
        root_id,
        "--codec",
        codec,
        "--request-transport",
        request_transport,
    ]
    if client == "python":
        return (
            [
                "uv",
                "run",
                "--directory",
                str(ROOT / "sdks/python"),
                "python",
                str(HARNESS / "python_harness.py"),
                "client",
                *common,
            ],
            ROOT,
        )
    if client == "typescript":
        return (
            ["node", str(HARNESS / "ts/ts_harness.mjs"), "client", *common],
            ROOT,
        )
    if client == "elixir":
        return (
            [
                "mix",
                "run",
                str(HARNESS / "elixir/elixir_harness.exs"),
                "--",
                "client",
                *common,
            ],
            ROOT / "sdks/elixir/durable_nats_sdk",
        )
    if client == "rust":
        rust_codec = "url" if worker == "elixir" else "native"
        common[common.index("--codec") + 1] = rust_codec
        return (
            [
                str(
                    ROOT
                    / "sdks/rust/durable-nats-sdk/target/debug/examples/interop_harness"
                ),
                "client",
                *common,
            ],
            ROOT,
        )
    raise ValueError(client)


def replay_command(
    reader: str, root_id: str, nats: str, http: str, group: str
) -> tuple[list[str], Path]:
    common = [
        "--nats",
        nats,
        "--http",
        http,
        "--group",
        group,
        "--root-id",
        root_id,
    ]
    if reader == "python":
        return (
            [
                "uv",
                "run",
                "--directory",
                str(ROOT / "sdks/python"),
                "python",
                str(HARNESS / "python_harness.py"),
                "replay",
                *common,
            ],
            ROOT,
        )
    if reader == "typescript":
        return (
            ["node", str(HARNESS / "ts/ts_harness.mjs"), "replay", *common],
            ROOT,
        )
    if reader == "elixir":
        return (
            [
                "mix",
                "run",
                str(HARNESS / "elixir/elixir_harness.exs"),
                "--",
                "replay",
                *common,
            ],
            ROOT / "sdks/elixir/durable_nats_sdk",
        )
    if reader == "rust":
        return (
            [
                str(
                    ROOT
                    / "sdks/rust/durable-nats-sdk/target/debug/examples/interop_harness"
                ),
                "replay",
                *common,
            ],
            ROOT,
        )
    raise ValueError(reader)


def step_command(
    sdk: str, mode: str, steps: list[dict], nats: str, http: str, group: str
) -> tuple[list[str], Path]:
    common = [
        "--nats",
        nats,
        "--http",
        http,
        "--group",
        group,
        "--steps",
        json.dumps(steps, separators=(",", ":")),
    ]
    if sdk == "python":
        return (
            [
                "uv",
                "run",
                "--directory",
                str(ROOT / "sdks/python"),
                "python",
                str(HARNESS / "python_harness.py"),
                mode,
                *common,
            ],
            ROOT,
        )
    if sdk == "typescript":
        return (
            ["node", str(HARNESS / "ts/ts_harness.mjs"), mode, *common],
            ROOT,
        )
    if sdk == "elixir":
        return (
            [
                "mix",
                "run",
                str(HARNESS / "elixir/elixir_harness.exs"),
                "--",
                mode,
                *common,
            ],
            ROOT / "sdks/elixir/durable_nats_sdk",
        )
    if sdk == "rust":
        return (
            [
                str(
                    ROOT
                    / "sdks/rust/durable-nats-sdk/target/debug/examples/interop_harness"
                ),
                mode,
                *common,
            ],
            ROOT,
        )
    raise ValueError(sdk)


def run_object_scenarios(run_id: str, nats: str, http: str) -> list[dict]:
    """Each writer seeds a distinct key for every reader with its native object codec."""
    origin = f"interop-{run_id}-objects"

    def invoke(sdk: str, transport: str, steps: list[dict]) -> list[dict]:
        cmd, cwd = step_command(sdk, "object", steps, nats, http, origin)
        cmd.extend(["--request-transport", transport])
        try:
            payload = parse_json_lines(run(cmd, cwd, timeout=90))
        except (subprocess.SubprocessError, ValueError) as error:
            # The full command can include connection credentials.
            raise RuntimeError(
                f"{sdk} object harness failed over {transport} for {steps[0]['key']} "
                f"({type(error).__name__})"
            ) from None
        if payload["sdk"] != sdk or len(payload["steps"]) != len(steps):
            raise ValueError(f"{sdk}: incomplete object result")
        return payload["steps"]

    def deposit(key: str, command: str, amount: int, memo: str) -> dict:
        return {
            "op": "deposit",
            "key": key,
            "commandId": command,
            "input": {"amount": amount, "memo": memo},
        }

    def success(balance: int, memo: str) -> dict:
        return {"ok": True, "value": {"balance": balance, "memo": memo}}

    # Exercise both base64 alphabets and non-ASCII state without a harness adapter.
    memo = ">>>???/東京"
    conflict = {"ok": False, "code": "command_conflict"}
    rows = []
    for writer, reader, (outbound, inbound) in product(SDKS, SDKS, OBJECT_TRANSPORTS):
        key = f"{writer}/{reader}/{outbound}"
        first = deposit(key, "first", 10, memo)
        second = deposit(key, "second", 5, writer)
        third = deposit(key, "third", 2, reader)
        view = {"op": "view", "key": key}
        changed = deposit(key, "first", 99, memo)
        initial = invoke(writer, outbound, [first, second])
        retried = invoke(reader, inbound, [view, first, changed, third, view])
        final = invoke(writer, outbound, [third, view])
        original = success(10, memo)
        latest = success(15, writer)
        updated = success(17, reader)
        passed = (
            initial == [original, latest]
            and retried == [latest, original, conflict, updated, updated]
            and final == [updated, updated]
        )
        rows.append(
            {
                "writer": writer,
                "reader": reader,
                "passed": passed,
                "writerTransport": outbound,
                "readerTransport": inbound,
                "initial": initial,
                "retried": retried,
                "final": final,
            }
        )
        print(
            f"object {writer}/{outbound} -> {reader}/{inbound} passed={passed}",
            flush=True,
        )
    return rows


def run_turn_scenarios(run_id: str, nats: str, http: str, log_dir: Path) -> list[dict]:
    """Start a second process after the owner enters a handler that needs renewal."""
    origin = f"interop-{run_id}-turns"

    def start(
        sdk: str, transport: str, steps: list[dict], label: str
    ) -> ManagedProcess:
        cmd, cwd = step_command(sdk, "turn", steps, nats, http, origin)
        cmd.extend(["--request-transport", transport])
        return ManagedProcess(label, cmd, cwd, log_dir)

    def finish(process: ManagedProcess) -> dict:
        result = process.read_json_line(ready_only=False)
        if process.proc.wait(timeout=10):
            raise RuntimeError(f"{process.name} failed, see {process.log_path}")
        return result

    rows = []
    for writer, reader, (outbound, inbound) in product(SDKS, SDKS, OBJECT_TRANSPORTS):
        key = f"{writer}-{reader}-{outbound}"
        first = {
            "key": key,
            "op": "deposit",
            "commandId": "first",
            "input": {"amount": 10, "memo": writer},
            "delayMs": 1600,
            "leaseMs": 1000,
        }
        second = {
            "key": key,
            "op": "deposit",
            "commandId": "second",
            "input": {"amount": 5, "memo": reader},
            "delayMs": 0,
        }
        steps = [second, first, {"key": key, "op": "view"}]
        owner = start(writer, outbound, [first], f"turn-{key}-owner")
        try:
            if owner.read_json_line(ready_only=False) != {"entered": True}:
                raise RuntimeError(f"{key} owner did not enter handler")
            entered = time.monotonic()
            waiter = start(reader, inbound, steps, f"turn-{key}-waiter")
            try:
                if waiter.read_json_line(ready_only=False) != {"entered": True}:
                    raise RuntimeError(f"{key} waiter did not enter handler")
                elapsed = int((time.monotonic() - entered) * 1000)
                initial = finish(owner)
                final = finish(waiter)
            finally:
                waiter.stop()
        finally:
            owner.stop()
        result = {"ok": True, "value": {"balance": 10, "memo": writer}}
        updated = {"ok": True, "value": {"balance": 15, "memo": reader}}
        # A re-evaluation during receipt recovery emits another entry marker.
        passed = (
            elapsed >= first["leaseMs"]
            and initial == {"sdk": writer, "steps": [result]}
            and final == {"sdk": reader, "steps": [updated, result, updated]}
        )
        rows.append(
            {
                "writer": writer,
                "reader": reader,
                "passed": passed,
                "writerTransport": outbound,
                "readerTransport": inbound,
                "handlerEntryGapMs": elapsed,
                "initial": initial,
                "final": final,
            }
        )
        print(
            f"turn {writer}/{outbound} -> {reader}/{inbound} passed={passed}",
            flush=True,
        )
    return rows


def run_fifo_scenarios(run_id: str, nats: str, http: str, log_dir: Path) -> list[dict]:
    """Verify admission order with all four SDKs waiting behind one lease."""
    origin = f"interop-{run_id}-fifo"

    def turn(key: str, action: str, **fields: object) -> dict:
        body = dict(origin=origin, name="account", key=key, action=action, **fields)
        request = urllib.request.Request(
            f"{http}/durable_nats.v1.ObjectService/TurnObject",
            data=json.dumps(body).encode(),
            headers={"Content-Type": "application/json"},
        )
        with urllib.request.urlopen(request, timeout=5) as response:
            return json.load(response)

    def wait_for_slot(key: str, count: int, process: ManagedProcess) -> None:
        # A temporary tail entry observes queue depth through the public API.
        # Registration, not the order of process starts, establishes the FIFO.
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if process.proc.poll() is not None:
                raise RuntimeError(f"{process.name} exited, see {process.log_path}")
            probe = uuid.uuid4().hex
            try:
                reply = turn(key, "enqueue", waiterId=probe, leaseMs=1000)
                if reply.get("position") == count + 1:
                    return
                if reply.get("granted"):
                    raise RuntimeError(f"{key} lost the blocking lease")
            finally:
                turn(key, "withdraw", waiterId=probe)
            time.sleep(0.05)
        raise TimeoutError(f"{process.name} did not register at position {count}")

    rows = []
    for index, transports in enumerate(OBJECT_TRANSPORTS):
        key = f"fifo-{index}"
        calls = []
        processes = []
        token = turn(key, "acquire", leaseMs=90000)["turnToken"]
        try:
            for i, sdk in enumerate(SDKS):
                transport = transports[i % 2]
                step = {
                    "key": key,
                    "op": "deposit",
                    "commandId": sdk,
                    "input": {"amount": 1, "memo": sdk},
                    "delayMs": 0,
                }
                cmd, cwd = step_command(sdk, "turn", [step], nats, http, origin)
                cmd.extend(["--request-transport", transport])
                process = ManagedProcess(f"{key}-{sdk}", cmd, cwd, log_dir)
                processes.append(process)
                wait_for_slot(key, i + 1, process)
                calls.append({"sdk": sdk, "transport": transport, "position": i + 1})
            if not turn(key, "release", turnToken=token)["granted"]:
                raise RuntimeError(f"{key} could not release the blocking lease")
            token = None
            for call, process in zip(calls, processes, strict=True):
                if process.read_json_line(ready_only=False) != {"entered": True}:
                    raise RuntimeError(f"{process.name} did not enter its handler")
                result = process.read_json_line(ready_only=False)
                if process.proc.wait(timeout=10):
                    raise RuntimeError(f"{process.name} failed, see {process.log_path}")
                call["result"] = result
                expected = {"balance": call["position"], "memo": call["sdk"]}
                call["passed"] = result == {
                    "sdk": call["sdk"],
                    "steps": [{"ok": True, "value": expected}],
                }
        finally:
            for process in processes:
                process.stop()
            if token is not None:
                turn(key, "release", turnToken=token)
        passed = all(call["passed"] for call in calls)
        rows.append({"calls": calls, "passed": passed})
        print(f"{key} all SDKs passed={passed}", flush=True)
    return rows


ActorDriver = Callable[[list[dict]], list[dict]]


def actor_coordination(
    submit: ActorDriver, suspend: ActorDriver, settle: ActorDriver, resume: ActorDriver, ledger: Path
) -> dict:
    """A new SDK takes over each stage. No worker bridges the child wait."""
    parent = {"key": "parent", "id": "request"}
    follow_up = {"key": "parent", "id": "next"}
    inspect = {"op": "inspect", "key": "parent"}
    steer = {"op": "steer", **parent}
    first = {**steer, "instructionId": "one", "value": SIGNAL_CODEC_PROBE}
    second = {**steer, "instructionId": "two", "value": "before"}
    third = {**steer, "instructionId": "three", "value": "during"}
    submitted = submit([
        {"op": "submit", **parent, "method": "delegate", "input": 2},
        {"op": "submit", **follow_up, "input": 1},
        first, second,
    ])
    suspended = suspend([{"op": "delegate"}, inspect])
    # Retry a committed instruction and send another while the parent is offline.
    ledger.touch(exist_ok=False)
    work = {"op": "work", "ledger": str(ledger)}
    settled = settle([first, third, inspect, work, inspect])
    reads = [{"op": "get", **parent}, {"op": "get", **follow_up}]
    resumed = resume([{"op": "delegate"}, *reads, work, work])
    final = submit([*reads, third, inspect])
    effects = ledger.read_text().splitlines()
    waiting = {
        "status": "suspended", "attempt": 1, "checkpointIndex": 1,
        "child": ["counter", "child", "request"], "pendingInstructions": 0,
        "leaseExpirations": 0, "nextSequence": 1,
    }
    buffered = {**waiting, "pendingInstructions": 1}
    ready = {**buffered, "status": "queued", "child": None}
    completed = {**waiting, "status": "succeeded", "child": None}
    result = {
        "status": "succeeded", "sequence": 1, "attempt": 1, "checkpointIndex": 1,
        "result": {
            "child": 2,
            "instructions": [[1, "one", SIGNAL_CODEC_PROBE], [2, "two", "before"], [3, "three", "during"]],
        },
    }
    queued = {"status": "queued", "sequence": 2, "attempt": 0, "checkpointIndex": 0}
    accepted = {**queued, "sequence": 1}
    paused = {**accepted, "status": "suspended", "attempt": 1, "checkpointIndex": 1}
    next_result = {**queued, "status": "succeeded", "attempt": 1, "checkpointIndex": 1, "result": 1}
    worked = {"worked": True}
    passed = (
        submitted == [accepted, queued, accepted, accepted]
        and suspended == [worked, waiting]
        and settled == [paused, paused, buffered, worked, ready]
        and resumed == [worked, result, queued, worked, {"worked": False}]
        and final == [result, next_result, result, completed]
        and effects == ["request 1 1", "request 1 2", "next 1 1"]
    )
    return {
        "submitted": submitted, "suspended": suspended, "settled": settled, "resumed": resumed,
        "final": final, "effects": effects, "passed": passed,
    }


def run_actor_scenarios(run_id: str, nats: str, http: str, log_dir: Path) -> list[dict]:
    """Rotate caller, crashed worker, replacement and observer across SDKs."""
    rows = []
    for i, (offset, transports) in enumerate(product(range(len(SDKS)), OBJECT_TRANSPORTS)):
        origin = f"interop-{run_id}-actor-{i}"
        caller, worker, replacement, observer = SDKS[offset:] + SDKS[:offset]
        outbound, inbound = transports

        def drive(sdk: str, transport: str, steps: list[dict], group: str = origin) -> list[dict]:
            cmd, cwd = step_command(sdk, "actor", steps, nats, http, group)
            cmd.extend(["--request-transport", transport])
            try:
                result = parse_json_lines(run(cmd, cwd, timeout=45))
            except subprocess.CalledProcessError as error:
                raise RuntimeError(f"{sdk} actor over {transport}: {error.stderr}") from error
            if result["sdk"] != sdk or len(result["steps"]) != len(steps):
                raise ValueError(f"{sdk}: incomplete actor result")
            return result["steps"]

        calls = [
            {"op": "submit", "key": "k", "id": "a", "input": 4},
            {"op": "submit", "key": "k", "id": "b", "input": 3},
        ]
        reads = [{"op": "get", "key": "k", "id": call["id"]} for call in calls]
        ledger = log_dir / f"actor-{i}-effects"
        ledger.touch(exist_ok=False)
        work = {"op": "work", "ledger": str(ledger)}
        # Both submitters exit before the first worker starts.
        initial = drive(caller, outbound, calls)
        duplicate = drive(observer, inbound, [calls[0]])
        cmd, cwd = step_command(worker, "actor", [{**work, "hold": True}], nats, http, origin)
        cmd.extend(["--request-transport", inbound])
        process = ManagedProcess(f"actor-{i}-{worker}", cmd, cwd, log_dir, own_session=True)
        try:
            if process.read_json_line(ready_only=False) != {"checkpointed": True}:
                raise RuntimeError(f"{worker} did not confirm a checkpoint")
            held = drive(observer, outbound, [*reads, work])
            # The group includes the SDK process when launched via uv or mix.
            os.killpg(process.proc.pid, signal.SIGKILL)
            process.proc.wait(timeout=10)
        finally:
            process.stop()
        time.sleep(2.1)  # The worker requested a two-second lease.
        recovered = drive(replacement, outbound, [work, *reads, work, work])
        final = drive(caller, inbound, reads)
        recovery = drive(observer, inbound, [{"op": "inspect", "key": "k"}])[0]
        coordination = actor_coordination(
            lambda steps: drive(caller, outbound, steps),
            lambda steps: drive(worker, inbound, steps),
            lambda steps: drive(observer, inbound, steps),
            lambda steps: drive(replacement, outbound, steps),
            log_dir / f"coordination-{i}-effects",
        )
        queued = [
            {"status": "queued", "sequence": seq, "attempt": 0, "checkpointIndex": 0}
            for seq in (1, 2)
        ]
        effects = ledger.read_text().splitlines()
        running = {**queued[0], "status": "running", "attempt": 1, "checkpointIndex": 3}
        a = {**running, "status": "succeeded", "attempt": 2, "checkpointIndex": 4, "result": 4}
        b = {**running, "status": "succeeded", "sequence": 2, "result": 7}
        passed = (
            initial == queued and duplicate == queued[:1]
            and held == [running, queued[1], {"worked": False}]
            and recovered == [{"worked": True}, a, queued[1], {"worked": True}, {"worked": False}]
            and final == [a, b]
            and recovery == {
                "status": "succeeded", "attempt": 2, "checkpointIndex": 4,
                "child": None, "pendingInstructions": 0, "leaseExpirations": 1, "nextSequence": 1,
            }
            and coordination["passed"]
            and effects == ["a 1 1", "a 1 2", "a 1 3", "a 2 4", "b 1 1", "b 1 2", "b 1 3"]
        )
        rows.append({
            "caller": caller, "worker": worker, "replacement": replacement, "observer": observer,
            "submitTransport": outbound, "claimTransport": inbound,
            "initial": initial, "duplicate": duplicate, "held": held,
            "recovered": recovered, "final": final, "effects": effects,
            "recovery": recovery, "coordination": coordination, "passed": passed,
        })
        print(f"actor {worker}/{inbound} -> {replacement}/{outbound} passed={passed}", flush=True)
    return rows


def signal_sender_codec(sender: str, receiver: str) -> str:
    """The sender supplies the receiver's wire shape across codec families."""
    if (sender, receiver) in NATIVE:
        return "native"
    return "url" if sender == "rust" else "standard"


def signal_dedupe_codec(first: str, second: str) -> str:
    """One common payload encoding makes the engine dedupe hash agree."""
    return "native" if (first, second) in NATIVE else "url"


def run_signal_scenarios(
    run_id: str, nats: str, http: str, engine_revision: str
) -> tuple[list[dict], dict]:
    rows: list[dict] = []
    generation_closed: dict[str, set[str]] = {sdk: set() for sdk in SDKS}
    conflict_codes: dict[str, set[str]] = {sdk: set() for sdk in SDKS}

    def invoke(sdk: str, steps: list[dict], origin: str) -> tuple[dict, dict]:
        cmd, cwd = step_command(sdk, "signal", steps, nats, http, origin)
        started = time.monotonic()
        try:
            payload = parse_json_lines(run(cmd, cwd, timeout=90))
        except Exception as error:
            payload = {"sdk": sdk, "steps": [], "error": str(error)}
        return payload, {
            "command": portable_command(cmd),
            "durationMs": int((time.monotonic() - started) * 1000),
        }

    def step_at(payload: dict, index: int) -> dict:
        steps = payload.get("steps") or []
        if index < len(steps):
            return steps[index]
        return {"ok": False, "error": payload.get("error", "missing step")}

    # 1. Every ordered pair: sender A's message is received by SDK B.
    for sender in SDKS:
        for receiver in SDKS:
            native = (sender, receiver) in NATIVE
            codec = signal_sender_codec(sender, receiver)
            origin = f"interop-{run_id}-signal-sr-{sender}-{receiver}"
            inbox = f"sr-{run_id}-{sender}-{receiver}"
            payload = {
                "kind": "signal",
                "value": "interop-value",
                "n": 1,
                "probe": SIGNAL_CODEC_PROBE,
            }
            headers = {"trace": "signal-interop", "pair": f"{sender}-{receiver}"}
            sent, sent_meta = invoke(
                sender,
                [
                    {
                        "op": "send",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                        "payload": payload,
                        "headers": headers,
                        "codec": codec,
                    }
                ],
                origin,
            )
            received, received_meta = invoke(
                receiver,
                [
                    {
                        "op": "receive",
                        "inbox": inbox,
                        "signal": "approval",
                        "generation": 1,
                        "cursor": 0,
                        "codec": "native",
                    }
                ],
                origin,
            )
            send_step = step_at(sent, 0)
            receive_step = step_at(received, 0)
            send_receipt = send_step.get("receipt") or {}
            message = receive_step.get("message") or {}
            receive_receipt = message.get("receipt") or {}
            wire_payload = message.get("wirePayload") or {}
            checks = {
                "sendAccepted": send_step.get("ok") is True
                and send_receipt.get("state") == "accepted"
                and send_receipt.get("messageId") == "m-1",
                "received": receive_step.get("ok") is True
                and message.get("payload") == payload,
                "messageIdRoundTrip": receive_receipt.get("messageId") == "m-1",
                "headersRoundTrip": wire_payload.get("headers") == headers,
                "sequenceMatches": receive_receipt.get("sequence")
                == send_receipt.get("sequence"),
                "deliveryCount": receive_receipt.get("deliveryCount") == 1,
            }
            passed = all(checks.values())
            rows.append(
                {
                    "scenario": "sendReceive",
                    "writer": sender,
                    "reader": receiver,
                    "sender": sender,
                    "receiver": receiver,
                    "transport": {"request": "connect", "delivery": "signal"},
                    "codec": codec,
                    "qualification": "native" if native else "wire-adapted",
                    "nativeQualified": native,
                    "engineRevision": engine_revision,
                    "origin": origin,
                    "inbox": inbox,
                    "steps": {"send": send_step, "receive": receive_step},
                    "checks": checks,
                    "commands": {
                        "send": sent_meta["command"],
                        "receive": received_meta["command"],
                    },
                    "durationMs": sent_meta["durationMs"]
                    + received_meta["durationMs"],
                    "expected": SIGNAL_EXPECTED["sendReceive"],
                    "passed": passed,
                    "outcome": "ok" if passed else "error",
                    "skips": 0,
                }
            )
            print(
                f"signal {sender:10} -> {receiver:10} sendReceive "
                f"{'ok' if passed else 'FAIL'}",
                flush=True,
            )

    # 2. One inbox through all four SDKs, in a round-robin chain.
    origin = f"interop-{run_id}-signal-round-robin"
    inbox = f"round-robin-{run_id}"
    order = ["rust", "python", "typescript", "elixir"]
    hops = []
    hop_steps: dict[str, dict] = {}
    hop_commands: dict[str, dict] = {}
    hop_checks: dict[str, bool] = {}
    hop_duration = 0
    for index, (sender, receiver) in enumerate(
        zip(order, order[1:] + order[:1])
    ):
        codec = signal_sender_codec(sender, receiver)
        message_id = f"m-{index + 1}"
        payload = {"chain": index + 1, "probe": SIGNAL_CODEC_PROBE}
        headers = {"trace": "round-robin", "hop": str(index + 1)}
        sent, sent_meta = invoke(
            sender,
            [
                {
                    "op": "send",
                    "inbox": inbox,
                    "signal": "approval",
                    "messageId": message_id,
                    "payload": payload,
                    "headers": headers,
                    "codec": codec,
                }
            ],
            origin,
        )
        received, received_meta = invoke(
            receiver,
            [
                {
                    "op": "receive",
                    "inbox": inbox,
                    "signal": "approval",
                    "generation": 1,
                    "cursor": index,
                    "codec": "native",
                }
            ],
            origin,
        )
        send_step = step_at(sent, 0)
        receive_step = step_at(received, 0)
        message = receive_step.get("message") or {}
        receipt = message.get("receipt") or {}
        hop = f"hop{index + 1}"
        hop_steps[hop] = {"send": send_step, "receive": receive_step}
        hop_commands[hop] = {
            "send": sent_meta["command"],
            "receive": received_meta["command"],
        }
        hop_duration += sent_meta["durationMs"] + received_meta["durationMs"]
        hop_checks[f"{hop}Sent"] = send_step.get("ok") is True
        hop_checks[f"{hop}Received"] = (
            receive_step.get("ok") is True
            and receipt.get("messageId") == message_id
            and message.get("payload") == payload
        )
        hops.append(
            {
                "writer": sender,
                "reader": receiver,
                "codec": codec,
                "messageId": message_id,
            }
        )
    checks = {
        **hop_checks,
        "allFourSdks": {hop["writer"] for hop in hops}
        | {hop["reader"] for hop in hops}
        == set(SDKS),
    }
    passed = all(checks.values())
    rows.append(
        {
            "scenario": "roundRobin",
            "writer": "all-four",
            "reader": "all-four",
            "hops": hops,
            "transport": {"request": "connect", "delivery": "signal"},
            "codec": "mixed",
            "qualification": "wire-adapted",
            "nativeQualified": False,
            "engineRevision": engine_revision,
            "origin": origin,
            "inbox": inbox,
            "steps": hop_steps,
            "checks": checks,
            "commands": hop_commands,
            "durationMs": hop_duration,
            "expected": SIGNAL_EXPECTED["roundRobin"],
            "passed": passed,
            "outcome": "ok" if passed else "error",
            "skips": 0,
        }
    )
    print(
        f"signal {'all-four':10} -> {'all-four':10} roundRobin "
        f"{'ok' if passed else 'FAIL'}",
        flush=True,
    )

    # 3. Generation rollover: the successor continues the logical cursor.
    for first in SDKS:
        for second in SDKS:
            native = (first, second) in NATIVE
            second_codec = signal_sender_codec(first, second)
            origin = f"interop-{run_id}-signal-ro-{first}-{second}"
            inbox = f"ro-{run_id}-{first}-{second}"
            first_payload = {"kind": "signal", "value": "first"}
            second_payload = {
                "kind": "signal",
                "value": "second",
                "probe": SIGNAL_CODEC_PROBE,
            }
            headers = {"trace": "rollover"}
            first_run, first_meta = invoke(
                first,
                [
                    {
                        "op": "bind",
                        "inbox": inbox,
                        "generation": 1,
                        "taskId": "task-a",
                    },
                    {
                        "op": "send",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                        "payload": first_payload,
                        "headers": headers,
                        "codec": "native",
                    },
                    {
                        "op": "send",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-2",
                        "payload": second_payload,
                        "headers": headers,
                        "codec": second_codec,
                    },
                    {
                        "op": "receive",
                        "inbox": inbox,
                        "signal": "approval",
                        "generation": 1,
                        "cursor": 0,
                        "codec": "native",
                    },
                ],
                origin,
            )
            second_run, second_meta = invoke(
                second,
                [
                    {
                        "op": "bind",
                        "inbox": inbox,
                        "generation": 2,
                        "taskId": "task-b",
                    },
                    {
                        "op": "receive",
                        "inbox": inbox,
                        "signal": "approval",
                        "generation": 2,
                        "cursor": 0,
                        "codec": "native",
                    },
                    {
                        "op": "receive",
                        "inbox": inbox,
                        "signal": "approval",
                        "generation": 1,
                        "cursor": 1,
                        "codec": "native",
                    },
                ],
                origin,
            )
            old_run, old_meta = invoke(
                first,
                [
                    {
                        "op": "receive",
                        "inbox": inbox,
                        "signal": "approval",
                        "generation": 1,
                        "cursor": 1,
                        "codec": "native",
                    }
                ],
                origin,
            )
            first_bind = step_at(first_run, 0)
            first_receive = step_at(first_run, 3)
            second_bind = step_at(second_run, 0)
            second_receive = step_at(second_run, 1)
            second_old = step_at(second_run, 2)
            first_old = step_at(old_run, 0)
            first_message = first_receive.get("message") or {}
            second_message = second_receive.get("message") or {}
            first_receipt = first_message.get("receipt") or {}
            second_receipt = second_message.get("receipt") or {}
            generation_closed[first].add(str(first_old.get("code")))
            generation_closed[second].add(str(second_old.get("code")))
            checks = {
                "firstBound": first_bind.get("ok") is True
                and first_bind.get("activeGeneration") == 1,
                "firstReceived": first_receive.get("ok") is True
                and (first_message.get("receipt") or {}).get("messageId") == "m-1"
                and first_receipt.get("sequence") == 1
                and first_message.get("payload") == first_payload,
                "secondBound": second_bind.get("ok") is True
                and second_bind.get("activeGeneration") == 2,
                "continuedAtFirstUnconsumed": second_receive.get("ok") is True
                and second_receipt.get("messageId") == "m-2"
                and second_receipt.get("sequence") == 2
                and second_message.get("payload") == second_payload,
                "firstGenerationClosed": first_old.get("ok") is False
                and first_old.get("code") == "generation_closed",
                "secondGenerationClosed": second_old.get("ok") is False
                and second_old.get("code") == "generation_closed",
                "sameCode": first_old.get("code")
                == second_old.get("code")
                == "generation_closed",
            }
            passed = all(checks.values())
            rows.append(
                {
                    "scenario": "rollover",
                    "writer": first,
                    "reader": second,
                    "first": first,
                    "second": second,
                    "transport": {"request": "connect", "delivery": "signal"},
                    "codec": second_codec,
                    "codecs": {"m-1": "native", "m-2": second_codec},
                    "qualification": "native" if native else "wire-adapted",
                    "nativeQualified": native,
                    "engineRevision": engine_revision,
                    "origin": origin,
                    "inbox": inbox,
                    "steps": {
                        "first": first_run.get("steps") or [],
                        "second": second_run.get("steps") or [],
                        "firstAfterRollover": old_run.get("steps") or [],
                    },
                    "checks": checks,
                    "commands": {
                        "first": first_meta["command"],
                        "second": second_meta["command"],
                        "firstAfterRollover": old_meta["command"],
                    },
                    "durationMs": first_meta["durationMs"]
                    + second_meta["durationMs"]
                    + old_meta["durationMs"],
                    "expected": SIGNAL_EXPECTED["rollover"],
                    "passed": passed,
                    "outcome": "ok" if passed else "error",
                    "skips": 0,
                }
            )
            print(
                f"signal {first:10} -> {second:10} rollover    "
                f"{'ok' if passed else 'FAIL'}",
                flush=True,
            )

    # 4. Dedupe and conflict. Both senders must produce identical wire payloads.
    for first in SDKS:
        for second in SDKS:
            native = (first, second) in NATIVE
            codec = signal_dedupe_codec(first, second)
            origin = f"interop-{run_id}-signal-dd-{first}-{second}"
            inbox = f"dd-{run_id}-{first}-{second}"
            payload = "dedupe-payload"
            conflict_payload = "different-payload"
            headers = {"trace": "dedupe"}
            first_run, first_meta = invoke(
                first,
                [
                    {
                        "op": "send",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                        "payload": payload,
                        "headers": headers,
                        "codec": codec,
                    }
                ],
                origin,
            )
            second_run, second_meta = invoke(
                second,
                [
                    {
                        "op": "send",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                        "payload": payload,
                        "headers": headers,
                        "codec": codec,
                    },
                    {
                        "op": "send",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                        "payload": conflict_payload,
                        "headers": headers,
                        "codec": codec,
                    },
                ],
                origin,
            )
            first_send = step_at(first_run, 0)
            duplicate = step_at(second_run, 0)
            conflict = step_at(second_run, 1)
            first_receipt = first_send.get("receipt") or {}
            duplicate_receipt = duplicate.get("receipt") or {}
            if conflict.get("code") is not None:
                conflict_codes[second].add(str(conflict.get("code")))
            checks = {
                "firstAccepted": first_send.get("ok") is True
                and first_send.get("duplicate") is False,
                "duplicate": duplicate.get("ok") is True
                and duplicate.get("duplicate") is True
                and duplicate_receipt.get("sequence") == first_receipt.get("sequence")
                and duplicate_receipt.get("payloadHash")
                == first_receipt.get("payloadHash"),
                "conflict": conflict.get("ok") is False
                and conflict.get("status") == 409
                and conflict.get("code") == "conflict",
            }
            passed = all(checks.values())
            rows.append(
                {
                    "scenario": "dedupe",
                    "writer": first,
                    "reader": second,
                    "first": first,
                    "second": second,
                    "transport": {"request": "connect", "delivery": "signal"},
                    "codec": codec,
                    "qualification": "native" if native else "wire-adapted",
                    "nativeQualified": native,
                    "engineRevision": engine_revision,
                    "origin": origin,
                    "inbox": inbox,
                    "steps": {
                        "first": first_run.get("steps") or [],
                        "second": second_run.get("steps") or [],
                    },
                    "checks": checks,
                    "commands": {
                        "first": first_meta["command"],
                        "second": second_meta["command"],
                    },
                    "durationMs": first_meta["durationMs"]
                    + second_meta["durationMs"],
                    "expected": SIGNAL_EXPECTED["dedupe"],
                    "passed": passed,
                    "outcome": "ok" if passed else "error",
                    "skips": 0,
                }
            )
            print(
                f"signal {first:10} -> {second:10} dedupe      "
                f"{'ok' if passed else 'FAIL'}",
                flush=True,
            )

    # 5. Receipt and close are observed from an SDK other than the sender.
    for sender in SDKS:
        for observer in SDKS:
            if sender == observer:
                continue
            origin = f"interop-{run_id}-signal-rc-{sender}-{observer}"
            inbox = f"rc-{run_id}-{sender}-{observer}"
            payload = "receipt-payload"
            headers = {"trace": "receipt-close"}
            sender_run, sender_meta = invoke(
                sender,
                [
                    {
                        "op": "send",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                        "payload": payload,
                        "headers": headers,
                        "codec": "native",
                    }
                ],
                origin,
            )
            observer_run, observer_meta = invoke(
                observer,
                [
                    {
                        "op": "receipt",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                    },
                    {"op": "close", "inbox": inbox},
                    {
                        "op": "receipt",
                        "inbox": inbox,
                        "signal": "approval",
                        "messageId": "m-1",
                    },
                ],
                origin,
            )
            sent = step_at(sender_run, 0)
            receipt = step_at(observer_run, 0)
            closed = step_at(observer_run, 1)
            retained = step_at(observer_run, 2)
            sent_receipt = sent.get("receipt") or {}
            observed_receipt = receipt.get("receipt") or {}
            retained_receipt = retained.get("receipt") or {}
            checks = {
                "sendAccepted": sent.get("ok") is True,
                "receiptObserved": receipt.get("ok") is True
                and observed_receipt.get("messageId") == "m-1"
                and observed_receipt.get("sequence") == sent_receipt.get("sequence")
                and observed_receipt.get("payloadHash")
                == sent_receipt.get("payloadHash")
                and observed_receipt.get("state") == "accepted",
                "closed": closed.get("ok") is True
                and closed.get("state") == "terminal",
                "receiptRetained": retained.get("ok") is True
                and retained_receipt.get("sequence")
                == sent_receipt.get("sequence")
                and retained_receipt.get("payloadHash")
                == sent_receipt.get("payloadHash")
                and retained_receipt.get("deliveryCount") == 0,
            }
            passed = all(checks.values())
            rows.append(
                {
                    "scenario": "receiptClose",
                    "writer": sender,
                    "reader": observer,
                    "sender": sender,
                    "observer": observer,
                    "transport": {"request": "connect", "delivery": "signal"},
                    "codec": "native",
                    "qualification": "native",
                    "nativeQualified": True,
                    "engineRevision": engine_revision,
                    "origin": origin,
                    "inbox": inbox,
                    "steps": {
                        "sender": sender_run.get("steps") or [],
                        "observer": observer_run.get("steps") or [],
                    },
                    "checks": checks,
                    "commands": {
                        "sender": sender_meta["command"],
                        "observer": observer_meta["command"],
                    },
                    "durationMs": sender_meta["durationMs"]
                    + observer_meta["durationMs"],
                    "expected": SIGNAL_EXPECTED["receiptClose"],
                    "passed": passed,
                    "outcome": "ok" if passed else "error",
                    "skips": 0,
                }
            )
            print(
                f"signal {sender:10} -> {observer:10} receiptClose "
                f"{'ok' if passed else 'FAIL'}",
                flush=True,
            )

    codes = {
        "generationClosed": {
            sdk: sorted(generation_closed[sdk]) for sdk in SDKS
        },
        "conflict": {sdk: sorted(conflict_codes[sdk]) for sdk in SDKS},
    }
    return rows, codes


def build_artifacts(skip_build: bool) -> None:
    if skip_build:
        return
    run(["cargo", "build", "--offline", "--bin", "durable-nats"], ROOT)
    run(["pnpm", "build"], ROOT / "sdks/ts")
    run(
        ["cargo", "build", "--offline", "--example", "interop_harness"],
        ROOT / "sdks/rust/durable-nats-sdk",
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument(
        "--objects-only",
        action="store_true",
        help="test objects including exclusive turns, leaving the full report untouched",
    )
    parser.add_argument("--actors-only", action="store_true", help="test actor recovery and coordination only")
    parser.add_argument("--nats-url")
    parser.add_argument("--engine-url")
    parser.add_argument("--keep", action="store_true")
    parser.add_argument(
        "--strict",
        action="store_true",
        help="exit non-zero when an exercised acceptance expectation fails",
    )
    parser.add_argument("--output")
    args = parser.parse_args()

    build_artifacts(args.skip_build)
    run_id = f"{os.getpid()}-{uuid.uuid4().hex[:8]}"
    log_dir = ROOT / "target" / "interop" / run_id
    log_dir.mkdir(parents=True, exist_ok=True)

    engine_revision = revision()
    observed = {
        "schema": 1,
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "runId": run_id,
        "engine": engine_revision,
        "artifacts": artifact_hashes(),
        "sdkVersions": sdk_versions(),
        "invocationRows": [],
        "signalRows": [],
        "signalCodes": {},
        "replayRows": [],
        "journals": {},
        "skipCounts": {"invocation": 0, "signal": 0, "replay": 0, "total": 0},
        "unqualified": {
            "invocationNative": 0,
            "signalNative": 0,
            "replayCrossSdk": 0,
        },
        "commands": [],
    }

    nats_container = None
    engine_proc = None
    workers: list[ManagedProcess] = []
    nats_url = args.nats_url
    http_url = args.engine_url

    try:
        if nats_url is None:
            port = free_port()
            nats_container = f"interop-nats-{run_id}"
            run(
                [
                    "docker",
                    "run",
                    "--rm",
                    "-d",
                    "--name",
                    nats_container,
                    "-p",
                    f"{port}:4222",
                    "nats:2.14.6",
                    "-js",
                ],
                ROOT,
            )
            nats_url = f"nats://127.0.0.1:{port}"
            wait_nats("127.0.0.1", port)

        if http_url is None:
            port = free_port()
            http_url = f"http://127.0.0.1:{port}"
            engine_proc = ManagedProcess(
                "engine",
                [
                    str(ROOT / "target/debug/durable-nats"),
                    "connect-serve",
                    "--nats-url",
                    nats_url,
                    "--http-addr",
                    f"127.0.0.1:{port}",
                    "--partitions",
                    "1",
                ],
                ROOT,
                log_dir,
            )
            wait_tcp("127.0.0.1", port)

        actor_rows = run_actor_scenarios(run_id, nats_url, http_url, log_dir)
        actors_ok = len(actor_rows) == len(SDKS) * len(OBJECT_TRANSPORTS) and all(
            row["passed"] for row in actor_rows
        )
        observed["actorRows"] = actor_rows
        if args.actors_only:
            if args.output:
                report = {
                    k: observed[k]
                    for k in ("schema", "generatedAt", "runId", "engine", "artifacts", "sdkVersions", "actorRows")
                }
                report["acceptance"] = {"actors": actors_ok, "passed": actors_ok}
                write_report(Path(args.output), report)
            return 0 if actors_ok else 1

        object_rows = run_object_scenarios(run_id, nats_url, http_url)
        objects_ok = len(object_rows) == len(SDKS) ** 2 * len(
            OBJECT_TRANSPORTS
        ) and all(row["passed"] for row in object_rows)
        observed["objectRows"] = object_rows
        turn_rows = run_turn_scenarios(run_id, nats_url, http_url, log_dir)
        turns_ok = len(turn_rows) == len(SDKS) ** 2 * len(OBJECT_TRANSPORTS) and all(
            row["passed"] for row in turn_rows
        )
        observed["turnRows"] = turn_rows
        fifo_rows = run_fifo_scenarios(run_id, nats_url, http_url, log_dir)
        fifo_ok = len(fifo_rows) == len(OBJECT_TRANSPORTS) and all(
            row["passed"] for row in fifo_rows
        )
        observed["fifoRows"] = fifo_rows
        if args.objects_only:
            if args.output:
                report = {
                    k: observed[k]
                    for k in (
                        "schema",
                        "generatedAt",
                        "runId",
                        "engine",
                        "artifacts",
                        "sdkVersions",
                        "objectRows",
                        "turnRows",
                        "fifoRows",
                        "actorRows",
                    )
                }
                report["acceptance"] = {
                    "objects": objects_ok,
                    "turns": turns_ok,
                    "fifo": fifo_ok,
                    "actors": actors_ok,
                    "passed": objects_ok and turns_ok and fifo_ok and actors_ok,
                }
                write_report(Path(args.output), report)
            return 0 if objects_ok and turns_ok and fifo_ok and actors_ok else 1

        worker_groups = {sdk: f"interop-{run_id}-{sdk}" for sdk in SDKS}
        for sdk in SDKS:
            cmd, cwd = worker_command(sdk, nats_url, http_url, worker_groups[sdk])
            proc = ManagedProcess(f"worker-{sdk}", cmd, cwd, log_dir)
            workers.append(proc)
            try:
                proc.read_json_line()
            except Exception as error:
                observed["skipCounts"]["invocation"] += 4
                observed["skipCounts"]["replay"] += 1
                observed["invocationRows"].append(
                    {
                        "client": sdk,
                        "worker": sdk,
                        "outcome": "skipped",
                        "reason": f"worker startup failed: {error}",
                        "writer": sdk,
                        "reader": sdk,
                        "engineRevision": engine_revision["commit"],
                        "skips": 4,
                    }
                )
                raise

        root_ids: dict[tuple[str, str, str], str] = {}
        for client in SDKS:
            for worker in SDKS:
                native = (client, worker) in NATIVE
                if native:
                    codec = "native"
                elif worker == "rust":
                    codec = "standard"
                elif client == "rust":
                    codec = "url" if worker == "elixir" else "native"
                else:
                    codec = "native"
                scenarios = ["resolve", "external"]
                if client == worker:
                    scenarios = ["resolve", "reject", "unknown", "external"]
                for scenario in scenarios:
                    root_id = f"interop-{run_id}-{client}-{worker}-{scenario}"
                    root_ids[(client, worker, scenario)] = root_id
                    cmd, cwd = client_command(
                        client,
                        worker,
                        scenario,
                        root_id,
                        nats_url,
                        http_url,
                        worker_groups[worker],
                        codec,
                    )
                    started = time.monotonic()
                    try:
                        output = run(cmd, cwd, timeout=90)
                        row = parse_json_lines(output)
                        row["command"] = portable_command(cmd)
                    except Exception as error:
                        row = {
                            "client": client,
                            "worker": worker,
                            "scenario": scenario,
                            "rootId": root_id,
                            "outcome": "error",
                            "error": str(error),
                        }
                    row.update(
                        {
                            "writer": worker,
                            "reader": client,
                            "qualification": "native" if native else "wire-adapted",
                            "nativeQualified": native,
                            "engineRevision": engine_revision["commit"],
                            "skips": 0 if client == worker else 2,
                        }
                    )
                    row.setdefault("durationMs", int((time.monotonic() - started) * 1000))
                    observed["invocationRows"].append(row)
                    observed["skipCounts"]["invocation"] += row["skips"]
                    if not native:
                        observed["unqualified"]["invocationNative"] += 1
                    print(
                        f"{client:10} -> {worker:10} {scenario:8} {row['outcome']}",
                        flush=True,
                    )

        # NATS request transport row: the public Python NatsNetwork is the
        # lower-level request path used by the SDK before Connect became the
        # default. Worker delivery is NATS in every row.
        root_id = f"interop-{run_id}-python-python-nats-resolve"
        cmd, cwd = client_command(
            "python",
            "python",
            "resolve",
            root_id,
            nats_url,
            http_url,
            worker_groups["python"],
            "native",
            request_transport="nats",
        )
        try:
            row = parse_json_lines(run(cmd, cwd, timeout=90))
            row["command"] = portable_command(cmd)
        except Exception as error:
            row = {
                "client": "python",
                "worker": "python",
                "scenario": "resolve",
                "rootId": root_id,
                "outcome": "error",
                "error": str(error),
            }
        row.update(
            {
                "writer": "python",
                "reader": "python",
                "qualification": "native-low-level",
                "nativeQualified": True,
                "engineRevision": engine_revision["commit"],
                "skips": 3,
            }
        )
        observed["invocationRows"].append(row)
        observed["skipCounts"]["invocation"] += row["skips"]
        print(f"{'python':10} -> {'python':10} {'resolve':8} {row['outcome']} (nats request)", flush=True)

        # Cross-SDK durable signal inbox plane.
        signal_rows, signal_codes = run_signal_scenarios(
            run_id, nats_url, http_url, engine_revision["commit"]
        )
        observed["signalRows"] = signal_rows
        observed["signalCodes"] = signal_codes

        # Offline replay probes and journal layout snapshots.
        for writer in SDKS:
            root_id = root_ids[(writer, writer, "external")]
            group = worker_groups[writer]
            journal_cmd = [
                str(ROOT / "target/debug/durable-nats"),
                "promises",
                "journal",
                root_id,
                "--nats-url",
                nats_url,
                "--origin",
                group,
                "--json",
            ]
            try:
                journal_text = run(journal_cmd, ROOT, timeout=60)
                observed["journals"][writer] = json.loads(journal_text)
            except Exception as error:
                observed["journals"][writer] = {"error": str(error)}

            for reader in SDKS:
                cmd, cwd = replay_command(reader, root_id, nats_url, http_url, group)
                try:
                    probe = parse_json_lines(run(cmd, cwd, timeout=90))
                    probe["command"] = portable_command(cmd)
                except Exception as error:
                    probe = {
                        "reader": reader,
                        "rootId": root_id,
                        "outcome": "error",
                        "detail": str(error),
                    }
                qualified = reader == writer
                if qualified:
                    reason = "same SDK journal layout, codec and replay implementation"
                elif "typescript" in (writer, reader):
                    reason = "journal layout mismatch: TypeScript uses dot, the others use slash"
                else:
                    reason = (
                        "shared slash layout is not a replay contract: argument digests, "
                        "call identity and value encodings are SDK-specific"
                    )
                probe.update(
                    {
                        "writer": writer,
                        "readerSdk": reader,
                        "qualified": qualified,
                        "qualificationReason": reason,
                        "liveTakeoverQualified": qualified,
                        "engineRevision": engine_revision["commit"],
                        "skips": 0,
                    }
                )
                observed["replayRows"].append(probe)
                if not qualified:
                    observed["unqualified"]["replayCrossSdk"] += 1
                print(
                    f"replay {writer:10} -> {reader:10} {probe.get('outcome')} "
                    f"qualified={qualified}",
                    flush=True,
                )

        observed["commands"] = [
            "python3 conformance/interop/harness/run_matrix.py",
            "DURABLE_NATS_E2E=1 uv run --directory sdks/python pytest tests/test_interop_with_rust_sdk.py",
            "DURABLE_NATS_E2E=1 pnpm --dir sdks/ts test test/interop.test.ts",
            "cargo test --test nats_write_connect_read --test connect_write_nats_read --test connect_settle_sdk_get -- --ignored",
        ]
    finally:
        for proc in workers:
            proc.stop()
        if engine_proc is not None:
            engine_proc.stop()
        if nats_container is not None and not args.keep:
            subprocess.run(
                ["docker", "stop", nats_container],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )

    observed["invocationRows"] = aggregate_invocation(
        observed["invocationRows"], engine_revision["commit"]
    )
    observed["unqualified"]["invocationNative"] = sum(
        1 for row in observed["invocationRows"] if not row["nativeQualified"]
    )
    observed["unqualified"]["signalNative"] = sum(
        1 for row in observed["signalRows"] if not row["nativeQualified"]
    )
    observed["skipCounts"]["invocation"] = sum(
        row["skips"] for row in observed["invocationRows"]
    )
    observed["skipCounts"]["signal"] = sum(
        row["skips"] for row in observed["signalRows"]
    )
    observed["skipCounts"]["total"] = (
        observed["skipCounts"]["invocation"]
        + observed["skipCounts"]["signal"]
        + observed["skipCounts"]["replay"]
    )
    invocation_ok = all(
        row["passed"] for row in observed["invocationRows"]
    )
    signal_counts = {
        name: sum(1 for row in observed["signalRows"] if row["scenario"] == name)
        for name in SIGNAL_SCENARIOS
    }
    expected_signal_counts = {
        "sendReceive": len(SDKS) ** 2,
        "roundRobin": 1,
        "rollover": len(SDKS) ** 2,
        "dedupe": len(SDKS) ** 2,
        "receiptClose": len(SDKS) * (len(SDKS) - 1),
    }
    signal_coverage_ok = signal_counts == expected_signal_counts
    signal_codes_ok = all(
        codes == ["generation_closed"]
        for codes in observed["signalCodes"].get("generationClosed", {}).values()
    ) and all(
        codes == ["conflict"]
        for codes in observed["signalCodes"].get("conflict", {}).values()
    )
    signal_ok = signal_coverage_ok and signal_codes_ok and all(
        row["passed"] for row in observed["signalRows"]
    )
    signal_scenarios = {
        name: all(
            row["passed"]
            for row in observed["signalRows"]
            if row["scenario"] == name
        )
        for name in SIGNAL_SCENARIOS
    }
    replay_ok = all(
        row["outcome"].lower() == "completed"
        for row in observed["replayRows"]
        if row["qualified"]
    )
    observed["acceptance"] = {
        "objects": objects_ok,
        "turns": turns_ok,
        "fifo": fifo_ok,
        "actors": actors_ok,
        "invocation": invocation_ok,
        "signal": signal_ok,
        "signalCoverage": signal_counts,
        "signalScenarios": signal_scenarios,
        "sameSdkReplay": replay_ok,
        "crossSdkReplayProbed": len(observed["replayRows"]) == len(SDKS) ** 2,
        "passed": objects_ok and turns_ok and fifo_ok and actors_ok and invocation_ok and signal_ok and replay_ok,
        "expectations": EXPECTED,
        "signalExpectations": SIGNAL_EXPECTED,
    }
    write_report(Path(args.output) if args.output else INTEROP / "observed.json", observed)
    if args.strict and not observed["acceptance"]["passed"]:
        return 1
    return 0


def write_report(output: Path, observed: dict) -> None:
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(observed, indent=2, sort_keys=True) + "\n")
    print(f"wrote {output}")


def aggregate_invocation(rows: list[dict], engine_revision: str) -> list[dict]:
    grouped: dict[tuple, dict] = {}
    for row in rows:
        transport = row.get("transport", {"request": "connect", "delivery": "nats"})
        key = (
            row.get("client"),
            row.get("worker"),
            transport.get("request"),
            transport.get("delivery"),
            row.get("codec"),
            row.get("qualification"),
        )
        group = grouped.setdefault(
            key,
            {
                "client": row.get("client"),
                "worker": row.get("worker"),
                "writer": row.get("worker"),
                "reader": row.get("client"),
                "transport": transport,
                "codec": row.get("codec"),
                "qualification": row.get("qualification"),
                "nativeQualified": row.get("nativeQualified"),
                "engineRevision": engine_revision,
                "scenarios": {},
            },
        )
        scenario = row.get("scenario", "unknown")
        group["scenarios"][scenario] = {
            key: value
            for key, value in row.items()
            if key
            in {
                "outcome",
                "value",
                "error",
                "observedState",
                "rejectionDetail",
                "durationMs",
                "rootId",
                "command",
            }
        }
    result = []
    for group in grouped.values():
        group["skips"] = 4 - len(group["scenarios"])
        for name, scenario in group["scenarios"].items():
            expected = EXPECTED.get(name)
            scenario["expected"] = expected
            scenario["passed"] = scenario.get("outcome") == expected
        group["passed"] = all(
            scenario["passed"] for scenario in group["scenarios"].values()
        )
        group["outcome"] = "ok" if group["passed"] else "error"
        result.append(group)
    return sorted(
        result,
        key=lambda row: (
            SDKS.index(row["client"]),
            SDKS.index(row["worker"]),
            row["transport"]["request"],
        ),
    )


if __name__ == "__main__":
    sys.exit(main())
