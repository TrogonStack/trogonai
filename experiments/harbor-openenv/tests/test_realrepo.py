from __future__ import annotations

import importlib.util
import json
import os
import re
from pathlib import Path

import pytest
from harbor.models.task.task import Task

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
TEMPLATE = REALREPO / "template"
TASKS = sorted(p for p in (REALREPO / "tasks").iterdir() if p.is_dir())

SHARED = {
    name: (TEMPLATE / name).read_text()
    for name in ("tests/test.sh", "tests/grade.py", "solution/solve.sh")
}


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


grade = load("realrepo_grade", TEMPLATE / "tests" / "grade.py")
generate = load("realrepo_generate", REALREPO / "generate.py")


def test_suite_has_the_sixteen_clean_tasks() -> None:
    assert len(TASKS) == 16
    assert {p.name for p in TASKS}.isdisjoint(generate.EXCLUDED)


@pytest.mark.parametrize("task_dir", TASKS, ids=lambda p: p.name)
def test_task_loads_and_is_wired_to_its_upstream_base(task_dir: Path) -> None:
    task = Task(task_dir)
    assert task.config.verifier.network_mode.value == "no-network"
    assert task.config.agent.network_mode.value == "no-network"

    tests = json.loads((task_dir / "tests" / "config.json").read_text())
    assert tests["fail_to_pass"], (
        "a task with nothing to fix grades every run as a pass"
    )
    assert (
        f"https://github.com/{tests['repo']} {tests['base']}"
        in (task_dir / "environment" / "Dockerfile").read_text()
    )
    # Some fixes change only a fixture the existing test file reads.
    hidden = (task_dir / "tests" / "hidden.patch").read_text()
    assert hidden.startswith("diff --git a/")
    fix = (task_dir / "solution" / "fix.patch").read_text()
    assert re.search(r"^diff --git a/\S+\.py ", fix, re.MULTILINE)

    for name, text in SHARED.items():
        assert (task_dir / name).read_text() == text, (
            f"{name} drifted; rerun generate.py"
        )
    assert os.access(task_dir / "tests" / "test.sh", os.X_OK)
    assert os.access(task_dir / "solution" / "solve.sh", os.X_OK)


JUNIT = """<testsuites><testsuite>
<testcase classname="tests.test_a" name="test_fixed"/>
<testcase classname="tests.test_a" name="test_kept"><failure message="boom"/></testcase>
<testcase classname="tests.test_a" name="test_skipped"><skipped/></testcase>
<testcase classname="tests.test_a" name="test_errored"><error message="setup"/></testcase>
</testsuite></testsuites>"""


def test_outcomes_read_pass_fail_skip_and_error(tmp_path: Path) -> None:
    junit = tmp_path / "junit.xml"
    junit.write_text(JUNIT)
    assert grade.outcomes(junit) == {
        "tests.test_a::test_fixed": "passed",
        "tests.test_a::test_kept": "failed",
        "tests.test_a::test_skipped": "skipped",
        "tests.test_a::test_errored": "failed",
    }
    assert grade.outcomes(tmp_path / "missing.xml") == {}


def test_score_needs_every_fail_to_pass_and_pass_to_pass_test() -> None:
    config = {"fail_to_pass": ["t::fixed"], "pass_to_pass": ["t::kept"]}
    assert grade.score(config, {"t::fixed": "passed", "t::kept": "passed"})["pass"]

    broken = grade.score(config, {"t::fixed": "passed", "t::kept": "failed"})
    assert not broken["pass"]
    assert broken["pass_to_pass_broken"] == ["t::kept"]

    unfixed = grade.score(config, {"t::kept": "passed"})
    assert not unfixed["pass"]
    assert unfixed["fail_to_pass"] == "0/1"

    assert not grade.score(config, {"t::fixed": "skipped", "t::kept": "passed"})["pass"]
