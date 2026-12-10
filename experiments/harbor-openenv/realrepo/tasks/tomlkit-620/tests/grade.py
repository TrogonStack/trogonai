"""Grade a real-repo bug fix the way the original rig did (SWE-bench style).

Usage: ``grade.py <tests dir> <agent workspace> <base tree> <verifier log dir>``.

Runs in a fresh verifier container. The agent's workspace arrives as an
artifact; the base tree is the image's untouched copy of the pre-fix repo.
The grader copies into the base tree only the agent's changes to the repo's
own packages, skipping test directories, ``conftest.py`` and ``.pth`` files,
so nothing else the agent wrote runs with the tests. It then writes the fix's
test files from ``hidden.patch``, runs pytest with networking already cut off
by the task, and passes only when every ``fail_to_pass`` and every
``pass_to_pass`` test passes. Writes the reward to ``reward.txt`` and the
per-test detail, including any agent changes it ignored, to ``grade.json``.
"""

from __future__ import annotations

import filecmp
import json
import os
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

PYTEST_TIMEOUT_SEC = 900
# Never part of a fix, and able to change what pytest reports.
SKIPPED_DIRS = {"tests", "test", "testing"}
SKIPPED_NAMES = {"conftest.py"}
SKIPPED_SUFFIXES = {".pth"}
# The workspace artifact's exclude list in task.toml, so absent there by design.
UNCOPIED = {
    ".git",
    "__pycache__",
    ".pytest_cache",
    ".venv",
    ".tox",
    ".mypy_cache",
    ".ruff_cache",
    "node_modules",
}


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


def run_pytest(config: dict, tree: Path, logs: Path) -> int | str:
    env = dict(
        os.environ,
        PYTHONDONTWRITEBYTECODE="1",
        PYTHONPATH=str(tree / config["srcdir"]),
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
                cwd=tree,
                env=env,
                stdout=log,
                stderr=subprocess.STDOUT,
                timeout=PYTEST_TIMEOUT_SEC,
            ).returncode
        except subprocess.TimeoutExpired:
            return "timeout"


def files(root: Path) -> set[Path]:
    """Relative paths of the regular files under ``root``, outside UNCOPIED."""
    found = set()
    for directory, dirs, names in os.walk(root):
        dirs[:] = [d for d in dirs if d not in UNCOPIED]
        for name in names:
            path = Path(directory, name)
            if path.is_file() and not path.is_symlink():
                found.add(path.relative_to(root))
    return found


def gradable(path: Path, base: Path, srcdir: str) -> bool:
    """Whether a change to ``path`` belongs to the repo's own packages.

    The path must sit inside a top-level package the base tree already has
    (under ``srcdir`` when the repo uses one), so an agent cannot add a
    package, a root module or a config file that pytest would pick up.
    """
    prefix = Path(srcdir).parts
    parts = path.parts
    if parts[: len(prefix)] != prefix or len(parts) < len(prefix) + 2:
        return False
    package = base.joinpath(*parts[: len(prefix) + 1])
    return (
        (package / "__init__.py").is_file()
        and not SKIPPED_DIRS.intersection(parts)
        and path.name not in SKIPPED_NAMES
        and path.suffix not in SKIPPED_SUFFIXES
    )


def adopt_changes(agent: Path, base: Path, srcdir: str) -> dict[str, list[str]]:
    """Copy the agent's gradable changes from ``agent`` into ``base``."""
    adopted, ignored = [], []
    agent_files, base_files = files(agent), files(base)
    changed = [
        path
        for path in sorted(agent_files | base_files)
        if path not in agent_files
        or path not in base_files
        or not filecmp.cmp(agent / path, base / path, shallow=False)
    ]
    # Decide before writing: removing a package's __init__.py must not turn
    # the rest of that package's changes into ignored ones.
    keep = {path for path in changed if gradable(path, base, srcdir)}
    for path in changed:
        if path not in keep:
            ignored.append(str(path))
            continue
        if path in agent_files:
            (base / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(agent / path, base / path)
        else:
            (base / path).unlink()
        adopted.append(str(path))
    return {"adopted": adopted, "ignored": ignored}


def write_hidden_tests(patch: Path, tree: Path, logs: Path) -> None:
    """Apply ``patch`` to its recorded pre-image and write the result out.

    The pre-image comes from the blob ids in the patch, which the base commit
    put in the base tree's object store.
    """
    env = dict(os.environ, GIT_INDEX_FILE=str(logs / "hidden.index"))

    def git(*args: str) -> None:
        subprocess.run(["git", *args], check=True, cwd=tree, env=env)

    git("apply", f"--build-fake-ancestor={env['GIT_INDEX_FILE']}", str(patch))
    git("apply", "--cached", str(patch))
    git("checkout-index", "--all", "--force")


def main(tests_dir: Path, agent: Path, base: Path, logs: Path) -> None:
    config = json.loads((tests_dir / "config.json").read_text())
    changes = adopt_changes(agent, base, config["srcdir"])
    write_hidden_tests(tests_dir / "hidden.patch", base, logs)
    rc = run_pytest(config, base, logs)
    result = score(config, outcomes(logs / "junit.xml")) | {"pytest_exit": rc} | changes
    (logs / "grade.json").write_text(json.dumps(result, indent=1) + "\n")
    (logs / "reward.txt").write_text("1\n" if result["pass"] else "0\n")
    print(
        f"pass={result['pass']} fail_to_pass={result['fail_to_pass']} "
        f"pass_to_pass_broken={len(result['pass_to_pass_broken'])} pytest_exit={rc} "
        f"adopted={len(changes['adopted'])} ignored={len(changes['ignored'])}"
    )


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:5]))
