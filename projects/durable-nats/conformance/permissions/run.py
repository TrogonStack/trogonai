#!/usr/bin/env python3
"""Verify the broker resource boundary with a disposable authenticated NATS."""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import secrets
import select
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
import uuid
from pathlib import Path
from typing import Any

HARNESS = Path(__file__).resolve().parent
ROOT = HARNESS.parents[1]
SDK_DIR = ROOT / "sdks" / "python"
ENGINE = ROOT / "target" / "debug" / "durable-nats"
IMAGE = "nats:2.14.6"
GROUP = "permissions-smoke"
ORIGIN_TOKEN = base64.urlsafe_b64encode(GROUP.encode()).decode().rstrip("=")
REQUEST_SUBJECT = f"workflow.requests.{ORIGIN_TOKEN}"
WORKER_SUBJECT = f"workers.{GROUP}"
NEGATIVE_SUBJECT = "$JS.API.STREAM.CREATE.PERMISSION_PROBE"

CLIENT_PUBLISH = [REQUEST_SUBJECT]
CLIENT_SUBSCRIBE = ["_INBOX.>"]
WORKER_PUBLISH = [REQUEST_SUBJECT]
WORKER_SUBSCRIBE = ["_INBOX.>", WORKER_SUBJECT]
CONNECT_CLIENT_PUBLISH: list[str] = []
CONNECT_CLIENT_SUBSCRIBE = ["_INBOX.>"]
CONNECT_WORKER_PUBLISH: list[str] = []
CONNECT_WORKER_SUBSCRIBE = [WORKER_SUBJECT]
HTTP_CLIENT_PUBLISH: list[str] = []
HTTP_CLIENT_SUBSCRIBE: list[str] = []
OPERATOR_PUBLISH = [
    "$JS.API.INFO",
    "$JS.API.STREAM.INFO.WORKFLOW",
    "$JS.API.STREAM.CREATE.WORKFLOW",
    "$JS.API.STREAM.UPDATE.WORKFLOW",
    "$JS.API.STREAM.PURGE.WORKFLOW",
    "$JS.API.STREAM.MSG.GET.WORKFLOW",
    "$JS.API.STREAM.INFO.KV_WORKFLOW_STATE",
    "$JS.API.STREAM.CREATE.KV_WORKFLOW_STATE",
    "$JS.API.STREAM.PURGE.KV_WORKFLOW_STATE",
    "$JS.API.STREAM.MSG.GET.KV_WORKFLOW_STATE",
    "$JS.API.DIRECT.GET.KV_WORKFLOW_STATE",
    "$JS.API.DIRECT.GET.KV_WORKFLOW_STATE.>",
    "$JS.API.CONSUMER.CREATE.WORKFLOW.>",
    "$JS.API.CONSUMER.LIST.WORKFLOW",
    "$JS.API.CONSUMER.MSG.NEXT.WORKFLOW.>",
    "$JS.API.CONSUMER.CREATE.KV_WORKFLOW_STATE",
    "$JS.ACK.WORKFLOW.>",
    "$KV.WORKFLOW_STATE.>",
    "_INBOX.>",
    "workers.>",
    "workflow.internal.noreply",
    "workflow.requests.>",
    "workflow.timeouts.>",
]
OPERATOR_SUBSCRIBE = ["_INBOX.>"]


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def wait_tcp(host: str, port: int, timeout: float = 60.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.1)
    raise TimeoutError(f"{host}:{port} did not open")


def run(cmd: list[str], cwd: Path, timeout: int = 120) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        cwd=cwd,
        check=True,
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def portable_command(cmd: list[str], replacements: dict[str, str]) -> str:
    rendered = []
    for part in cmd:
        value = str(part)
        for secret, replacement in replacements.items():
            value = value.replace(secret, replacement)
        value = value.replace(str(ROOT), "<repo>")
        rendered.append(value)
    return " ".join(rendered)


class ManagedProcess:
    def __init__(
        self,
        name: str,
        cmd: list[str],
        cwd: Path,
        log_dir: Path,
        pipe_stdout: bool = False,
    ) -> None:
        self.name = name
        self.log_path = log_dir / f"{name}.log"
        self.log = self.log_path.open("w")
        self.proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            stdout=subprocess.PIPE if pipe_stdout else self.log,
            stderr=self.log if pipe_stdout else subprocess.STDOUT,
            text=True,
            bufsize=1,
            start_new_session=True,
        )

    def wait_for_event(self, event: str, timeout: float = 90.0) -> dict[str, Any]:
        assert self.proc.stdout is not None
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            ready, _, _ = select.select([self.proc.stdout], [], [], 0.5)
            if not ready:
                if self.proc.poll() is not None:
                    raise RuntimeError(
                        f"{self.name} exited with {self.proc.returncode}; see {self.log_path}"
                    )
                continue
            line = self.proc.stdout.readline()
            if not line:
                continue
            try:
                payload = json.loads(line)
            except json.JSONDecodeError:
                continue
            if payload.get("event") == event:
                return payload
        raise TimeoutError(f"{self.name} did not emit {event}; see {self.log_path}")

    def stop(self) -> None:
        if self.proc.poll() is None:
            try:
                os.killpg(os.getpgid(self.proc.pid), signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(self.proc.pid), signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.proc.wait(timeout=10)
        self.log.close()


def engine_revision() -> dict[str, Any]:
    head = run(["git", "rev-parse", "HEAD"], ROOT).stdout.strip()
    status = run(["git", "status", "--porcelain"], ROOT).stdout
    diff = subprocess.run(
        ["git", "diff", "--binary"], cwd=ROOT, capture_output=True, check=True
    ).stdout
    digest = hashlib.sha256()
    digest.update(diff)
    untracked = run(
        ["git", "ls-files", "--others", "--exclude-standard"], ROOT
    ).stdout.splitlines()
    for relative in untracked:
        if relative == "conformance/permissions/observed.json":
            continue
        if relative.startswith("conformance/permissions/__pycache__/"):
            continue
        path = ROOT / relative
        if path.is_file():
            digest.update(relative.encode())
            digest.update(path.read_bytes())
    return {
        "commit": head,
        "dirty": bool(status.strip()),
        "workingTreeSha256": digest.hexdigest(),
    }


def artifact_hashes() -> dict[str, dict[str, Any]]:
    paths = {
        "engineBinary": ENGINE,
        "runner": HARNESS / "run.py",
        "sdkFlow": HARNESS / "sdk_flow.py",
        "guide": ROOT / "docs" / "broker-permissions.md",
    }
    hashes = {}
    for name, path in paths.items():
        if not path.is_file():
            continue
        data = path.read_bytes()
        hashes[name] = {
            "path": str(path.relative_to(ROOT)),
            "sha256": hashlib.sha256(data).hexdigest(),
            "bytes": len(data),
        }
    return hashes


def user_block(
    name: str,
    password: str,
    publish: list[str],
    subscribe: list[str],
) -> str:
    pub = (
        "deny: [\">\"]"
        if not publish
        else f"allow: [{', '.join(json.dumps(subject) for subject in publish)}]"
    )
    sub = (
        "deny: [\">\"]"
        if not subscribe
        else f"allow: [{', '.join(json.dumps(subject) for subject in subscribe)}]"
    )
    return f"""    {{
      user: {json.dumps(name)}
      password: {json.dumps(password)}
      permissions: {{
        publish: {{ {pub} }}
        subscribe: {{ {sub} }}
      }}
    }}"""


def broker_config(passwords: dict[str, str]) -> str:
    users = [
        user_block("operator", passwords["operator"], OPERATOR_PUBLISH, OPERATOR_SUBSCRIBE),
        user_block("client", passwords["client"], CLIENT_PUBLISH, CLIENT_SUBSCRIBE),
        user_block("worker", passwords["worker"], WORKER_PUBLISH, WORKER_SUBSCRIBE),
        user_block(
            "connect-client",
            passwords["connect-client"],
            CONNECT_CLIENT_PUBLISH,
            CONNECT_CLIENT_SUBSCRIBE,
        ),
        user_block(
            "connect-worker",
            passwords["connect-worker"],
            CONNECT_WORKER_PUBLISH,
            CONNECT_WORKER_SUBSCRIBE,
        ),
        user_block(
            "http-client",
            passwords["http-client"],
            HTTP_CLIENT_PUBLISH,
            HTTP_CLIENT_SUBSCRIBE,
        ),
    ]
    return f"""listen: 0.0.0.0:4222
http: 0.0.0.0:8222
server_name: permissions_check
jetstream {{ store_dir: "/data" }}
no_auth_user: operator
authorization {{
  users = [
{chr(10).join(users)}
  ]
}}
"""


def auth_url(port: int, user: str, password: str) -> str:
    return f"nats://{user}:{password}@127.0.0.1:{port}"


def snapshot(monitor_port: int) -> dict[str, list[str]]:
    url = (
        f"http://127.0.0.1:{monitor_port}/jsz"
        "?acc=%24G&streams=true&consumers=true&config=true"
    )
    with urllib.request.urlopen(url, timeout=5) as response:
        payload = json.loads(response.read())
    streams: set[str] = set()
    buckets: set[str] = set()
    consumers: set[str] = set()
    for account in payload.get("account_details", []):
        for stream in account.get("stream_detail", []):
            name = stream.get("name", "")
            if not name:
                continue
            if name.startswith("KV_"):
                buckets.add(name[3:])
            else:
                streams.add(name)
            for consumer in stream.get("consumer_detail", []):
                config = consumer.get("config", {})
                durable = config.get("durable_name")
                if durable:
                    consumers.add(f"{name}/{durable}")
    return {
        "streams": sorted(streams),
        "buckets": sorted(buckets),
        "durableConsumers": sorted(consumers),
    }


def stable_snapshot(monitor_port: int, timeout: float = 60.0) -> dict[str, list[str]]:
    deadline = time.monotonic() + timeout
    previous: dict[str, list[str]] | None = None
    while time.monotonic() < deadline:
        current = snapshot(monitor_port)
        if current == previous and current["streams"]:
            return current
        previous = current
        time.sleep(0.5)
    raise TimeoutError(f"broker resources did not stabilize: {previous}")


def stream_first_sequence(monitor_port: int, stream_name: str) -> int:
    url = (
        f"http://127.0.0.1:{monitor_port}/jsz"
        "?acc=%24G&streams=true&config=true"
    )
    with urllib.request.urlopen(url, timeout=5) as response:
        payload = json.loads(response.read())
    for account in payload.get("account_details", []):
        for stream in account.get("stream_detail", []):
            if stream.get("name") == stream_name:
                return int(stream["state"]["first_seq"])
    raise KeyError(f"stream {stream_name} not found")


def permission_violations(log_text: str) -> list[dict[str, str]]:
    found = []
    seen: set[tuple[str, str, str]] = set()
    for line in log_text.splitlines():
        if "violation" not in line.lower():
            continue
        subject_match = re.search(r'(?:Subject|to) "([^"]+)"', line)
        if subject_match is None:
            continue
        user_match = re.search(r'user:([^"\s]+)', line)
        if user_match is None:
            user_match = re.search(r'User "([^"]+)"', line)
        if "publish violation" in line.lower():
            action = "publish"
        elif (
            "subscription violation" in line.lower()
            or "subscribe violation" in line.lower()
        ):
            action = "subscribe"
        else:
            action_match = re.search(
                r"permissions violation for (publish|subscribe|subscription)",
                line,
                re.IGNORECASE,
            )
            if action_match is None:
                continue
            action = action_match.group(1).lower()
        found.append(
            {
                "user": user_match.group(1) if user_match else "unknown",
                "action": action,
                "subject": subject_match.group(1),
            }
        )
        key = (
            user_match.group(1) if user_match else "unknown",
            action,
            subject_match.group(1),
        )
        if key in seen:
            found.pop()
            continue
        seen.add(key)
    return found


def normalize_observed_subject(user: str, subject: str) -> str:
    if subject.startswith("_INBOX."):
        return "_INBOX.>"
    if user != "operator":
        return subject
    prefixes = (
        ("$JS.ACK.WORKFLOW.", "$JS.ACK.WORKFLOW.>"),
        ("$KV.WORKFLOW_STATE.", "$KV.WORKFLOW_STATE.>"),
        ("workflow.timeouts.", "workflow.timeouts.>"),
        ("workflow.requests.", "workflow.requests.>"),
        ("$JS.API.CONSUMER.CREATE.WORKFLOW.", "$JS.API.CONSUMER.CREATE.WORKFLOW.>"),
        ("$JS.API.CONSUMER.MSG.NEXT.WORKFLOW.", "$JS.API.CONSUMER.MSG.NEXT.WORKFLOW.>"),
        ("$JS.API.DIRECT.GET.KV_WORKFLOW_STATE.", "$JS.API.DIRECT.GET.KV_WORKFLOW_STATE.>"),
    )
    for prefix, replacement in prefixes:
        if subject.startswith(prefix):
            return replacement
    return subject


def trace_operations(log_text: str) -> dict[str, dict[str, list[str]]]:
    operations: dict[str, dict[str, set[str]]] = {}
    for line in log_text.splitlines():
        if "<<- [" not in line:
            continue
        user_match = re.search(r'"\$G/user:([^"]+)"', line)
        if user_match is None:
            continue
        operation = line.split("<<- [", 1)[1]
        subject = None
        action = None
        if operation.startswith("HPUB ") or operation.startswith("PUB "):
            action = "publish"
            subject = operation.split()[1]
        elif operation.startswith("SUB "):
            action = "subscribe"
            subject = operation.split()[1]
        if subject is None or action is None:
            continue
        user = user_match.group(1)
        operations.setdefault(user, {"publish": set(), "subscribe": set()})
        operations[user][action].add(normalize_observed_subject(user, subject))
    return {
        user: {
            "publish": sorted(actions["publish"]),
            "subscribe": sorted(actions["subscribe"]),
        }
        for user, actions in sorted(operations.items())
    }


def sanitize(text: str, replacements: dict[str, str]) -> str:
    for secret, replacement in replacements.items():
        text = text.replace(secret, replacement)
    return text.replace(str(ROOT), "<repo>")


def sdk_command(
    mode: str,
    transport: str | None,
    nats_url: str,
    http_url: str,
    run_id: str,
    heartbeat: bool = False,
    poll: bool = False,
    label: str | None = None,
) -> list[str]:
    cmd = [
        "mise",
        "exec",
        "--",
        "uv",
        "run",
        "--frozen",
        "python",
        str(HARNESS / "sdk_flow.py"),
        mode,
        "--nats-url",
        nats_url,
    ]
    if mode == "negative-stream-create":
        return cmd
    cmd.extend(["--transport", transport or "connect", "--http-url", http_url])
    if mode == "worker":
        cmd.extend(["--group", GROUP])
    else:
        cmd.extend(
            [
                "--group",
                GROUP,
                "--id",
                f"permissions-{run_id}-{label or transport}",
            ]
        )
        if heartbeat:
            cmd.append("--exercise-heartbeat")
        if poll:
            cmd.append("--poll")
    return cmd


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument(
        "--output", default=str(HARNESS / "observed.json"), help=argparse.SUPPRESS
    )
    args = parser.parse_args()

    if not args.skip_build:
        run(
            ["mise", "exec", "--", "cargo", "build", "--locked", "--bin", "durable-nats"],
            ROOT,
            timeout=1800,
        )

    run_id = f"{os.getpid()}-{uuid.uuid4().hex[:8]}"
    revision = engine_revision()
    roles = (
        "operator",
        "client",
        "worker",
        "connect-client",
        "connect-worker",
        "http-client",
    )
    passwords = {role: secrets.token_hex(24) for role in roles}
    replacements = {
        password: f"<{role}-password>" for role, password in passwords.items()
    }
    for role, password in passwords.items():
        replacements[f"{role}:{password}@"] = f"{role}:<password>@"

    observed: dict[str, Any] = {
        "schema": 1,
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "runId": run_id,
        "engine": revision,
        "artifacts": artifact_hashes(),
        "broker": {"image": IMAGE, "jetStream": True, "portMapping": "loopback-random"},
        "engineAuthentication": {
            "method": "no_auth_user operator",
            "reason": (
                "The engine's async-nats 0.42 connect path ignores URL userinfo. "
                "A direct credentialed URL was rejected with authorization violation."
            ),
            "securityNote": (
                "The no_auth_user mapping is restricted to this disposable "
                "loopback check and is not a production configuration."
            ),
        },
        "cliAuthentication": {
            "method": "same async-nats 0.42 connect path as the engine",
            "limitation": (
                "CLI commands cannot authenticate with a username/password URL. "
                "Repair and status use the same loopback operator mapping."
            ),
        },
        "permissions": {
            "operator": {"publish": OPERATOR_PUBLISH, "subscribe": OPERATOR_SUBSCRIBE},
            "client": {"publish": CLIENT_PUBLISH, "subscribe": CLIENT_SUBSCRIBE},
            "worker": {"publish": WORKER_PUBLISH, "subscribe": WORKER_SUBSCRIBE},
            "connect-client": {
                "publish": CONNECT_CLIENT_PUBLISH,
                "subscribe": CONNECT_CLIENT_SUBSCRIBE,
            },
            "connect-worker": {
                "publish": CONNECT_WORKER_PUBLISH,
                "subscribe": CONNECT_WORKER_SUBSCRIBE,
            },
            "http-client": {
                "publish": HTTP_CLIENT_PUBLISH,
                "subscribe": HTTP_CLIENT_SUBSCRIBE,
            },
        },
        "flows": [],
        "commands": [],
    }

    output_path = Path(args.output)
    if output_path.exists():
        try:
            previous = json.loads(output_path.read_text())
            if "tighteningObservations" in previous:
                observed["tighteningObservations"] = previous[
                    "tighteningObservations"
                ]
        except (OSError, json.JSONDecodeError):
            pass

    container = f"durable-permissions-{run_id}"
    engine: ManagedProcess | None = None
    worker: ManagedProcess | None = None
    broker_started = False

    with tempfile.TemporaryDirectory(prefix="durable-permissions-") as temp:
        temp_dir = Path(temp)
        config_path = temp_dir / "nats.conf"
        config_path.write_text(broker_config(passwords))
        config_path.chmod(0o644)
        nats_port = free_port()
        monitor_port = free_port()
        http_port = free_port()
        nats_urls = {
            role: auth_url(nats_port, role, password)
            for role, password in passwords.items()
        }
        http_url = f"http://127.0.0.1:{http_port}"
        replacements.update(
            {
                nats_urls["operator"]: "nats://operator:<password>@127.0.0.1:<nats-port>",
                nats_urls["client"]: "nats://client:<password>@127.0.0.1:<nats-port>",
                nats_urls["worker"]: "nats://worker:<password>@127.0.0.1:<nats-port>",
                nats_urls["connect-client"]: "nats://connect-client:<password>@127.0.0.1:<nats-port>",
                nats_urls["connect-worker"]: "nats://connect-worker:<password>@127.0.0.1:<nats-port>",
                nats_urls["http-client"]: "nats://http-client:<password>@127.0.0.1:<nats-port>",
                str(nats_port): "<nats-port>",
                str(http_port): "<http-port>",
            }
        )

        try:
            run(
                [
                    "mise",
                    "exec",
                    "--",
                    "docker",
                    "run",
                    "-d",
                    "--name",
                    container,
                    "-p",
                    f"127.0.0.1:{nats_port}:4222",
                    "-p",
                    f"127.0.0.1:{monitor_port}:8222",
                    "-v",
                    f"{config_path}:/etc/nats/nats.conf:ro",
                    IMAGE,
                    "-c",
                    "/etc/nats/nats.conf",
                    "-js",
                    "-VV",
                ],
                ROOT,
                timeout=180,
            )
            broker_started = True
            wait_tcp("127.0.0.1", nats_port)
            wait_tcp("127.0.0.1", monitor_port)
            time.sleep(1.0)

            # async-nats 0.42 does not promote URL userinfo into CONNECT
            # credentials. The disposable broker maps this unauthenticated
            # loopback connection to the operator role explicitly.
            engine_nats_url = f"nats://127.0.0.1:{nats_port}"
            engine_cmd = [
                str(ENGINE),
                "connect-serve",
                "--nats-url",
                engine_nats_url,
                "--http-addr",
                f"127.0.0.1:{http_port}",
                "--partitions",
                "1",
            ]
            observed["commands"].append(
                portable_command(engine_cmd, replacements)
            )
            engine = ManagedProcess("engine", engine_cmd, ROOT, temp_dir)
            wait_tcp("127.0.0.1", http_port)
            engine.stop()
            engine = ManagedProcess("engine", engine_cmd, ROOT, temp_dir)
            wait_tcp("127.0.0.1", http_port)
            before = stable_snapshot(monitor_port)
            observed["resourcesBefore"] = before
            observed["engineRestarted"] = True

            def run_flow(
                label: str,
                transport: str,
                client_role: str,
                worker_role: str,
                heartbeat: bool = False,
                poll: bool = False,
            ) -> None:
                nonlocal worker
                worker_cmd = sdk_command(
                    "worker",
                    transport,
                    nats_urls[worker_role],
                    http_url,
                    run_id,
                    label=label,
                )
                observed["commands"].append(
                    portable_command(worker_cmd, replacements)
                )
                worker = ManagedProcess(
                    f"worker-{label}",
                    worker_cmd,
                    SDK_DIR,
                    temp_dir,
                    pipe_stdout=True,
                )
                worker.wait_for_event("ready")

                client_cmd = sdk_command(
                    "client",
                    transport,
                    nats_urls[client_role],
                    http_url,
                    run_id,
                    heartbeat=heartbeat,
                    poll=poll,
                    label=label,
                )
                observed["commands"].append(
                    portable_command(client_cmd, replacements)
                )
                started = time.monotonic()
                completed = run(client_cmd, SDK_DIR, timeout=180)
                client_result = json.loads(completed.stdout.strip().splitlines()[-1])
                client_result["wallMs"] = int((time.monotonic() - started) * 1000)
                client_result["label"] = label
                client_result["clientIdentity"] = client_role
                client_result["workerIdentity"] = worker_role
                observed["flows"].append(client_result)

                worker.stop()
                worker_log = worker.log_path.read_text()
                worker = None
                if heartbeat:
                    heartbeat_seen = "heartbeat sent" in worker_log
                    observed["heartbeat"] = {
                        "observed": heartbeat_seen,
                        "task": f"permissions-{run_id}-{label}-paced",
                    }
                    if not heartbeat_seen:
                        raise AssertionError("worker did not log a successful heartbeat")
                if not client_result.get("passed"):
                    raise AssertionError(f"{label} SDK flow failed")

            run_flow("nats", "nats", "client", "worker", heartbeat=True)
            run_flow("connect", "connect", "client", "worker")
            run_flow("connect-restricted", "connect", "connect-client", "connect-worker")
            run_flow(
                "connect-http-only",
                "connect",
                "http-client",
                "connect-worker",
                poll=True,
            )

            first_sequence = stream_first_sequence(monitor_port, "WORKFLOW")
            repair_cmd = [
                str(ENGINE),
                "repair",
                "--nats-url",
                engine_nats_url,
                "--stream-seq",
                str(first_sequence),
                "--origin",
                GROUP,
                "--dry-run",
            ]
            observed["commands"].append(
                portable_command(repair_cmd, replacements)
            )
            repair_run = run(repair_cmd, ROOT, timeout=60)
            repair = json.loads(repair_run.stdout)
            if repair.get("published") is not False:
                raise AssertionError("repair dry run unexpectedly published")
            repair_publish_cmd = [
                str(ENGINE),
                "repair",
                "--nats-url",
                engine_nats_url,
                "--stream-seq",
                str(first_sequence),
                "--origin",
                GROUP,
            ]
            observed["commands"].append(
                portable_command(repair_publish_cmd, replacements)
            )
            repair_publish_run = run(repair_publish_cmd, ROOT, timeout=60)
            repair_published = json.loads(repair_publish_run.stdout)
            if repair_published.get("published") is not True:
                raise AssertionError("repair did not republish the retained request")
            observed["repair"] = {
                "dryRun": repair,
                "republished": repair_published,
            }

            status_cmd = [
                str(ENGINE),
                "status",
                "--nats-url",
                engine_nats_url,
                "--origin",
                GROUP,
                "--json",
            ]
            observed["commands"].append(
                portable_command(status_cmd, replacements)
            )
            status_run = run(status_cmd, ROOT, timeout=60)
            status = json.loads(status_run.stdout)
            if not status.get("ready"):
                raise AssertionError("status did not report ready")
            observed["status"] = status

            status_all_cmd = [
                str(ENGINE),
                "status",
                "--nats-url",
                engine_nats_url,
                "--all",
                "--json",
            ]
            observed["commands"].append(
                portable_command(status_all_cmd, replacements)
            )
            status_all_run = run(status_all_cmd, ROOT, timeout=60)
            status_all = json.loads(status_all_run.stdout)
            if not status_all.get("ready"):
                raise AssertionError("aggregate status did not report ready")
            observed["statusAll"] = status_all

            negative_cmd = sdk_command(
                "negative-stream-create",
                None,
                nats_urls["client"],
                http_url,
                run_id,
            )
            observed["commands"].append(
                portable_command(negative_cmd, replacements)
            )
            negative_run = run(negative_cmd, SDK_DIR, timeout=60)
            negative = json.loads(negative_run.stdout.strip().splitlines()[-1])
            observed["negativeCase"] = negative
            if not negative.get("passed"):
                raise AssertionError("client JetStream stream create was not denied")

            time.sleep(1.0)
            after = stable_snapshot(monitor_port)
            observed["resourcesAfter"] = after
            observed["resourceBoundary"] = {
                "equal": before == after,
                "addedStreams": sorted(set(after["streams"]) - set(before["streams"])),
                "addedBuckets": sorted(set(after["buckets"]) - set(before["buckets"])),
                "addedDurableConsumers": sorted(
                    set(after["durableConsumers"]) - set(before["durableConsumers"])
                ),
                "removedStreams": sorted(set(before["streams"]) - set(after["streams"])),
                "removedBuckets": sorted(set(before["buckets"]) - set(after["buckets"])),
                "removedDurableConsumers": sorted(
                    set(before["durableConsumers"]) - set(after["durableConsumers"])
                ),
            }
            if before != after:
                raise AssertionError("SDK processes changed broker resources")

            logs = run(
                ["mise", "exec", "--", "docker", "logs", container],
                ROOT,
                timeout=60,
            )
            violations = permission_violations(logs.stdout + logs.stderr)
            observed["observedOperations"] = trace_operations(
                logs.stdout + logs.stderr
            )
            observed["permissionViolations"] = violations
            unexpected = [
                item
                for item in violations
                if not (
                    item["user"] == "client"
                    and item["subject"] == NEGATIVE_SUBJECT
                    and item["action"] == "publish"
                )
            ]
            observed["unexpectedPermissionViolations"] = unexpected
            if unexpected:
                raise AssertionError(f"unexpected permission violations: {unexpected}")

            observed["passed"] = True
        except Exception as exc:
            observed["passed"] = False
            observed["error"] = sanitize(str(exc), replacements)
            if broker_started:
                try:
                    logs = run(
                        ["mise", "exec", "--", "docker", "logs", container],
                        ROOT,
                        timeout=60,
                    )
                    log_text = logs.stdout + logs.stderr
                    observed["permissionViolations"] = permission_violations(log_text)
                    observed["brokerLogTail"] = sanitize(
                        "\n".join(log_text.splitlines()[-40:]), replacements
                    )
                except Exception as log_error:
                    observed["brokerLogError"] = sanitize(
                        str(log_error), replacements
                    )
            if engine is not None:
                observed["engineLogTail"] = sanitize(
                    "\n".join(engine.log_path.read_text().splitlines()[-40:]),
                    replacements,
                )
            raise
        finally:
            if worker is not None:
                worker.stop()
            if engine is not None:
                engine.stop()
            if broker_started:
                subprocess.run(
                    ["mise", "exec", "--", "docker", "rm", "-f", container],
                    cwd=ROOT,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=60,
                )
            output_path.write_text(json.dumps(observed, indent=2, sort_keys=True) + "\n")

    print(
        json.dumps(
            {
                "passed": observed.get("passed", False),
                "output": str(output_path.relative_to(ROOT)),
                "resourcesBefore": observed.get("resourcesBefore"),
                "resourcesAfter": observed.get("resourcesAfter"),
                "permissionViolations": observed.get("permissionViolations", []),
            },
            sort_keys=True,
        )
    )
    return 0 if observed.get("passed") else 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except subprocess.CalledProcessError as error:
        print(error.stdout, file=sys.stderr)
        print(error.stderr, file=sys.stderr)
        raise
