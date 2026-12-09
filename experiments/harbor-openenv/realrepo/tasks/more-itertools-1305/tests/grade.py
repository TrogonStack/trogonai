"""Grade a real-repo bug fix the way the original rig did (SWE-bench style).

Usage: ``grade.py <tests dir> <workspace> <verifier log dir>``.

Writes the fix's test files into the workspace from ``hidden.patch``,
replacing any edits the agent made to them, runs pytest on them
with networking already cut off by the task, and passes only when every
``fail_to_pass`` and every ``pass_to_pass`` test passes. Writes the reward
to ``reward.txt`` and the per-test detail to ``grade.json``.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

PYTEST_TIMEOUT_SEC = 900


def outcomes(junit_xml: Path) -> dict[str, str]:
    """Map ``classname::name`` to passed, failed or skipped."""
    if not junit_xml.is_file():
        return {}
    result = {}
    for case in ET.parse(junit_xml).iter("testcase"):
        state = "passed"
        for child in case:
            if child.tag in ("failure", "error"):
                state = "failed"
            elif child.tag == "skipped":
                state = "skipped"
        result[f"{case.get('classname')}::{case.get('name')}"] = state
    return result


def score(config: dict, tests: dict[str, str]) -> dict:
    f2p = config["fail_to_pass"]
    f2p_failed = [t for t in f2p if tests.get(t) != "passed"]
    p2p_broken = [t for t in config["pass_to_pass"] if tests.get(t) != "passed"]
    return {
        "pass": not f2p_failed and not p2p_broken,
        "fail_to_pass": f"{len(f2p) - len(f2p_failed)}/{len(f2p)}",
        "fail_to_pass_failed": f2p_failed,
        "pass_to_pass_broken": p2p_broken,
    }


def run_pytest(config: dict, workspace: Path, logs: Path) -> int | str:
    env = dict(
        os.environ,
        PYTHONDONTWRITEBYTECODE="1",
        PYTHONPATH=str(workspace / config["srcdir"]),
    )
    command = [
        sys.executable,
        "-m",
        "pytest",
        "-p",
        "no:cacheprovider",
        "-q",
        f"--junitxml={logs / 'junit.xml'}",
        "-o",
        "addopts=",
        *config["pytest"],
    ]
    with open(logs / "pytest.log", "w") as log:
        try:
            return subprocess.run(
                command,
                check=False,
                cwd=workspace,
                env=env,
                stdout=log,
                stderr=subprocess.STDOUT,
                timeout=PYTEST_TIMEOUT_SEC,
            ).returncode
        except subprocess.TimeoutExpired:
            return "timeout"


def write_hidden_tests(patch: Path, workspace: Path, logs: Path) -> None:
    """Apply ``patch`` to its recorded pre-image and write the result out.

    The pre-image comes from the blob ids in the patch, which the base commit
    put in the workspace's object store, so the agent's edits to those files
    and to the git history do not change what is graded.
    """
    env = dict(os.environ, GIT_INDEX_FILE=str(logs / "hidden.index"))

    def git(*args: str) -> None:
        subprocess.run(["git", *args], check=True, cwd=workspace, env=env)

    git("apply", f"--build-fake-ancestor={env['GIT_INDEX_FILE']}", str(patch))
    git("apply", "--cached", str(patch))
    git("checkout-index", "--all", "--force")


def main(tests_dir: Path, workspace: Path, logs: Path) -> None:
    config = json.loads((tests_dir / "config.json").read_text())
    write_hidden_tests(tests_dir / "hidden.patch", workspace, logs)
    rc = run_pytest(config, workspace, logs)
    result = score(config, outcomes(logs / "junit.xml")) | {"pytest_exit": rc}
    (logs / "grade.json").write_text(json.dumps(result, indent=1) + "\n")
    (logs / "reward.txt").write_text("1\n" if result["pass"] else "0\n")
    print(
        f"pass={result['pass']} fail_to_pass={result['fail_to_pass']} "
        f"pass_to_pass_broken={len(result['pass_to_pass_broken'])} pytest_exit={rc}"
    )


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]))
