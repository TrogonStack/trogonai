#!/usr/bin/env python3
"""Exercise engine and SDK version skew against disposable NATS brokers.

The harness uses real durable-nats engine binaries, a real NATS 2.14.6
container, and the Python, TypeScript, Rust, and Elixir SDKs. It writes
sanitized JSON and removes every container and process it starts.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from collections import Counter
from pathlib import Path
from typing import Any, Callable


sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[2]
DRIVER = Path(__file__).with_name("sdk_driver.py")
TS_DRIVER = Path(__file__).with_name("ts_driver.mjs")
ELIXIR_DRIVER = Path(__file__).with_name("elixir_driver.exs")
RUST_DRIVER = (
    Path(__file__).with_name("rust_driver") / "target" / "debug" / "compat-rust-driver"
)
CASES = (
    "default-worker-on-new-engine",
    "old-engine-capability-gate",
    "mixed-workers-on-new-engine",
    "rollback-retained-run",
    "old-sdk-default-worker-on-new-engine",
    "old-sdk-retained-run-old-to-new",
    "old-sdk-to-new-sdk-retained-run",
    "ts-default-worker-on-old-engine",
    "ts-old-engine-capability-gate",
    "ts-external-wait-old-to-new",
    "ts-timer-old-to-new",
    "ts-mixed-workers-on-new-engine",
    "rust-default-worker-on-old-engine",
    "rust-old-engine-capability-gate",
    "rust-external-wait-old-to-new",
    "rust-timer-old-to-new",
    "rust-mixed-workers-on-new-engine",
    "elixir-default-worker-on-old-engine",
    "elixir-old-engine-capability-gate",
    "elixir-external-wait-old-to-new",
    "elixir-timer-old-to-new",
    "elixir-mixed-workers-on-new-engine",
)
COMMAND_TEMPLATE = (
    "python3 conformance/compatibility/run_compatibility.py"
    " --case {case}"
    " --new-engine <new-engine>"
    " --old-engine <old-engine>"
    " --python-sdk-source <python-sdk-source>"
    " --old-python-sdk-source <old-python-sdk-source>"
    " --ts-sdk-source <ts-sdk-source>"
    " --rust-sdk-source <rust-sdk-source>"
    " --elixir-sdk-source <elixir-sdk-source>"
    " --new-revision {new_revision}"
    " --old-revision {old_revision}"
    " --sdk-revision {sdk_revision}"
    " --old-sdk-revision {old_sdk_revision}"
)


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


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sdk_source_digest(source: Path) -> str:
    digest = hashlib.sha256()
    for path in sorted(source.rglob("*.py")):
        digest.update(path.relative_to(source).as_posix().encode())
        digest.update(b"\0")
        digest.update(path.read_bytes())
        digest.update(b"\0")
    return digest.hexdigest()


def source_digest(source: Path, patterns: tuple[str, ...]) -> str:
    digest = hashlib.sha256()
    files: set[Path] = set()
    for pattern in patterns:
        files.update(path for path in source.glob(pattern) if path.is_file())
    for path in sorted(files):
        digest.update(path.relative_to(source).as_posix().encode())
        digest.update(b"\0")
        digest.update(path.read_bytes())
        digest.update(b"\0")
    return digest.hexdigest()


def read_json_version(path: Path) -> str | None:
    try:
        value = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError):
        return None
    version = value.get("version")
    return str(version) if version is not None else None


def read_pattern_version(path: Path, pattern: str) -> str | None:
    try:
        match = re.search(pattern, path.read_text(), re.MULTILINE)
    except OSError:
        return None
    return match.group(1) if match else None


def sanitize(value: Any) -> Any:
    if isinstance(value, str):
        value = re.sub("/" + r"Users/[^\s\"']+", "<local-path>", value)
        value = re.sub("/" + r"Volumes/[^\s\"']+", "<local-path>", value)
        value = re.sub("/" + r"(?:private/)?tmp/[^\s\"']+", "<local-path>", value)
        value = re.sub("/" + r"var/folders/[^\s\"']+", "<local-path>", value)
        value = re.sub("/" + r"home/[^\s\"']+", "<local-path>", value)
        return value
    if isinstance(value, list):
        return [sanitize(item) for item in value]
    if isinstance(value, dict):
        return {key: sanitize(item) for key, item in value.items()}
    return value


class Broker:
    def __init__(self, work_dir: Path) -> None:
        self.port = free_port()
        self.url = f"nats://127.0.0.1:{self.port}"
        self.name = f"durable-compat-{os.getpid()}-{uuid.uuid4().hex[:8]}"
        self.log_path = work_dir / "broker.log"
        self.started = False

    def start(self) -> None:
        with self.log_path.open("w") as log:
            subprocess.run(
                [
                    "docker",
                    "run",
                    "--rm",
                    "-d",
                    "--name",
                    self.name,
                    "-p",
                    f"127.0.0.1:{self.port}:4222",
                    "nats:2.14.6",
                    "-js",
                ],
                check=True,
                stdout=log,
                stderr=subprocess.STDOUT,
                text=True,
                timeout=60,
            )
        self.started = True
        wait_tcp("127.0.0.1", self.port)

    def stop(self) -> None:
        if not self.started:
            return
        subprocess.run(
            ["docker", "stop", self.name],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=60,
        )
        self.started = False


class Engine:
    def __init__(
        self,
        new_binary: Path,
        old_binary: Path,
        nats_url: str,
        http_port: int,
        work_dir: Path,
    ) -> None:
        self.binaries = {"new": new_binary, "old": old_binary}
        self.nats_url = nats_url
        self.http_port = http_port
        self.http_url = f"http://127.0.0.1:{http_port}"
        self.work_dir = work_dir
        self.process: subprocess.Popen[str] | None = None
        self.log_handle: Any = None
        self.kind: str | None = None

    def start(self, kind: str) -> None:
        self.stop()
        binary = self.binaries[kind]
        log_path = self.work_dir / f"engine-{kind}-{int(time.time() * 1000)}.log"
        self.log_handle = log_path.open("w")
        self.process = subprocess.Popen(
            [
                str(binary),
                "connect-serve",
                "--nats-url",
                self.nats_url,
                "--http-addr",
                f"127.0.0.1:{self.http_port}",
                "--partitions",
                "1",
            ],
            cwd=binary.parent,
            stdout=self.log_handle,
            stderr=subprocess.STDOUT,
            text=True,
        )
        self.kind = kind
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(
                    f"{kind} engine exited with {self.process.returncode}: "
                    f"{sanitize(log_path.read_text()[-2000:])}"
                )
            try:
                wait_tcp("127.0.0.1", self.http_port, timeout=0.5)
                return
            except TimeoutError:
                time.sleep(0.1)
        raise TimeoutError(f"{kind} engine did not open its HTTP listener")

    def stop(self) -> None:
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=10)
        self.process = None
        self.kind = None
        if self.log_handle is not None:
            self.log_handle.close()
            self.log_handle = None


class WorkerHandle:
    def __init__(self, client: Any, worker: Any, task: asyncio.Task[None]) -> None:
        self.client = client
        self.worker = worker
        self.task = task

    async def stop(self) -> None:
        if not self.task.done():
            self.task.cancel()
        await asyncio.gather(self.task, return_exceptions=True)
        await self.client.close()


class ObservedCaseFailure(Exception):
    def __init__(self, observed: dict[str, Any]) -> None:
        self.observed = observed
        super().__init__(str(observed.get("error") or "case failed"))


def signal_process_group(process: asyncio.subprocess.Process, sig: int) -> None:
    try:
        os.killpg(process.pid, sig)
    except ProcessLookupError:
        pass


def sdk_driver_command(
    sdk_source: Path,
    role: str,
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    extra: list[str],
) -> list[str]:
    return [
        "mise",
        "exec",
        "--",
        "uv",
        "run",
        "--frozen",
        "--extra",
        "dev",
        "python",
        "-B",
        str(DRIVER),
        "--sdk-source",
        str(sdk_source),
        "--role",
        role,
        "--nats-url",
        nats_url,
        "--http-url",
        http_url,
        "--group",
        group,
        "--pid",
        pid,
        *extra,
    ]


def sdk_driver_environment() -> dict[str, str]:
    environment = os.environ.copy()
    environment.pop("VIRTUAL_ENV", None)
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    return environment


async def run_sdk_driver(
    sdk_source: Path,
    role: str,
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    extra: list[str],
    timeout: float = 60.0,
) -> dict[str, Any]:
    process = await asyncio.create_subprocess_exec(
        *sdk_driver_command(sdk_source, role, nats_url, http_url, group, pid, extra),
        cwd=sdk_source.parent,
        env=sdk_driver_environment(),
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
        start_new_session=True,
    )
    try:
        stdout, stderr = await asyncio.wait_for(process.communicate(), timeout=timeout)
    except TimeoutError:
        signal_process_group(process, signal.SIGKILL)
        await process.wait()
        raise TimeoutError(f"{role} subprocess did not finish")
    if process.returncode != 0:
        detail = sanitize(stderr.decode(errors="replace")[-3000:])
        raise RuntimeError(
            f"{role} subprocess exited {process.returncode}: {detail}"
        )
    lines = [line for line in stdout.decode().splitlines() if line.strip()]
    if not lines:
        raise RuntimeError(f"{role} subprocess produced no JSON")
    try:
        return json.loads(lines[-1])
    except json.JSONDecodeError as error:
        raise RuntimeError(
            f"{role} subprocess produced invalid JSON: {lines[-1]}"
        ) from error


class SdkWorkerHandle:
    def __init__(
        self,
        process: asyncio.subprocess.Process,
        log_handle: Any,
        log_path: Path,
        role: str,
    ) -> None:
        self.process = process
        self.log_handle = log_handle
        self.log_path = log_path
        self.role = role
        self.stopped = False

    @classmethod
    async def start(
        cls,
        sdk_source: Path,
        role: str,
        label: str,
        nats_url: str,
        http_url: str,
        group: str,
        pid: str,
        work_dir: Path,
    ) -> "SdkWorkerHandle":
        log_path = work_dir / f"{role}-{pid}-{uuid.uuid4().hex[:8]}.log"
        log_handle = log_path.open("w")
        process = await asyncio.create_subprocess_exec(
            *sdk_driver_command(
                sdk_source,
                role,
                nats_url,
                http_url,
                group,
                pid,
                ["--worker-label", label, "--timeout", "30"],
            ),
            cwd=sdk_source.parent,
            env=sdk_driver_environment(),
            stdout=asyncio.subprocess.PIPE,
            stderr=log_handle,
            start_new_session=True,
        )
        handle = cls(process, log_handle, log_path, role)
        try:
            assert process.stdout is not None
            line = await asyncio.wait_for(process.stdout.readline(), timeout=60)
            if not line:
                raise RuntimeError(
                    f"{role} exited before ready: {handle.log_tail()}"
                )
            ready = json.loads(line)
            if ready.get("event") != "ready":
                raise RuntimeError(f"{role} did not report ready: {ready}")
            return handle
        except Exception:
            await handle.stop()
            raise

    def log_tail(self) -> str:
        try:
            return sanitize(self.log_path.read_text()[-3000:])
        except OSError:
            return ""

    async def stop(self) -> None:
        if self.stopped:
            return
        self.stopped = True
        if self.process.returncode is None:
            signal_process_group(self.process, signal.SIGTERM)
            try:
                await asyncio.wait_for(self.process.wait(), timeout=10)
            except TimeoutError:
                signal_process_group(self.process, signal.SIGKILL)
                await self.process.wait()
        self.log_handle.close()


def driver_environment() -> dict[str, str]:
    environment = os.environ.copy()
    environment.pop("VIRTUAL_ENV", None)
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    environment["NODE_NO_WARNINGS"] = "1"
    return environment


async def read_json_line(
    stream: Any,
    timeout: float,
) -> dict[str, Any] | None:
    deadline = time.monotonic() + timeout
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("timed out waiting for a JSON line")
        line = await asyncio.wait_for(stream.readline(), timeout=remaining)
        if not line:
            return None
        try:
            return json.loads(line)
        except json.JSONDecodeError:
            continue


async def run_driver_command(
    command: list[str],
    cwd: Path,
    role: str,
    timeout: float = 90.0,
) -> dict[str, Any]:
    process = await asyncio.create_subprocess_exec(
        *command,
        cwd=cwd,
        env=driver_environment(),
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
        start_new_session=True,
    )
    try:
        stdout, stderr = await asyncio.wait_for(process.communicate(), timeout=timeout)
    except TimeoutError:
        signal_process_group(process, signal.SIGKILL)
        await process.wait()
        raise TimeoutError(f"{role} subprocess did not finish")
    if process.returncode != 0:
        detail = sanitize(stderr.decode(errors="replace")[-3000:])
        raise RuntimeError(f"{role} subprocess exited {process.returncode}: {detail}")
    lines = [line for line in stdout.decode().splitlines() if line.strip()]
    if not lines:
        raise RuntimeError(f"{role} subprocess produced no JSON")
    for line in reversed(lines):
        try:
            return json.loads(line)
        except json.JSONDecodeError:
            continue
    raise RuntimeError(f"{role} subprocess produced no JSON: {lines[-1]}")


class DriverWorkerHandle:
    def __init__(
        self,
        process: asyncio.subprocess.Process,
        log_handle: Any,
        log_path: Path,
        role: str,
    ) -> None:
        self.process = process
        self.log_handle = log_handle
        self.log_path = log_path
        self.role = role
        self.stopped = False
        self.startup: dict[str, Any] = {}

    @classmethod
    async def start(
        cls,
        command: list[str],
        cwd: Path,
        role: str,
        work_dir: Path,
    ) -> "DriverWorkerHandle":
        log_path = work_dir / f"{role}-{uuid.uuid4().hex[:8]}.log"
        log_handle = log_path.open("w")
        process = await asyncio.create_subprocess_exec(
            *command,
            cwd=cwd,
            env=driver_environment(),
            stdout=asyncio.subprocess.PIPE,
            stderr=log_handle,
            start_new_session=True,
        )
        handle = cls(process, log_handle, log_path, role)
        try:
            assert process.stdout is not None
            ready = await read_json_line(process.stdout, 90)
            if ready is None:
                raise RuntimeError(f"{role} exited before ready: {handle.log_tail()}")
            if ready.get("event") != "ready":
                raise RuntimeError(f"{role} did not report ready: {ready}")
            handle.startup = ready
            return handle
        except Exception:
            await handle.stop()
            raise

    def log_tail(self) -> str:
        try:
            return sanitize(self.log_path.read_text()[-3000:])
        except OSError:
            return ""

    async def stop(self) -> None:
        if self.stopped:
            return
        self.stopped = True
        if self.process.returncode is None:
            signal_process_group(self.process, signal.SIGTERM)
            try:
                await asyncio.wait_for(self.process.wait(), timeout=10)
            except TimeoutError:
                signal_process_group(self.process, signal.SIGKILL)
                await self.process.wait()
        self.log_handle.close()


async def probe_driver_worker(
    command: list[str],
    cwd: Path,
    role: str,
    work_dir: Path,
) -> tuple[dict[str, Any], DriverWorkerHandle | None]:
    log_path = work_dir / f"{role}-probe-{uuid.uuid4().hex[:8]}.log"
    log_handle = log_path.open("w")
    process = await asyncio.create_subprocess_exec(
        *command,
        cwd=cwd,
        env=driver_environment(),
        stdout=asyncio.subprocess.PIPE,
        stderr=log_handle,
        start_new_session=True,
    )
    handle = DriverWorkerHandle(process, log_handle, log_path, role)
    try:
        assert process.stdout is not None
        payload = await read_json_line(process.stdout, 90)
    except Exception:
        await handle.stop()
        raise
    if payload is None:
        tail = handle.log_tail()
        await handle.stop()
        raise RuntimeError(f"{role} exited before reporting startup: {tail}")
    if payload.get("event") == "ready":
        handle.startup = payload
        return payload, handle
    await asyncio.wait_for(process.wait(), timeout=30)
    log_handle.close()
    handle.stopped = True
    return payload, None


async def wait_until(predicate: Callable[[], bool], timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        await asyncio.sleep(0.05)
    raise TimeoutError("condition did not become true")


async def start_worker(
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    register: Callable[[Any], None],
    required_capabilities: set[str] | None = None,
) -> WorkerHandle:
    client = await Client.connect(nats_url, http_url, group=group, pid=pid)
    worker = client.worker(required_capabilities=required_capabilities)
    register(worker)
    task = asyncio.create_task(worker.start())
    try:
        await wait_until(
            lambda: worker._subscription is not None or task.done(), timeout=20
        )
    except Exception:
        if not task.done():
            task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await client.close()
        raise
    if task.done():
        error = task.exception()
        await client.close()
        raise RuntimeError(f"worker failed to start: {error}")
    return WorkerHandle(client, worker, task)


async def task_state(client: Any, task_id: str) -> str:
    response = await client._network.send(_make_envelope("task.get", {"id": task_id}))
    return str(response.data["task"]["state"])


async def case_default_worker_on_new_engine(
    engine: Engine, nats_url: str, http_url: str, new_revision: str
) -> dict[str, Any]:
    await asyncio.to_thread(engine.start, "new")
    group = "compat-default-new"
    root_id = "compat-default-new-run"
    client = await Client.connect(nats_url, http_url, group=group, pid="compat-client")
    worker_handle: WorkerHandle | None = None
    try:
        connect_info = await client.engine_info()
        nats_network = await NatsNetwork.connect(nats_url, group)
        try:
            nats_info = await discover_engine(nats_network)
        finally:
            await nats_network.close()

        def register(worker: Any) -> None:
            def echo(_ctx: Any, value: Any) -> Any:
                return {"worker": "default", "value": value}

            worker.register("compat_echo", echo)

        worker_handle = await start_worker(
            nats_url,
            http_url,
            group,
            "compat-default-worker",
            register,
        )
        handle = await client.workflows.start(root_id, "compat_echo", [{"case": 1}])
        result = await asyncio.wait_for(handle.result(), timeout=20)
        assert result == {"worker": "default", "value": {"case": 1}}
        assert worker_handle.worker.engine_info is None
        assert connect_info.capabilities == frozenset(
            {
                "engine.info.v1",
                "promise.settlement_sequence.v1",
                "task.attempt.v1",
            }
        )
        assert nats_info.capabilities == connect_info.capabilities
        return {
            "engine": "new",
            "sdkRevision": new_revision,
            "workerMode": "default, no capability sets",
            "workerDiscoveryProbe": False,
            "connectDiscovery": {
                "protocolVersion": connect_info.protocol_version,
                "engineVersion": connect_info.engine_version,
                "capabilities": sorted(connect_info.capabilities),
                "scope": connect_info.scope,
            },
            "natsDiscovery": {
                "protocolVersion": nats_info.protocol_version,
                "capabilities": sorted(nats_info.capabilities),
                "scope": nats_info.scope,
            },
            "result": result,
        }
    finally:
        if worker_handle is not None:
            await worker_handle.stop()
        await client.close()


async def case_old_engine_capability_gate(
    engine: Engine, nats_url: str, http_url: str, new_revision: str
) -> dict[str, Any]:
    await asyncio.to_thread(engine.start, "old")
    group = "compat-old-gate"
    gated_calls: list[str] = []
    gated_client = await Client.connect(nats_url, http_url, group=group, pid="compat-gated")
    gated_error: dict[str, Any] = {}
    try:
        gated = gated_client.worker(required_capabilities={"engine.info.v1"})

        def gated_fn(_ctx: Any) -> str:
            gated_calls.append("called")
            return "gated"

        gated.register("compat_probe", gated_fn)
        try:
            await asyncio.wait_for(gated.start(), timeout=30)
        except EngineIncompatibleError as error:
            cause = error.__cause__
            gated_error = {
                "type": type(error).__name__,
                "message": str(error),
                "legacyStatus": getattr(cause, "status", None),
                "missingCapabilities": sorted(error.missing_capabilities),
            }
        else:
            raise AssertionError("capability-gated worker unexpectedly started")
        assert not gated_calls
    finally:
        await gated_client.close()

    client = await Client.connect(nats_url, http_url, group=group, pid="compat-client")
    worker_handle: WorkerHandle | None = None
    try:
        def register(worker: Any) -> None:
            worker.register("compat_probe", lambda _ctx: "default-old")

        worker_handle = await start_worker(
            nats_url,
            http_url,
            group,
            "compat-default-old",
            register,
        )
        handle = await client.workflows.start("compat-old-gate-run", "compat_probe", [])
        result = await asyncio.wait_for(handle.result(), timeout=20)
        assert result == "default-old"
        assert not gated_calls
        return {
            "engine": "old",
            "sdkRevision": new_revision,
            "requiredCapability": "engine.info.v1",
            "gatedWorker": gated_error,
            "gatedUserCodeCalls": len(gated_calls),
            "defaultWorkerResult": result,
        }
    finally:
        if worker_handle is not None:
            await worker_handle.stop()
        await client.close()


async def case_mixed_workers_on_new_engine(
    engine: Engine, nats_url: str, http_url: str, new_revision: str
) -> dict[str, Any]:
    await asyncio.to_thread(engine.start, "new")
    group = "compat-mixed"
    default_handle: WorkerHandle | None = None
    gated_handle: WorkerHandle | None = None
    client = await Client.connect(nats_url, http_url, group=group, pid="compat-client")
    try:
        def register_default(worker: Any) -> None:
            worker.register(
                "compat_mixed", lambda _ctx, value: {"worker": "default", "value": value}
            )

        def register_gated(worker: Any) -> None:
            worker.register(
                "compat_mixed", lambda _ctx, value: {"worker": "gated", "value": value}
            )

        default_handle = await start_worker(
            nats_url,
            http_url,
            group,
            "compat-mixed-default",
            register_default,
        )
        gated_handle = await start_worker(
            nats_url,
            http_url,
            group,
            "compat-mixed-gated",
            register_gated,
            required_capabilities={"engine.info.v1"},
        )
        await asyncio.sleep(0.5)
        counts: Counter[str] = Counter()
        values: list[Any] = []
        for index in range(12):
            handle = await client.workflows.start(
                f"compat-mixed-run-{index}", "compat_mixed", [index]
            )
            result = await asyncio.wait_for(handle.result(), timeout=20)
            assert result["value"] == index
            counts[result["worker"]] += 1
            values.append(result)
        assert counts["default"] > 0, dict(counts)
        assert counts["gated"] > 0, dict(counts)
        return {
            "engine": "new",
            "sdkRevision": new_revision,
            "workerModes": ["default", "required engine.info.v1"],
            "invocations": len(values),
            "servedBy": dict(sorted(counts.items())),
            "gatedWorkerDiscovery": {
                "protocolVersion": gated_handle.worker.engine_info.protocol_version,
                "capabilities": sorted(gated_handle.worker.engine_info.capabilities),
            },
        }
    finally:
        if gated_handle is not None:
            await gated_handle.stop()
        if default_handle is not None:
            await default_handle.stop()
        await client.close()


async def case_rollback_retained_run(
    engine: Engine, nats_url: str, http_url: str, new_revision: str
) -> dict[str, Any]:
    await asyncio.to_thread(engine.start, "new")
    group = "compat-rollback"
    root_id = "compat-rollback-run"
    wait_id = "compat-rollback/approval"
    client = await Client.connect(nats_url, http_url, group=group, pid="compat-client")
    worker_handle: WorkerHandle | None = None
    try:
        def register(worker: Any) -> None:
            def approval(ctx: Any, approval_id: str) -> Any:
                decision = yield ctx.external(approval_id)
                return {"decision": decision, "completedBy": "default-worker"}

            worker.register("compat_approval", approval)

        worker_handle = await start_worker(
            nats_url,
            http_url,
            group,
            "compat-rollback-worker",
            register,
        )
        handle = await client.workflows.start(root_id, "compat_approval", [wait_id])
        deadline = time.monotonic() + 20
        state = await task_state(client, root_id)
        while state != "suspended" and time.monotonic() < deadline:
            await asyncio.sleep(0.1)
            state = await task_state(client, root_id)
        assert state == "suspended", state
        wait_before = await client.waits.get(wait_id)
        assert wait_before.is_pending

        await asyncio.to_thread(engine.start, "old")
        retained = await client.workflows.get(root_id)
        assert retained.is_pending
        await client.waits.resolve(wait_id, {"approved": True})
        try:
            result = await asyncio.wait_for(handle.result(), timeout=30)
            completed = True
            error = None
        except Exception as caught:
            result = None
            completed = False
            error = f"{type(caught).__name__}: {caught}"
        final = await client.workflows.get(root_id)
        assert completed, error
        assert final.state == "resolved", final.state
        return {
            "startedOn": "new",
            "resumedOn": "old",
            "sdkRevision": new_revision,
            "suspendedStateBeforeRollback": state,
            "retainedStateAfterOldEngineStart": retained.state,
            "externalWaitSettledThrough": "old",
            "runCompleted": completed,
            "result": result,
            "finalState": final.state,
            "error": error,
        }
    finally:
        if worker_handle is not None:
            await worker_handle.stop()
        await client.close()


async def start_old_sdk_retained_run(
    engine: Engine,
    nats_url: str,
    http_url: str,
    old_sdk_source: Path,
    group: str,
    root_id: str,
    wait_id: str,
    work_dir: Path,
) -> tuple[SdkWorkerHandle, dict[str, Any]]:
    await asyncio.to_thread(engine.start, "old")
    worker = await SdkWorkerHandle.start(
        old_sdk_source,
        "retained-worker",
        "old-sdk-worker",
        nats_url,
        http_url,
        group,
        "compat-old-sdk-retained-worker",
        work_dir,
    )
    try:
        started = await run_sdk_driver(
            old_sdk_source,
            "start-retained",
            nats_url,
            http_url,
            group,
            "compat-old-sdk-retained-client",
            [
                "--root-id",
                root_id,
                "--wait-id",
                wait_id,
                "--timeout",
                "30",
            ],
        )
        assert started["taskState"] == "suspended", started
        assert started["waitState"] == "pending", started
        assert started["workflowState"] == "pending", started
        return worker, started
    except Exception:
        await worker.stop()
        raise


async def case_old_sdk_default_worker_on_new_engine(
    engine: Engine,
    nats_url: str,
    http_url: str,
    old_sdk_source: Path,
    old_sdk_revision: str,
    work_dir: Path,
) -> dict[str, Any]:
    await asyncio.to_thread(engine.start, "new")
    group = "compat-old-sdk-new-engine"
    root_id = "compat-old-sdk-new-engine-run"
    worker = await SdkWorkerHandle.start(
        old_sdk_source,
        "echo-worker",
        "old-sdk-default",
        nats_url,
        http_url,
        group,
        "compat-old-sdk-default-worker",
        work_dir,
    )
    try:
        completed = await run_sdk_driver(
            old_sdk_source,
            "run-echo",
            nats_url,
            http_url,
            group,
            "compat-old-sdk-client",
            [
                "--root-id",
                root_id,
                "--value-json",
                json.dumps({"case": "old-sdk"}),
                "--timeout",
                "30",
            ],
        )
        expected = {"worker": "old-sdk-default", "value": {"case": "old-sdk"}}
        assert completed["result"] == expected, completed
        assert completed["finalState"] == "resolved", completed
        return {
            "engine": "new",
            "sdkRevision": old_sdk_revision,
            "sdkVersion": read_sdk_version(old_sdk_source),
            "workerMode": "default, no discovery API",
            "result": completed["result"],
            "finalState": completed["finalState"],
        }
    finally:
        await worker.stop()


async def case_old_sdk_retained_run_old_to_new(
    engine: Engine,
    nats_url: str,
    http_url: str,
    old_sdk_source: Path,
    old_sdk_revision: str,
    work_dir: Path,
) -> dict[str, Any]:
    group = "compat-old-sdk-retained-upgrade"
    root_id = "compat-old-sdk-retained-upgrade-run"
    wait_id = f"{root_id}/0"
    worker, started = await start_old_sdk_retained_run(
        engine,
        nats_url,
        http_url,
        old_sdk_source,
        group,
        root_id,
        wait_id,
        work_dir,
    )
    try:
        await asyncio.to_thread(engine.start, "new")
        assert worker.process.returncode is None, worker.log_tail()
        retained = await run_sdk_driver(
            old_sdk_source,
            "inspect-retained",
            nats_url,
            http_url,
            group,
            "compat-old-sdk-retained-client",
            ["--root-id", root_id, "--wait-id", wait_id],
        )
        assert retained["taskState"] == "suspended", retained
        assert retained["workflowState"] == "pending", retained
        assert retained["waitState"] == "pending", retained

        settled = await run_sdk_driver(
            old_sdk_source,
            "settle-wait",
            nats_url,
            http_url,
            group,
            "compat-old-sdk-retained-client",
            [
                "--wait-id",
                wait_id,
                "--value-json",
                json.dumps({"approved": True}),
            ],
        )
        assert settled["waitState"] == "resolved", settled
        completed = await run_sdk_driver(
            old_sdk_source,
            "await-result",
            nats_url,
            http_url,
            group,
            "compat-old-sdk-retained-client",
            ["--root-id", root_id, "--timeout", "30"],
        )
        expected = {
            "decision": {"approved": True},
            "completedBy": "old-sdk-worker",
        }
        assert completed["result"] == expected, completed
        assert completed["finalState"] == "resolved", completed
        return {
            "startedOn": "old",
            "resumedOn": "new",
            "sdkRevision": old_sdk_revision,
            "suspension": "lfc call on a pre-created external promise",
            "suspendedStateBeforeUpgrade": started["taskState"],
            "retainedStateAfterNewEngineStart": retained["workflowState"],
            "waitStateAfterNewEngineStart": retained["waitState"],
            "externalWaitSettledThrough": "new",
            "runCompleted": True,
            "result": completed["result"],
            "finalState": completed["finalState"],
            "error": None,
        }
    finally:
        await worker.stop()


async def case_old_sdk_to_new_sdk_retained_run(
    engine: Engine,
    nats_url: str,
    http_url: str,
    old_sdk_source: Path,
    new_sdk_source: Path,
    old_sdk_revision: str,
    new_revision: str,
    work_dir: Path,
) -> dict[str, Any]:
    group = "compat-old-to-new-sdk-retained"
    root_id = "compat-old-to-new-sdk-retained-run"
    wait_id = f"{root_id}/0"
    observed: dict[str, Any] = {
        "startedOn": "old",
        "resumedOn": "new",
        "writerSdkRevision": old_sdk_revision,
        "workerSdkRevision": new_revision,
        "suspension": "lfc call on a pre-created external promise",
        "externalWaitSettledThrough": "new",
        "runCompleted": False,
        "result": None,
        "error": None,
    }
    old_worker: SdkWorkerHandle | None = None
    new_worker: SdkWorkerHandle | None = None
    try:
        old_worker, started = await start_old_sdk_retained_run(
            engine,
            nats_url,
            http_url,
            old_sdk_source,
            group,
            root_id,
            wait_id,
            work_dir,
        )
        observed["suspendedStateBeforeUpgrade"] = started["taskState"]
        await asyncio.to_thread(engine.start, "new")
        retained = await run_sdk_driver(
            old_sdk_source,
            "inspect-retained",
            nats_url,
            http_url,
            group,
            "compat-old-sdk-retained-client",
            ["--root-id", root_id, "--wait-id", wait_id],
        )
        assert retained["taskState"] == "suspended", retained
        assert retained["workflowState"] == "pending", retained
        assert retained["waitState"] == "pending", retained
        observed["retainedStateAfterNewEngineStart"] = retained["workflowState"]
        observed["waitStateAfterNewEngineStart"] = retained["waitState"]

        await old_worker.stop()
        old_worker = None
        new_worker = await SdkWorkerHandle.start(
            new_sdk_source,
            "retained-worker",
            "new-sdk-worker",
            nats_url,
            http_url,
            group,
            "compat-new-sdk-retained-worker",
            work_dir,
        )
        settled = await run_sdk_driver(
            new_sdk_source,
            "settle-wait",
            nats_url,
            http_url,
            group,
            "compat-new-sdk-retained-client",
            [
                "--wait-id",
                wait_id,
                "--value-json",
                json.dumps({"approved": True}),
            ],
        )
        assert settled["waitState"] == "resolved", settled
        observed["waitStateAfterSettlement"] = settled["waitState"]
        completed = await run_sdk_driver(
            new_sdk_source,
            "await-result",
            nats_url,
            http_url,
            group,
            "compat-new-sdk-retained-client",
            ["--root-id", root_id, "--timeout", "30"],
        )
        observed["result"] = completed["result"]
        observed["finalState"] = completed["finalState"]
        expected = {
            "decision": {"approved": True},
            "completedBy": "new-sdk-worker",
        }
        assert completed["result"] == expected, completed
        assert completed["finalState"] == "resolved", completed
        observed["runCompleted"] = True
        return observed
    except Exception as caught:
        observed["error"] = f"{type(caught).__name__}: {caught}"
        try:
            final = await run_sdk_driver(
                new_sdk_source,
                "inspect-retained",
                nats_url,
                http_url,
                group,
                "compat-new-sdk-retained-client",
                ["--root-id", root_id, "--wait-id", wait_id],
            )
            observed["taskState"] = final["taskState"]
            observed["waitStateAfterSettlement"] = final["waitState"]
            observed["finalState"] = final["workflowState"]
        except Exception as inspect_error:
            observed["inspectionError"] = (
                f"{type(inspect_error).__name__}: {inspect_error}"
            )
        raise ObservedCaseFailure(observed) from caught
    finally:
        if old_worker is not None:
            await old_worker.stop()
        if new_worker is not None:
            await new_worker.stop()


LANGUAGE_CASE_PREFIX = {
    "typescript": "ts",
    "rust": "rust",
    "elixir": "elixir",
}


def language_sdk_source(language: str, args: argparse.Namespace) -> Path:
    if language == "typescript":
        return Path(args.ts_sdk_source).resolve()
    if language == "rust":
        return Path(args.rust_sdk_source).resolve()
    if language == "elixir":
        return Path(args.elixir_sdk_source).resolve()
    raise ValueError(language)


def language_driver_command(
    language: str,
    args: argparse.Namespace,
    role: str,
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    extra: list[str],
) -> tuple[list[str], Path]:
    source = language_sdk_source(language, args)
    if language == "typescript":
        command = [
            "mise",
            "exec",
            "--",
            "node",
            str(TS_DRIVER),
            "--sdk-dist",
            str(source / "dist" / "index.js"),
        ]
    elif language == "rust":
        binary = (
            Path(args.rust_driver_binary).resolve()
            if args.rust_driver_binary
            else RUST_DRIVER
        )
        command = ["mise", "exec", "--", str(binary)]
    elif language == "elixir":
        command = ["mise", "exec", "--", "mix", "run", str(ELIXIR_DRIVER)]
    else:
        raise ValueError(language)
    command += [
        "--role",
        role,
        "--nats-url",
        nats_url,
        "--http-url",
        http_url,
        "--group",
        group,
        "--pid",
        pid,
        *extra,
    ]
    return command, source


async def run_language_driver(
    language: str,
    args: argparse.Namespace,
    role: str,
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    extra: list[str],
    timeout: float = 90.0,
) -> dict[str, Any]:
    command, cwd = language_driver_command(
        language, args, role, nats_url, http_url, group, pid, extra
    )
    return await run_driver_command(command, cwd, f"{language}:{role}", timeout)


async def start_language_worker(
    language: str,
    args: argparse.Namespace,
    mode: str,
    label: str,
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    work_dir: Path,
) -> DriverWorkerHandle:
    invocation_log = work_dir / f"{language}-{mode}-invocations.log"
    command, cwd = language_driver_command(
        language,
        args,
        "worker",
        nats_url,
        http_url,
        group,
        pid,
        [
            "--mode",
            mode,
            "--worker-label",
            label,
            "--invocation-log",
            str(invocation_log),
        ],
    )
    return await DriverWorkerHandle.start(
        command, cwd, f"{language}-worker-{mode}", work_dir
    )


async def probe_language_worker(
    language: str,
    args: argparse.Namespace,
    mode: str,
    label: str,
    nats_url: str,
    http_url: str,
    group: str,
    pid: str,
    work_dir: Path,
) -> tuple[dict[str, Any], DriverWorkerHandle | None, Path]:
    invocation_log = work_dir / f"{language}-{mode}-probe-invocations.log"
    command, cwd = language_driver_command(
        language,
        args,
        "worker",
        nats_url,
        http_url,
        group,
        pid,
        [
            "--mode",
            mode,
            "--worker-label",
            label,
            "--invocation-log",
            str(invocation_log),
        ],
    )
    payload, handle = await probe_driver_worker(
        command, cwd, f"{language}-worker-{mode}", work_dir
    )
    return payload, handle, invocation_log


def count_invocations(
    path: Path, event: str, function: str, detail: str | None = None
) -> int:
    try:
        lines = path.read_text().splitlines()
    except OSError:
        return 0
    expected = f"{event}:{function}"
    if detail is not None:
        expected = f"{expected}:{detail}"
    return sum(1 for line in lines if line == expected)


def language_observed_base(
    language: str,
    sdk_revision: str,
    sdk_version: str | None,
) -> dict[str, Any]:
    return {
        "sdk": language,
        "sdkRevision": sdk_revision,
        "sdkVersion": sdk_version,
    }


async def case_language_default_worker_on_old_engine(
    language: str,
    engine: Engine,
    nats_url: str,
    http_url: str,
    args: argparse.Namespace,
    sdk_version: str | None,
    work_dir: Path,
) -> dict[str, Any]:
    prefix = LANGUAGE_CASE_PREFIX[language]
    label = f"{prefix}-default"
    group = f"compat-{prefix}-old-default"
    root_id = f"compat-{prefix}-old-default-run"
    observed = {
        **language_observed_base(language, args.sdk_revision, sdk_version),
        "engine": "old",
        "workerMode": "default, no capability sets",
        "workerDiscoveryProbe": False,
    }
    worker: DriverWorkerHandle | None = None
    try:
        await asyncio.to_thread(engine.start, "old")
        worker = await start_language_worker(
            language,
            args,
            "default",
            label,
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-default-worker",
            work_dir,
        )
        completed = await run_language_driver(
            language,
            args,
            "run-simple",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-default-client",
            [
                "--root-id",
                root_id,
                "--value-json",
                json.dumps(21),
            ],
        )
        result = completed["result"]
        assert completed["finalState"] == "resolved", completed
        assert result["worker"] == label, result
        assert result["value"] == 21, result
        assert result["stepped"] == 42, result
        assert result["child"] == {"child": 42}, result
        completions = count_invocations(
            work_dir / f"{language}-default-invocations.log",
            "complete",
            "compat_simple",
        )
        assert completions == 1, completions
        observed.update(
            {
                "result": result,
                "finalState": completed["finalState"],
                "taskState": completed["taskState"],
                "workflowCompletions": completions,
            }
        )
        return observed
    except Exception as caught:
        observed["error"] = f"{type(caught).__name__}: {caught}"
        raise ObservedCaseFailure(observed) from caught
    finally:
        if worker is not None:
            await worker.stop()


async def case_language_old_engine_capability_gate(
    language: str,
    engine: Engine,
    nats_url: str,
    http_url: str,
    args: argparse.Namespace,
    sdk_version: str | None,
    work_dir: Path,
) -> dict[str, Any]:
    prefix = LANGUAGE_CASE_PREFIX[language]
    group = f"compat-{prefix}-old-gate"
    root_id = f"compat-{prefix}-old-gate-run"
    observed = {
        **language_observed_base(language, args.sdk_revision, sdk_version),
        "engine": "old",
        "requiredCapability": "engine.info.v1",
        "gatedWorkerStarted": False,
    }
    probe_handle: DriverWorkerHandle | None = None
    worker: DriverWorkerHandle | None = None
    try:
        await asyncio.to_thread(engine.start, "old")
        gated, probe_handle, probe_log = await probe_language_worker(
            language,
            args,
            "gated",
            f"{prefix}-gated",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-gated-worker",
            work_dir,
        )
        if probe_handle is not None:
            observed["gatedWorkerStarted"] = True
            observed["gatedWorker"] = gated
            observed["error"] = (
                "capability-requiring worker started against an engine that "
                "reported discovery"
            )
            raise ObservedCaseFailure(observed)
        assert gated.get("event") == "startup-error", gated
        assert gated.get("userCodeCalls") == 0, gated
        observed["gatedWorker"] = {
            key: gated.get(key)
            for key in (
                "type",
                "message",
                "status",
                "missingCapabilities",
                "userCodeCalls",
            )
        }
        observed["gatedUserCodeCalls"] = count_invocations(
            probe_log, "user-code", "compat_gated"
        )
        assert observed["gatedUserCodeCalls"] == 0, observed

        label = f"{prefix}-default"
        worker = await start_language_worker(
            language,
            args,
            "default",
            label,
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-default-worker",
            work_dir,
        )
        completed = await run_language_driver(
            language,
            args,
            "run-simple",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-default-client",
            [
                "--root-id",
                root_id,
                "--value-json",
                json.dumps(21),
            ],
        )
        result = completed["result"]
        assert completed["finalState"] == "resolved", completed
        assert result["stepped"] == 42, result
        assert result["child"] == {"child": 42}, result
        observed["defaultWorkerResult"] = result
        observed["finalState"] = completed["finalState"]
        return observed
    except ObservedCaseFailure:
        raise
    except Exception as caught:
        observed["error"] = f"{type(caught).__name__}: {caught}"
        raise ObservedCaseFailure(observed) from caught
    finally:
        if probe_handle is not None:
            await probe_handle.stop()
        if worker is not None:
            await worker.stop()


async def case_language_mixed_workers_on_new_engine(
    language: str,
    engine: Engine,
    nats_url: str,
    http_url: str,
    args: argparse.Namespace,
    sdk_version: str | None,
    work_dir: Path,
) -> dict[str, Any]:
    prefix = LANGUAGE_CASE_PREFIX[language]
    group = f"compat-{prefix}-mixed"
    default_label = f"{prefix}-mixed-default"
    gated_label = f"{prefix}-mixed-gated"
    delivery = (
        "queue group workflow-consumers"
        if language == "elixir"
        else "plain subscription; task acquire selects the handler"
    )
    observed = {
        **language_observed_base(language, args.sdk_revision, sdk_version),
        "engine": "new",
        "workerModes": ["default", "required engine.info.v1"],
        "delivery": delivery,
        "runsStarted": 0,
        "runsCompleted": 0,
        "handlerInvocations": 0,
        "servedBy": {},
    }
    default_worker: DriverWorkerHandle | None = None
    gated_worker: DriverWorkerHandle | None = None
    try:
        await asyncio.to_thread(engine.start, "new")
        default_worker = await start_language_worker(
            language,
            args,
            "mixed-default",
            default_label,
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-mixed-default-worker",
            work_dir,
        )
        gated_worker = await start_language_worker(
            language,
            args,
            "mixed-gated",
            gated_label,
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-mixed-gated-worker",
            work_dir,
        )
        admission: dict[str, Any] = {}
        for role, worker in (
            ("default", default_worker),
            ("gated", gated_worker),
        ):
            assert worker.startup.get("workerSubscribed") is True, worker.startup
            admission[role] = {
                "admitted": True,
                "subscribed": True,
            }
        observed["workerAdmission"] = admission

        discovery = gated_worker.startup.get("workerDiscovery")
        assert isinstance(discovery, dict), gated_worker.startup
        assert discovery.get("protocolVersion"), discovery
        assert "engine.info.v1" in discovery.get("capabilities", []), discovery
        assert gated_worker.startup.get("workerDiscoveryProbe") is True, gated_worker.startup
        observed["gatedWorkerDiscovery"] = {
            "protocolVersion": discovery["protocolVersion"],
            "capabilities": sorted(discovery["capabilities"]),
        }

        counts: Counter[str] = Counter()
        for index in range(12):
            observed["runsStarted"] += 1
            root_id = f"compat-{prefix}-mixed-run-{index}"
            completed = await run_language_driver(
                language,
                args,
                "run-mixed",
                nats_url,
                http_url,
                group,
                f"compat-{prefix}-mixed-client-{index}",
                [
                    "--root-id",
                    root_id,
                    "--value-json",
                    json.dumps(index),
                ],
            )
            assert completed["finalState"] == "resolved", completed
            result = completed["result"]
            assert isinstance(result, dict), completed
            worker_label = result.get("worker")
            assert worker_label in (default_label, gated_label), result
            assert result == {"worker": worker_label, "value": index}, completed
            counts[worker_label] += 1
            observed["runsCompleted"] += 1
            observed["servedBy"] = dict(sorted(counts.items()))

            default_calls = count_invocations(
                work_dir / f"{language}-mixed-default-invocations.log",
                "complete",
                "compat_mixed",
                str(index),
            )
            gated_calls = count_invocations(
                work_dir / f"{language}-mixed-gated-invocations.log",
                "complete",
                "compat_mixed",
                str(index),
            )
            assert default_calls + gated_calls == 1, (
                index,
                default_calls,
                gated_calls,
            )
            expected_calls = (
                default_calls if worker_label == default_label else gated_calls
            )
            assert expected_calls == 1, (index, worker_label, default_calls, gated_calls)

        observed["handlerInvocations"] = sum(counts.values())
        assert observed["handlerInvocations"] == 12, observed
        if language == "elixir":
            assert counts[default_label] > 0, dict(counts)
            assert counts[gated_label] > 0, dict(counts)
            observed["splitAssertion"] = "both workers served at least one"
        else:
            observed["splitAssertion"] = (
                "not required; the acquire race can leave either worker at zero"
            )
        return observed
    except ObservedCaseFailure:
        raise
    except Exception as caught:
        observed["error"] = f"{type(caught).__name__}: {caught}"
        raise ObservedCaseFailure(observed) from caught
    finally:
        if gated_worker is not None:
            await gated_worker.stop()
        if default_worker is not None:
            await default_worker.stop()


async def case_language_external_wait_old_to_new(
    language: str,
    engine: Engine,
    nats_url: str,
    http_url: str,
    args: argparse.Namespace,
    sdk_version: str | None,
    work_dir: Path,
) -> dict[str, Any]:
    prefix = LANGUAGE_CASE_PREFIX[language]
    label = f"{prefix}-worker"
    group = f"compat-{prefix}-external-upgrade"
    root_id = f"compat-{prefix}-external-upgrade-run"
    wait_id = f"{root_id}/approval"
    observed = {
        **language_observed_base(language, args.sdk_revision, sdk_version),
        "startedOn": "old",
        "resumedOn": "new",
        "suspension": "external wait",
        "externalWaitSettledThrough": "new",
        "runCompleted": False,
        "result": None,
        "error": None,
    }
    worker: DriverWorkerHandle | None = None
    try:
        await asyncio.to_thread(engine.start, "old")
        worker = await start_language_worker(
            language,
            args,
            "default",
            label,
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-worker-pid",
            work_dir,
        )
        started = await run_language_driver(
            language,
            args,
            "start-retained",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-start-client",
            ["--root-id", root_id, "--wait-id", wait_id],
        )
        assert started["taskState"] == "suspended", started
        assert started["waitState"] == "pending", started
        assert started["workflowState"] == "pending", started
        observed["suspendedStateBeforeUpgrade"] = started["taskState"]

        await asyncio.to_thread(engine.start, "new")
        assert worker.process.returncode is None, worker.log_tail()
        retained = await run_language_driver(
            language,
            args,
            "inspect-retained",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-inspect-client",
            ["--root-id", root_id, "--wait-id", wait_id],
        )
        assert retained["taskState"] == "suspended", retained
        assert retained["waitState"] == "pending", retained
        assert retained["workflowState"] == "pending", retained
        observed["retainedStateAfterNewEngineStart"] = retained["workflowState"]
        observed["waitStateAfterNewEngineStart"] = retained["waitState"]

        settled = await run_language_driver(
            language,
            args,
            "settle-wait",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-settle-client",
            [
                "--wait-id",
                wait_id,
                "--value-json",
                json.dumps({"approved": True}),
            ],
        )
        assert settled["waitState"] == "resolved", settled
        observed["waitStateAfterSettlement"] = settled["waitState"]

        completed = await run_language_driver(
            language,
            args,
            "await-result",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-await-client",
            [
                "--root-id",
                root_id,
                "--fn-name",
                "compat_external",
                "--args-json",
                json.dumps([wait_id]),
            ],
        )
        expected = {"decision": {"approved": True}, "completedBy": label}
        assert completed["result"] == expected, completed
        assert completed["finalState"] == "resolved", completed
        observed["runCompleted"] = True
        observed["result"] = completed["result"]
        observed["finalState"] = completed["finalState"]
        observed["taskState"] = completed["taskState"]
        return observed
    except ObservedCaseFailure:
        raise
    except Exception as caught:
        observed["error"] = f"{type(caught).__name__}: {caught}"
        raise ObservedCaseFailure(observed) from caught
    finally:
        if worker is not None:
            await worker.stop()


async def case_language_timer_old_to_new(
    language: str,
    engine: Engine,
    nats_url: str,
    http_url: str,
    args: argparse.Namespace,
    sdk_version: str | None,
    work_dir: Path,
) -> dict[str, Any]:
    prefix = LANGUAGE_CASE_PREFIX[language]
    label = f"{prefix}-timer-worker"
    group = f"compat-{prefix}-timer-upgrade"
    root_id = f"compat-{prefix}-timer-upgrade-run"
    timer_id = (
        f"{root_id}.0" if language == "typescript" else f"{root_id}/0"
    )
    sleep_ms = 10_000
    observed = {
        **language_observed_base(language, args.sdk_revision, sdk_version),
        "startedOn": "old",
        "resumedOn": "new",
        "timerId": timer_id,
        "timerDelayMs": sleep_ms,
        "workerRunningWhenTimerFired": False,
        "runCompleted": False,
        "result": None,
        "error": None,
    }
    worker: DriverWorkerHandle | None = None
    replacement: DriverWorkerHandle | None = None
    try:
        await asyncio.to_thread(engine.start, "old")
        worker = await start_language_worker(
            language,
            args,
            "default",
            label,
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-timer-worker-pid",
            work_dir,
        )
        started = await run_language_driver(
            language,
            args,
            "start-timer",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-timer-start-client",
            [
                "--root-id",
                root_id,
                "--timer-id",
                timer_id,
                "--sleep-ms",
                str(sleep_ms),
            ],
        )
        assert started["taskState"] == "suspended", started
        assert started["timerState"] == "pending", started
        assert started["workflowState"] == "pending", started
        observed["timerStateBeforeUpgrade"] = started["timerState"]
        observed["suspendedStateBeforeUpgrade"] = started["taskState"]

        await worker.stop()
        worker = None
        await asyncio.to_thread(engine.start, "new")

        fired = await wait_until_async(
            lambda: run_language_driver(
                language,
                args,
                "inspect-timer",
                nats_url,
                http_url,
                group,
                f"compat-{prefix}-timer-inspect-client",
                ["--root-id", root_id, "--timer-id", timer_id],
            ),
            lambda payload: payload.get("timerState") == "resolved",
            timeout=30.0,
        )
        assert fired["taskState"] == "pending", fired
        assert fired["taskResumes"] == [timer_id], fired
        observed["timerStateAfterNewEngineStart"] = fired["timerState"]
        observed["timerSettledAt"] = fired.get("timerSettledAt")
        observed["taskResumesAfterTimerFire"] = fired["taskResumes"]
        observed["taskStateAfterTimerFire"] = fired["taskState"]

        replacement = await start_language_worker(
            language,
            args,
            "default",
            label,
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-timer-replacement-pid",
            work_dir,
        )
        completed = await run_language_driver(
            language,
            args,
            "await-result",
            nats_url,
            http_url,
            group,
            f"compat-{prefix}-timer-await-client",
            [
                "--root-id",
                root_id,
                "--fn-name",
                "compat_timer",
                "--args-json",
                json.dumps([sleep_ms]),
            ],
        )
        expected = {"timer": "fired", "completedBy": label}
        assert completed["result"] == expected, completed
        assert completed["finalState"] == "resolved", completed
        completions = count_invocations(
            work_dir / f"{language}-default-invocations.log",
            "complete",
            "compat_timer",
        )
        assert completions == 1, completions
        observed["runCompleted"] = True
        observed["result"] = completed["result"]
        observed["finalState"] = completed["finalState"]
        observed["workflowCompletions"] = completions
        return observed
    except ObservedCaseFailure:
        raise
    except Exception as caught:
        observed["error"] = f"{type(caught).__name__}: {caught}"
        raise ObservedCaseFailure(observed) from caught
    finally:
        if worker is not None:
            await worker.stop()
        if replacement is not None:
            await replacement.stop()


async def wait_until_async(
    operation: Callable[[], Any],
    predicate: Callable[[Any], bool],
    timeout: float,
) -> Any:
    deadline = time.monotonic() + timeout
    last_error: Exception | None = None
    while time.monotonic() < deadline:
        try:
            value = await operation()
            if predicate(value):
                return value
        except Exception as caught:
            last_error = caught
        await asyncio.sleep(0.2)
    if last_error is not None:
        raise last_error
    raise TimeoutError("condition did not become true")


LANGUAGE_CASE_HANDLERS: dict[
    str, tuple[str, Callable[..., Any]]
] = {}
for _language, _prefix in LANGUAGE_CASE_PREFIX.items():
    LANGUAGE_CASE_HANDLERS[f"{_prefix}-default-worker-on-old-engine"] = (
        _language,
        case_language_default_worker_on_old_engine,
    )
    LANGUAGE_CASE_HANDLERS[f"{_prefix}-old-engine-capability-gate"] = (
        _language,
        case_language_old_engine_capability_gate,
    )
    LANGUAGE_CASE_HANDLERS[f"{_prefix}-external-wait-old-to-new"] = (
        _language,
        case_language_external_wait_old_to_new,
    )
    LANGUAGE_CASE_HANDLERS[f"{_prefix}-timer-old-to-new"] = (
        _language,
        case_language_timer_old_to_new,
    )
    LANGUAGE_CASE_HANDLERS[f"{_prefix}-mixed-workers-on-new-engine"] = (
        _language,
        case_language_mixed_workers_on_new_engine,
    )


def read_sdk_version(source: Path) -> str | None:
    pyproject = source.parent / "pyproject.toml"
    if not pyproject.exists():
        return None
    match = re.search(
        r'^version = "([^"]+)"',
        pyproject.read_text(),
        re.MULTILINE,
    )
    return match.group(1) if match else None


async def run_cases(args: argparse.Namespace) -> dict[str, Any]:
    global Client, EngineIncompatibleError, NatsNetwork, _make_envelope
    global discover_engine

    sdk_source = Path(args.python_sdk_source).resolve()
    old_sdk_source = Path(args.old_python_sdk_source).resolve()
    args.sdk_revision = args.sdk_revision or args.new_revision
    language_versions = {
        "typescript": read_json_version(
            language_sdk_source("typescript", args) / "package.json"
        ),
        "rust": read_pattern_version(
            language_sdk_source("rust", args) / "Cargo.toml",
            r'^version = "([^"]+)"',
        ),
        "elixir": read_pattern_version(
            language_sdk_source("elixir", args) / "mix.exs",
            r'version: "([^"]+)"',
        ),
    }
    sys.path.insert(0, str(sdk_source))
    from durable_nats_sdk.client import Client as ClientClass
    from durable_nats_sdk.durable import _make_envelope as make_envelope
    from durable_nats_sdk.errors import EngineIncompatibleError as IncompatibleError
    from durable_nats_sdk.network import NatsNetwork as NatsNetworkClass
    from durable_nats_sdk.network import discover_engine as discover
    from durable_nats_sdk.wire import PYTHON_SDK_VERSION

    Client = ClientClass
    EngineIncompatibleError = IncompatibleError
    NatsNetwork = NatsNetworkClass
    _make_envelope = make_envelope
    discover_engine = discover

    selected = CASES if args.case == "all" else (args.case,)
    work_context = tempfile.TemporaryDirectory(prefix="durable-compat-")
    work_dir = Path(work_context.name)
    broker = Broker(work_dir)
    engine = Engine(
        Path(args.new_engine).resolve(),
        Path(args.old_engine).resolve(),
        broker.url,
        free_port(),
        work_dir,
    )
    results: list[dict[str, Any]] = []
    started_at = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    try:
        await asyncio.to_thread(broker.start)
        for case in selected:
            case_started = time.monotonic()
            try:
                if case == "default-worker-on-new-engine":
                    observed = await case_default_worker_on_new_engine(
                        engine, broker.url, engine.http_url, args.sdk_revision
                    )
                elif case == "old-engine-capability-gate":
                    observed = await case_old_engine_capability_gate(
                        engine, broker.url, engine.http_url, args.sdk_revision
                    )
                elif case == "mixed-workers-on-new-engine":
                    observed = await case_mixed_workers_on_new_engine(
                        engine, broker.url, engine.http_url, args.sdk_revision
                    )
                elif case == "rollback-retained-run":
                    observed = await case_rollback_retained_run(
                        engine, broker.url, engine.http_url, args.sdk_revision
                    )
                elif case == "old-sdk-default-worker-on-new-engine":
                    observed = await case_old_sdk_default_worker_on_new_engine(
                        engine,
                        broker.url,
                        engine.http_url,
                        old_sdk_source,
                        args.old_sdk_revision,
                        work_dir,
                    )
                elif case == "old-sdk-retained-run-old-to-new":
                    observed = await case_old_sdk_retained_run_old_to_new(
                        engine,
                        broker.url,
                        engine.http_url,
                        old_sdk_source,
                        args.old_sdk_revision,
                        work_dir,
                    )
                elif case == "old-sdk-to-new-sdk-retained-run":
                    observed = await case_old_sdk_to_new_sdk_retained_run(
                        engine,
                        broker.url,
                        engine.http_url,
                        old_sdk_source,
                        sdk_source,
                        args.old_sdk_revision,
                        args.sdk_revision,
                        work_dir,
                    )
                elif case in LANGUAGE_CASE_HANDLERS:
                    language, handler = LANGUAGE_CASE_HANDLERS[case]
                    observed = await handler(
                        language,
                        engine,
                        broker.url,
                        engine.http_url,
                        args,
                        language_versions[language],
                        work_dir,
                    )
                else:
                    raise ValueError(case)
                results.append(
                    {
                        "case": case,
                        "command": COMMAND_TEMPLATE.format(
                            case=case,
                            new_revision=args.new_revision,
                            old_revision=args.old_revision,
                            sdk_revision=args.sdk_revision,
                            old_sdk_revision=args.old_sdk_revision,
                        ),
                        "passed": True,
                        "durationMs": int((time.monotonic() - case_started) * 1000),
                        "observed": observed,
                    }
                )
            except ObservedCaseFailure as error:
                results.append(
                    {
                        "case": case,
                        "command": COMMAND_TEMPLATE.format(
                            case=case,
                            new_revision=args.new_revision,
                            old_revision=args.old_revision,
                            sdk_revision=args.sdk_revision,
                            old_sdk_revision=args.old_sdk_revision,
                        ),
                        "passed": False,
                        "durationMs": int((time.monotonic() - case_started) * 1000),
                        "observed": error.observed,
                        "error": f"{type(error).__name__}: {error}",
                    }
                )
                if args.strict:
                    break
            except Exception as error:
                results.append(
                    {
                        "case": case,
                        "command": COMMAND_TEMPLATE.format(
                            case=case,
                            new_revision=args.new_revision,
                            old_revision=args.old_revision,
                            sdk_revision=args.sdk_revision,
                            old_sdk_revision=args.old_sdk_revision,
                        ),
                        "passed": False,
                        "durationMs": int((time.monotonic() - case_started) * 1000),
                        "error": f"{type(error).__name__}: {error}",
                    }
                )
                if args.strict:
                    break
    finally:
        engine.stop()
        try:
            broker.stop()
        finally:
            work_context.cleanup()

    sdk_version = read_sdk_version(sdk_source)
    old_sdk_version = read_sdk_version(old_sdk_source)

    return sanitize(
        {
            "schema": 1,
            "generatedAt": started_at,
            "harnessSha256": sha256_file(Path(__file__).resolve()),
            "sdkDriverSha256": sha256_file(DRIVER),
            "broker": {"image": "nats:2.14.6", "jetStream": True},
            "engines": {
                "new": {
                    "revision": args.new_revision,
                    "binarySha256": sha256_file(Path(args.new_engine).resolve()),
                },
                "old": {
                    "revision": args.old_revision,
                    "binarySha256": sha256_file(Path(args.old_engine).resolve()),
                },
            },
            "sdk": {
                "language": "python",
                "version": sdk_version or PYTHON_SDK_VERSION,
                "revision": args.sdk_revision,
                "sourceSha256": sdk_source_digest(sdk_source),
                "oldVersion": old_sdk_version,
                "oldRevision": args.old_sdk_revision,
                "oldSourceSha256": sdk_source_digest(old_sdk_source),
            },
            "sdkSources": {
                "typescript": {
                    "version": language_versions["typescript"],
                    "revision": args.sdk_revision,
                    "sourceSha256": source_digest(
                        language_sdk_source("typescript", args),
                        ("src/**/*.ts", "package.json", "tsconfig.json", "pnpm-lock.yaml"),
                    ),
                },
                "rust": {
                    "version": language_versions["rust"],
                    "revision": args.sdk_revision,
                    "sourceSha256": source_digest(
                        language_sdk_source("rust", args),
                        ("src/**/*.rs", "Cargo.toml", "Cargo.lock"),
                    ),
                },
                "elixir": {
                    "version": language_versions["elixir"],
                    "revision": args.sdk_revision,
                    "sourceSha256": source_digest(
                        language_sdk_source("elixir", args),
                        ("lib/**/*.ex", "mix.exs", "mix.lock"),
                    ),
                },
            },
            "cases": results,
            "acceptance": {
                "allSelectedCasesObserved": all(result["passed"] for result in results),
                "selectedCases": list(selected),
                "completedCases": [
                    result["case"] for result in results if result["passed"]
                ],
            },
        }
    )


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--new-engine", required=True, help="new durable-nats binary")
    parser.add_argument("--old-engine", required=True, help="old durable-nats binary")
    parser.add_argument(
        "--python-sdk-source",
        default=str(ROOT / "sdks/python/src"),
        help="new Python SDK src directory",
    )
    parser.add_argument(
        "--old-python-sdk-source",
        required=True,
        help="old Python SDK src directory",
    )
    parser.add_argument(
        "--ts-sdk-source",
        default=str(ROOT / "sdks/ts"),
        help="TypeScript SDK package directory",
    )
    parser.add_argument(
        "--rust-sdk-source",
        default=str(ROOT / "sdks/rust/durable-nats-sdk"),
        help="Rust SDK crate directory",
    )
    parser.add_argument(
        "--elixir-sdk-source",
        default=str(ROOT / "sdks/elixir/durable_nats_sdk"),
        help="Elixir SDK application directory",
    )
    parser.add_argument(
        "--rust-driver-binary",
        default="",
        help="prebuilt Rust compatibility driver",
    )
    parser.add_argument("--new-revision", required=True)
    parser.add_argument("--old-revision", required=True)
    parser.add_argument(
        "--sdk-revision",
        default="",
        help="current SDK source revision; defaults to --new-revision",
    )
    parser.add_argument("--old-sdk-revision", required=True)
    parser.add_argument("--case", choices=(*CASES, "all"), default="all")
    parser.add_argument(
        "--output",
        default=str(ROOT / "conformance/compatibility/observed.json"),
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="stop at the first failed case and exit non-zero after writing",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    observed = asyncio.run(run_cases(args))
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(observed, indent=2, sort_keys=True) + "\n")
    print(json.dumps(observed["acceptance"], sort_keys=True))
    failed = not observed["acceptance"]["allSelectedCasesObserved"]
    return 1 if args.strict and failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
