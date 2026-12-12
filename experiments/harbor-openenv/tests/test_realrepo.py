from __future__ import annotations

import importlib.util
import json
import os
import re
import sys
from pathlib import Path

import pytest
from harbor.models.task.task import Task

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
sys.path.insert(0, str(REALREPO))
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


def test_suite_has_the_fifty_six_clean_tasks() -> None:
    assert len(TASKS) == 56
    assert {p.name for p in TASKS}.isdisjoint(generate.EXCLUDED)


@pytest.mark.parametrize("task_dir", TASKS, ids=lambda p: p.name)
def test_task_loads_and_is_wired_to_its_upstream_base(task_dir: Path) -> None:
    task = Task(task_dir)
    assert task.config.verifier.network_mode.value == "no-network"
    assert task.config.agent.network_mode.value == "no-network"
    assert task.config.verifier.environment_mode.value == "separate"
    [artifact] = task.config.artifacts
    assert artifact.source == "/workspace"
    # The grader skips exactly what the artifact leaves out.
    assert set(artifact.exclude) == grade.UNCOPIED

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
    values = {
        "TID": task_dir.name,
        "REPO": tests["repo"],
        "PROJECT": tests["repo"].split("/")[1],
        "ISSUE": str(tests["issue"]),
        "PR": str(tests["pr"]),
        "BASE": tests["base"],
    }
    for name in generate.FILLED:
        text = (TEMPLATE / name).read_text()
        for key, value in values.items():
            text = text.replace(f"@{key}@", value)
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


def tree(root: Path, files: dict[str, str]) -> Path:
    for name, text in files.items():
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_text(text)
    return root


@pytest.mark.parametrize("srcdir", ["", "src"])
def test_adopt_changes_keeps_only_package_source(tmp_path: Path, srcdir: str) -> None:
    pkg = str(Path(srcdir, "lib"))
    base = tree(
        tmp_path / "base",
        {
            f"{pkg}/__init__.py": "",
            f"{pkg}/core.py": "bug",
            f"{pkg}/old.py": "x",
            f"{pkg}/tests/test_core.py": "t",
            "tests/test_lib.py": "t",
            "setup.py": "s",
            "docs/index.md": "d",
        },
    )
    agent = tree(
        tmp_path / "agent",
        {
            f"{pkg}/__init__.py": "",
            f"{pkg}/core.py": "fixed",
            f"{pkg}/helper.py": "new",
            f"{pkg}/tests/test_core.py": "weakened",
            f"{pkg}/conftest.py": "forge",
            f"{pkg}/hook.pth": "import os",
            "tests/test_lib.py": "weakened",
            "conftest.py": "forge",
            "pytest/__init__.py": "shadow",
            "sitecustomize.py": "forge",
            "setup.py": "changed",
            "docs/index.md": "d",
        },
    )
    changes = grade.adopt_changes(agent, base, srcdir)

    assert changes["adopted"] == sorted(
        [f"{pkg}/core.py", f"{pkg}/helper.py", f"{pkg}/old.py"]
    )
    assert (base / pkg / "core.py").read_text() == "fixed"
    assert (base / pkg / "helper.py").read_text() == "new"
    assert not (base / pkg / "old.py").exists()

    assert set(changes["ignored"]) == {
        f"{pkg}/tests/test_core.py",
        f"{pkg}/conftest.py",
        f"{pkg}/hook.pth",
        "tests/test_lib.py",
        "conftest.py",
        "pytest/__init__.py",
        "sitecustomize.py",
        "setup.py",
    }
    assert (base / pkg / "tests" / "test_core.py").read_text() == "t"
    assert not (base / "conftest.py").exists()
    assert not (base / "pytest").exists()


def test_adopt_changes_decides_before_writing(tmp_path: Path) -> None:
    base = tree(tmp_path / "base", {"lib/__init__.py": "", "lib/core.py": "bug"})
    agent = tree(tmp_path / "agent", {"lib/core.py": "fixed"})

    changes = grade.adopt_changes(agent, base, "")

    assert changes == {"adopted": ["lib/__init__.py", "lib/core.py"], "ignored": []}
    assert (base / "lib" / "core.py").read_text() == "fixed"


summarize = load("realrepo_summarize", REALREPO / "summarize.py")


def rows(harness: str, rewards: dict[str, list[float | None]]) -> list[str]:
    return [
        json.dumps({"harness": harness, "task": task, "reward": reward})
        for task, values in rewards.items()
        for reward in values
    ]


def test_summarize_load_drops_excluded_tasks_and_fails_crashed_trials() -> None:
    excluded = next(iter(generate.EXCLUDED))
    outcomes, dropped = summarize.load(
        rows("a", {"t1": [1.0, None, 0.0], excluded: [1.0]}), set(generate.EXCLUDED)
    )
    assert outcomes == {"a": {"t1": [1.0, 0.0, 0.0]}}
    assert dropped == {excluded: 1}


def test_summarize_pass_rate_interval_stays_within_zero_and_one() -> None:
    tasks = [f"t{i}" for i in range(6)]
    outcomes, _ = summarize.load(
        rows("rare", {t: [1.0 if i == 0 else 0.0] for i, t in enumerate(tasks)}),
        set(),
    )
    assert summarize.arms(outcomes)["rare"].low == 0.0


def test_summarize_pairs_arms_on_shared_tasks() -> None:
    tasks = [f"t{i}" for i in range(6)]
    outcomes, _ = summarize.load(
        rows("always", {t: [1.0, 1.0] for t in tasks})
        + rows("never", {t: [0.0, 0.0] for t in tasks + ["only-never"]})
        + rows(
            "half",
            {t: [1.0, 0.0] if i % 2 else [1.0, 1.0] for i, t in enumerate(tasks)},
        ),
        set(),
    )
    arms = summarize.arms(outcomes)
    assert arms["always"] == (1.0, 0.0, 1.0, 1.0, 6)
    assert arms["never"].tasks == 7

    pairs = summarize.pairs(outcomes)
    assert pairs[("always", "never")] == (1.0, 0.0, 1.0, 1.0, 6)
    # always - half: per-task gaps 0, .5, 0, .5, 0, .5
    gap = pairs[("always", "half")]
    assert gap.mean == pytest.approx(0.25)
    assert gap.se == pytest.approx(0.5 * 0.5477 / 6**0.5, rel=1e-3)
    assert gap.low == pytest.approx(0.25 - 2.571 * gap.se)


def test_summarize_keeps_the_real_repo_exclusions_only_for_that_suite(
    tmp_path: Path,
) -> None:
    excluded = min(summarize.excluded_for(tmp_path))
    assert excluded
    (tmp_path / "run.json").write_text(json.dumps({"commit": "x"}))
    assert excluded in summarize.excluded_for(tmp_path)
    (tmp_path / "run.json").write_text(json.dumps({"dataset": {"ref": "a/b@1"}}))
    assert summarize.excluded_for(tmp_path) == set()
