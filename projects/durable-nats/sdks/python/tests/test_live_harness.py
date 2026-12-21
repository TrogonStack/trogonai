from __future__ import annotations

import contextlib
import json
import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

import tests.live_harness as lh

SDK_ROOT = Path(__file__).resolve().parent.parent
PROBE = "tests/harness_probes/live_probe.py"
_STATE_FIELDS = (
    "messages",
    "bytes",
    "first_seq",
    "last_seq",
    "consumer_count",
    "num_subjects",
    "num_deleted",
)

live = pytest.mark.skipif(not lh.live_enabled(), reason=lh._SKIP_MSG)


@pytest.fixture(autouse=True)
def _clear_live_environment(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    inherited_binary = os.environ.get(lh.BINARY_ENV)
    for name in (
        lh.NATS_URL_ENV,
        lh.LEGACY_NATS_URL_ENV,
        lh.CREDS_ENV,
        lh.ANONYMOUS_ENV,
        lh.DOCKER_ENV,
        lh.IMAGE_ENV,
        lh.BINARY_ENV,
    ):
        monkeypatch.delenv(name, raising=False)
    if inherited_binary:
        monkeypatch.setenv(lh.BINARY_ENV, inherited_binary)
    # Records go under the test's own directory so a harness that is built but
    # never closed leaves nothing in the shared temporary directory.
    records = tmp_path / "records"
    records.mkdir()
    monkeypatch.setenv(lh.RECORD_ENV, str(records))


def _wait_until(predicate, timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.1)
    raise AssertionError("condition not met before timeout")


def _pid_running(pid: int | None) -> bool:
    if not pid:
        return False
    done = subprocess.run(
        ["ps", "-p", str(pid), "-o", "stat="],
        capture_output=True,
        text=True,
        timeout=5,
    )
    if done.returncode != 0 or not done.stdout.strip():
        return False
    return not done.stdout.strip().startswith("Z")


def _assert_pid_gone(pid: int | None, timeout: float = 30.0) -> None:
    _wait_until(lambda: not _pid_running(pid), timeout)


def _assert_container_gone(name: str, timeout: float = 30.0) -> None:
    _wait_until(lambda: lh._inspect_container(name) is None, timeout)


def _container_running(name: str) -> bool:
    done = lh._docker(
        ["inspect", "--format", "{{.State.Running}}", name], timeout=20
    )
    return (
        done is not None
        and done.returncode == 0
        and done.stdout.strip() == "true"
    )


def _read_json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text())


def _child_env(record: Path, out: Path, extra: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    inherited_binary = env.get(lh.BINARY_ENV)
    env[lh.E2E_ENV] = "1"
    env[lh.RECORD_ENV] = str(record)
    env["DURABLE_NATS_LIVE_PROBE_OUT"] = str(out)
    for name in (
        lh.NATS_URL_ENV,
        lh.LEGACY_NATS_URL_ENV,
        lh.CREDS_ENV,
        lh.ANONYMOUS_ENV,
        lh.DOCKER_ENV,
        lh.IMAGE_ENV,
        lh.BINARY_ENV,
        lh.REQUIRED_ENV,
    ):
        env.pop(name, None)
    if inherited_binary:
        env[lh.BINARY_ENV] = inherited_binary
    if extra:
        env.update(extra)
    return env


def _probe_command(test_name: str) -> list[str]:
    return [
        sys.executable,
        "-m",
        "pytest",
        "-q",
        "-rs",
        "-p",
        "no:cacheprovider",
        f"{PROBE}::{test_name}",
    ]


def _run_probe(
    env: dict[str, str], test_name: str = "test_probe_engine", timeout: float = 120.0
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        _probe_command(test_name),
        cwd=str(SDK_ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def _assert_skip_and_required(env: dict[str, str], reason: str) -> None:
    skipped = _run_probe(env)
    assert skipped.returncode == 0, skipped.stdout + skipped.stderr
    assert reason in skipped.stdout, skipped.stdout + skipped.stderr

    required_env = dict(env)
    required_env[lh.REQUIRED_ENV] = "1"
    failed = _run_probe(required_env)
    assert failed.returncode != 0, failed.stdout + failed.stderr
    assert reason in failed.stdout, failed.stdout + failed.stderr


@contextlib.contextmanager
def _nats_broker(
    tmp_path: Path, *, no_auth_user: str | None = "run"
) -> Any:
    if shutil.which("nats-server") is None:
        lh.skip_or_fail("nats-server binary not on PATH")
    port = lh._free_port()
    store = tmp_path / "jetstream"
    store.mkdir()
    run_password = secrets.token_hex(12)
    other_password = secrets.token_hex(12)
    config = tmp_path / "nats.conf"
    config.write_text(
        f"port: {port}\n"
        f'jetstream {{ store_dir: "{store}" }}\n'
        "accounts {\n"
        "  RUN {\n"
        "    jetstream: enabled\n"
        f'    users: [ {{user: "run", password: "{run_password}"}} ]\n'
        "  }\n"
        "  OTHER {\n"
        "    jetstream: enabled\n"
        f'    users: [ {{user: "other", password: "{other_password}"}} ]\n'
        "  }\n"
        "}\n"
        + (f"no_auth_user: {no_auth_user}\n" if no_auth_user else "")
    )
    log_path = tmp_path / "nats.log"
    log = open(log_path, "wb")
    process = subprocess.Popen(
        ["nats-server", "-c", str(config)],
        stdout=log,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    try:
        if not lh._wait_for_tcp_sync("127.0.0.1", port):
            raise AssertionError("nats-server did not start")
        run_creds = tmp_path / "run-creds.json"
        run_creds.write_text(
            json.dumps({"user": "run", "password": run_password})
        )
        other_creds = tmp_path / "other-creds.json"
        other_creds.write_text(
            json.dumps({"user": "other", "password": other_password})
        )
        yield SimpleNamespace(
            url=f"nats://127.0.0.1:{port}",
            creds_path=run_creds,
            other_creds_path=other_creds,
            port=port,
        )
    finally:
        if process.poll() is None:
            try:
                os.killpg(os.getpgid(process.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        process.wait()
        log.close()


@pytest.fixture
def nats_broker(tmp_path: Path) -> Any:
    with _nats_broker(tmp_path) as broker:
        yield broker


@contextlib.contextmanager
def _existing_env(
    monkeypatch: pytest.MonkeyPatch,
    broker: Any,
    *,
    record: Path | None = None,
    binary: Path | None = None,
    anonymous: bool = False,
) -> Any:
    monkeypatch.setenv(lh.E2E_ENV, "1")
    monkeypatch.setenv(lh.NATS_URL_ENV, broker.url)
    if anonymous:
        monkeypatch.setenv(lh.ANONYMOUS_ENV, "1")
        monkeypatch.delenv(lh.CREDS_ENV, raising=False)
    else:
        monkeypatch.setenv(lh.CREDS_ENV, str(broker.creds_path))
        monkeypatch.delenv(lh.ANONYMOUS_ENV, raising=False)
    if record is not None:
        monkeypatch.setenv(lh.RECORD_ENV, str(record))
    if binary is not None:
        monkeypatch.setenv(lh.BINARY_ENV, str(binary))
    yield


async def _seed_account(url: str, creds_path: Path, prefix: str = "") -> None:
    credentials = lh._load_credentials(url, str(creds_path))
    nc = await lh._connect_nats(url, credentials)
    try:
        js = nc.jetstream()
        stream = f"{prefix}PROTECTED_STREAM"
        bucket = f"{prefix}PROTECTED_KV"
        await js.add_stream(name=stream, subjects=[f"{prefix.lower()}protected.events"])
        await js.publish(f"{prefix.lower()}protected.events", b"protected-payload")
        kv = await js.create_key_value(bucket=bucket)
        await kv.put("protected-key", b"protected-value")
    finally:
        await nc.close()


async def _raw_inventory(url: str, creds_path: Path) -> dict[str, Any]:
    credentials = lh._load_credentials(url, str(creds_path))
    nc = await lh._connect_nats(url, credentials)
    try:
        streams: dict[str, Any] = {}
        for name in await lh._list_streams(nc):
            info = await lh._js_request(nc, f"$JS.API.STREAM.INFO.{name}", {})
            state = info.get("state") or {}
            streams[name] = {
                "config": info.get("config") or {},
                "state": {field: state.get(field) for field in _STATE_FIELDS},
                "consumers": await lh._list_consumers(nc, name),
            }
        return {"streams": streams}
    finally:
        await nc.close()


async def _protected_bytes(url: str, creds_path: Path) -> dict[str, Any]:
    credentials = lh._load_credentials(url, str(creds_path))
    nc = await lh._connect_nats(url, credentials)
    try:
        stream_message = await lh._js_request(
            nc, "$JS.API.STREAM.MSG.GET.PROTECTED_STREAM", {"seq": 1}
        )
        kv_message = await lh._js_request(
            nc, "$JS.API.STREAM.MSG.GET.KV_PROTECTED_KV", {"seq": 1}
        )
        return {
            "stream_message": stream_message["message"],
            "kv_message": kv_message["message"],
        }
    finally:
        await nc.close()


def _engine_stream_names(url: str, creds_path: Path) -> list[str]:
    inventory = lh._run_async(_raw_inventory(url, creds_path))
    return sorted(set(inventory["streams"]) & lh.ENGINE_STREAM_NAMES)


async def _exercise_engine(engine: lh.Engine, suffix: str) -> None:
    from durable_nats_sdk.client import Client

    async with await Client.connect(
        engine.nats_url, engine.http_url, group=f"harness-{suffix}"
    ) as client:
        promise = await client.promises.create(
            f"harness-{suffix}-{time.time_ns()}", param={"ok": True}
        )
        assert promise.is_pending


def test_required_mode_uses_the_same_reason_for_skip_and_fail(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    reason = "engine binary missing or not executable: DURABLE_NATS_E2E_BINARY"
    monkeypatch.delenv(lh.REQUIRED_ENV, raising=False)
    with pytest.raises(pytest.skip.Exception) as skipped:
        lh.skip_or_fail(reason)
    assert str(skipped.value) == reason

    monkeypatch.setenv(lh.REQUIRED_ENV, "1")
    with pytest.raises(pytest.fail.Exception) as failed:
        lh.skip_or_fail(reason)
    assert str(failed.value) == reason


def test_credentials_are_read_by_path_and_never_rendered(
    tmp_path: Path,
) -> None:
    path = tmp_path / "credentials.json"
    path.write_text(json.dumps({"user": "run", "password": "secret-value"}))
    credentials = lh._load_credentials("nats://127.0.0.1:4222", str(path))
    assert credentials is not None
    assert credentials.user == "run"
    assert "secret-value" not in repr(credentials)
    assert lh._redact_url("nats://run:secret-value@127.0.0.1:4222") == (
        "nats://127.0.0.1:4222"
    )


def test_engine_resource_detection_covers_fixed_names_subjects_and_consumers() -> None:
    snapshot = {
        "streams": {
            "WORKFLOW": {"config": {"subjects": []}, "consumers": {}},
            "KV_WORKFLOW_STATE": {"config": {"subjects": []}, "consumers": {}},
            "OTHER": {
                "config": {"subjects": ["workflow.requests.>"]},
                "consumers": {"workflow-consumer-0": {}},
            },
        }
    }
    found = lh._engine_resources(snapshot)
    assert "stream WORKFLOW" in found
    assert "stream KV_WORKFLOW_STATE" in found
    assert "subjects on stream OTHER" in found
    assert "consumer workflow-consumer-0 on stream OTHER" in found


def test_snapshot_diff_names_changes_without_values() -> None:
    before = {
        "streams": {
            "A": {
                "config": {"subjects": ["a"]},
                "state": {},
                "consumers": {},
                "messages": [{"data": "c2VjcmV0"}],
            }
        }
    }
    after = {
        "streams": {
            "A": {
                "config": {"subjects": ["a"]},
                "state": {},
                "consumers": {},
                "messages": [{"data": "b3RoZXI="}],
            }
        }
    }
    diff = lh._snapshot_diff(before, after)
    assert "stream A changed" in diff
    assert "c2VjcmV0" not in diff
    assert "b3RoZXI=" not in diff


def test_close_runs_cleanup_only_once(monkeypatch: pytest.MonkeyPatch) -> None:
    harness = lh.LiveHarness(run_id=f"once-{secrets.token_hex(4)}")
    calls: list[str] = []
    monkeypatch.setattr(harness, "_stop_engine", lambda: calls.append("engine"))
    monkeypatch.setattr(
        lh, "_remove_owned_container", lambda name, run_id: calls.append("broker")
    )
    harness.close()
    harness.record_path.unlink()
    harness.close()
    assert calls == ["engine", "broker"]


def test_watchdog_starts_only_once(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(lh.RECORD_ENV, str(tmp_path / "run.json"))
    harness = lh.LiveHarness(run_id=f"watchdog-{secrets.token_hex(4)}")
    calls: list[list[str]] = []

    class FakeProcess:
        pid = 424242

    def fake_popen(command, **kwargs):
        calls.append(command)
        return FakeProcess()

    monkeypatch.setattr(lh.subprocess, "Popen", fake_popen)
    harness._start_watchdog()
    harness._start_watchdog()
    assert len(calls) == 1
    assert harness._watchdog_starts == 1
    assert (tmp_path / "run.json.watchdog.pid").read_text() == "424242"


def _recording_popen(calls: list[dict[str, Any]]):
    class FakeProcess:
        pid = 424242
        returncode = None

        def poll(self) -> None:
            return None

    def fake_popen(command, **kwargs):
        calls.append({"command": command, **kwargs})
        return FakeProcess()

    return fake_popen


def test_children_carry_the_configured_engine_binary(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    configured = tmp_path / "configured-engine"
    monkeypatch.setenv(lh.BINARY_ENV, str(configured))
    harness = lh.LiveHarness(run_id=f"binary-{secrets.token_hex(4)}")
    calls: list[dict[str, Any]] = []
    monkeypatch.setattr(lh.subprocess, "Popen", _recording_popen(calls))
    monkeypatch.setattr(lh, "_engine_logged_ready", lambda path, offset: True)

    harness._start_engine_once(configured, "nats://127.0.0.1:4222")
    harness._start_watchdog()

    engine_call, watchdog_call = calls
    assert engine_call["command"][0] == str(configured)
    assert engine_call["env"][lh.BINARY_ENV] == str(configured)
    assert watchdog_call["env"][lh.BINARY_ENV] == str(configured)
    assert harness._record["binary"] == str(configured)


@pytest.mark.parametrize("value", [None, ""])
def test_unset_or_empty_engine_binary_falls_back_to_the_default(
    monkeypatch: pytest.MonkeyPatch, value: str | None
) -> None:
    if value is None:
        monkeypatch.delenv(lh.BINARY_ENV, raising=False)
    else:
        monkeypatch.setenv(lh.BINARY_ENV, value)
    assert lh._engine_binary() == lh.DEFAULT_BINARY
    assert lh._child_environment()[lh.BINARY_ENV] == str(lh.DEFAULT_BINARY)


def test_process_ownership_requires_binary_and_marker() -> None:
    binary = lh.DEFAULT_BINARY
    address = "127.0.0.1:45678"
    processes = [
        subprocess.Popen(
            [
                sys.executable,
                "-c",
                "import time; time.sleep(60)",
                *extra,
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        for extra in (
            [str(binary), "connect-serve", "--http-addr", address],
            [str(binary)],
            ["connect-serve", "--http-addr", address],
        )
    ]
    try:
        both, binary_only, marker_only = processes
        assert lh._process_matches(both.pid, binary, address)
        assert not lh._process_matches(binary_only.pid, binary, address)
        assert not lh._process_matches(marker_only.pid, binary, address)
    finally:
        for process in processes:
            try:
                os.killpg(os.getpgid(process.pid), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
            process.wait()


def test_stop_engine_leaves_foreign_process() -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        harness = lh.LiveHarness(run_id=f"foreign-{secrets.token_hex(4)}")
        harness._record["binary"] = "/nonexistent/durable-nats"
        harness._record["http_addr"] = "127.0.0.1:1"
        harness._record["engine_pid"] = process.pid
        harness._stop_engine()
        assert _pid_running(process.pid)
    finally:
        try:
            os.killpg(os.getpgid(process.pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        process.wait()


def test_container_ownership_requires_name_and_label(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    info = {"id": "abc", "name": "owned", "label": "run-1"}
    monkeypatch.setattr(lh, "_inspect_container", lambda name: dict(info))
    assert lh._owned_container_info("owned", "run-1") == info
    assert lh._owned_container_info("other", "run-1") is None
    assert lh._owned_container_info("owned", "run-2") is None


@live
def test_disposable_run_cleans_its_own_resources(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    record = tmp_path / "disposable.json"
    monkeypatch.setenv(lh.RECORD_ENV, str(record))
    with lh.engine_context() as engine:
        assert engine.profile == "disposable"
        assert engine.container_name
        assert engine.container_id
        assert engine.engine_pid
        lh._run_async(_exercise_engine(engine, "disposable"))
        name = engine.container_name
        pid = engine.engine_pid
    data = _read_json(record)
    assert data["cleanup_complete"] is True
    assert set(lh.ENGINE_STREAM_NAMES) <= set(data["broker_resources"])
    _assert_container_gone(name)
    _assert_pid_gone(pid)


@live
def test_two_disposable_runs_are_isolated(tmp_path: Path) -> None:
    token_a = secrets.token_hex(5)
    token_b = secrets.token_hex(5)
    out_a = tmp_path / "a.json"
    out_b = tmp_path / "b.json"
    record_a = tmp_path / "a-run.json"
    record_b = tmp_path / "b-run.json"
    env_a = _child_env(
        record_a,
        out_a,
        {
            "DURABLE_NATS_LIVE_PROBE_TOKEN": token_a,
            "DURABLE_NATS_LIVE_PROBE_PEER": token_b,
        },
    )
    env_b = _child_env(
        record_b,
        out_b,
        {
            "DURABLE_NATS_LIVE_PROBE_TOKEN": token_b,
            "DURABLE_NATS_LIVE_PROBE_PEER": token_a,
        },
    )
    log_a = open(tmp_path / "a.log", "w")
    log_b = open(tmp_path / "b.log", "w")
    try:
        first = subprocess.Popen(
            _probe_command("test_isolation_probe"),
            cwd=str(SDK_ROOT),
            env=env_a,
            stdout=log_a,
            stderr=subprocess.STDOUT,
        )
        second = subprocess.Popen(
            _probe_command("test_isolation_probe"),
            cwd=str(SDK_ROOT),
            env=env_b,
            stdout=log_b,
            stderr=subprocess.STDOUT,
        )
        assert first.wait(timeout=180) == 0, (tmp_path / "a.log").read_text()
        assert second.wait(timeout=180) == 0, (tmp_path / "b.log").read_text()
    finally:
        log_a.close()
        log_b.close()
    assert _read_json(out_a)["run_id"] != _read_json(out_b)["run_id"]
    for record in (record_a, record_b):
        data = _read_json(record)
        assert data["cleanup_complete"] is True
        _assert_container_gone(data["container_name"])
        _assert_pid_gone(data["engine_pid"])


@live
def test_failed_child_cleans_up(tmp_path: Path) -> None:
    record = tmp_path / "failed-run.json"
    out = tmp_path / "failed-ready.json"
    env = _child_env(record, out)
    done = _run_probe(env, "test_fail_after_start")
    assert done.returncode != 0
    data = _read_json(record)
    assert data["cleanup_complete"] is True
    _assert_container_gone(data["container_name"])
    _assert_pid_gone(data["engine_pid"])


@live
def test_killed_child_is_reaped_by_watchdog(tmp_path: Path) -> None:
    record = tmp_path / "killed-run.json"
    out = tmp_path / "killed-ready.json"
    env = _child_env(record, out)
    process = subprocess.Popen(
        _probe_command("test_hang_after_start"),
        cwd=str(SDK_ROOT),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        _wait_until(out.exists, timeout=120)
        data = _read_json(record)
        assert data["container_id"]
        assert data["engine_pid"]
        process.kill()
        process.wait(timeout=30)
        _assert_container_gone(data["container_name"])
        _assert_pid_gone(data["engine_pid"])
        watchdog_pid = int(
            record.with_name(record.name + ".watchdog.pid").read_text()
        )
        _assert_pid_gone(watchdog_pid)
        assert _read_json(record)["cleanup_complete"] is True
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


@live
def test_terminated_child_cleans_up(tmp_path: Path) -> None:
    record = tmp_path / "terminated-run.json"
    out = tmp_path / "terminated-ready.json"
    env = _child_env(record, out)
    process = subprocess.Popen(
        _probe_command("test_hang_after_start"),
        cwd=str(SDK_ROOT),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        _wait_until(out.exists, timeout=120)
        data = _read_json(record)
        os.kill(process.pid, signal.SIGTERM)
        process.wait(timeout=30)
        output = process.stdout.read() if process.stdout is not None else ""
        assert "SystemExit: 143" in output
        assert _read_json(record)["cleanup_complete"] is True
        _assert_container_gone(data["container_name"])
        _assert_pid_gone(data["engine_pid"])
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


@live
def test_half_started_engine_removes_broker(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    script = tmp_path / "failing-engine"
    script.write_text("#!/bin/sh\nexit 9\n")
    script.chmod(0o755)
    record = tmp_path / "half-started.json"
    monkeypatch.setenv(lh.BINARY_ENV, str(script))
    monkeypatch.setenv(lh.RECORD_ENV, str(record))
    with pytest.raises(lh.LivePrerequisiteError) as caught:
        lh.LiveHarness().start()
    assert "engine failed to start" in caught.value.reason
    data = _read_json(record)
    assert data["container_id"]
    assert data["cleanup_complete"] is True
    _assert_container_gone(data["container_name"])
    _assert_pid_gone(data["engine_pid"])


@live
def test_existing_broker_preserves_state_after_success_and_failure(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    nats_broker: Any,
) -> None:
    lh._run_async(_seed_account(nats_broker.url, nats_broker.creds_path))
    lh._run_async(
        _seed_account(nats_broker.url, nats_broker.other_creds_path, "OTHER_")
    )
    before = lh._run_async(
        _protected_bytes(nats_broker.url, nats_broker.creds_path)
    )
    other_before = lh._run_async(
        _raw_inventory(nats_broker.url, nats_broker.other_creds_path)
    )
    for failing in (False, True):
        record = tmp_path / f"existing-{failing}.json"
        with _existing_env(monkeypatch, nats_broker, record=record):
            if failing:
                with pytest.raises(RuntimeError, match="intentional"):
                    with lh.engine_context() as engine:
                        lh._run_async(_exercise_engine(engine, "existing-fail"))
                        raise RuntimeError("intentional")
            else:
                with lh.engine_context() as engine:
                    lh._run_async(_exercise_engine(engine, "existing-pass"))
        data = _read_json(record)
        assert data["cleanup_complete"] is True
        assert _read_json(record)["broker_resources_removed"] == [
            "KV_WORKFLOW_STATE",
            "WORKFLOW",
        ]
        assert (
            lh._run_async(
                _protected_bytes(nats_broker.url, nats_broker.creds_path)
            )
            == before
        )
        assert (
            lh._run_async(
                _raw_inventory(nats_broker.url, nats_broker.other_creds_path)
            )
            == other_before
        )
        assert _engine_stream_names(nats_broker.url, nats_broker.creds_path) == []


@live
@pytest.mark.parametrize("resource", ["stream", "kv"])
def test_existing_broker_refuses_preexisting_engine_resources(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    nats_broker: Any,
    resource: str,
) -> None:
    lh._run_async(_seed_account(nats_broker.url, nats_broker.creds_path))
    credentials = lh._load_credentials(
        nats_broker.url, str(nats_broker.creds_path)
    )

    async def create_engine_resource() -> None:
        nc = await lh._connect_nats(nats_broker.url, credentials)
        try:
            if resource == "stream":
                response = await lh._js_request(
                    nc,
                    "$JS.API.STREAM.CREATE.WORKFLOW",
                    {
                        "name": "WORKFLOW",
                        "subjects": ["workflow.requests.*", "workflow.timeouts.>"],
                    },
                )
                assert not response.get("error")
            else:
                js = nc.jetstream()
                await js.create_key_value(bucket="WORKFLOW_STATE")
        finally:
            await nc.close()

    lh._run_async(create_engine_resource())
    before = lh._run_async(
        _raw_inventory(nats_broker.url, nats_broker.creds_path)
    )
    marker = tmp_path / "engine-started"
    script = tmp_path / "engine-marker"
    script.write_text(f"#!/bin/sh\necho started > {marker}\n")
    script.chmod(0o755)
    record = tmp_path / f"refusal-{resource}.json"
    with _existing_env(monkeypatch, nats_broker, record=record, binary=script):
        with pytest.raises(lh.LivePrerequisiteError) as caught:
            lh.LiveHarness().start()
    assert "isolation not satisfiable" in caught.value.reason
    assert "dedicated broker account" in caught.value.reason
    assert not marker.exists()
    assert _read_json(record)["engine_pid"] is None
    assert (
        lh._run_async(_raw_inventory(nats_broker.url, nats_broker.creds_path))
        == before
    )


@live
def test_existing_broker_refuses_when_engine_cannot_authenticate(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    with _nats_broker(tmp_path, no_auth_user=None) as broker:
        lh._run_async(_seed_account(broker.url, broker.creds_path))
        before = lh._run_async(_raw_inventory(broker.url, broker.creds_path))
        record = tmp_path / "no-auth-user.json"
        with _existing_env(monkeypatch, broker, record=record):
            with pytest.raises(lh.LivePrerequisiteError) as caught:
                lh.LiveHarness().start()
        assert "cannot connect without broker credentials" in caught.value.reason
        assert (
            lh._run_async(_raw_inventory(broker.url, broker.creds_path)) == before
        )


@live
def test_existing_broker_refuses_when_anonymous_account_differs(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    with _nats_broker(tmp_path, no_auth_user="other") as broker:
        lh._run_async(_seed_account(broker.url, broker.creds_path))
        before = lh._run_async(_raw_inventory(broker.url, broker.creds_path))
        record = tmp_path / "wrong-account.json"
        with _existing_env(monkeypatch, broker, record=record):
            with pytest.raises(lh.LivePrerequisiteError) as caught:
                lh.LiveHarness().start()
        assert "different broker account" in caught.value.reason
        assert (
            lh._run_async(_raw_inventory(broker.url, broker.creds_path)) == before
        )


@live
def test_disposable_run_does_not_touch_foreign_container(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    name = f"durable-python-live-foreign-{secrets.token_hex(5)}"
    started = lh._docker(
        [
            "run",
            "--detach",
            "--name",
            name,
            "--label",
            f"{lh.CONTAINER_LABEL}=foreign",
            lh._broker_image(),
            "-js",
        ],
        timeout=180,
    )
    assert started is not None and started.returncode == 0, started
    try:
        with lh.engine_context():
            pass
        assert lh._inspect_container(name) is not None
    finally:
        lh._docker(["rm", "-f", name], timeout=60)


@live
def test_stop_broker_requires_ownership(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    name = f"durable-python-live-stop-{secrets.token_hex(5)}"
    port = lh._free_port()
    started = lh._docker(
        [
            "run",
            "--detach",
            "--name",
            name,
            "--label",
            f"{lh.CONTAINER_LABEL}=foreign",
            "--publish",
            f"127.0.0.1:{port}:4222",
            lh._broker_image(),
            "-js",
        ],
        timeout=180,
    )
    assert started is not None and started.returncode == 0, started
    try:
        harness = lh.LiveHarness(run_id=f"owner-{secrets.token_hex(4)}")
        harness._record["container_name"] = name
        harness._record["broker_port"] = port
        harness.stop_broker()
        assert _container_running(name)
    finally:
        lh._docker(["rm", "-f", name], timeout=60)


@live
def test_start_broker_requires_ownership(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    name = f"durable-python-live-start-{secrets.token_hex(5)}"
    port = lh._free_port()
    started = lh._docker(
        [
            "run",
            "--detach",
            "--name",
            name,
            "--label",
            f"{lh.CONTAINER_LABEL}=foreign",
            "--publish",
            f"127.0.0.1:{port}:4222",
            lh._broker_image(),
            "-js",
        ],
        timeout=180,
    )
    assert started is not None and started.returncode == 0, started
    try:
        stopped = lh._docker(["stop", "--time", "1", name], timeout=60)
        assert stopped is not None and stopped.returncode == 0
        harness = lh.LiveHarness(run_id=f"owner-{secrets.token_hex(4)}")
        harness._record["container_name"] = name
        harness._record["broker_port"] = port
        with pytest.raises(lh.LivePrerequisiteError):
            harness.start_broker()
        assert not _container_running(name)
    finally:
        lh._docker(["rm", "-f", name], timeout=60)


@live
def test_required_mode_container_runtime(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    env = _child_env(tmp_path / "record.json", tmp_path / "out.txt")
    env[lh.DOCKER_ENV] = "/nonexistent/docker"
    _assert_skip_and_required(env, lh.REASON_CONTAINER_RUNTIME)


@live
def test_required_mode_engine_binary(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    env = _child_env(tmp_path / "record.json", tmp_path / "out.txt")
    env[lh.BINARY_ENV] = "/nonexistent/durable-nats"
    _assert_skip_and_required(env, lh.REASON_ENGINE_BINARY)


@live
def test_required_mode_broker_unreachable(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    env = _child_env(tmp_path / "record.json", tmp_path / "out.txt")
    env[lh.NATS_URL_ENV] = f"nats://127.0.0.1:{lh._free_port()}"
    env[lh.ANONYMOUS_ENV] = "1"
    _assert_skip_and_required(env, lh.REASON_BROKER_UNREACHABLE)


@live
def test_required_mode_isolation_config(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    env = _child_env(tmp_path / "record.json", tmp_path / "out.txt")
    env[lh.NATS_URL_ENV] = "nats://127.0.0.1:4222"
    _assert_skip_and_required(env, "isolation not satisfiable")


@live
def test_required_mode_existing_engine_resources(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    nats_broker: Any,
) -> None:
    credentials = lh._load_credentials(
        nats_broker.url, str(nats_broker.creds_path)
    )

    async def create_engine_stream() -> None:
        nc = await lh._connect_nats(nats_broker.url, credentials)
        try:
            response = await lh._js_request(
                nc,
                "$JS.API.STREAM.CREATE.WORKFLOW",
                {"name": "WORKFLOW", "subjects": ["workflow.requests.*"]},
            )
            assert not response.get("error")
        finally:
            await nc.close()

    lh._run_async(create_engine_stream())
    env = _child_env(tmp_path / "record.json", tmp_path / "out.txt")
    env[lh.NATS_URL_ENV] = nats_broker.url
    env[lh.CREDS_ENV] = str(nats_broker.creds_path)
    _assert_skip_and_required(env, "isolation not satisfiable")


async def _put_protected_value(url: str, creds_path: Path, value: bytes) -> None:
    credentials = lh._load_credentials(url, str(creds_path))
    nc = await lh._connect_nats(url, credentials)
    try:
        kv = await nc.jetstream().key_value("PROTECTED_KV")
        await kv.put("protected-key", value)
    finally:
        await nc.close()


async def _create_stream(url: str, creds_path: Path, name: str) -> None:
    credentials = lh._load_credentials(url, str(creds_path))
    nc = await lh._connect_nats(url, credentials)
    try:
        response = await lh._js_request(
            nc,
            f"$JS.API.STREAM.CREATE.{name}",
            {"name": name, "subjects": [f"{name.lower()}.events"]},
        )
        assert not response.get("error")
    finally:
        await nc.close()


async def _delete_stream(url: str, creds_path: Path, name: str) -> None:
    credentials = lh._load_credentials(url, str(creds_path))
    nc = await lh._connect_nats(url, credentials)
    try:
        await lh._js_request(nc, f"$JS.API.STREAM.DELETE.{name}", {})
    finally:
        await nc.close()


@live
def test_remove_owned_container_leaves_foreign_container(tmp_path: Path) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    name = f"durable-python-live-remove-{secrets.token_hex(5)}"
    started = lh._docker(
        [
            "run",
            "--detach",
            "--name",
            name,
            "--label",
            f"{lh.CONTAINER_LABEL}=foreign",
            lh._broker_image(),
            "-js",
        ],
        timeout=180,
    )
    assert started is not None and started.returncode == 0, started
    try:
        assert lh._remove_owned_container(name, "another-run") is False
        assert lh._inspect_container(name) is not None
    finally:
        lh._docker(["rm", "-f", name], timeout=60)


@live
def test_close_leaves_foreign_container(tmp_path: Path) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    name = f"durable-python-live-close-{secrets.token_hex(5)}"
    started = lh._docker(
        [
            "run",
            "--detach",
            "--name",
            name,
            "--label",
            f"{lh.CONTAINER_LABEL}=foreign",
            lh._broker_image(),
            "-js",
        ],
        timeout=180,
    )
    assert started is not None and started.returncode == 0, started
    try:
        harness = lh.LiveHarness(run_id=f"other-{secrets.token_hex(4)}")
        harness._record["container_name"] = name
        harness._record["engine_pid"] = None
        harness._record["binary"] = "/nonexistent/durable-nats"
        harness._record["http_addr"] = "127.0.0.1:1"
        harness.close()
        assert lh._inspect_container(name) is not None
    finally:
        lh._docker(["rm", "-f", name], timeout=60)


@live
def test_watchdog_cleanup_leaves_foreign_container(tmp_path: Path) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    name = f"durable-python-live-watchdog-{secrets.token_hex(5)}"
    started = lh._docker(
        [
            "run",
            "--detach",
            "--name",
            name,
            "--label",
            f"{lh.CONTAINER_LABEL}=foreign",
            lh._broker_image(),
            "-js",
        ],
        timeout=180,
    )
    assert started is not None and started.returncode == 0, started
    try:
        lh._cleanup_record(
            {
                "profile": "disposable",
                "container_name": name,
                "run_id": "another-run",
                "engine_pid": None,
                "binary": "/nonexistent/durable-nats",
                "http_addr": "127.0.0.1:1",
            }
        )
        assert lh._inspect_container(name) is not None
    finally:
        lh._docker(["rm", "-f", name], timeout=60)


def test_watchdog_cleanup_leaves_foreign_process() -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        lh._cleanup_record(
            {
                "profile": "existing",
                "run_id": "other",
                "engine_pid": process.pid,
                "binary": "/nonexistent/durable-nats",
                "http_addr": "127.0.0.1:1",
            }
        )
        assert _pid_running(process.pid)
    finally:
        try:
            os.killpg(os.getpgid(process.pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        process.wait()


def test_watchdog_exits_when_cleanup_already_complete(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    calls: list[dict[str, Any]] = []
    monkeypatch.setattr(lh, "_cleanup_record", lambda record: calls.append(record))
    record = tmp_path / "complete.json"
    record.write_text(json.dumps({"cleanup_complete": True}))
    lh._watchdog_main(str(record), os.getpid())
    assert calls == []


def test_verify_engine_resources_visible_detects_missing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    harness = lh.LiveHarness(run_id=f"visible-{secrets.token_hex(4)}")
    harness.profile = "existing"
    harness._nats_url = "nats://127.0.0.1:4222"
    monkeypatch.setattr(
        lh, "_snapshot_with_credentials", lambda url, credentials: {"streams": {}}
    )
    with pytest.raises(lh.LivePrerequisiteError, match="did not create"):
        harness._verify_engine_resources_visible()


@live
def test_existing_broker_detects_state_change(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    nats_broker: Any,
) -> None:
    lh._run_async(_seed_account(nats_broker.url, nats_broker.creds_path))
    record = tmp_path / "state-change.json"
    with _existing_env(monkeypatch, nats_broker, record=record):
        with pytest.raises(lh.LiveIsolationError):
            with lh.engine_context():
                lh._run_async(
                    _put_protected_value(
                        nats_broker.url,
                        nats_broker.creds_path,
                        b"changed-value",
                    )
                )
    lh._run_async(
        _put_protected_value(
            nats_broker.url, nats_broker.creds_path, b"protected-value"
        )
    )
    data = _read_json(record)
    data["cleanup_complete"] = True
    record.write_text(json.dumps(data))


@live
def test_existing_broker_does_not_delete_other_new_streams(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    nats_broker: Any,
) -> None:
    lh._run_async(_seed_account(nats_broker.url, nats_broker.creds_path))
    record = tmp_path / "foreign-stream.json"
    with _existing_env(monkeypatch, nats_broker, record=record):
        with pytest.raises(lh.LiveIsolationError):
            with lh.engine_context():
                lh._run_async(
                    _create_stream(
                        nats_broker.url,
                        nats_broker.creds_path,
                        "FOREIGN_STREAM",
                    )
                )
    inventory = lh._run_async(
        _raw_inventory(nats_broker.url, nats_broker.creds_path)
    )
    assert "FOREIGN_STREAM" in inventory["streams"]
    lh._run_async(
        _delete_stream(nats_broker.url, nats_broker.creds_path, "FOREIGN_STREAM")
    )
    data = _read_json(record)
    data["cleanup_complete"] = True
    record.write_text(json.dumps(data))


@live
def test_required_mode_engine_binary_existing_profile(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    env = _child_env(tmp_path / "record.json", tmp_path / "out.txt")
    env[lh.NATS_URL_ENV] = "nats://127.0.0.1:4222"
    env[lh.ANONYMOUS_ENV] = "1"
    env[lh.BINARY_ENV] = "/nonexistent/durable-nats"
    _assert_skip_and_required(env, lh.REASON_ENGINE_BINARY)


@live
def test_required_mode_engine_start(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    script = tmp_path / "failing-engine"
    script.write_text("#!/bin/sh\nexit 9\n")
    script.chmod(0o755)
    env = _child_env(tmp_path / "record.json", tmp_path / "out.txt")
    env[lh.BINARY_ENV] = str(script)
    _assert_skip_and_required(env, "engine failed to start")


def _install_failing_docker(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> Path:
    real_docker = shutil.which("docker")
    assert real_docker is not None
    log = tmp_path / "docker-calls.jsonl"
    script = tmp_path / "fake-docker"
    script.write_text(
        f"#!{sys.executable}\n"
        "import json, os, subprocess, sys\n"
        "args = sys.argv[1:]\n"
        "with open(os.environ['FAKE_DOCKER_LOG'], 'a') as handle:\n"
        "    handle.write(json.dumps(args) + '\\n')\n"
        "if args and args[0] == 'info':\n"
        "    sys.exit(0)\n"
        "if args and args[0] == 'run':\n"
        "    name = args[args.index('--name') + 1]\n"
        "    label = args[args.index('--label') + 1]\n"
        "    subprocess.run([os.environ['REAL_DOCKER'], 'run', '--detach', '--name', name, '--label', label, 'nats:2.14.6', '-js'], stdout=subprocess.DEVNULL, check=False)\n"
        "    sys.exit(1)\n"
        "sys.exit(subprocess.run([os.environ['REAL_DOCKER'], *args]).returncode)\n"
    )
    script.chmod(0o755)
    monkeypatch.setenv(lh.DOCKER_ENV, str(script))
    monkeypatch.setenv("REAL_DOCKER", real_docker)
    monkeypatch.setenv("FAKE_DOCKER_LOG", str(log))
    return log


def _failed_docker_container_names(log: Path) -> list[str]:
    names = []
    for line in log.read_text().splitlines():
        args = json.loads(line)
        if "--name" in args:
            names.append(args[args.index("--name") + 1])
    return names


@live
def test_partial_container_start_cleans_owned_container(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    log = _install_failing_docker(monkeypatch, tmp_path)
    monkeypatch.setenv(lh.RECORD_ENV, str(tmp_path / "partial.json"))
    with pytest.raises(lh.LivePrerequisiteError, match="broker container failed"):
        lh.LiveHarness().start()
    names = _failed_docker_container_names(log)
    assert names
    for name in names:
        _assert_container_gone(name)


@live
def test_partial_container_start_retry_cleanup_is_independent(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    if not lh._docker_available():
        lh.skip_or_fail(lh.REASON_CONTAINER_RUNTIME)
    log = _install_failing_docker(monkeypatch, tmp_path)
    monkeypatch.setenv(lh.RECORD_ENV, str(tmp_path / "partial-retry.json"))
    monkeypatch.setattr(lh.LiveHarness, "close", lambda self: None)
    with pytest.raises(lh.LivePrerequisiteError, match="broker container failed"):
        lh.LiveHarness().start()
    names = _failed_docker_container_names(log)
    assert names
    for name in names:
        _assert_container_gone(name)


def test_marker_requires_connect_serve_and_http_address() -> None:
    address = "127.0.0.1:45678"
    assert lh._marker_matches(
        f"durable-nats connect-serve --http-addr {address}", address
    )
    assert not lh._marker_matches(
        "durable-nats connect-serve --http-addr 127.0.0.1:1", address
    )
    assert not lh._marker_matches(
        f"other-binary --http-addr {address}", address
    )


def test_stop_engine_proc_handle_leaves_foreign_process() -> None:
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )

    class FakeProcess:
        pid = process.pid

        def poll(self):
            return None

        def wait(self, timeout=None):
            return 0

    try:
        harness = lh.LiveHarness(run_id=f"proc-{secrets.token_hex(4)}")
        harness._proc = FakeProcess()
        harness._record["binary"] = "/nonexistent/durable-nats"
        harness._record["http_addr"] = "127.0.0.1:1"
        harness._stop_engine()
        assert _pid_running(process.pid)
    finally:
        try:
            os.killpg(os.getpgid(process.pid), signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        process.wait()


def test_close_skips_when_record_already_clean(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    harness = lh.LiveHarness(run_id=f"clean-{secrets.token_hex(4)}")
    calls: list[str] = []
    monkeypatch.setattr(harness, "_stop_engine", lambda: calls.append("engine"))
    monkeypatch.setattr(
        lh, "_remove_owned_container", lambda name, run_id: calls.append("broker")
    )
    lh._write_record(harness.record_path, {"cleanup_complete": True})
    harness.close()
    assert calls == []


def test_watchdog_first_cleanup_complete_check_short_circuits(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    reads = iter([{"cleanup_complete": True}, {"cleanup_complete": False}])
    monkeypatch.setattr(lh, "_read_record", lambda path: next(reads))
    calls: list[dict[str, Any]] = []
    monkeypatch.setattr(lh, "_cleanup_record", lambda record: calls.append(record))
    lh._watchdog_main(str(tmp_path / "record.json"), 999999)
    assert calls == []


def test_watchdog_second_cleanup_complete_check_short_circuits(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    reads = iter([{"cleanup_complete": False}, {"cleanup_complete": True}])
    monkeypatch.setattr(lh, "_read_record", lambda path: next(reads))
    calls: list[dict[str, Any]] = []
    monkeypatch.setattr(lh, "_cleanup_record", lambda record: calls.append(record))
    lh._watchdog_main(str(tmp_path / "record.json"), 999999)
    assert calls == []


def test_cleanup_existing_removes_created_engine_consumers(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    before = {
        "streams": {
            "A": {
                "config": {},
                "state": {},
                "consumers": {"keep": {}},
                "messages": [],
            }
        }
    }
    after = {
        "streams": {
            "A": {
                "config": {},
                "state": {},
                "consumers": {"keep": {}, "workflow-consumer-0": {}},
                "messages": [],
            },
            "WORKFLOW": {"config": {}, "state": {}, "consumers": {}, "messages": []},
            "KV_WORKFLOW_STATE": {
                "config": {},
                "state": {},
                "consumers": {},
                "messages": [],
            },
        }
    }
    snapshots = iter([after, before])
    deleted_consumers: list[tuple[str, str]] = []
    deleted_streams: list[str] = []
    monkeypatch.setattr(
        lh,
        "_snapshot_with_credentials",
        lambda url, credentials: next(snapshots),
    )
    monkeypatch.setattr(
        lh,
        "_delete_consumer",
        lambda url, credentials, stream, consumer: deleted_consumers.append(
            (stream, consumer)
        ),
    )
    monkeypatch.setattr(
        lh,
        "_delete_stream",
        lambda url, credentials, name: deleted_streams.append(name),
    )
    harness = lh.LiveHarness(run_id=f"consumers-{secrets.token_hex(4)}")
    harness._nats_url = "nats://127.0.0.1:4222"
    harness._before = before
    harness._cleanup_existing()
    assert deleted_consumers == [("A", "workflow-consumer-0")]
    assert deleted_streams == ["KV_WORKFLOW_STATE", "WORKFLOW"]


def test_engine_exit_status_is_reported(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    script = tmp_path / "failing-engine"
    script.write_text("#!/bin/sh\nexit 9\n")
    script.chmod(0o755)
    monkeypatch.setenv(lh.RECORD_ENV, str(tmp_path / "engine-exit.json"))
    harness = lh.LiveHarness(run_id=f"exit-{secrets.token_hex(4)}")
    with pytest.raises(lh.LivePrerequisiteError) as caught:
        harness._start_engine(script, "nats://127.0.0.1:1")
    assert "exit status 9" in caught.value.reason


def test_engine_start_recovers_when_its_port_is_taken(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    script = tmp_path / "binding-engine"
    script.write_text(
        f"#!{sys.executable}\n"
        "import socket, sys, time\n"
        "host, port = sys.argv[sys.argv.index('--http-addr') + 1].split(':')\n"
        "listener = socket.socket()\n"
        "try:\n"
        "    listener.bind((host, int(port)))\n"
        "except OSError:\n"
        "    print('address already in use', flush=True)\n"
        "    sys.exit(1)\n"
        "listener.listen()\n"
        "print('Server started.', flush=True)\n"
        "time.sleep(30)\n"
    )
    script.chmod(0o755)
    real_free_port = lh._free_port
    thief = socket.socket()
    thief.bind(("127.0.0.1", 0))
    thief.listen()
    stolen = thief.getsockname()[1]
    ports = iter([stolen])
    monkeypatch.setattr(lh, "_free_port", lambda: next(ports, None) or real_free_port())
    monkeypatch.setenv(lh.RECORD_ENV, str(tmp_path / "stolen-port.json"))
    harness = lh.LiveHarness(run_id=f"stolen-{secrets.token_hex(4)}")
    try:
        harness._start_engine(script, "nats://127.0.0.1:1")
        assert harness._record["http_addr"] != f"127.0.0.1:{stolen}"
        assert harness._proc is not None and harness._proc.poll() is None
    finally:
        thief.close()
        if harness._proc is not None and harness._proc.poll() is None:
            harness._proc.kill()
            harness._proc.wait(timeout=10)


def test_cleanup_existing_without_before_does_nothing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[int] = []
    monkeypatch.setattr(
        lh,
        "_snapshot_with_credentials",
        lambda url, credentials: calls.append(1),
    )
    harness = lh.LiveHarness(run_id=f"before-{secrets.token_hex(4)}")
    harness._before = None
    harness._cleanup_existing()
    assert calls == []


def test_start_existing_calls_resource_visibility_check(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(lh.NATS_URL_ENV, "nats://127.0.0.1:4222")
    monkeypatch.setenv(lh.ANONYMOUS_ENV, "1")
    monkeypatch.setenv(lh.BINARY_ENV, "/bin/sh")
    monkeypatch.setenv(lh.RECORD_ENV, str(tmp_path / "existing-call.json"))
    harness = lh.LiveHarness()
    calls: list[str] = []
    monkeypatch.setattr(lh, "_run_async", lambda value: value)
    monkeypatch.setattr(
        lh, "_probe_and_snapshot", lambda url, credentials: {"streams": {}}
    )
    monkeypatch.setattr(harness, "_start_watchdog", lambda: None)
    monkeypatch.setattr(harness, "_start_engine", lambda binary, url: None)
    monkeypatch.setattr(
        harness, "_verify_engine_resources_visible", lambda: calls.append("checked")
    )
    harness._start_existing()
    assert calls == ["checked"]


def test_cleanup_existing_record_without_before_does_nothing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[int] = []
    monkeypatch.setattr(lh, "_existing_url", lambda: ("nats://127.0.0.1:4222", False))
    monkeypatch.setattr(lh, "_run_async", lambda value: calls.append(1))
    lh._cleanup_existing_record({"profile": "existing", "run_id": "other"})
    assert calls == []


def _quiet_cleanup(monkeypatch: pytest.MonkeyPatch, harness: lh.LiveHarness) -> None:
    monkeypatch.setattr(harness, "_stop_engine", lambda: None)
    monkeypatch.setattr(lh, "_remove_owned_container", lambda name, run_id: True)


def test_clean_close_removes_the_run_directory_it_created(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(lh.RECORD_ENV)
    harness = lh.LiveHarness(run_id=f"owned-{secrets.token_hex(4)}")
    directory = harness.record_path.parent
    try:
        _quiet_cleanup(monkeypatch, harness)
        assert directory.is_dir()
        harness.close()
        assert not directory.exists()
    finally:
        shutil.rmtree(directory, ignore_errors=True)


def test_close_removes_its_run_directory_when_record_is_already_clean(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(lh.RECORD_ENV)
    harness = lh.LiveHarness(run_id=f"owned-clean-{secrets.token_hex(4)}")
    directory = harness.record_path.parent
    try:
        _quiet_cleanup(monkeypatch, harness)
        lh._write_record(harness.record_path, {"cleanup_complete": True})
        harness.close()
        assert not directory.exists()
    finally:
        shutil.rmtree(directory, ignore_errors=True)


def test_failed_cleanup_keeps_the_run_directory_and_the_watchdog(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(lh.RECORD_ENV)
    harness = lh.LiveHarness(run_id=f"owned-failed-{secrets.token_hex(4)}")
    directory = harness.record_path.parent
    waits: list[float | None] = []
    watchdog = SimpleNamespace(
        wait=lambda timeout=None: waits.append(timeout), kill=lambda: None
    )
    try:

        def fail() -> None:
            raise RuntimeError("engine would not stop")

        monkeypatch.setattr(harness, "_stop_engine", fail)
        harness._watchdog = watchdog  # type: ignore[assignment]
        with pytest.raises(RuntimeError, match="engine would not stop"):
            harness.close()
        assert json.loads(harness.record_path.read_text())["cleanup_complete"] is False
        assert waits == []
        assert harness._watchdog is watchdog
    finally:
        shutil.rmtree(directory, ignore_errors=True)


def test_clean_close_keeps_a_configured_record(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    record = tmp_path / "kept" / "run.json"
    monkeypatch.setenv(lh.RECORD_ENV, str(record))
    harness = lh.LiveHarness(run_id=f"kept-{secrets.token_hex(4)}")
    _quiet_cleanup(monkeypatch, harness)
    harness.close()
    saved = json.loads(record.read_text())
    assert saved["cleanup_complete"] is True
    assert saved["record_directory_owned"] is False


def test_clean_close_waits_for_the_watchdog_before_removing_the_directory(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(lh.RECORD_ENV)
    harness = lh.LiveHarness(run_id=f"owned-wait-{secrets.token_hex(4)}")
    directory = harness.record_path.parent
    seen: list[tuple[str, bool]] = []

    def wait(timeout: float | None = None) -> int:
        seen.append((f"wait:{timeout}", directory.is_dir()))
        return 0

    try:
        _quiet_cleanup(monkeypatch, harness)
        harness._watchdog = SimpleNamespace(  # type: ignore[assignment]
            wait=wait, kill=lambda: seen.append(("kill", directory.is_dir()))
        )
        harness.close()
        assert seen == [(f"wait:{lh.WATCHDOG_EXIT_TIMEOUT_S}", True)]
        assert harness._watchdog is None
        assert not directory.exists()
    finally:
        shutil.rmtree(directory, ignore_errors=True)


def test_clean_close_kills_a_watchdog_that_does_not_exit(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    harness = lh.LiveHarness(run_id=f"stuck-{secrets.token_hex(4)}")
    seen: list[str] = []

    def wait(timeout: float | None = None) -> int:
        seen.append(f"wait:{timeout}")
        if timeout is not None:
            raise subprocess.TimeoutExpired("watchdog", timeout)
        return -9

    _quiet_cleanup(monkeypatch, harness)
    harness._watchdog = SimpleNamespace(  # type: ignore[assignment]
        wait=wait, kill=lambda: seen.append("kill")
    )
    harness.close()
    assert seen == [f"wait:{lh.WATCHDOG_EXIT_TIMEOUT_S}", "kill", "wait:None"]


def test_clean_close_reaps_a_real_watchdog_and_leaves_no_directory(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(lh.RECORD_ENV)
    harness = lh.LiveHarness(run_id=f"owned-real-{secrets.token_hex(4)}")
    directory = harness.record_path.parent
    try:
        _quiet_cleanup(monkeypatch, harness)
        harness._write_record()
        harness._start_watchdog()
        watchdog = harness._watchdog
        assert watchdog is not None and watchdog.poll() is None
        harness.close()
        # A zero status means it saw the finished record and left on its own.
        assert watchdog.returncode == 0
        assert not directory.exists()
    finally:
        if harness._watchdog is not None:
            harness._watchdog.kill()
        shutil.rmtree(directory, ignore_errors=True)


def _watchdog_record(tmp_path: Path, *, owned: bool) -> Path:
    directory = tmp_path / "run"
    directory.mkdir()
    record = directory / "record.json"
    lh._write_record(
        record, {"cleanup_complete": False, "record_directory_owned": owned}
    )
    return record


def test_watchdog_removes_a_run_directory_the_run_created(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    record = _watchdog_record(tmp_path, owned=True)
    monkeypatch.setattr(lh, "_cleanup_record", lambda record: None)
    lh._watchdog_main(str(record), 999999)
    assert not record.parent.exists()


def test_watchdog_keeps_the_run_directory_when_cleanup_fails(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    record = _watchdog_record(tmp_path, owned=True)

    def fail(record: dict[str, Any]) -> None:
        raise RuntimeError("broker would not stop")

    monkeypatch.setattr(lh, "_cleanup_record", fail)
    lh._watchdog_main(str(record), 999999)
    assert json.loads(record.read_text())["cleanup_complete"] is False


def test_watchdog_keeps_a_configured_record(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    record = _watchdog_record(tmp_path, owned=False)
    monkeypatch.setattr(lh, "_cleanup_record", lambda record: None)
    lh._watchdog_main(str(record), 999999)
    assert json.loads(record.read_text())["cleanup_complete"] is True


def test_cleanup_existing_leaves_earlier_and_foreign_resources(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Startup refuses an account that already holds engine resources, so these
    # shapes should not occur; deleting them would destroy someone else's data,
    # which is why the rule is pinned anyway.
    def stream(*consumers: str) -> dict[str, Any]:
        return {
            "config": {},
            "state": {},
            "consumers": {name: {} for name in consumers},
            "messages": [],
        }

    before = {
        "streams": {
            "A": stream("keep", "workflow-consumer-7"),
            "WORKFLOW": stream(),
        }
    }
    after = {
        "streams": {
            "A": stream("keep", "workflow-consumer-7", "someone-else"),
            "WORKFLOW": stream(),
        }
    }
    deleted: list[tuple[str, ...]] = []
    monkeypatch.setattr(
        lh, "_snapshot_with_credentials", lambda url, credentials: after
    )
    monkeypatch.setattr(
        lh,
        "_delete_consumer",
        lambda url, credentials, stream, consumer: deleted.append((stream, consumer)),
    )
    monkeypatch.setattr(
        lh, "_delete_stream", lambda url, credentials, name: deleted.append((name,))
    )
    harness = lh.LiveHarness(run_id=f"earlier-{secrets.token_hex(4)}")
    harness._nats_url = "nats://127.0.0.1:4222"
    harness._before = before
    with pytest.raises(lh.LiveIsolationError):
        harness._cleanup_existing()
    assert deleted == []
