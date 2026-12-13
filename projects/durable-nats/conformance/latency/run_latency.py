#!/usr/bin/env python3
from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import logging
import math
import os
import platform
import random
import re
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

LATENCY_DIR = Path(__file__).resolve().parent
ROOT = LATENCY_DIR.parents[1]
ENGINE_BINARY = ROOT / "target" / "debug" / "durable-nats"
sys.path.insert(0, str(LATENCY_DIR))

from delay_proxy import DelayProxy  # noqa: E402

logging.getLogger("durable_nats_sdk").setLevel(logging.CRITICAL)

HISTORY_LENGTHS = [1, 10, 50, 200]
PHASES = ["first_execution", "resume_replay", "timer_wake", "fanout"]
TRANSPORTS = ["nats", "connect"]
GATE_EVENTS: dict[str, asyncio.Event] = {}


def step(_ctx: Context, value: int) -> int:
    return value + 1


def history_workflow(ctx: Context, history: int, _seed_value: int) -> Any:
    value = 0
    for _ in range(history):
        value = yield ctx.lfi.run(step, value)
    return value


async def gate(ctx: Context, value: int) -> int:
    event = GATE_EVENTS.get(ctx.corr_id)
    if event is None:
        await asyncio.sleep(30)
    else:
        await event.wait()
    return value


def suspend_workflow(ctx: Context, history: int, _seed_value: int) -> Any:
    value = 0
    for _ in range(history):
        value = yield ctx.lfi.run(step, value)
    value = yield ctx.lfc.run("gate", value)
    return value


def timer_workflow(
    ctx: Context, history: int, wait_id: str, timeout_ms: int, _seed_value: int
) -> Any:
    value = 0
    for _ in range(history):
        value = yield ctx.lfi.run(step, value)
    timeout_at = int(time.time() * 1000) + timeout_ms
    try:
        yield ctx.external(wait_id, timeout_at=timeout_at)
    except ValueError:
        return value
    return value


async def fanout_leaf(_ctx: Context, value: int) -> int:
    await asyncio.sleep(0.01)
    return value * 2


def fanout_workflow(
    ctx: Context, history: int, width: int, _seed_value: int
) -> Any:
    value = 0
    for _ in range(history):
        value = yield ctx.lfi.run(step, value)
    child_ids: list[str] = []
    for index in range(width):
        child_ids.append((yield ctx.detached(fanout_leaf, index)))
    return {"value": value, "children": child_ids}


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


def run_command(
    command: list[str], cwd: Path = ROOT, timeout: int = 600
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        command,
        cwd=cwd,
        check=True,
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def portable_command(command: list[str]) -> str:
    prefix = f"{ROOT}/"
    return " ".join(part.replace(prefix, "") for part in command)


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    rank = max(1, math.ceil((pct / 100.0) * len(ordered)))
    return ordered[rank - 1]


def linear_fit(xs: list[float], ys: list[float]) -> dict[str, float]:
    if len(xs) != len(ys) or not xs:
        return {"slope": 0.0, "intercept": 0.0, "rSquared": 0.0}
    mean_x = statistics.fmean(xs)
    mean_y = statistics.fmean(ys)
    denominator = sum((x - mean_x) ** 2 for x in xs)
    if denominator == 0:
        return {"slope": 0.0, "intercept": mean_y, "rSquared": 0.0}
    slope = sum((x - mean_x) * (y - mean_y) for x, y in zip(xs, ys)) / denominator
    intercept = mean_y - slope * mean_x
    ss_total = sum((y - mean_y) ** 2 for y in ys)
    ss_residual = sum(
        (y - (intercept + slope * x)) ** 2 for x, y in zip(xs, ys)
    )
    r_squared = 1.0 if ss_total == 0 else 1.0 - ss_residual / ss_total
    return {"slope": slope, "intercept": intercept, "rSquared": r_squared}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def file_artifact(path: Path) -> dict[str, Any]:
    data = path.read_bytes()
    return {
        "path": str(path.relative_to(ROOT)),
        "sha256": sha256_bytes(data),
        "bytes": len(data),
    }


def tree_digest(paths: list[Path], exclude: set[str] | None = None) -> str:
    excluded = exclude or set()
    digest = hashlib.sha256()
    files: list[Path] = []
    for path in paths:
        if path.is_file():
            files.append(path)
        elif path.is_dir():
            files.extend(candidate for candidate in path.rglob("*") if candidate.is_file())
    for path in sorted(files, key=lambda item: str(item.relative_to(ROOT))):
        relative = str(path.relative_to(ROOT))
        if relative in excluded:
            continue
        digest.update(relative.encode())
        digest.update(path.read_bytes())
    return digest.hexdigest()


def revision(exclude: set[str]) -> dict[str, Any]:
    head = run_command(["git", "rev-parse", "HEAD"]).stdout.strip()
    status = run_command(["git", "status", "--porcelain"]).stdout
    digest = hashlib.sha256()
    diff = subprocess.run(
        ["git", "diff", "--binary"], cwd=ROOT, capture_output=True, check=True
    ).stdout
    digest.update(diff)
    for relative in run_command(
        ["git", "ls-files", "--others", "--exclude-standard"]
    ).stdout.splitlines():
        if any(relative.startswith(prefix) for prefix in exclude):
            continue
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


class ManagedProcess:
    def __init__(
        self, name: str, command: list[str], cwd: Path, log_dir: Path
    ) -> None:
        self.name = name
        self.command = command
        self.log_path = log_dir / f"{name}.log"
        self._log = self.log_path.open("w")
        self.process = subprocess.Popen(
            command,
            cwd=cwd,
            stdout=self._log,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
        )

    def stop(self) -> None:
        if self.process.poll() is None:
            try:
                os.killpg(os.getpgid(self.process.pid), signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(self.process.pid), signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.process.wait(timeout=5)
        self._log.close()


class DisposableBroker:
    def __init__(self, seed: int) -> None:
        self.name = f"durable-latency-{seed}-{os.getpid()}"
        self.client_port = free_port()
        self.monitor_port = free_port()
        self.url = f"nats://127.0.0.1:{self.client_port}"
        self.image = "nats:2.14.6"
        self.command = [
            "docker",
            "run",
            "--rm",
            "-d",
            "--name",
            self.name,
            "-p",
            f"127.0.0.1:{self.client_port}:4222",
            "-p",
            f"127.0.0.1:{self.monitor_port}:8222",
            self.image,
            "-js",
            "-m",
            "8222",
        ]
        self.info: dict[str, Any] = {}

    def start(self) -> None:
        run_command(self.command, timeout=120)
        wait_tcp("127.0.0.1", self.client_port)
        wait_tcp("127.0.0.1", self.monitor_port)
        self.info = self._read_info()

    def _read_info(self) -> dict[str, Any]:
        deadline = time.monotonic() + 20
        varz: dict[str, Any] = {}
        while time.monotonic() < deadline:
            try:
                with urllib.request.urlopen(
                    f"http://127.0.0.1:{self.monitor_port}/varz", timeout=1
                ) as response:
                    varz = json.loads(response.read())
                break
            except Exception:
                time.sleep(0.2)
        if not varz:
            raise RuntimeError("broker monitoring endpoint did not return varz")
        jetstream = varz.get("jetstream", {})
        config = jetstream.get("config", {}) if isinstance(jetstream, dict) else {}
        return {
            "image": self.image,
            "version": varz.get("version"),
            "jetstreamEnabled": True,
            "command": "-js -m 8222",
            "maxPayloadBytes": varz.get("max_payload"),
            "maxPendingBytes": varz.get("max_pending"),
            "writeDeadline": varz.get("write_deadline"),
            "jetstreamMaxMemoryBytes": (
                config.get("max_memory") if isinstance(config, dict) else None
            ),
            "jetstreamMaxStoreBytes": (
                config.get("max_storage") if isinstance(config, dict) else None
            ),
            "portMapping": "loopback-only",
        }

    def stop(self) -> None:
        try:
            subprocess.run(
                ["docker", "stop", self.name],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=30,
            )
        except subprocess.TimeoutExpired:
            pass
        subprocess.run(
            ["docker", "rm", "-f", self.name],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=30,
        )


@dataclass
class Case:
    transport: str
    phase: str
    history: int
    repetition: int
    seed_value: int


class LatencyHarness:
    def __init__(
        self,
        *,
        seed: int,
        delay_ms: float,
        control_delay_ms: float,
        repetitions: int,
        history_lengths: list[int],
        fanout_width: int,
        timer_timeout_ms: int,
        output: Path,
        log_dir: Path,
    ) -> None:
        self.seed = seed
        self.delay_ms = delay_ms
        self.control_delay_ms = control_delay_ms
        self.repetitions = repetitions
        self.history_lengths = history_lengths
        self.fanout_width = fanout_width
        self.timer_timeout_ms = timer_timeout_ms
        self.output = output
        self.log_dir = log_dir
        self.run_label = f"latency-{seed}"
        self.broker = DisposableBroker(seed)
        self.engine_http_port = free_port()
        self.proxy_ports = {
            "engine_nats": free_port(),
            "client_nats": free_port(),
            "worker_nats": free_port(),
            "client_http": free_port(),
            "worker_http": free_port(),
        }
        self.proxies: dict[str, DelayProxy] = {}
        self.recorder = BoundaryRecorder(self.proxies)
        self.engine: ManagedProcess | None = None
        self.clients: dict[str, Any] = {}
        self.worker_clients: dict[str, Any] = {}
        self.workers: dict[str, Any] = {}
        self.worker_tasks: dict[str, asyncio.Task[None]] = {}
        self.active_groups: dict[str, str] = {}
        self._inbox_counter = 0
        self.engine_revision: dict[str, Any] = {}
        self.source_start: dict[str, Any] = {}
        self.main_connection_start: dict[str, dict[str, int]] = {}
        self.main_connection_end: dict[str, dict[str, int]] = {}
        self.main_request_counts: dict[str, int] = {}

    @property
    def engine_http_url(self) -> str:
        return f"http://127.0.0.1:{self.engine_http_port}"

    def group(self, transport: str) -> str:
        if transport in self.active_groups:
            return self.active_groups[transport]
        return f"{self.run_label}-{transport}"

    def _next_inbox(self) -> str:
        self._inbox_counter += 1
        return f"_INBOX.{self.run_label}.{self._inbox_counter}"

    async def start(self) -> None:
        self.broker.start()
        targets = {
            "engine_nats": ("127.0.0.1", self.broker.client_port),
            "client_nats": ("127.0.0.1", self.broker.client_port),
            "worker_nats": ("127.0.0.1", self.broker.client_port),
            "client_http": ("127.0.0.1", self.engine_http_port),
            "worker_http": ("127.0.0.1", self.engine_http_port),
        }
        for name, (host, port) in targets.items():
            self.proxies[name] = await DelayProxy(
                name,
                self.proxy_ports[name],
                host,
                port,
                delay_ms=0,
            ).start()
        self.recorder = BoundaryRecorder(self.proxies)
        self.main_connection_start = {
            name: proxy.snapshot() for name, proxy in self.proxies.items()
        }
        self.engine = ManagedProcess(
            "engine",
            [
                str(ENGINE_BINARY),
                "connect-serve",
                "--nats-url",
                f"nats://127.0.0.1:{self.proxy_ports['engine_nats']}",
                "--http-addr",
                f"127.0.0.1:{self.engine_http_port}",
                "--partitions",
                "1",
            ],
            ROOT,
            self.log_dir,
        )
        await asyncio.to_thread(wait_tcp, "127.0.0.1", self.engine_http_port)
        await self._connect_sdk_clients()

    async def _connect_sdk_clients(self) -> None:
        for transport in TRANSPORTS:
            group = self.group(transport)
            self.clients[transport] = await connect_client(
                nats_url=f"nats://127.0.0.1:{self.proxy_ports['client_nats']}",
                http_url=f"http://127.0.0.1:{self.proxy_ports['client_http']}",
                group=group,
                pid=f"{self.run_label}-{transport}-client",
                transport=transport,
                role="client",
                recorder=self.recorder,
            )
        await self._wait_engine_ready()
        for transport in TRANSPORTS:
            await self._start_worker(transport, self.group(transport))
        await asyncio.sleep(0.75)
        for transport, task in self.worker_tasks.items():
            if task.done():
                raise RuntimeError(f"{transport} worker exited during startup")

    def _register_functions(self, worker: Any) -> None:
        for name, function in {
            "step": step,
            "history_workflow": history_workflow,
            "gate": gate,
            "suspend_workflow": suspend_workflow,
            "timer_workflow": timer_workflow,
            "fanout_leaf": fanout_leaf,
            "fanout_workflow": fanout_workflow,
        }.items():
            worker.register(name, function)

    async def _start_worker(self, transport: str, group: str) -> None:
        self.worker_clients[transport] = await connect_client(
            nats_url=f"nats://127.0.0.1:{self.proxy_ports['worker_nats']}",
            http_url=f"http://127.0.0.1:{self.proxy_ports['worker_http']}",
            group=group,
            pid=f"{group}-worker",
            transport=transport,
            role="worker",
            recorder=self.recorder,
        )
        worker = self.worker_clients[transport].worker()
        self._register_functions(worker)
        self.workers[transport] = worker
        self.worker_tasks[transport] = asyncio.create_task(worker.start())

    async def _stop_transport(self, transport: str) -> None:
        worker = self.workers.pop(transport, None)
        task = self.worker_tasks.pop(transport, None)
        if worker is not None:
            for active in list(getattr(worker, "_active_tasks", set())):
                active.cancel()
        if task is not None:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        for client_map in (self.clients, self.worker_clients):
            client = client_map.pop(transport, None)
            if client is not None:
                try:
                    await asyncio.wait_for(client.close(), timeout=5)
                except Exception:
                    pass
        self.active_groups.pop(transport, None)

    async def use_group(self, transport: str, group: str) -> None:
        await self._stop_transport(transport)
        self.active_groups[transport] = group
        self.clients[transport] = await connect_client(
            nats_url=f"nats://127.0.0.1:{self.proxy_ports['client_nats']}",
            http_url=f"http://127.0.0.1:{self.proxy_ports['client_http']}",
            group=group,
            pid=f"{group}-client",
            transport=transport,
            role="client",
            recorder=self.recorder,
        )
        await self._start_worker(transport, group)
        await asyncio.sleep(0.2)
        if self.worker_tasks[transport].done():
            raise RuntimeError(f"{transport} worker exited during cell setup")

    async def use_main_cell(
        self, transport: str, phase: str, history: int, repetition: int
    ) -> None:
        group = (
            f"{self.run_label}-{transport}-{phase}-h{history}-r{repetition}"
        )
        await self.use_group(transport, group)

    async def _wait_engine_ready(self) -> None:
        deadline = time.monotonic() + 45
        last_error: Exception | None = None
        while time.monotonic() < deadline:
            for transport in TRANSPORTS:
                try:
                    await asyncio.wait_for(
                        self.clients[transport].engine_info(), timeout=2
                    )
                except Exception as exc:
                    last_error = exc
                    continue
                return
            await asyncio.sleep(0.2)
        raise RuntimeError(f"engine did not become ready: {last_error}")

    def set_all_delays(self, delay_ms: float) -> None:
        for proxy in self.proxies.values():
            proxy.set_delay_ms(delay_ms)

    async def _start_root(
        self,
        transport: str,
        root_id: str,
        function: str,
        args: list[Any],
    ) -> None:
        client = self.clients[transport]
        await client.promises.create(
            root_id,
            param={"func": function, "args": args, "kwargs": {}},
            tags={
                "workflow:fn": function,
                "workflow:target": client.worker_address,
            },
        )

    async def _new_waiter(
        self, transport: str, promise_id: str
    ) -> PushWaiter:
        return await PushWaiter.create(
            self.clients[transport], promise_id, self._next_inbox()
        )

    async def _task_state(self, transport: str, task_id: str) -> str | None:
        envelope = _make_envelope("task.get", {"id": task_id})
        try:
            response = await self.clients[transport]._network.send(envelope)
        except ServerError as exc:
            if exc.status == 404:
                return None
            raise
        task = response.data.get("task", {})
        return task.get("state")

    async def _wait_task_state(
        self, transport: str, task_id: str, expected: str, timeout: float = 45.0
    ) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            state = await self._task_state(transport, task_id)
            if state == expected:
                return
            await asyncio.sleep(0.01)
        raise TimeoutError(f"{task_id} did not reach {expected}")

    async def _journal_entries(
        self, transport: str, root_id: str
    ) -> int | None:
        try:
            process = await asyncio.create_subprocess_exec(
                *(
                    [
                    str(ENGINE_BINARY),
                    "promises",
                    "journal",
                    root_id,
                    "--nats-url",
                    self.broker.url,
                    "--origin",
                    self.group(transport),
                    "--json",
                    ]
                ),
                cwd=ROOT,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
            )
            stdout, _stderr = await asyncio.wait_for(
                process.communicate(), timeout=60
            )
            if process.returncode != 0:
                return None
            payload = json.loads(stdout)
            entries = payload.get("entries")
            return len(entries) if isinstance(entries, list) else None
        except Exception:
            return None

    async def _wait_child_result(
        self, transport: str, child_id: str, timeout: float = 90.0
    ) -> Any:
        client = self.clients[transport]
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            promise = await client.promises.get(child_id)
            if promise.is_settled:
                return client._codec.decode(promise.value)
            await asyncio.sleep(0.01)
        raise TimeoutError(f"{child_id} did not settle")

    async def _wait_child_settles(
        self, mark: Any, child_ids: set[str], timeout: float = 90.0
    ) -> None:
        pending = set(child_ids)
        deadline = time.monotonic() + timeout
        while pending and time.monotonic() < deadline:
            for event in self.recorder.events[mark.event_index :]:
                if (
                    event.ok
                    and event.kind == "promise.settle"
                    and event.subject_id in pending
                ):
                    pending.discard(event.subject_id)
            if pending:
                await asyncio.sleep(0.001)
        if pending:
            raise TimeoutError(f"child settlements not observed: {sorted(pending)}")

    @staticmethod
    def _event_predicate(
        root_id: str, wait_id: str | None = None
    ) -> Callable[[RequestEvent], bool]:
        def include(event: RequestEvent) -> bool:
            if event.kind == "task.heartbeat":
                return False
            subject_id = event.subject_id
            if event.kind.startswith("task."):
                return subject_id == root_id
            if subject_id is None:
                return False
            if subject_id == root_id or subject_id.startswith(f"{root_id}/"):
                return True
            return wait_id is not None and subject_id == wait_id

        return include

    def _payload_bytes(self, mark: Any) -> dict[str, Any]:
        by_role_transport: dict[str, dict[str, int]] = {}
        sent = 0
        received = 0
        for role in ("client", "worker"):
            for transport in ("nats", "http"):
                role_sent = self.recorder.wire_delta(
                    mark, role, transport, "sent"
                )
                role_received = self.recorder.wire_delta(
                    mark, role, transport, "received"
                )
                if role_sent or role_received:
                    by_role_transport[f"{role}:{transport}"] = {
                        "sent": role_sent,
                        "received": role_received,
                    }
                sent += role_sent
                received += role_received
        return {
            "sent": sent,
            "received": received,
            "byRoleTransport": by_role_transport,
        }

    def _tcp_bytes(self, mark: Any) -> dict[str, Any]:
        by_link: dict[str, dict[str, int]] = {}
        sdk_sent = 0
        sdk_received = 0
        for name, proxy in self.proxies.items():
            before = mark.proxies[name]
            after = proxy.snapshot()
            sent = after["clientToServerBytes"] - before["clientToServerBytes"]
            received = (
                after["serverToClientBytes"] - before["serverToClientBytes"]
            )
            by_link[name] = {
                "sent": sent,
                "received": received,
                "sentChunks": (
                    after["clientToServerChunks"]
                    - before["clientToServerChunks"]
                ),
                "receivedChunks": (
                    after["serverToClientChunks"]
                    - before["serverToClientChunks"]
                ),
                "sentBatches": (
                    after["clientToServerBatches"]
                    - before["clientToServerBatches"]
                ),
                "receivedBatches": (
                    after["serverToClientBatches"]
                    - before["serverToClientBatches"]
                ),
            }
            if name != "engine_nats":
                sdk_sent += sent
                sdk_received += received
        return {
            "sdk": {"sent": sdk_sent, "received": sdk_received},
            "engineToBroker": by_link["engine_nats"],
            "byLink": by_link,
        }

    def _collect(
        self,
        *,
        mark: Any,
        root_id: str,
        wait_id: str | None,
        latency_ms: float,
        extra: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        events = self.recorder.events_since(
            mark, self._event_predicate(root_id, wait_id)
        )
        durations = [event.duration_ns / 1_000_000 for event in events]
        payload = self._payload_bytes(mark)
        tcp = self._tcp_bytes(mark)
        result: dict[str, Any] = {
            "latencyMs": latency_ms,
            "requestCount": len(events),
            "requestKinds": dict(sorted(Counter(event.kind for event in events).items())),
            "requestLatencyP50Ms": percentile(durations, 50),
            "requestLatencyP95Ms": percentile(durations, 95),
            "payloadBytesSent": payload["sent"],
            "payloadBytesReceived": payload["received"],
            "payloadBytes": payload,
            "tcpBytes": tcp,
        }
        if extra:
            result.update(extra)
        return result

    async def _close_waiters(self, waiters: list[PushWaiter]) -> None:
        for waiter in waiters:
            try:
                await waiter.close()
            except Exception:
                pass

    async def measure_first(
        self,
        transport: str,
        history: int,
        repetition: int,
        seed_value: int,
        *,
        label: str = "main",
        verify_journal: bool = True,
    ) -> dict[str, Any]:
        root_id = (
            f"{self.run_label}-{label}-{transport}-first-h{history}-r{repetition}"
        )
        waiters: list[PushWaiter] = []
        try:
            mark = self.recorder.mark()
            started = time.perf_counter()
            await self._start_root(
                transport, root_id, "history_workflow", [history, seed_value]
            )
            waiter = await self._new_waiter(transport, root_id)
            waiters.append(waiter)
            result = await waiter.wait(timeout=90)
            latency_ms = (time.perf_counter() - started) * 1000
            if result != history:
                raise RuntimeError(f"unexpected first-execution result: {result!r}")
            await asyncio.sleep(0.05)
            journal_entries = (
                await self._journal_entries(transport, root_id)
                if verify_journal and repetition == 0
                else None
            )
            return self._collect(
                mark=mark,
                root_id=root_id,
                wait_id=None,
                latency_ms=latency_ms,
                extra={"journalEntries": journal_entries},
            )
        finally:
            await self._close_waiters(waiters)

    async def measure_resume(
        self,
        transport: str,
        history: int,
        repetition: int,
        seed_value: int,
        *,
        label: str = "main",
    ) -> dict[str, Any]:
        root_id = (
            f"{self.run_label}-{label}-{transport}-resume-h{history}-r{repetition}"
        )
        gate_id = f"{root_id}/{history}"
        gate_event = asyncio.Event()
        GATE_EVENTS[gate_id] = gate_event
        waiters: list[PushWaiter] = []
        try:
            await self._start_root(
                transport, root_id, "suspend_workflow", [history, seed_value]
            )
            waiter = await self._new_waiter(transport, root_id)
            waiters.append(waiter)
            await self._wait_task_state(transport, root_id, "suspended")
            await self._wait_task_state(
                transport, gate_id, "acquired", timeout=10
            )
            await asyncio.sleep(0.1)
            mark = self.recorder.mark()
            started = time.perf_counter()
            await self.clients[transport].promises.resolve(gate_id, history)
            gate_event.set()
            result = await waiter.wait(timeout=90)
            latency_ms = (time.perf_counter() - started) * 1000
            if result != history:
                raise RuntimeError(f"unexpected resume result: {result!r}")
            await asyncio.sleep(0.05)
            journal_entries = (
                await self._journal_entries(transport, root_id)
                if repetition == 0
                else None
            )
            return self._collect(
                mark=mark,
                root_id=root_id,
                wait_id=None,
                latency_ms=latency_ms,
                extra={
                    "journalEntries": journal_entries,
                    "releaseRequest": "promise.settle",
                },
            )
        finally:
            gate_event.set()
            GATE_EVENTS.pop(gate_id, None)
            await self._close_waiters(waiters)

    async def measure_timer(
        self,
        transport: str,
        history: int,
        repetition: int,
        seed_value: int,
        *,
        label: str = "main",
    ) -> dict[str, Any]:
        root_id = (
            f"{self.run_label}-{label}-{transport}-timer-h{history}-r{repetition}"
        )
        wait_id = f"{root_id}-timer"
        waiters: list[PushWaiter] = []
        try:
            await self._start_root(
                transport,
                root_id,
                "timer_workflow",
                [history, wait_id, self.timer_timeout_ms, seed_value],
            )
            waiter = await self._new_waiter(transport, root_id)
            waiters.append(waiter)
            await self._wait_task_state(transport, root_id, "suspended")
            await asyncio.sleep(0.1)
            wait_promise = await self.clients[transport].promises.get(wait_id)
            timeout_at = wait_promise.timeout_at
            scheduled_fire_ms = int(math.ceil(timeout_at / 1000.0) * 1000)
            mark = self.recorder.mark()
            delay_s = scheduled_fire_ms / 1000.0 - time.time()
            if delay_s > 0:
                await asyncio.sleep(delay_s)
            result = await waiter.wait(timeout=90)
            ended_at = time.time()
            latency_ms = (ended_at - scheduled_fire_ms / 1000.0) * 1000
            if result != history:
                raise RuntimeError(f"unexpected timer result: {result!r}")
            await asyncio.sleep(0.05)
            journal_entries = (
                await self._journal_entries(transport, root_id)
                if repetition == 0
                else None
            )
            return self._collect(
                mark=mark,
                root_id=root_id,
                wait_id=wait_id,
                latency_ms=latency_ms,
                extra={
                    "journalEntries": journal_entries,
                    "timeoutAtMs": timeout_at,
                    "scheduledFireAtMs": scheduled_fire_ms,
                    "scheduleRoundingMs": scheduled_fire_ms - timeout_at,
                },
            )
        finally:
            await self._close_waiters(waiters)

    async def measure_fanout(
        self,
        transport: str,
        history: int,
        repetition: int,
        seed_value: int,
        *,
        label: str = "main",
    ) -> dict[str, Any]:
        root_id = (
            f"{self.run_label}-{label}-{transport}-fanout-h{history}-r{repetition}"
        )
        child_ids = [
            f"{root_id}/{history + index}"
            for index in range(self.fanout_width)
        ]
        waiters: list[PushWaiter] = []
        try:
            mark = self.recorder.mark()
            started = time.perf_counter()
            await self._start_root(
                transport,
                root_id,
                "fanout_workflow",
                [history, self.fanout_width, seed_value],
            )
            parent_waiter = await self._new_waiter(transport, root_id)
            waiters.append(parent_waiter)
            parent_result, _ = await asyncio.gather(
                parent_waiter.wait(timeout=90),
                self._wait_child_settles(mark, set(child_ids)),
            )
            latency_ms = (time.perf_counter() - started) * 1000
            if parent_result.get("value") != history:
                raise RuntimeError(f"unexpected fan-out parent: {parent_result!r}")
            await asyncio.sleep(0.05)
            journal_entries = (
                await self._journal_entries(transport, root_id)
                if repetition == 0
                else None
            )
            sample = self._collect(
                mark=mark,
                root_id=root_id,
                wait_id=None,
                latency_ms=latency_ms,
                extra={
                    "journalEntries": journal_entries,
                    "fanoutWidth": self.fanout_width,
                    "childObservation": (
                        "worker promise.settle acknowledgements, verified "
                        "with reads outside the measured window"
                    ),
                },
            )
            child_results = await asyncio.gather(
                *(
                    self._wait_child_result(transport, child_id)
                    for child_id in child_ids
                )
            )
            expected_children = [index * 2 for index in range(self.fanout_width)]
            if child_results != expected_children:
                raise RuntimeError(
                    f"unexpected fan-out child results: {child_results!r}"
                )
            return sample
        finally:
            await self._close_waiters(waiters)

    def set_only_delay(self, link: str, delay_ms: float) -> None:
        self.set_all_delays(0)
        self.proxies[link].set_delay_ms(delay_ms)

    async def _ensure_probe(self, transport: str) -> str:
        probe_id = f"{self.run_label}-{transport}-probe"
        client = self.clients[transport]
        try:
            await client.promises.get(probe_id)
        except ServerError as exc:
            if exc.status != 404:
                raise
            await client.promises.create(probe_id, param={"probe": True})
        return probe_id

    async def _get_sweep(
        self, transport: str, probe_id: str, count: int
    ) -> dict[str, float]:
        client = self.clients[transport]
        started = time.perf_counter()
        for _ in range(count):
            await client.promises.get(probe_id)
        elapsed_ms = (time.perf_counter() - started) * 1000
        return {
            "dependentRequests": count,
            "totalLatencyMs": elapsed_ms,
            "latencyPerRequestMs": elapsed_ms / count,
        }

    async def _request_link_control(
        self, link: str, transport: str
    ) -> dict[str, Any]:
        probe_id = await self._ensure_probe(transport)
        counts = [1, 5, 20]
        zero: list[dict[str, float]] = []
        delayed: list[dict[str, float]] = []
        self.set_all_delays(0)
        for count in counts:
            zero.append(await self._get_sweep(transport, probe_id, count))
        self.set_only_delay(link, self.control_delay_ms)
        for count in counts:
            delayed.append(await self._get_sweep(transport, probe_id, count))
        self.set_all_delays(0)
        zero_totals = [entry["totalLatencyMs"] for entry in zero]
        delayed_totals = [entry["totalLatencyMs"] for entry in delayed]
        return {
            "link": link,
            "requestTransport": transport,
            "operation": "promise.get",
            "isolatedLink": link,
            "counts": [
                {
                    "dependentRequests": count,
                    "zeroDelayTotalMs": zero_entry["totalLatencyMs"],
                    "delayedTotalMs": delayed_entry["totalLatencyMs"],
                    "addedLatencyMs": (
                        delayed_entry["totalLatencyMs"]
                        - zero_entry["totalLatencyMs"]
                    ),
                    "zeroDelayPerRequestMs": zero_entry["latencyPerRequestMs"],
                    "delayedPerRequestMs": delayed_entry["latencyPerRequestMs"],
                }
                for count, zero_entry, delayed_entry in zip(counts, zero, delayed)
            ],
            "zeroDelayFit": linear_fit([float(c) for c in counts], zero_totals),
            "delayedFit": linear_fit([float(c) for c in counts], delayed_totals),
        }

    async def _worker_link_control(
        self, link: str, transport: str
    ) -> dict[str, Any]:
        histories = [1, 10, 50]
        rows: list[dict[str, Any]] = []
        self.set_all_delays(0)
        for history in histories:
            await self.use_group(
                transport, f"{self.run_label}-delay-{link}-{history}-zero"
            )
            zero = await self.measure_first(
                transport,
                history,
                0,
                self.seed + history,
                label=f"delay-{link}-zero",
                verify_journal=False,
            )
            await self.use_group(
                transport, f"{self.run_label}-delay-{link}-{history}-delayed"
            )
            self.set_only_delay(link, self.control_delay_ms)
            delayed = await self.measure_first(
                transport,
                history,
                0,
                self.seed + history,
                label=f"delay-{link}-delayed",
                verify_journal=False,
            )
            self.set_all_delays(0)
            rows.append(
                {
                    "history": history,
                    "dependentRequestsZero": zero["requestCount"],
                    "dependentRequestsDelayed": delayed["requestCount"],
                    "zeroDelayLatencyMs": zero["latencyMs"],
                    "delayedLatencyMs": delayed["latencyMs"],
                    "addedLatencyMs": delayed["latencyMs"] - zero["latencyMs"],
                }
            )
        return {
            "link": link,
            "requestTransport": transport,
            "operation": "first_execution",
            "isolatedLink": link,
            "counts": rows,
            "zeroDelayFit": linear_fit(
                [float(row["dependentRequestsZero"]) for row in rows],
                [row["zeroDelayLatencyMs"] for row in rows],
            ),
            "delayedFit": linear_fit(
                [float(row["dependentRequestsDelayed"]) for row in rows],
                [row["delayedLatencyMs"] for row in rows],
            ),
        }

    async def run_delay_validation(self) -> dict[str, Any]:
        controls = [
            await self._request_link_control("client_nats", "nats"),
            await self._request_link_control("client_http", "connect"),
            await self._request_link_control("engine_nats", "connect"),
            await self._worker_link_control("worker_nats", "nats"),
            await self._worker_link_control("worker_http", "connect"),
        ]
        self.set_all_delays(self.delay_ms)
        return {
            "injection": {
                "mainOneWayChunkDelayMs": self.delay_ms,
                "mainNominalRoundTripDelayMs": self.delay_ms * 2,
                "controlOneWayChunkDelayMs": self.control_delay_ms,
                "controlNominalRoundTripDelayMs": self.control_delay_ms * 2,
                "mode": (
                    "zero-delay baseline matrix with isolated-link "
                    "delayed controls"
                ),
                "point": (
                    "Bytes that arrive together are coalesced into a "
                    "forwarded batch. Each batch is delayed once in each "
                    "direction by the link proxy. A serialized request and "
                    "its reply normally incur one delay in each direction."
                ),
            },
            "controls": controls,
        }

    async def warmup(self) -> None:
        self.set_all_delays(self.delay_ms)
        for transport in TRANSPORTS:
            await self.use_group(
                transport, f"{self.run_label}-{transport}"
            )
            await self.measure_first(
                transport,
                1,
                0,
                self.seed,
                label="warmup",
                verify_journal=False,
            )

    async def run_cases(self) -> dict[str, Any]:
        cases: list[Case] = []
        for transport in TRANSPORTS:
            for phase in PHASES:
                for history in self.history_lengths:
                    for repetition in range(self.repetitions):
                        cases.append(
                            Case(
                                transport=transport,
                                phase=phase,
                                history=history,
                                repetition=repetition,
                                seed_value=0,
                            )
                        )
        rng = random.Random(self.seed)
        for case in cases:
            case.seed_value = rng.randrange(1, 2_000_000_000)
        cell_keys = sorted(
            {(case.transport, case.phase, case.history) for case in cases}
        )
        rng.shuffle(cell_keys)
        grouped: dict[str, dict[str, dict[str, list[dict[str, Any]]]]] = {
            transport: {phase: {} for phase in PHASES}
            for transport in TRANSPORTS
        }
        sample_plan: list[dict[str, Any]] = []
        self.main_request_counts = {"nats": 0, "http": 0}
        for transport, phase, history in cell_keys:
            cell_cases = [
                case
                for case in cases
                if (case.transport, case.phase, case.history)
                == (transport, phase, history)
            ]
            rng.shuffle(cell_cases)
            for case in cell_cases:
                await self.use_main_cell(
                    case.transport,
                    case.phase,
                    case.history,
                    case.repetition,
                )
                if case.phase == "first_execution":
                    sample = await self.measure_first(
                        case.transport,
                        case.history,
                        case.repetition,
                        case.seed_value,
                    )
                elif case.phase == "resume_replay":
                    sample = await self.measure_resume(
                        case.transport,
                        case.history,
                        case.repetition,
                        case.seed_value,
                    )
                elif case.phase == "timer_wake":
                    sample = await self.measure_timer(
                        case.transport,
                        case.history,
                        case.repetition,
                        case.seed_value,
                    )
                elif case.phase == "fanout":
                    sample = await self.measure_fanout(
                        case.transport,
                        case.history,
                        case.repetition,
                        case.seed_value,
                    )
                else:
                    raise ValueError(case.phase)
                sample["repetition"] = case.repetition
                sample["seedValue"] = case.seed_value
                sample["rootId"] = self.root_id(case)
                sample_plan.append(
                    {
                        "transport": case.transport,
                        "phase": case.phase,
                        "history": case.history,
                        "repetition": case.repetition,
                        "seedValue": case.seed_value,
                        "rootId": self.root_id(case),
                        "group": self.group(case.transport),
                    }
                )
                grouped[case.transport][case.phase].setdefault(
                    str(case.history), []
                ).append(sample)
                self.main_request_counts[
                    "nats" if case.transport == "nats" else "http"
                ] += sample["requestCount"]
                print(
                    f"{case.transport:7} {case.phase:16} "
                    f"h={case.history:<3} r={case.repetition} "
                    f"{sample['latencyMs']:.1f} ms "
                    f"requests={sample['requestCount']}",
                    flush=True,
                )
        self.main_connection_end = {
            name: proxy.snapshot() for name, proxy in self.proxies.items()
        }
        results: dict[str, Any] = {}
        for transport in TRANSPORTS:
            results[transport] = {}
            for phase in PHASES:
                results[transport][phase] = {}
                for history in self.history_lengths:
                    samples = grouped[transport][phase].get(str(history), [])
                    results[transport][phase][str(history)] = aggregate_cell(
                        samples
                    )
        return {"cells": results, "samplePlan": sample_plan}

    def root_id(self, case: Case) -> str:
        phase_token = {
            "first_execution": "first",
            "resume_replay": "resume",
            "timer_wake": "timer",
            "fanout": "fanout",
        }[case.phase]
        return (
            f"{self.run_label}-main-{case.transport}-{phase_token}-"
            f"h{case.history}-r{case.repetition}"
        )

    def connection_report(self) -> dict[str, Any]:
        links: dict[str, Any] = {}
        for name in self.proxies:
            before = self.main_connection_start[name]
            after = self.main_connection_end[name]
            links[name] = {
                "acceptedConnections": (
                    after["connectionsTotal"] - before["connectionsTotal"]
                ),
                "activeConnectionsAtEnd": after["connectionsActive"],
                "sdkRequests": (
                    self.main_request_counts["nats"]
                    if name.endswith("nats")
                    else self.main_request_counts["http"]
                ),
            }
        nats_accepted = sum(
            links[name]["acceptedConnections"]
            for name in ("client_nats", "worker_nats")
        )
        http_accepted = sum(
            links[name]["acceptedConnections"]
            for name in ("client_http", "worker_http")
        )
        nats_requests = self.main_request_counts["nats"]
        http_requests = self.main_request_counts["http"]
        return {
            "links": links,
            "natsConnectionsReused": (
                nats_accepted > 0 and nats_requests > nats_accepted
            ),
            "httpConnectionsReused": (
                http_accepted > 0 and http_requests > http_accepted
                if http_requests
                else None
            ),
            "natsSdkConnectionCount": nats_accepted,
            "httpAcceptedConnectionCount": http_accepted,
        }

    async def close(self) -> None:
        self.set_all_delays(0)
        for event in GATE_EVENTS.values():
            event.set()
        for worker in self.workers.values():
            for task in list(getattr(worker, "_active_tasks", set())):
                task.cancel()
        for task in self.worker_tasks.values():
            task.cancel()
        if self.worker_tasks:
            await asyncio.gather(
                *self.worker_tasks.values(), return_exceptions=True
            )
        for client in list(self.clients.values()) + list(
            self.worker_clients.values()
        ):
            try:
                await asyncio.wait_for(client.close(), timeout=5)
            except Exception:
                pass
        if self.engine is not None:
            self.engine.stop()
        for proxy in self.proxies.values():
            await proxy.stop()
        self.broker.stop()


def aggregate_cell(samples: list[dict[str, Any]]) -> dict[str, Any]:
    if not samples:
        return {"sampleCount": 0}
    latencies = [sample["latencyMs"] for sample in samples]
    request_counts = [sample["requestCount"] for sample in samples]
    sent = [sample["payloadBytesSent"] for sample in samples]
    received = [sample["payloadBytesReceived"] for sample in samples]
    journal_entries = next(
        (
            sample.get("journalEntries")
            for sample in samples
            if sample.get("journalEntries") is not None
        ),
        None,
    )
    return {
        "sampleCount": len(samples),
        "requestCountMedian": statistics.median(request_counts),
        "requestCountMin": min(request_counts),
        "requestCountMax": max(request_counts),
        "payloadBytesSentMedian": statistics.median(sent),
        "payloadBytesReceivedMedian": statistics.median(received),
        "latencyP50Ms": percentile(latencies, 50),
        "latencyP95Ms": percentile(latencies, 95),
        "latencyMinMs": min(latencies),
        "latencyMaxMs": max(latencies),
        "requestLatencyP50MsMedian": statistics.median(
            sample["requestLatencyP50Ms"] for sample in samples
        ),
        "requestLatencyP95MsMedian": statistics.median(
            sample["requestLatencyP95Ms"] for sample in samples
        ),
        "journalEntries": journal_entries,
        "samples": samples,
    }


def sdk_metadata() -> dict[str, Any]:
    pyproject = (ROOT / "sdks" / "python" / "pyproject.toml").read_text()
    match = re.search(r'^version = "([^"]+)"', pyproject, re.MULTILINE)
    return {
        "version": match.group(1) if match else "unknown",
        "sourceTreeSha256": tree_digest(
            [ROOT / "sdks" / "python" / "src" / "durable_nats_sdk"]
        ),
        "pythonRuntime": platform.python_version(),
        "requestBoundary": "durable_nats_sdk.network.Network.send",
    }


def wait_for_stable_sdk(timeout: float = 300.0) -> str:
    path = ROOT / "sdks" / "python" / "src" / "durable_nats_sdk"
    deadline = time.monotonic() + timeout
    previous = tree_digest([path])
    stable_since = time.monotonic()
    while time.monotonic() < deadline:
        time.sleep(2)
        current = tree_digest([path])
        if current == previous:
            if time.monotonic() - stable_since >= 5:
                return current
        else:
            previous = current
            stable_since = time.monotonic()
    raise TimeoutError("Python SDK source did not become stable")


def load_sdk_modules() -> None:
    from network_probe import (
        BoundaryRecorder,
        PushWaiter,
        RequestEvent,
        connect_client,
    )
    from durable_nats_sdk.context import Context
    from durable_nats_sdk.durable import _make_envelope
    from durable_nats_sdk.network import ServerError

    globals().update(
        {
            "BoundaryRecorder": BoundaryRecorder,
            "PushWaiter": PushWaiter,
            "RequestEvent": RequestEvent,
            "connect_client": connect_client,
            "Context": Context,
            "_make_envelope": _make_envelope,
            "ServerError": ServerError,
        }
    )


def load_matching_sdk() -> str:
    for _attempt in range(3):
        stable_hash = wait_for_stable_sdk()
        load_sdk_modules()
        loaded_hash = tree_digest(
            [ROOT / "sdks" / "python" / "src" / "durable_nats_sdk"]
        )
        if loaded_hash == stable_hash:
            return loaded_hash
        for module_name in list(sys.modules):
            if module_name == "network_probe" or module_name.startswith(
                "durable_nats_sdk"
            ):
                del sys.modules[module_name]
    raise RuntimeError("Python SDK changed while it was being imported")


def measurement_documentation() -> dict[str, Any]:
    return {
        "latency": (
            "End-to-end latency for each repetition. Percentiles use the "
            "nearest-rank method over repetition latencies."
        ),
        "requestLatency": (
            "Latency of individual Network.send calls, excluding task.heartbeat."
        ),
        "dependentRequests": (
            "Network.send calls on the measured client, worker, and control "
            "path. Heartbeats are excluded. Worker delivery and push "
            "notifications are receives, not requests."
        ),
        "payloadBytes": (
            "SDK payload bytes. NATS counts publish payloads and received "
            "message data. HTTP counts request bodies and response bodies. "
            "NATS headers, NATS protocol, HTTP headers, and TCP framing are "
            "excluded. TCP bytes are reported separately and include them."
        ),
        "tcpBytes": (
            "Proxy-side client-to-server and server-to-client bytes. For "
            "client and worker links, sent means SDK to broker or engine. "
            "For engine_nats, sent means engine to broker."
        ),
        "percentileMethod": "nearest-rank",
        "phases": {
            "first_execution": (
                "Fresh root. Timed from before promise.create through push "
                "observation of the settled root."
            ),
            "resume_replay": (
                "The root first executes the configured history and an LFC "
                "gate, then suspends. Timed from settlement of that gate "
                "through push observation of the resumed root."
            ),
            "timer_wake": (
                "The root first executes the configured history and creates "
                "an external wait with a short timeout. Timed from the "
                "whole-second JetStream scheduled firing instant through "
                "push observation of the resumed root."
            ),
            "fanout": (
                "Fresh root. After the configured history, the workflow "
                "creates detached children concurrently. Timed from before "
                "promise.create until the parent push and every child "
                "settle acknowledgement have been observed."
            ),
        },
        "history": (
            "Number of ordinary local-first invocation child entries before "
            "the phase-specific effect. Resume adds one LFC gate entry. "
            "Fan-out adds the configured number of detached entries. The "
            "external timer wait has an independent ID and adds no sequence "
            "entry. Every repetition uses a fresh origin and worker, so no "
            "other sample's roots share its retained state."
        ),
        "fanoutLimit": (
            "Fan-out uses the SDK detached effect, which runs local child "
            "engines as concurrent asyncio tasks. It is not a server "
            "dispatched remote-worker fan-out."
        ),
        "timerLimit": (
            "The Python SDK sleep effect uses asyncio.sleep and does not "
            "suspend the task. Timer wake therefore uses an external wait "
            "with timeout_at so the engine's timer settlement and callback "
            "path performs the wake."
        ),
    }


def build_results(
    *,
    harness: LatencyHarness,
    cases: dict[str, Any],
    delay_validation: dict[str, Any] | None,
    source_start: dict[str, Any],
    source_end: dict[str, Any],
    sdk_start: dict[str, Any],
    sdk_end: dict[str, Any],
    engine_binary_at_end: dict[str, Any],
    reproduction_command: str,
) -> dict[str, Any]:
    return {
        "schema": 1,
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "runId": harness.run_label,
        "engine": source_start,
        "sourceAtStart": source_start,
        "sourceAtEnd": source_end,
        "sourceStableDuringRun": source_start == source_end,
        "sdk": {"atStart": sdk_start, "atEnd": sdk_end},
        "artifacts": {
            "engineBinary": file_artifact(ENGINE_BINARY),
            "engineBinaryAtEnd": engine_binary_at_end,
            "orchestrator": file_artifact(LATENCY_DIR / "run_latency.py"),
            "networkProbe": file_artifact(LATENCY_DIR / "network_probe.py"),
            "delayProxy": file_artifact(LATENCY_DIR / "delay_proxy.py"),
        },
        "broker": harness.broker.info,
        "engineConfig": {
            "command": portable_command(harness.engine.command)
            if harness.engine is not None
            else None,
            "partitions": 1,
            "connectListener": "loopback-only",
            "natsLink": "engine_nats delay proxy",
        },
        "transportConfig": {
            "nats": {
                "clientRequests": "NATS request envelope through client_nats",
                "workerRequests": "NATS request envelope through worker_nats",
                "delivery": "NATS through engine_nats and worker_nats",
                "clientPush": "NATS through client_nats",
            },
            "connect": {
                "clientRequests": "Connect JSON HTTP through client_http",
                "workerRequests": "Connect JSON HTTP through worker_http",
                "delivery": "NATS through engine_nats and worker_nats",
                "clientPush": "NATS through client_nats",
                "httpClient": "one httpx.AsyncClient per SDK client with pooling",
            },
        },
        "seedData": {
            "seed": harness.seed,
            "historyLengths": harness.history_lengths,
            "repetitionsPerCell": harness.repetitions,
            "fanoutWidth": harness.fanout_width,
            "timerTimeoutMs": harness.timer_timeout_ms,
            "samplePlan": cases["samplePlan"],
        },
        "connections": harness.connection_report(),
        "delayValidation": delay_validation,
        "measurement": measurement_documentation(),
        "results": cases["cells"],
        "reproduction": {
            "command": reproduction_command,
            "workingDirectory": "repository root",
            "requires": [
                "mise",
                "Docker",
                "uv",
                "Rust toolchain from the repository configuration",
            ],
        },
    }


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Measure SDK request counts, payload bytes, and latency for a "
            "fixed workflow over NATS request and Connect transports."
        )
    )
    parser.add_argument("--seed", type=int, default=20261209)
    parser.add_argument("--delay-ms", type=float, default=0.0)
    parser.add_argument("--control-delay-ms", type=float, default=2.0)
    parser.add_argument("--repetitions", type=int, default=7)
    parser.add_argument(
        "--history-lengths", type=int, nargs="+", default=HISTORY_LENGTHS
    )
    parser.add_argument("--fanout-width", type=int, default=4)
    parser.add_argument("--timer-timeout-ms", type=int, default=500)
    parser.add_argument(
        "--output", default="conformance/latency/results.json"
    )
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--skip-delay-validation", action="store_true")
    args = parser.parse_args()
    if args.delay_ms < 0:
        parser.error("--delay-ms must be non-negative")
    if args.control_delay_ms < 0:
        parser.error("--control-delay-ms must be non-negative")
    if args.repetitions < 1:
        parser.error("--repetitions must be positive")
    if args.fanout_width < 1:
        parser.error("--fanout-width must be positive")
    if args.timer_timeout_ms < 1:
        parser.error("--timer-timeout-ms must be positive")
    if any(history < 1 for history in args.history_lengths):
        parser.error("history lengths must be positive")
    return args


async def run(args: argparse.Namespace) -> None:
    output = Path(args.output)
    if not output.is_absolute():
        output = ROOT / output
    output = output.resolve()
    if LATENCY_DIR not in output.parents and output != LATENCY_DIR:
        raise ValueError("output must stay under conformance/latency")
    if not args.skip_build:
        run_command(
            ["cargo", "build", "--bin", "durable-nats"], timeout=900
        )
    output_relative = str(output.relative_to(ROOT))
    excluded = {output_relative, "conformance/latency/.tmp-"}
    loaded_sdk_hash = load_matching_sdk()
    source_start = revision(excluded)
    sdk_start = sdk_metadata()
    sdk_start["loadedSourceTreeSha256"] = loaded_sdk_hash
    reproduction_command = (
        "mise exec -- uv run --directory sdks/python python "
        "../../conformance/latency/run_latency.py "
        f"--seed {args.seed} --delay-ms {args.delay_ms:g} "
        f"--control-delay-ms {args.control_delay_ms:g} "
        f"--repetitions {args.repetitions} "
        f"--history-lengths {' '.join(str(h) for h in args.history_lengths)} "
        f"--fanout-width {args.fanout_width} "
        f"--timer-timeout-ms {args.timer_timeout_ms} "
        f"--output {output_relative}"
    )
    with tempfile.TemporaryDirectory(
        prefix=".tmp-", dir=LATENCY_DIR
    ) as temp_dir:
        harness = LatencyHarness(
            seed=args.seed,
            delay_ms=args.delay_ms,
            control_delay_ms=args.control_delay_ms,
            repetitions=args.repetitions,
            history_lengths=args.history_lengths,
            fanout_width=args.fanout_width,
            timer_timeout_ms=args.timer_timeout_ms,
            output=output,
            log_dir=Path(temp_dir),
        )
        try:
            await harness.start()
            delay_validation = (
                None
                if args.skip_delay_validation
                else await harness.run_delay_validation()
            )
            await harness.warmup()
            cases = await harness.run_cases()
        except Exception:
            if harness.engine is not None and harness.engine.log_path.exists():
                print(harness.engine.log_path.read_text()[-16000:])
            raise
        finally:
            await harness.close()
    source_end = revision(excluded)
    sdk_end = sdk_metadata()
    results = build_results(
        harness=harness,
        cases=cases,
        delay_validation=delay_validation,
        source_start=source_start,
        source_end=source_end,
        sdk_start=sdk_start,
        sdk_end=sdk_end,
        engine_binary_at_end=file_artifact(ENGINE_BINARY),
        reproduction_command=reproduction_command,
    )
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n")
    print(f"wrote {output.relative_to(ROOT)}")


def main() -> int:
    asyncio.run(run(parse_args()))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
