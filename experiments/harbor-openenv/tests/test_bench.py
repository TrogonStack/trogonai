"""bench.py's run settings: what a resume may change and what the native agent
is told. No network and no model."""

from __future__ import annotations

import json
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
    "agent_timeout_seconds": 2400.0,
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
        {"agent_timeout_seconds": 60.0},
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
