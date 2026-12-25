"""bench.py's run settings: what a resume may change and what the native agent
is told. No network and no model."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest
from openenv.harbor import seams

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
sys.path.insert(0, str(REALREPO))

import bench

from trogonai_harbor.seam import SCRIPTS_SEAM_NAME

SAVED = {
    "suite": "realrepo",
    "tasks": [],
    "selected": ["a"],
    "agent_timeout_seconds": 2400,
    "cpu_limit_enforced": False,
}


def test_a_resume_with_the_same_settings_keeps_the_run_and_adds_tasks(
    tmp_path: Path,
) -> None:
    path = tmp_path / "suite.json"
    bench.write_settings(path, SAVED)
    bench.write_settings(path, {**SAVED, "selected": ["b"]})
    assert json.loads(path.read_text())["selected"] == ["a", "b"]


def test_a_resume_with_another_budget_or_suite_is_refused(tmp_path: Path) -> None:
    path = tmp_path / "suite.json"
    bench.write_settings(path, SAVED)
    for change in (
        {"agent_timeout_seconds": 60},
        {"cpu_limit_enforced": True},
        {"suite": "other"},
    ):
        with pytest.raises(SystemExit, match="new --out"):
            bench.write_settings(path, {**SAVED, **change})
    assert json.loads(path.read_text()) == SAVED


def test_the_native_agent_gets_the_configured_timeout() -> None:
    previous = dict(seams.SEAMS)
    try:
        bench.native_limits(123)
        kwargs = seams.SEAMS[bench.NATIVE].kwargs("http://x", "s", "m")
        assert kwargs["max_duration_seconds"] == 123
        assert kwargs["context_window"] == bench.NATIVE_LIMITS["context_window"]
        assert "keep_sessions" not in kwargs
        bench.native_limits()
        kwargs = seams.SEAMS[bench.NATIVE].kwargs("http://x", "s", "m")
        assert kwargs["max_duration_seconds"] == bench.AGENT_TIMEOUT
    finally:
        seams.SEAMS.clear()
        seams.SEAMS.update(previous)


def test_the_native_agent_can_opt_into_keeping_sessions() -> None:
    previous = dict(seams.SEAMS)
    try:
        bench.native_limits(123, keep_sessions=True)
        kwargs = seams.SEAMS[bench.NATIVE].kwargs("http://x", "s", "m")
        assert kwargs["keep_sessions"] is True
        assert kwargs["max_duration_seconds"] == 123
    finally:
        seams.SEAMS.clear()
        seams.SEAMS.update(previous)


def test_the_arms_of_a_task_take_turns_going_first() -> None:
    tasks = [Path("t1"), Path("t2")]
    jobs = bench.schedule(tasks, ["a", "b"], attempts=2)
    assert [(harness, task.name, attempt) for harness, task, attempt in jobs] == [
        ("a", "t1", 1),
        ("b", "t1", 1),
        ("b", "t2", 1),
        ("a", "t2", 1),
        ("b", "t1", 2),
        ("a", "t1", 2),
        ("a", "t2", 2),
        ("b", "t2", 2),
    ]


def test_only_the_scripts_arm_offers_scripts() -> None:
    previous = dict(seams.SEAMS)
    try:
        bench.native_limits(123, keep_sessions=True)
        plain = seams.SEAMS[bench.NATIVE].kwargs("http://x", "s", "m")
        scripts = seams.SEAMS[SCRIPTS_SEAM_NAME].kwargs("http://x", "s", "m")
        assert "script_engine" not in plain
        assert scripts == plain | {"script_engine": "djs"}, (
            "the arms differ in nothing else"
        )
    finally:
        seams.SEAMS.clear()
        seams.SEAMS.update(previous)


TRIAL = "click-3769-a1-click-3769-0123abcd__env"


def network(name: str, *subnets: str, project: str | None = None) -> dict:
    labels = {"com.docker.compose.project": project} if project else {}
    return {
        "Name": name,
        "Labels": labels,
        "IPAM": {"Config": [{"Subnet": s, "Gateway": "x"} for s in subnets]},
    }


def fake_docker(networks: list[dict]):
    """A ``subprocess.run`` stand-in answering ``docker network ls`` and
    ``docker network inspect`` from ``networks``."""
    calls = []

    def run(argv, **kwargs):
        calls.append(argv)
        if argv[:3] == ["docker", "network", "ls"]:
            out = "\n".join(n["Name"] for n in networks) + "\n"
        else:
            assert argv[:3] == ["docker", "network", "inspect"]
            out = json.dumps([n for n in networks if n["Name"] in argv[3:]])
        return subprocess.CompletedProcess(argv, 0, stdout=out, stderr="")

    return run, calls


def test_a_host_ip_inside_a_docker_subnet_is_refused_before_any_trial() -> None:
    nets = [
        network("bridge", "172.17.0.0/16"),
        network("lan-clash", "192.168.0.0/20", "fd00::/64"),
    ]
    run, calls = fake_docker(nets)
    with pytest.raises(SystemExit, match=r"lan-clash \(192\.168\.0\.0/20\)"):
        bench.check_host_ip("192.168.1.20", bench.docker_networks(run))
    assert calls[1][:3] == ["docker", "network", "inspect"]


def test_a_host_ip_outside_every_docker_subnet_passes(capsys) -> None:
    run, _ = fake_docker(
        [network("bridge", "172.17.0.0/16", "fd00::/64"), network("none")]
    )
    bench.check_host_ip("100.64.0.7", bench.docker_networks(run))
    assert capsys.readouterr().err == ""


def test_no_networks_skips_inspect() -> None:
    run, calls = fake_docker([])
    assert bench.docker_networks(run) == []
    assert len(calls) == 1


def test_leaked_trial_networks_are_listed(capsys) -> None:
    nets = [
        network(f"{TRIAL}_default", "192.168.16.0/20", project=TRIAL),
        network("other_default", "172.18.0.0/16", project="other"),
    ]
    bench.check_host_ip("10.0.0.5", nets)
    err = capsys.readouterr().err
    assert f"docker network rm {TRIAL}_default" in err
    assert "other_default" not in err
    with pytest.raises(SystemExit, match=f"network rm {TRIAL}_default"):
        bench.check_host_ip("192.168.17.1", nets)


def test_a_host_ip_that_is_not_an_address_is_refused() -> None:
    with pytest.raises(SystemExit, match="not an IP address"):
        bench.check_host_ip("host.example", [])


def test_a_docker_failure_is_a_clear_exit() -> None:
    def run(argv, **kwargs):
        raise FileNotFoundError("docker")

    with pytest.raises(SystemExit, match="docker network ls"):
        bench.docker_networks(run)


def test_a_docker_error_keeps_its_diagnostic() -> None:
    def run(argv, **kwargs):
        raise subprocess.CalledProcessError(
            1, argv, stderr="Cannot connect to the Docker daemon\n"
        )

    with pytest.raises(SystemExit, match="Cannot connect to the Docker daemon"):
        bench.docker_networks(run)


def test_only_harbor_trial_projects_count_as_leaked() -> None:
    bare = "click-3769-a1-click-3769-0123abcd"
    nets = [
        network("a", project=f"{bare}__env"),
        network("b", project=f"{bare}__verifier__tests"),
        network("c", project=bare),
        network("d", project="myapp"),
    ]
    assert bench.leaked_networks(nets) == ["a", "b"]


class _Upstream:
    """A provider that answers every chat call with one fixed error."""

    def __init__(self, status: int, retry_after: str | None) -> None:
        import http.server
        import threading

        upstream = self
        self.calls = 0

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self) -> None:
                self.rfile.read(int(self.headers.get("content-length") or 0))
                upstream.calls += 1
                body = json.dumps({"error": {"message": "busy"}}).encode()
                self.send_response(status)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(body)))
                if retry_after is not None:
                    self.send_header("retry-after", retry_after)
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_: object) -> None:
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/v1"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def _ask_through_capture(
    monkeypatch: pytest.MonkeyPatch,
    status: int,
    retry_after: str | None,
    stream: bool = False,
) -> tuple[Any, int]:
    """One agent chat call through the bench's capture app; the reply and how
    many times the proxy called the provider."""
    import asyncio

    import httpx
    from openenv.core.harness.capture import CaptureServer
    from openenv.core.harness.capture.upstream import InferenceClient

    # The bench patches the client class for its process; undo it per test.
    for name in ("_RETRY_STATUSES", "_raise_for_status"):
        monkeypatch.setattr(InferenceClient, name, getattr(InferenceClient, name))
    monkeypatch.setattr(InferenceClient, "_bench_passes_429", False, raising=False)

    upstream = _Upstream(status, retry_after)
    try:
        capture = CaptureServer(
            llm_url=upstream.url,
            model="m",
            api_key="upstream-key",
            capture_level="text",
            admin_key="admin",
        )
        app = bench.pass_rate_limits_through(capture.app)

        async def ask() -> httpx.Response:
            transport = httpx.ASGITransport(app=app)
            async with httpx.AsyncClient(
                transport=transport, base_url="http://capture"
            ) as client:
                session = await client.post(
                    "/sessions", json={}, headers={"authorization": "Bearer admin"}
                )
                session.raise_for_status()
                return await client.post(
                    "/v1/chat/completions",
                    json={
                        "model": "m",
                        "stream": stream,
                        "messages": [{"role": "user", "content": "hi"}],
                    },
                    headers={"authorization": f"Bearer {session.json()['session_id']}"},
                    timeout=30,
                )

        return asyncio.run(ask()), upstream.calls
    finally:
        upstream.close()


def test_a_provider_429_reaches_the_agent_as_429_with_its_retry_after(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    reply, calls = _ask_through_capture(monkeypatch, 429, "7")
    assert reply.status_code == 429
    assert reply.headers["retry-after"] == "7"
    assert calls == 1, "the proxy must leave the 429 backoff to the agent"


def test_a_streaming_call_gets_the_429_too(monkeypatch: pytest.MonkeyPatch) -> None:
    reply, calls = _ask_through_capture(monkeypatch, 429, "7", stream=True)
    assert reply.status_code == 429
    assert reply.headers["retry-after"] == "7"
    assert calls == 1


def test_a_provider_429_without_retry_after_is_still_a_429(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    reply, calls = _ask_through_capture(monkeypatch, 429, None)
    assert reply.status_code == 429
    assert "retry-after" not in reply.headers
    assert calls == 1


def test_other_transient_provider_errors_keep_the_proxy_retries(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    reply, calls = _ask_through_capture(monkeypatch, 503, "0")
    assert reply.status_code == 502
    assert "retry-after" not in reply.headers
    assert calls == 3
