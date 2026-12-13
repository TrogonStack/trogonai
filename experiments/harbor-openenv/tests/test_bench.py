"""bench.py's run settings: what a resume may change and what the native agent
is told. No network and no model."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import pytest
from openenv.harbor import seams

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
sys.path.insert(0, str(REALREPO))

import bench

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
        bench.native_limits()
        kwargs = seams.SEAMS[bench.NATIVE].kwargs("http://x", "s", "m")
        assert kwargs["max_duration_seconds"] == bench.AGENT_TIMEOUT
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
