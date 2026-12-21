#!/usr/bin/env python3
"""Observe error replies from a running engine on NATS and Connect/HTTP."""

from __future__ import annotations

import argparse
import asyncio
import base64
import getpass
import hashlib
import http.client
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
from pathlib import Path
from typing import Any

import nats

HERE = Path(__file__).resolve().parent
DECISIONS = HERE / "decisions.json"
OBSERVED = HERE / "observed.json"
NATS_IMAGE = "nats:2.14.6"
VERSION = "2026-04-01"
TIMEOUT = 10.0


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def wait_tcp(port: int, timeout: float = 60.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.1)
    raise TimeoutError(f"port {port} did not open")


def run(command: list[str], timeout: int = 120) -> subprocess.CompletedProcess[str]:
    return subprocess.run(command, check=True, text=True, capture_output=True, timeout=timeout)


def publish_subject(origin: str) -> str:
    raw = origin.encode()
    if len(raw) <= 1024:
        token = base64.urlsafe_b64encode(raw).decode().rstrip("=")
    else:
        token = (
            "h1="
            + base64.urlsafe_b64encode(hashlib.sha256(raw).digest())
            .decode()
            .rstrip("=")
        )
    return f"workflow.requests.{token}"


def envelope(kind: str, corr_id: str, origin: str, data: Any) -> bytes:
    return json.dumps(
        {
            "kind": kind,
            "head": {
                "corrId": corr_id,
                "version": VERSION,
                "workflow:origin": origin,
            },
            "data": data,
        },
        separators=(",", ":"),
    ).encode()


def shape(value: Any) -> str:
    if value is None:
        return "none"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        if "code" in value and "message" in value:
            return "connect_error"
        return "object"
    return type(value).__name__


_LOCAL_PATH = re.compile(r"(?:/Users|/Volumes|/home|/tmp|/private|/var)/[^\s\"']*")
_PRIVATE_NAMES = {name for name in (getpass.getuser(), socket.gethostname()) if name}


def sanitize(value: Any) -> Any:
    if isinstance(value, dict):
        return {str(key): sanitize(item) for key, item in value.items()}
    if isinstance(value, list):
        return [sanitize(item) for item in value]
    if not isinstance(value, str):
        return value
    cleaned = _LOCAL_PATH.sub("<path>", value)
    for name in _PRIVATE_NAMES:
        cleaned = cleaned.replace(name, "<host>")
    return cleaned


class Broker:
    def __init__(self) -> None:
        self.name = f"durable-errors-{os.getpid()}-{uuid.uuid4().hex[:8]}"
        self.port = 0

    def start(self) -> str:
        run(
            [
                "docker",
                "run",
                "-d",
                "--rm",
                "--name",
                self.name,
                "-p",
                "127.0.0.1::4222",
                NATS_IMAGE,
                "-js",
            ]
        )
        mapping = run(["docker", "port", self.name, "4222/tcp"]).stdout.strip()
        self.port = int(mapping.rsplit(":", 1)[1])
        wait_tcp(self.port)
        return f"nats://127.0.0.1:{self.port}"

    def stop(self) -> None:
        subprocess.run(
            ["docker", "rm", "-f", self.name],
            text=True,
            capture_output=True,
            timeout=60,
        )


class Engine:
    def __init__(self, binary: Path, nats_url: str, log_dir: Path) -> None:
        self.binary = binary
        self.nats_url = nats_url
        self.http_port = free_port()
        self.log_path = log_dir / "engine.log"
        self.log = self.log_path.open("w")
        self.process = subprocess.Popen(
            [
                str(binary),
                "connect-serve",
                "--nats-url",
                nats_url,
                "--http-addr",
                f"127.0.0.1:{self.http_port}",
                "--partitions",
                "1",
            ],
            stdout=self.log,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
        )

    def wait_ready(self, timeout: float = 90.0) -> None:
        deadline = time.monotonic() + timeout
        wait_tcp(self.http_port, timeout)
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(
                    f"engine exited with {self.process.returncode}; see {self.log_path}"
                )
            try:
                reply = http_request(
                    self.http_port,
                    "EngineService",
                    "Info",
                    {"origin": "readiness"},
                    timeout=2.0,
                )
                if reply["status"] == 200:
                    return
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(0.2)
        raise TimeoutError("engine did not become ready")

    def stop(self) -> None:
        if self.process.poll() is None:
            try:
                os.killpg(os.getpgid(self.process.pid), signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                self.process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(self.process.pid), signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.process.wait(timeout=10)
        self.log.close()


async def connect_nats(url: str, timeout: float = 60.0) -> Any:
    deadline = time.monotonic() + timeout
    last_error: Exception | None = None
    while time.monotonic() < deadline:
        try:
            return await nats.connect(
                servers=[url],
                connect_timeout=1,
                allow_reconnect=False,
                max_reconnect_attempts=0,
            )
        except Exception as error:
            last_error = error
            await asyncio.sleep(0.1)
    raise TimeoutError(f"NATS did not accept a client: {last_error}")


async def raw_nats_request(
    nc: Any,
    subject: str,
    payload: bytes,
    timeout: float = TIMEOUT,
    protocol_reply: bool = False,
) -> Any:
    inbox = nc.new_inbox()
    sub = await nc.subscribe(inbox)
    try:
        if protocol_reply:
            await nc.publish(subject, payload, reply=inbox)
        else:
            await nc.publish(subject, payload, headers={"Workflow-Reply-To": inbox})
        await nc.flush()
        return await sub.next_msg(timeout=timeout)
    finally:
        await sub.unsubscribe()


def decode_nats_message(msg: Any) -> dict[str, Any]:
    headers = {str(key).lower(): value for key, value in (msg.headers or {}).items()}
    status_header = headers.get("status")
    if status_header is not None:
        description = next(
            (value for key, value in headers.items() if "description" in key), ""
        )
        return {
            "status_header": int(status_header),
            "description": description,
            "payload_shape": "empty" if not msg.data else shape(msg.data.decode(errors="replace")),
        }
    if not msg.data:
        raise ValueError("NATS reply had neither a status header nor a payload")
    body = json.loads(msg.data)
    head = body.get("head") or {}
    data = body.get("data")
    return {
        "kind": body.get("kind", ""),
        "corrId": head.get("corrId", ""),
        "status": head.get("status"),
        "data": data,
        "data_shape": shape(data),
    }


async def nats_request(
    nc: Any,
    origin: str,
    kind: str,
    data: Any,
    corr_id: str,
) -> dict[str, Any]:
    msg = await raw_nats_request(
        nc, publish_subject(origin), envelope(kind, corr_id, origin, data)
    )
    if msg is None:
        raise TimeoutError(f"no NATS reply for {kind}")
    return decode_nats_message(msg)


async def nats_success(
    nc: Any,
    origin: str,
    kind: str,
    data: Any,
    corr_id: str,
) -> dict[str, Any]:
    reply = await nats_request(nc, origin, kind, data, corr_id)
    if reply.get("status") != 200:
        raise AssertionError(f"{kind} setup failed: {reply}")
    return reply


def http_request(
    port: int,
    service: str,
    method: str,
    body: Any,
    *,
    raw_body: bytes | None = None,
    timeout: float = TIMEOUT,
    allow_connection_refused: bool = False,
) -> dict[str, Any]:
    payload = raw_body if raw_body is not None else json.dumps(body).encode()
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        connection.request(
            "POST",
            f"/durable_nats.v1.{service}/{method}",
            body=payload,
            headers={"Content-Type": "application/json"},
        )
        response = connection.getresponse()
        raw = response.read()
        status = response.status
    except ConnectionRefusedError:
        if not allow_connection_refused:
            raise
        return {
            "status": None,
            "code": None,
            "error": "connection_refused",
            "body_shape": "none",
        }
    finally:
        connection.close()

    parsed: Any = None
    if raw:
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError:
            parsed = raw.decode(errors="replace")
    return {
        "status": status,
        "code": parsed.get("code") if isinstance(parsed, dict) else None,
        "body": parsed,
        "body_shape": shape(parsed),
    }


def http_success(port: int, service: str, method: str, body: Any) -> dict[str, Any]:
    reply = http_request(port, service, method, body)
    if reply["status"] != 200:
        raise AssertionError(f"{service}/{method} setup failed: {reply}")
    return reply


async def setup_stale_task(nc: Any, origin: str, task_id: str) -> None:
    now = int(time.time() * 1000)
    await nats_success(
        nc,
        origin,
        "promise.create",
        {
            "id": task_id,
            "timeoutAt": now + 3_600_000,
            "param": {},
            "tags": {"workflow:target": "nats://workers/main"},
        },
        f"setup-{task_id}-create",
    )
    await nats_success(
        nc,
        origin,
        "task.acquire",
        {"id": task_id, "version": 0, "pid": "worker-a", "ttl": 60_000},
        f"setup-{task_id}-acquire-a",
    )
    await nats_success(
        nc,
        origin,
        "task.release",
        {"id": task_id, "version": 1},
        f"setup-{task_id}-release",
    )
    await nats_success(
        nc,
        origin,
        "task.acquire",
        {"id": task_id, "version": 1, "pid": "worker-b", "ttl": 60_000},
        f"setup-{task_id}-acquire-b",
    )


def fulfill_data(task_id: str, version: int) -> dict[str, Any]:
    return {
        "id": task_id,
        "version": version,
        "action": {
            "kind": "promise.settle",
            "head": {"corrId": "", "version": VERSION},
            "data": {"id": task_id, "state": "resolved", "value": {}},
        },
    }


def suspend_data(task_id: str, version: int, awaited: str) -> dict[str, Any]:
    return {
        "id": task_id,
        "version": version,
        "actions": [
            {
                "kind": "promise.register_callback",
                "head": {"corrId": "", "version": VERSION},
                "data": {"awaiter": task_id, "awaited": awaited},
            }
        ],
    }


async def observe_engine(
    nc: Any,
    port: int,
    origin: str,
    observations: list[dict[str, Any]],
) -> None:
    now = int(time.time() * 1000)

    async def nats_case(entry_id: str, kind: str, data: Any, corr: str) -> None:
        reply = await nats_request(nc, origin, kind, data, corr)
        observations.append({"id": entry_id, "transport": "nats", "reply": reply})

    def http_case(entry_id: str, service: str, method: str, body: Any) -> None:
        reply = http_request(port, service, method, body)
        observations.append({"id": entry_id, "transport": "http", "reply": reply})

    await nats_case(
        "malformed_input_request",
        "promise.settle",
        {"id": "p", "state": "bogus", "value": {}},
        "err-malformed-request",
    )
    http_case(
        "malformed_input_request",
        "PromiseService",
        "Settle",
        {"origin": origin, "id": "p", "state": "bogus", "value": {}},
    )

    msg = await raw_nats_request(nc, publish_subject(origin), b'{"kind":')
    if msg is None:
        raise TimeoutError("no NATS reply for malformed envelope")
    observations.append(
        {
            "id": "malformed_input_envelope",
            "transport": "nats",
            "reply": decode_nats_message(msg),
        }
    )
    observations.append(
        {
            "id": "malformed_input_envelope",
            "transport": "http",
            "reply": http_request(
                port,
                "PromiseService",
                "Get",
                None,
                raw_body=b'{"origin":',
            ),
        }
    )

    async def fill_quota_nats(quota_origin: str) -> dict[str, Any]:
        payload = "A" * (96 * 1024)
        for index in range(40):
            reply = await nats_request(
                nc,
                quota_origin,
                "promise.create",
                {
                    "id": f"quota-{index}",
                    "timeoutAt": now + 3_600_000,
                    "param": {"data": payload},
                    "tags": {},
                },
                f"quota-nats-{index}",
            )
            if reply.get("status") != 200:
                return reply
        raise AssertionError("NATS quota condition was not reached")

    def fill_quota_http(quota_origin: str) -> dict[str, Any]:
        payload = "B" * (96 * 1024)
        for index in range(40):
            reply = http_request(
                port,
                "PromiseService",
                "Create",
                {
                    "origin": quota_origin,
                    "id": f"quota-{index}",
                    "timeoutAt": now + 3_600_000,
                    "param": {"data": payload},
                    "tags": {},
                },
            )
            if reply["status"] != 200:
                return reply
        raise AssertionError("HTTP quota condition was not reached")

    observations.append(
        {
            "id": "quota_state_payload_limit",
            "transport": "nats",
            "reply": await fill_quota_nats(f"{origin}-quota-nats"),
        }
    )
    observations.append(
        {
            "id": "quota_state_payload_limit",
            "transport": "http",
            "reply": fill_quota_http(f"{origin}-quota-http"),
        }
    )

    await nats_case(
        "missing_evidence_promise_get",
        "promise.get",
        {"id": "missing-promise"},
        "err-missing-promise",
    )
    http_case(
        "missing_evidence_promise_get",
        "PromiseService",
        "Get",
        {"origin": origin, "id": "missing-promise"},
    )
    await nats_case(
        "missing_evidence_task_acquire",
        "task.acquire",
        {"id": "missing-task", "version": 0, "pid": "p", "ttl": 1000},
        "err-missing-task",
    )
    http_case(
        "missing_evidence_task_acquire",
        "TaskService",
        "Acquire",
        {"origin": origin, "id": "missing-task", "version": 0, "pid": "p", "ttl": 1000},
    )

    # Both refusals must leave the same offer available to a compatible worker.
    task_id = "versioned-offer"
    await nats_success(
        nc,
        origin,
        "promise.create",
        {
            "id": task_id,
            "timeoutAt": now + 3_600_000,
            "param": {},
            "tags": {
                "workflow:target": "nats://workers.main",
                "workflow:fn": "work",
                "workflow:fn-version": "v2",
            },
        },
        "setup-versioned-offer",
    )
    offer = {"id": task_id, "version": 0, "pid": "worker", "ttl": 60_000}
    wrong = {**offer, "declaration": [{"function": "work", "version": "v1"}]}
    case = "lease_conflict_task_acquire_version_mismatch"
    await nats_case(case, "task.acquire", wrong, "err-version-mismatch")
    http_case(case, "TaskService", "Acquire", {"origin": origin, **wrong})
    await nats_success(
        nc,
        origin,
        "task.acquire",
        {**offer, "declaration": [{"function": "work", "version": "v2"}]},
        "claim-versioned-offer",
    )

    for transport in ("nats", "http"):
        task_id = f"lease-{transport}"
        await setup_stale_task(nc, origin, task_id)
        if transport == "nats":
            await nats_case(
                "lease_conflict_fulfill",
                "task.fulfill",
                fulfill_data(task_id, 1),
                "err-lease-fulfill-nats",
            )
            await nats_case(
                "lease_conflict_suspend",
                "task.suspend",
                suspend_data(task_id, 1, "awaited-missing"),
                "err-lease-suspend-nats",
            )
            await nats_case(
                "lease_conflict_heartbeat",
                "task.heartbeat",
                {"pid": "worker-a", "tasks": [{"id": task_id, "version": 1}]},
                "err-lease-heartbeat-nats",
            )
        else:
            http_case(
                "lease_conflict_fulfill",
                "TaskService",
                "Fulfill",
                {
                    "origin": origin,
                    "id": task_id,
                    "version": 1,
                    "action": {"promiseState": "resolved", "promiseValue": {}},
                },
            )
            http_case(
                "lease_conflict_suspend",
                "TaskService",
                "Suspend",
                {
                    "origin": origin,
                    "id": task_id,
                    "version": 1,
                    "callbacks": [{"awaiter": task_id, "awaited": "awaited-missing"}],
                },
            )
            http_case(
                "lease_conflict_heartbeat",
                "TaskService",
                "Heartbeat",
                {"origin": origin, "pid": "worker-a", "tasks": [{"id": task_id, "version": 1}]},
            )

    corrupt = {"data": "bm90IGpzb24"}
    await nats_success(
        nc,
        origin,
        "promise.create",
        {
            "id": "corrupt-nats",
            "timeoutAt": now + 3_600_000,
            "param": corrupt,
            "tags": {},
        },
        "setup-corrupt-nats",
    )
    await nats_case(
        "corrupt_payload_value_decode",
        "promise.get",
        {"id": "corrupt-nats"},
        "err-corrupt-nats",
    )
    http_success(
        port,
        "PromiseService",
        "Create",
        {
            "origin": origin,
            "id": "corrupt-http",
            "timeoutAt": now + 3_600_000,
            "param": corrupt,
            "tags": {},
        },
    )
    http_case(
        "corrupt_payload_value_decode",
        "PromiseService",
        "Get",
        {"origin": origin, "id": "corrupt-http"},
    )


async def observe_unavailable(
    engine: Engine,
    observations: list[dict[str, Any]],
) -> None:
    auxiliary = Broker()
    auxiliary.start()
    nc = None
    try:
        nc = await connect_nats(f"nats://127.0.0.1:{auxiliary.port}")
        msg = await raw_nats_request(
            nc,
            publish_subject("unavailable-engine"),
            envelope("promise.get", "err-unavailable-nats", "unavailable-engine", {"id": "p"}),
            protocol_reply=True,
        )
        if msg is None:
            raise TimeoutError("no NATS no-responder status message")
        observations.append(
            {
                "id": "unavailable_engine_nats_no_responder",
                "transport": "nats",
                "reply": decode_nats_message(msg),
            }
        )
    finally:
        if nc is not None:
            await nc.close()
        auxiliary.stop()

    engine.stop()
    reply = http_request(
        engine.http_port,
        "PromiseService",
        "Get",
        {"origin": "unavailable-engine", "id": "p"},
        allow_connection_refused=True,
    )
    if reply.get("error") != "connection_refused":
        raise AssertionError(f"expected connection refusal, got {reply}")
    observations.append(
        {
            "id": "unavailable_engine_http_connect",
            "transport": "http",
            "reply": reply,
        }
    )


def wire_matches(expected: dict[str, Any], observed: dict[str, Any], transport: str) -> list[str]:
    errors: list[str] = []
    if transport == "nats":
        if "status_header" in expected:
            if observed.get("status_header") != expected["status_header"]:
                errors.append(
                    f"NATS status header {observed.get('status_header')} != {expected['status_header']}"
                )
            if "description" in expected and observed.get("description") != expected["description"]:
                errors.append(
                    f"NATS description {observed.get('description')!r} != {expected['description']!r}"
                )
            return errors
        if expected.get("reply") == "none":
            return errors
        for field in ("kind", "corrId", "status", "data_shape"):
            if field in expected and observed.get(field) != expected[field]:
                errors.append(
                    f"NATS {field} {observed.get(field)!r} != {expected[field]!r}"
                )
        if "data_reason" in expected:
            data = observed.get("data")
            if not isinstance(data, dict) or data.get("reason") != expected["data_reason"]:
                errors.append(f"NATS missing refusal reason {expected['data_reason']!r}")
        return errors

    if "error" in expected:
        if observed.get("error") != expected["error"]:
            errors.append(f"HTTP error {observed.get('error')!r} != {expected['error']!r}")
        return errors
    for field in ("status", "code", "body_shape"):
        if field in expected and observed.get(field) != expected[field]:
            errors.append(f"HTTP {field} {observed.get(field)!r} != {expected[field]!r}")
    if "message_prefix" in expected:
        body = observed.get("body")
        message = body.get("message") if isinstance(body, dict) else None
        if not isinstance(message, str) or not message.startswith(expected["message_prefix"]):
            errors.append(f"HTTP missing refusal prefix {expected['message_prefix']!r}")
    return errors


def strict_check(fixture: dict[str, Any], observed: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    entries = {entry["id"]: entry for entry in fixture["entries"]}
    observations = observed.get("observations")
    if not isinstance(observations, list):
        return ["observed.json has no observations list"]

    seen: set[tuple[str, str]] = set()
    for observation in observations:
        entry_id = observation.get("id")
        transport = observation.get("transport")
        if entry_id not in entries:
            errors.append(f"observed unknown entry id: {entry_id}")
            continue
        if transport not in {"nats", "http"}:
            errors.append(f"{entry_id}: invalid transport {transport!r}")
            continue
        seen.add((entry_id, transport))
        expected = entries[entry_id].get(transport)
        if expected is None:
            errors.append(f"{entry_id}: unexpected {transport} observation")
            continue
        for error in wire_matches(expected, observation.get("reply") or {}, transport):
            errors.append(f"{entry_id}: {error}")

    for entry_id, entry in entries.items():
        if entry.get("evidence") != "observed":
            continue
        for transport in ("nats", "http"):
            if entry.get(transport) is not None and (entry_id, transport) not in seen:
                errors.append(f"{entry_id}: missing {transport} observation")
    return errors


async def run_harness(engine_binary: Path, log_dir: Path) -> dict[str, Any]:
    broker = Broker()
    engine: Engine | None = None
    observations: list[dict[str, Any]] = []
    try:
        nats_url = broker.start()
        engine = Engine(engine_binary, nats_url, log_dir)
        engine.wait_ready()
        nc = await connect_nats(nats_url)
        try:
            await observe_engine(nc, engine.http_port, "error-decisions", observations)
        finally:
            await nc.close()
        await observe_unavailable(engine, observations)
        engine = None
    finally:
        if engine is not None:
            engine.stop()
        broker.stop()

    return {
        "format_version": "1.0",
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "engine": {"binary": "durable-nats", "protocol_version": VERSION},
        "broker": {"image": NATS_IMAGE, "jetstream": True},
        "observations": sanitize(observations),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", required=True, type=Path, help="durable-nats binary")
    parser.add_argument(
        "--strict",
        action="store_true",
        help="compare observed replies with decisions.json and fail on disagreement",
    )
    args = parser.parse_args()

    engine = args.engine.resolve()
    if not engine.is_file():
        print(f"engine binary not found: {engine}", file=sys.stderr)
        return 2

    with tempfile.TemporaryDirectory(prefix="durable-errors-") as temp:
        observed = asyncio.run(run_harness(engine, Path(temp)))

    OBSERVED.write_text(json.dumps(observed, indent=2, sort_keys=True) + "\n")

    if args.strict:
        fixture = json.loads(DECISIONS.read_text())
        errors = strict_check(fixture, observed)
        if errors:
            for error in errors:
                print(f"strict mismatch: {error}", file=sys.stderr)
            return 1
        print(f"strict ok: {len(observed['observations'])} observations match decisions.json")
    else:
        print(f"observed {len(observed['observations'])} replies")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
