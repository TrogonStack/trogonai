"""One live-test harness for the Python SDK.

Live tests need a real broker and a real engine process.  This module is the
only place that starts and stops them.  Two profiles are supported:

* disposable (default): a private broker container and engine process per run;
* existing broker: a maintainer-supplied broker account, selected explicitly
  by environment variables.

The engine's broker resource names are fixed, so an existing broker account
must be dedicated to the run.  The harness refuses to start when it finds
engine resources it did not create, records what was there before the run,
and verifies that state is unchanged after the run.
"""

from __future__ import annotations

import asyncio
import atexit
import contextlib
import fcntl
import json
import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterator, Sequence
from urllib.parse import unquote, urlsplit, urlunsplit

import pytest

PROJECT_ROOT = Path(__file__).resolve().parent.parent.parent.parent
SDK_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_BINARY = PROJECT_ROOT / "target" / "debug" / "durable-nats"

E2E_ENV = "DURABLE_NATS_E2E"
REQUIRED_ENV = "DURABLE_NATS_LIVE_REQUIRED"
BINARY_ENV = "DURABLE_NATS_E2E_BINARY"
NATS_URL_ENV = "DURABLE_NATS_LIVE_NATS_URL"
LEGACY_NATS_URL_ENV = "DURABLE_PYTHON_E2E_NATS_URL"
CREDS_ENV = "DURABLE_NATS_LIVE_NATS_CREDS"
ANONYMOUS_ENV = "DURABLE_NATS_LIVE_NATS_ANONYMOUS"
DOCKER_ENV = "DURABLE_NATS_LIVE_DOCKER"
IMAGE_ENV = "DURABLE_NATS_LIVE_BROKER_IMAGE"
RECORD_ENV = "DURABLE_NATS_LIVE_RECORD"
WATCHDOG_EXIT_TIMEOUT_S = 5.0

DEFAULT_IMAGE = "nats:2.14.6"
ENGINE_STREAM = "WORKFLOW"
ENGINE_KV_STREAM = "KV_WORKFLOW_STATE"
ENGINE_STREAM_NAMES = frozenset({ENGINE_STREAM, ENGINE_KV_STREAM})
ENGINE_CONSUMER_PREFIX = "workflow-consumer-"
ENGINE_SUBJECTS = ("workflow.requests.", "workflow.timeouts.")
ENGINE_START_ATTEMPTS = 3
ENGINE_READY_BANNER = b"Server started."
CONTAINER_LABEL = "durable-python-live-run"

REASON_CONTAINER_RUNTIME = "container runtime unavailable: docker CLI or daemon not reachable"
REASON_ENGINE_BINARY = "engine binary missing or not executable: DURABLE_NATS_E2E_BINARY"
REASON_BROKER_UNREACHABLE = "broker unreachable: DURABLE_NATS_LIVE_NATS_URL"
REASON_ISOLATION_CONFIG = (
    "isolation not satisfiable: existing broker profile requires a dedicated "
    "account; set DURABLE_NATS_LIVE_NATS_CREDS or "
    "DURABLE_NATS_LIVE_NATS_ANONYMOUS=1"
)
REASON_ENGINE_START = "engine failed to start"

_E2E_ENABLED = bool(os.environ.get(E2E_ENV))
_SKIP_MSG = "Set DURABLE_NATS_E2E=1 to run live tests"
_SNAPSHOT_MESSAGE_LIMIT = 10_000


class LivePrerequisiteError(RuntimeError):
    """A live-test prerequisite is missing or unsafe."""

    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


class LiveIsolationError(RuntimeError):
    """Broker state that the run did not own changed during the run."""


def _env_flag(name: str) -> bool:
    return bool(os.environ.get(name))


def live_enabled() -> bool:
    return _env_flag(E2E_ENV)


def required_mode() -> bool:
    return _env_flag(REQUIRED_ENV)


def _require(ok: bool, reason: str) -> None:
    if not ok:
        raise LivePrerequisiteError(reason)


def skip_or_fail(reason: str) -> None:
    """Skip or fail with the same one-line reason, depending on required mode."""
    if required_mode():
        pytest.fail(reason, pytrace=False)
    pytest.skip(reason)


def _run_async(coro: Any) -> Any:
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        return asyncio.run(coro)
    outcome: list[tuple[bool, Any]] = []

    def runner() -> None:
        try:
            outcome.append((True, asyncio.run(coro)))
        except BaseException as exc:
            outcome.append((False, exc))

    thread = threading.Thread(target=runner)
    thread.start()
    thread.join()
    if not outcome:
        raise RuntimeError("async operation failed")
    ok, value = outcome[0]
    if ok:
        return value
    raise value


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


async def _wait_for_tcp(host: str, port: int, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            _, writer = await asyncio.wait_for(
                asyncio.open_connection(host, port), timeout=0.5
            )
            writer.close()
            await writer.wait_closed()
            return
        except Exception:
            await asyncio.sleep(0.1)
    raise TimeoutError(f"port {port} not open after {timeout}s")


def _wait_for_tcp_sync(host: str, port: int, timeout: float = 30.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.5):
                return True
        except OSError:
            time.sleep(0.1)
    return False


def _engine_logged_ready(log_path: Path, offset: int) -> bool:
    """True when the engine wrote its start-up banner after ``offset``.

    The banner is printed only once the engine has bound its own listener, so
    unlike a TCP connect it cannot be satisfied by another process that took the
    port.
    """
    try:
        with open(log_path, "rb") as log:
            log.seek(offset)
            return ENGINE_READY_BANNER in log.read()
    except OSError:
        return False


def _pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def _process_command(pid: int) -> str:
    try:
        done = subprocess.run(
            # procps cuts the command at 80 columns when it finds no
            # terminal, which drops the binary path and the marker.
            ["ps", "-ww", "-p", str(pid), "-o", "command="],
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.TimeoutExpired):
        return ""
    return done.stdout.strip()


def _binary_matches(command: str, binary: Path) -> bool:
    return str(binary) in command


def _marker_matches(command: str, http_addr: str) -> bool:
    return "connect-serve" in command and http_addr in command


def _process_matches(pid: int, binary: Path, http_addr: str) -> bool:
    command = _process_command(pid)
    binary_matches = _binary_matches(command, binary)
    marker_matches = _marker_matches(command, http_addr)
    return binary_matches and marker_matches


def _terminate_pid(pid: int) -> None:
    if not _pid_alive(pid):
        return
    try:
        os.killpg(os.getpgid(pid), signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        return
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        if not _pid_alive(pid):
            return
        time.sleep(0.05)
    try:
        os.killpg(os.getpgid(pid), signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def _redact_url(url: str) -> str:
    return _replace_userinfo(url, None)


def _url_host(parts: Any) -> str:
    host = parts.hostname or ""
    if ":" in host and not host.startswith("["):
        host = f"[{host}]"
    if parts.port is not None:
        host = f"{host}:{parts.port}"
    return host


def _replace_userinfo(url: str, userinfo: str | None) -> str:
    parts = urlsplit(url)
    host = _url_host(parts)
    netloc = host if userinfo is None else f"{userinfo}@{host}"
    return urlunsplit((parts.scheme, netloc, parts.path, parts.query, parts.fragment))


@dataclass(frozen=True)
class _Credentials:
    user: str | None = None
    password: str | None = field(default=None, repr=False)
    token: str | None = field(default=None, repr=False)


def _load_credentials(url: str, creds_path: str | None) -> _Credentials | None:
    if creds_path:
        try:
            raw = Path(creds_path).read_text()
        except OSError as exc:
            raise LivePrerequisiteError(
                "credentials file unreadable: DURABLE_NATS_LIVE_NATS_CREDS"
            ) from exc
        try:
            data = json.loads(raw)
        except ValueError as exc:
            raise LivePrerequisiteError(
                "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
            ) from exc
        if not isinstance(data, dict):
            raise LivePrerequisiteError(
                "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
            )
        token = data.get("token")
        user = data.get("user")
        password = data.get("password")
        if token is not None and not isinstance(token, str):
            raise LivePrerequisiteError(
                "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
            )
        if user is not None and not isinstance(user, str):
            raise LivePrerequisiteError(
                "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
            )
        if password is not None and not isinstance(password, str):
            raise LivePrerequisiteError(
                "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
            )
        if token is None and user is None:
            raise LivePrerequisiteError(
                "credentials file invalid: DURABLE_NATS_LIVE_NATS_CREDS"
            )
        return _Credentials(user=user, password=password, token=token)
    parts = urlsplit(url)
    if parts.username is None:
        return None
    return _Credentials(
        user=unquote(parts.username),
        password=unquote(parts.password or ""),
    )


def _connect_kwargs(credentials: _Credentials | None) -> dict[str, Any]:
    if credentials is None:
        return {}
    if credentials.token is not None:
        return {"token": credentials.token}
    kwargs: dict[str, Any] = {}
    if credentials.user is not None:
        kwargs["user"] = credentials.user
    if credentials.password is not None:
        kwargs["password"] = credentials.password
    return kwargs


async def _connect_nats(url: str, credentials: _Credentials | None) -> Any:
    import nats

    return await nats.connect(
        servers=[_redact_url(url)],
        connect_timeout=3,
        max_reconnect_attempts=1,
        allow_reconnect=False,
        **_connect_kwargs(credentials),
    )


async def _js_request(nc: Any, subject: str, payload: dict[str, Any] | None = None) -> dict[str, Any]:
    message = await nc.request(
        subject,
        json.dumps(payload or {}).encode(),
        timeout=5,
    )
    return json.loads(message.data.decode())


async def _list_streams(nc: Any) -> list[str]:
    names: list[str] = []
    offset = 0
    while True:
        payload = {} if offset == 0 else {"offset": offset}
        response = await _js_request(nc, "$JS.API.STREAM.NAMES", payload)
        if response.get("error"):
            raise LiveIsolationError("broker stream inventory failed")
        batch = response.get("streams") or []
        names.extend(batch)
        total = int(response.get("total", len(names)))
        if len(names) >= total or not batch:
            return sorted(names)
        offset = len(names)


async def _list_consumers(nc: Any, stream: str) -> list[str]:
    response = await _js_request(nc, f"$JS.API.CONSUMER.NAMES.{stream}", {})
    if response.get("error"):
        raise LiveIsolationError("broker consumer inventory failed")
    return sorted(response.get("consumers") or [])


async def _read_messages(nc: Any, stream: str, state: dict[str, Any]) -> list[dict[str, Any]]:
    count = int(state.get("messages", 0))
    if count == 0:
        return []
    first = int(state.get("first_seq", 0))
    last = int(state.get("last_seq", 0))
    if last < first or last - first + 1 > _SNAPSHOT_MESSAGE_LIMIT:
        raise LiveIsolationError("broker state too large to snapshot")
    messages: list[dict[str, Any]] = []
    for seq in range(first, last + 1):
        response = await _js_request(
            nc, f"$JS.API.STREAM.MSG.GET.{stream}", {"seq": seq}
        )
        if response.get("error"):
            continue
        message = response.get("message")
        if message is not None:
            messages.append(message)
    return messages


_STATE_FIELDS = (
    "messages",
    "bytes",
    "first_seq",
    "last_seq",
    "consumer_count",
    "num_subjects",
    "num_deleted",
)


async def _snapshot_account(nc: Any) -> dict[str, Any]:
    streams: dict[str, Any] = {}
    for name in await _list_streams(nc):
        info = await _js_request(nc, f"$JS.API.STREAM.INFO.{name}", {})
        if info.get("error"):
            raise LiveIsolationError("broker stream inspection failed")
        config = info.get("config") or {}
        state = info.get("state") or {}
        consumers: dict[str, Any] = {}
        for consumer in await _list_consumers(nc, name):
            consumer_info = await _js_request(
                nc, f"$JS.API.CONSUMER.INFO.{name}.{consumer}", {}
            )
            if consumer_info.get("error"):
                raise LiveIsolationError("broker consumer inspection failed")
            consumers[consumer] = consumer_info.get("config") or {}
        streams[name] = {
            "config": config,
            "state": {field: state.get(field) for field in _STATE_FIELDS},
            "consumers": consumers,
            "messages": await _read_messages(nc, name, state),
        }
    return {"streams": streams}


def _engine_resources(snapshot: dict[str, Any]) -> list[str]:
    found: list[str] = []
    for name, stream in snapshot["streams"].items():
        if name in ENGINE_STREAM_NAMES:
            found.append(f"stream {name}")
        subjects = stream["config"].get("subjects") or []
        if any(
            subject.startswith(ENGINE_SUBJECTS) or subject == "workflow.timeouts.>"
            for subject in subjects
        ):
            found.append(f"subjects on stream {name}")
        for consumer in stream["consumers"]:
            if consumer.startswith(ENGINE_CONSUMER_PREFIX):
                found.append(f"consumer {consumer} on stream {name}")
    return found


def _snapshot_diff(before: dict[str, Any], after: dict[str, Any]) -> str:
    before_names = set(before["streams"])
    after_names = set(after["streams"])
    parts: list[str] = []
    if before_names != after_names:
        parts.append(
            "streams added="
            + ",".join(sorted(after_names - before_names))
            + " removed="
            + ",".join(sorted(before_names - after_names))
        )
    for name in sorted(before_names & after_names):
        if before["streams"][name] != after["streams"][name]:
            parts.append(f"stream {name} changed")
    return "; ".join(parts) or "unknown change"


def _snapshot_with_credentials(
    url: str, credentials: _Credentials | None
) -> dict[str, Any]:
    async def run() -> dict[str, Any]:
        nc = await _connect_nats(url, credentials)
        try:
            return await _snapshot_account(nc)
        finally:
            await nc.close()

    return _run_async(run())


async def _probe_and_snapshot(
    url: str, credentials: _Credentials | None
) -> dict[str, Any]:
    try:
        nc = await _connect_nats(url, credentials)
    except Exception as exc:
        raise LivePrerequisiteError(REASON_BROKER_UNREACHABLE) from exc
    try:
        return await _snapshot_account(nc)
    except LivePrerequisiteError:
        raise
    except Exception as exc:
        raise LivePrerequisiteError(
            "isolation not satisfiable: cannot inspect broker account"
        ) from exc
    finally:
        await nc.close()


async def _verify_engine_account(
    url: str, credentials: _Credentials, marker: str
) -> None:
    """Prove the engine's anonymous connection uses the supplied account.

    The engine has no broker-credential option, so an authenticated broker
    must map unauthenticated clients to the same account through
    ``no_auth_user``.  A marker stream created through the supplied
    credentials is visible on an anonymous connection only when both
    connections share the account.
    """
    nc = await _connect_nats(url, credentials)
    try:
        created = await _js_request(
            nc,
            f"$JS.API.STREAM.CREATE.{marker}",
            {
                "name": marker,
                "subjects": [f"{marker}.probe"],
                "storage": "memory",
            },
        )
        if created.get("error"):
            raise LivePrerequisiteError(
                "isolation not satisfiable: cannot create account probe"
            )
        try:
            try:
                anonymous = await _connect_nats(_redact_url(url), None)
            except Exception as exc:
                raise LivePrerequisiteError(
                    "isolation not satisfiable: engine cannot connect without "
                    "broker credentials; configure the broker's no_auth_user "
                    "to map anonymous clients to the dedicated account"
                ) from exc
            try:
                visible = marker in await _list_streams(anonymous)
            finally:
                await anonymous.close()
            if not visible:
                raise LivePrerequisiteError(
                    "isolation not satisfiable: engine would use a different "
                    "broker account; map the broker's no_auth_user to the "
                    "dedicated account"
                )
        finally:
            deleted = await _js_request(
                nc, f"$JS.API.STREAM.DELETE.{marker}", {}
            )
            if deleted.get("error") and not deleted.get("success"):
                raise LivePrerequisiteError(
                    "isolation not satisfiable: cannot remove account probe"
                )
    finally:
        await nc.close()


def _delete_stream(url: str, credentials: _Credentials | None, name: str) -> None:
    async def run() -> None:
        nc = await _connect_nats(url, credentials)
        try:
            response = await _js_request(nc, f"$JS.API.STREAM.DELETE.{name}", {})
            if response.get("error") and not response.get("success"):
                raise LiveIsolationError(f"failed to remove run-created stream {name}")
        finally:
            await nc.close()

    _run_async(run())


def _delete_consumer(
    url: str, credentials: _Credentials | None, stream: str, consumer: str
) -> None:
    async def run() -> None:
        nc = await _connect_nats(url, credentials)
        try:
            response = await _js_request(
                nc, f"$JS.API.CONSUMER.DELETE.{stream}.{consumer}", {}
            )
            if response.get("error") and not response.get("success"):
                raise LiveIsolationError(
                    f"failed to remove run-created consumer {consumer}"
                )
        finally:
            await nc.close()

    _run_async(run())


def _docker_bin() -> str:
    return os.environ.get(DOCKER_ENV, "docker")


def _docker(args: Sequence[str], timeout: float = 60.0) -> subprocess.CompletedProcess[str] | None:
    try:
        return subprocess.run(
            [_docker_bin(), *args],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None


def _docker_available() -> bool:
    done = _docker(["info", "--format", "{{.ServerVersion}}"], timeout=15)
    return done is not None and done.returncode == 0


def _inspect_container(name: str) -> dict[str, str] | None:
    done = _docker(
        [
            "inspect",
            "--format",
            '{{.Id}}\t{{.Name}}\t{{index .Config.Labels "' + CONTAINER_LABEL + '"}}',
            name,
        ],
        timeout=20,
    )
    if done is None or done.returncode != 0:
        return None
    parts = done.stdout.rstrip("\n").split("\t")
    if len(parts) != 3:
        return None
    return {"id": parts[0], "name": parts[1].lstrip("/"), "label": parts[2]}


def _remove_owned_container(name: str, run_id: str) -> bool:
    """Remove only the container whose name and run label both match."""
    info = _owned_container_info(name, run_id)
    if info is None:
        return False
    done = _docker(["rm", "-f", info["id"]], timeout=60)
    return done is not None and done.returncode == 0


def _record_path(run_id: str) -> Path:
    configured = os.environ.get(RECORD_ENV)
    if configured:
        path = Path(configured)
        if path.is_dir():
            return path / f"{run_id}.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        return path
    directory = Path(tempfile.mkdtemp(prefix="durable-python-live-"))
    return directory / f"{run_id}.json"


def _write_record(path: Path, record: dict[str, Any]) -> None:
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(json.dumps(record, sort_keys=True))
    os.chmod(temporary, 0o600)
    os.replace(temporary, path)


def _read_record(path: Path) -> dict[str, Any]:
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return {}


def _new_run_id() -> str:
    return f"{time.time_ns():x}-{os.getpid():x}-{secrets.token_hex(4)}"


def _engine_binary() -> Path:
    # An empty value counts as unset, so it falls back to the default binary.
    return Path(os.environ.get(BINARY_ENV) or DEFAULT_BINARY)


def _child_environment() -> dict[str, str]:
    """Environment for every process the harness spawns.

    The configured engine binary travels with the child so that anything it
    starts resolves the same binary rather than the default one.
    """
    env = os.environ.copy()
    env[BINARY_ENV] = str(_engine_binary())
    return env


def _broker_image() -> str:
    return os.environ.get(IMAGE_ENV, DEFAULT_IMAGE)


def _existing_url() -> tuple[str, bool] | None:
    configured = os.environ.get(NATS_URL_ENV)
    if configured:
        return configured, False
    legacy = os.environ.get(LEGACY_NATS_URL_ENV)
    if legacy:
        if not (
            legacy.startswith("nats://127.0.0.1:")
            or legacy.startswith("nats://[::1]:")
        ):
            raise ValueError(
                "DURABLE_PYTHON_E2E_NATS_URL must use a literal-loopback broker"
            )
        return legacy, True
    return None


@dataclass
class Engine:
    """A running broker and engine owned by one harness instance."""

    run_id: str
    profile: str
    nats_url: str
    http_url: str
    binary: Path
    record_path: Path
    container_name: str | None
    _harness: "LiveHarness"

    @property
    def http_addr(self) -> str:
        return self.http_url.removeprefix("http://")

    @property
    def nats_port(self) -> int:
        return int(urlsplit(self.nats_url).port or 4222)

    @property
    def container_id(self) -> str | None:
        return self._harness._record.get("container_id")

    @property
    def engine_pid(self) -> int | None:
        return self._harness._record.get("engine_pid")

    def stop_broker(self) -> None:
        self._harness.stop_broker()

    def start_broker(self) -> None:
        self._harness.start_broker()

    def restart_broker(self) -> None:
        self.stop_broker()
        self.start_broker()


@dataclass
class LiveHarness:
    """Owns one run's broker resources and engine process."""

    extra_args: tuple[str, ...] = ()
    run_id: str | None = None
    broker_max_payload: int | None = None

    def __post_init__(self) -> None:
        self.run_id = self.run_id or _new_run_id()
        existing = _existing_url()
        self.profile = "existing" if existing is not None else "disposable"
        self._legacy_anonymous = bool(existing and existing[1])
        # A directory this run made up is its own to remove; one the caller named
        # is kept so the record can be read after the run.
        self._owns_record_directory = not os.environ.get(RECORD_ENV)
        self.record_path = _record_path(self.run_id)
        self._lock_path = self.record_path.with_name(
            self.record_path.name + ".lock"
        )
        self._record: dict[str, Any] = {
            "run_id": self.run_id,
            "profile": self.profile,
            "parent_pid": os.getpid(),
            "created_at_ns": time.time_ns(),
            "container_name": (
                f"durable-python-live-{self.run_id}"
                if self.profile == "disposable"
                else None
            ),
            "container_id": None,
            "engine_pid": None,
            "engine_pgid": None,
            "http_addr": None,
            "binary": str(_engine_binary()),
            "nats_url": None,
            "before_streams": [],
            "before_consumers": {},
            "phase": "new",
            "cleanup_complete": False,
            "cleanup_attempts": 0,
            "record_directory_owned": self._owns_record_directory,
        }
        self._proc: subprocess.Popen[bytes] | None = None
        self._watchdog: subprocess.Popen[bytes] | None = None
        self._watchdog_starts = 0
        self._engine_log: Any = None
        self._credentials: _Credentials | None = None
        self._nats_url: str | None = None
        self._before: dict[str, Any] | None = None
        self._closed = False
        self._previous_handlers: dict[int, Any] = {}

    def _write_record(self) -> None:
        _write_record(self.record_path, self._record)

    def _install_handlers(self) -> None:
        if threading.current_thread() is threading.main_thread():
            for signum in (signal.SIGINT, signal.SIGTERM):
                try:
                    self._previous_handlers[signum] = signal.getsignal(signum)
                    signal.signal(signum, self._signal_handler)
                except (OSError, ValueError):
                    continue
        atexit.register(self.close)

    def _restore_handlers(self) -> None:
        for signum, previous in self._previous_handlers.items():
            try:
                signal.signal(signum, previous)
            except (OSError, ValueError):
                continue
        self._previous_handlers.clear()
        atexit.unregister(self.close)

    def _signal_handler(self, signum: int, frame: Any) -> None:
        try:
            self.close()
        finally:
            if signum == signal.SIGINT:
                raise KeyboardInterrupt
            raise SystemExit(128 + signum)

    def start(self) -> Engine:
        self._install_handlers()
        try:
            if self.profile == "existing":
                self._start_existing()
            else:
                self._start_disposable()
        except BaseException:
            try:
                self.close()
            except Exception:
                pass
            raise
        self._record["phase"] = "ready"
        self._write_record()
        return Engine(
            run_id=self.run_id,
            profile=self.profile,
            nats_url=self._nats_url or "",
            http_url=f"http://{self._record['http_addr']}",
            binary=Path(self._record["binary"]),
            record_path=self.record_path,
            container_name=self._record.get("container_name"),
            _harness=self,
        )

    def _start_disposable(self) -> None:
        binary = _engine_binary()
        _require(
            binary.is_file() and os.access(binary, os.X_OK),
            REASON_ENGINE_BINARY,
        )
        _require(_docker_available(), REASON_CONTAINER_RUNTIME)
        self._record["binary"] = str(binary)
        self._record["phase"] = "starting-broker"
        self._write_record()
        self._start_watchdog()

        broker_config: Path | None = None
        if self.broker_max_payload is not None:
            if (
                isinstance(self.broker_max_payload, bool)
                or not isinstance(self.broker_max_payload, int)
                or self.broker_max_payload < 1
            ):
                raise LivePrerequisiteError("broker max_payload must be positive")
            broker_config = self.record_path.with_name(
                self.record_path.name + ".nats.conf"
            )
            broker_config.write_text(
                f"jetstream: true\nmax_payload: {self.broker_max_payload}\n"
            )
            self._record["broker_config"] = str(broker_config)
            self._write_record()

        started = False
        for _ in range(3):
            port = _free_port()
            self._record["broker_port"] = port
            command = [
                "run",
                "--detach",
                "--name",
                self._record["container_name"],
                "--label",
                f"{CONTAINER_LABEL}={self.run_id}",
                "--publish",
                f"127.0.0.1:{port}:4222",
            ]
            if broker_config is not None:
                command.extend(
                    [
                        "--volume",
                        f"{broker_config}:/etc/nats/nats.conf:ro",
                    ]
                )
            command.append(_broker_image())
            if broker_config is not None:
                command.extend(["-c", "/etc/nats/nats.conf"])
            else:
                command.append("-js")
            done = _docker(command, timeout=180)
            if done is not None and done.returncode == 0:
                self._record["container_id"] = done.stdout.strip()
                started = True
                break
            _remove_owned_container(self._record["container_name"], self.run_id)
        _require(started, "broker container failed to start")
        self._write_record()
        nats_url = f"nats://127.0.0.1:{self._record['broker_port']}"
        self._nats_url = nats_url
        self._record["nats_url"] = _redact_url(nats_url)
        if not _wait_for_tcp_sync("127.0.0.1", int(self._record["broker_port"])):
            raise LivePrerequisiteError("broker container did not become reachable")
        self._wait_for_broker_log()
        self._start_engine(binary, nats_url)
        snapshot = _snapshot_with_credentials(nats_url, None)
        self._record["broker_resources"] = sorted(snapshot["streams"])
        self._write_record()

    def _start_existing(self) -> None:
        binary = _engine_binary()
        _require(
            binary.is_file() and os.access(binary, os.X_OK),
            REASON_ENGINE_BINARY,
        )
        existing = _existing_url()
        assert existing is not None
        url, legacy_anonymous = existing
        creds_path = os.environ.get(CREDS_ENV)
        credentials = _load_credentials(url, creds_path)
        if credentials is None and not (
            legacy_anonymous or _env_flag(ANONYMOUS_ENV)
        ):
            raise LivePrerequisiteError(REASON_ISOLATION_CONFIG)
        self._credentials = credentials
        self._nats_url = url
        self._record["binary"] = str(binary)
        self._record["nats_url"] = _redact_url(url)
        self._record["credentials_source"] = (
            "file" if creds_path else ("url" if credentials else "anonymous")
        )
        self._record["phase"] = "checking-broker"
        self._write_record()

        before = _run_async(_probe_and_snapshot(url, credentials))
        found = _engine_resources(before)
        if found:
            raise LivePrerequisiteError(
                "isolation not satisfiable: broker account already has engine "
                "resources ("
                + ", ".join(found)
                + "); supply a dedicated broker account via "
                + CREDS_ENV
            )
        if credentials is not None:
            _run_async(
                _verify_engine_account(
                    url, credentials, f"durable-python-live-probe-{self.run_id}"
                )
            )
            probed = _run_async(_probe_and_snapshot(url, credentials))
            if probed != before:
                raise LivePrerequisiteError(
                    "isolation not satisfiable: account probe changed broker state"
                )
            before = probed
        self._before = before
        self._record["before_streams"] = sorted(before["streams"])
        self._record["before_consumers"] = {
            name: sorted(stream["consumers"])
            for name, stream in before["streams"].items()
        }
        self._record["phase"] = "starting-engine"
        self._write_record()
        self._start_watchdog()
        self._start_engine(binary, _redact_url(url))
        self._verify_engine_resources_visible()

    def _verify_engine_resources_visible(self) -> None:
        if self.profile != "existing":
            return
        assert self._nats_url is not None
        snapshot = _snapshot_with_credentials(self._nats_url, self._credentials)
        missing = sorted(
            name for name in ENGINE_STREAM_NAMES if name not in snapshot["streams"]
        )
        if missing:
            raise LivePrerequisiteError(
                "isolation not satisfiable: engine did not create its resources "
                "in the supplied broker account"
            )

    def _wait_for_broker_log(self) -> None:
        container_id = self._record["container_id"]
        deadline = time.monotonic() + 30.0
        while time.monotonic() < deadline:
            done = _docker(["logs", container_id], timeout=20)
            if done is not None:
                output = (done.stdout or "") + (done.stderr or "")
                if "Server is ready" in output:
                    return
            time.sleep(0.1)
        raise LivePrerequisiteError("broker container did not become ready")

    def _start_engine(self, binary: Path, nats_url: str) -> None:
        # The engine binds its own port, so the one picked by _free_port can be
        # taken before it does. Retry a failed start on a fresh port.
        for attempt in range(ENGINE_START_ATTEMPTS):
            try:
                self._start_engine_once(binary, nats_url)
                return
            except LivePrerequisiteError:
                self._abandon_engine_attempt()
                if attempt == ENGINE_START_ATTEMPTS - 1:
                    raise

    def _abandon_engine_attempt(self) -> None:
        proc = self._proc
        if proc is not None and proc.poll() is None:
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
            except OSError:
                proc.kill()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
        if self._engine_log is not None:
            self._engine_log.close()
            self._engine_log = None

    def _start_engine_once(self, binary: Path, nats_url: str) -> None:
        http_port = _free_port()
        http_addr = f"127.0.0.1:{http_port}"
        self._record["http_addr"] = http_addr
        self._record["engine_pid"] = None
        self._write_record()
        log_path = self.record_path.with_name(self.record_path.name + ".engine.log")
        log_offset = log_path.stat().st_size if log_path.exists() else 0
        self._engine_log = open(log_path, "ab", buffering=0)
        command = [
            str(binary),
            "connect-serve",
            "--nats-url",
            nats_url,
            "--http-addr",
            http_addr,
            "--partitions",
            "1",
            *self.extra_args,
        ]
        try:
            self._proc = subprocess.Popen(
                command,
                cwd=str(PROJECT_ROOT),
                env=_child_environment(),
                stdin=subprocess.DEVNULL,
                stdout=self._engine_log,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
        except OSError as exc:
            raise LivePrerequisiteError(REASON_ENGINE_START) from exc
        self._record["engine_pid"] = self._proc.pid
        try:
            self._record["engine_pgid"] = os.getpgid(self._proc.pid)
        except OSError:
            self._record["engine_pgid"] = self._proc.pid
        self._write_record()

        deadline = time.monotonic() + 30.0
        while time.monotonic() < deadline:
            if self._proc.poll() is not None:
                raise LivePrerequisiteError(
                    f"{REASON_ENGINE_START}: exit status {self._proc.returncode}"
                )
            if _engine_logged_ready(log_path, log_offset):
                return
            time.sleep(0.05)
        raise LivePrerequisiteError(
            f"{REASON_ENGINE_START}: HTTP listener did not open"
        )

    def _start_watchdog(self) -> None:
        if self._watchdog is not None:
            return
        self._watchdog_starts += 1
        log_path = self.record_path.with_name(
            self.record_path.name + ".watchdog.log"
        )
        log = open(log_path, "ab", buffering=0)
        program = (
            "import importlib.util, sys;"
            "spec = importlib.util.spec_from_file_location('live_harness_watchdog', sys.argv[1]);"
            "module = importlib.util.module_from_spec(spec);"
            "sys.modules[spec.name] = module;"
            "spec.loader.exec_module(module);"
            "module._watchdog_main(sys.argv[2], int(sys.argv[3]))"
        )
        try:
            self._watchdog = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    program,
                    str(Path(__file__).resolve()),
                    str(self.record_path),
                    str(os.getpid()),
                ],
                cwd=str(SDK_ROOT),
                env=_child_environment(),
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
        finally:
            log.close()
        self.record_path.with_name(
            self.record_path.name + ".watchdog.pid"
        ).write_text(str(self._watchdog.pid))

    def _stop_engine(self) -> None:
        binary = Path(self._record["binary"])
        http_addr = self._record.get("http_addr") or ""
        if self._proc is not None:
            if self._proc.poll() is None:
                if _process_matches(self._proc.pid, binary, http_addr):
                    _terminate_pid(self._proc.pid)
            try:
                self._proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
            self._proc = None
        else:
            pid = self._record.get("engine_pid")
            if pid and _process_matches(pid, binary, http_addr):
                _terminate_pid(pid)
        if self._engine_log is not None:
            self._engine_log.close()
            self._engine_log = None

    def stop_broker(self) -> None:
        if self.profile != "disposable":
            raise RuntimeError("an existing broker is not owned by the harness")
        name = self._record["container_name"]
        info = _owned_container_info(name, self.run_id)
        if info is None:
            return
        done = _docker(["stop", "--time", "1", info["id"]], timeout=60)
        if done is None or done.returncode != 0:
            raise LivePrerequisiteError("broker container failed to stop")

    def start_broker(self) -> None:
        if self.profile != "disposable":
            raise RuntimeError("an existing broker is not owned by the harness")
        name = self._record["container_name"]
        info = _owned_container_info(name, self.run_id)
        if info is None:
            raise LivePrerequisiteError("broker container is missing")
        done = _docker(["start", info["id"]], timeout=60)
        if done is None or done.returncode != 0:
            raise LivePrerequisiteError("broker container failed to start")
        port = int(self._record["broker_port"])
        if not _wait_for_tcp_sync("127.0.0.1", port):
            raise LivePrerequisiteError("broker container did not become reachable")
        self._wait_for_broker_log()

    def _cleanup_existing(self) -> None:
        if self._before is None:
            return
        assert self._nats_url is not None
        after = _snapshot_with_credentials(self._nats_url, self._credentials)
        created_streams = [
            name
            for name in after["streams"]
            if name not in self._before["streams"] and name in ENGINE_STREAM_NAMES
        ]
        for name in sorted(created_streams):
            _delete_stream(self._nats_url, self._credentials, name)
        for name, stream in self._before["streams"].items():
            after_stream = after["streams"].get(name)
            if after_stream is None:
                continue
            before_consumers = set(stream["consumers"])
            for consumer in after_stream["consumers"]:
                if (
                    consumer.startswith(ENGINE_CONSUMER_PREFIX)
                    and consumer not in before_consumers
                ):
                    _delete_consumer(
                        self._nats_url, self._credentials, name, consumer
                    )
        final = _snapshot_with_credentials(self._nats_url, self._credentials)
        if final != self._before:
            raise LiveIsolationError(
                "existing broker state changed during the run: "
                + _snapshot_diff(self._before, final)
            )
        self._record["broker_resources_removed"] = sorted(created_streams)

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        error: BaseException | None = None
        clean = False
        try:
            self._lock_path.parent.mkdir(parents=True, exist_ok=True)
            with open(self._lock_path, "w") as lock:
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
                latest = _read_record(self.record_path)
                if latest.get("cleanup_complete"):
                    clean = True
                else:
                    try:
                        self._stop_engine()
                        if self.profile == "disposable":
                            _remove_owned_container(
                                self._record["container_name"], self.run_id
                            )
                        else:
                            self._cleanup_existing()
                    except BaseException as exc:
                        error = exc
                    self._record["cleanup_attempts"] = (
                        int(self._record.get("cleanup_attempts", 0)) + 1
                    )
                    self._record["cleanup_complete"] = error is None
                    self._record["phase"] = "cleaned"
                    self._write_record()
                    clean = error is None
        finally:
            self._restore_handlers()
        if clean:
            self._reap_watchdog()
            if self._owns_record_directory:
                shutil.rmtree(self.record_path.parent, ignore_errors=True)
        if error is not None:
            raise error

    def _reap_watchdog(self) -> None:
        # Only called after a finished cleanup: a failed one leaves the watchdog
        # running so it can retry once this process is gone.
        watchdog = self._watchdog
        if watchdog is None:
            return
        self._watchdog = None
        try:
            watchdog.wait(timeout=WATCHDOG_EXIT_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            watchdog.kill()
            watchdog.wait()


def _owned_container_info(name: str, run_id: str) -> dict[str, str] | None:
    info = _inspect_container(name)
    if info is None:
        return None
    name_matches = info["name"] == name
    label_matches = info["label"] == run_id
    if not (name_matches and label_matches):
        return None
    return info


def _cleanup_existing_record(record: dict[str, Any]) -> None:
    existing = _existing_url()
    if existing is None:
        return
    url, _ = existing
    credentials = _load_credentials(url, os.environ.get(CREDS_ENV))
    before_streams = set(record.get("before_streams") or [])
    before_consumers = record.get("before_consumers") or {}
    if "before_streams" not in record:
        return

    async def run() -> None:
        nc = await _connect_nats(url, credentials)
        try:
            streams = await _list_streams(nc)
            for name in streams:
                if name in before_streams or name not in ENGINE_STREAM_NAMES:
                    continue
                response = await _js_request(
                    nc, f"$JS.API.STREAM.DELETE.{name}", {}
                )
                if response.get("error") and not response.get("success"):
                    raise LiveIsolationError(
                        f"failed to remove run-created stream {name}"
                    )
            for stream in before_streams:
                if stream not in streams:
                    continue
                existing_consumers = await _list_consumers(nc, stream)
                for consumer in existing_consumers:
                    if (
                        consumer.startswith(ENGINE_CONSUMER_PREFIX)
                        and consumer not in (before_consumers.get(stream) or [])
                    ):
                        response = await _js_request(
                            nc,
                            f"$JS.API.CONSUMER.DELETE.{stream}.{consumer}",
                            {},
                        )
                        if response.get("error") and not response.get("success"):
                            raise LiveIsolationError(
                                f"failed to remove run-created consumer {consumer}"
                            )
        finally:
            await nc.close()

    _run_async(run())


def _cleanup_record(record: dict[str, Any]) -> None:
    pid = record.get("engine_pid")
    binary = Path(record.get("binary") or "")
    http_addr = record.get("http_addr") or ""
    if pid and _process_matches(int(pid), binary, http_addr):
        _terminate_pid(int(pid))
    if record.get("profile") == "disposable":
        name = record.get("container_name")
        if name:
            _remove_owned_container(name, record.get("run_id", ""))
    else:
        _cleanup_existing_record(record)


def _watchdog_main(record_path: str, parent_pid: int) -> None:
    path = Path(record_path)
    lock_path = path.with_name(path.name + ".lock")
    while True:
        record = _read_record(path)
        if record.get("cleanup_complete"):
            return
        if not _pid_alive(parent_pid):
            break
        time.sleep(0.2)
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    with open(lock_path, "w") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        record = _read_record(path)
        if record.get("cleanup_complete"):
            return
        ok = False
        try:
            _cleanup_record(record)
            ok = True
        except BaseException:
            ok = False
        record["cleanup_attempts"] = int(record.get("cleanup_attempts", 0)) + 1
        record["cleanup_complete"] = ok
        _write_record(path, record)
    if ok and record.get("record_directory_owned"):
        shutil.rmtree(path.parent, ignore_errors=True)


@contextlib.contextmanager
def engine_context(
    *,
    extra_args: Sequence[str] = (),
    run_id: str | None = None,
    broker_max_payload: int | None = None,
) -> Iterator[Engine]:
    harness = LiveHarness(
        extra_args=tuple(extra_args),
        run_id=run_id,
        broker_max_payload=broker_max_payload,
    )
    try:
        engine = harness.start()
    except LivePrerequisiteError as exc:
        skip_or_fail(exc.reason)
        raise AssertionError("unreachable") from exc
    try:
        yield engine
    finally:
        harness.close()


@pytest.fixture
def live_engine() -> Iterator[Engine]:
    with engine_context() as engine:
        yield engine


@pytest.fixture
def live_engine_factory() -> Iterator[Any]:
    with contextlib.ExitStack() as stack:

        def factory(
            *,
            extra_args: Sequence[str] = (),
            run_id: str | None = None,
            broker_max_payload: int | None = None,
        ) -> Engine:
            return stack.enter_context(
                engine_context(
                    extra_args=extra_args,
                    run_id=run_id,
                    broker_max_payload=broker_max_payload,
                )
            )

        yield factory
