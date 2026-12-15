"""Write the real-repo bug-fix suite as Harbor tasks.

Each source task directory holds what the original benchmark rig used:

- ``meta.json``: upstream repo, PR, issue, base and merge commits, the
  pytest arguments, the source directory to put on ``PYTHONPATH``, and the
  ``fail_to_pass`` / ``pass_to_pass`` test ids recorded by running the
  hidden tests against the base tree and against the base tree plus the fix.
- ``prompt.txt``: the issue text the agent receives.
- ``hidden/``: the fix's test files at the merge commit.
- ``fix/``: the fix's non-test files at the merge commit.

Each task stores ``hidden/`` and ``fix/`` as patches against the base commit
(``tests/hidden.patch`` and ``solution/fix.patch``), so this fetches every
base commit from GitHub.

Usage: ``python realrepo/generate.py <source dir> [<out dir>]``. The output
defaults to ``realrepo/tasks`` beside this script and is rewritten in full.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
TEMPLATE = HERE / "template"

# Every agent failed these because the hidden test checks a detail the issue
# never states, so they measure guessing rather than fixing.
EXCLUDED = {
    "more-itertools-1383": "hidden test expects a deque back; the issue does not say so",
    "networkx-8813": "hidden test also fixes the subgraph and monomorphism mapping direction; the issue limits itself to full-graph isomorphism",
    "networkx-8855": "the fix deprecates the module and the test expects the warning; the issue asks for lazy loading",
    "networkx-8936": "hidden test matches an exact error message the issue never gives",
    "sqlglot-8544": "hidden test needs a new exp.WeightString class and a four-argument form the issue never names",
    "sqlglot-8642": "hidden test checks the annotator's visited ids after positional and alias rewrites, not the pseudocolumn case the issue describes",
    "sqlglot-9222": "hidden test pins 'now' round-trips and a DuckDB UTC form the issue never states, and reverses a case the issue calls fine",
    "sqlglot-9287": "hidden test wants JULIANDAY(a, 'start of day'); the issue suggests JULIANDAY(DATE(a)), which the agents wrote",
    "sqlglot-9330": "hidden test parenthesizes chained comparisons; the issue never mentions them",
    "sqlglot-9446": "hidden test names an unnamed field in a partly named struct 'col1'; the issue never covers mixed structs",
    "tomlkit-552": "hidden test expects the opposite order for tables in arrays from the one the issue asks for",
    "tomlkit-610": "hidden test requires ValueError on whitespace and malformed strings the issue never mentions",
}

# What grade.py reads from tests/config.json.
CONFIG_KEYS = (
    "repo",
    "pr",
    "issue",
    "base",
    "merge",
    "srcdir",
    "pytest",
    "fail_to_pass",
    "pass_to_pass",
)

# Template files whose @NAME@ placeholders are filled per task.
FILLED = ("task.toml", "environment/Dockerfile")


def task_id(source: Path) -> str:
    return source.name.removeprefix("rr-")


def git(repo: Path, *args: str, index: Path | None = None) -> str:
    env = dict(os.environ, GIT_INDEX_FILE=str(index)) if index else None
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
        text=True,
        env=env,
    ).stdout


def fetch(clones: Path, repo: str, sha: str) -> Path:
    clone = clones / repo.replace("/", "__")
    if not clone.is_dir():
        clone.mkdir(parents=True)
        git(clone, "init", "-q")
    git(clone, "fetch", "-q", "--depth", "1", f"https://github.com/{repo}", sha)
    return clone


def diff_against(clone: Path, base: str, files: Path) -> str:
    """Return the patch that turns ``base`` into ``base`` plus ``files``.

    ``--full-index`` keeps whole blob ids so ``grade.py`` can rebuild the
    pre-image from the workspace's object store.
    """
    index = clone / "patch.index"
    git(clone, "read-tree", base, index=index)
    # Staging the files over the base keeps the base's file modes.
    git(
        clone,
        "-c",
        "core.fileMode=false",
        f"--work-tree={files}",
        "add",
        "--force",
        "--ignore-removal",
        ".",
        index=index,
    )
    patch = git(
        clone, "diff", "--cached", "--full-index", "--binary", base, index=index
    )
    index.unlink()
    if not patch:
        raise SystemExit(f"{files} matches {base}; nothing to patch")
    return patch


def write_task(source: Path, dst: Path, clones: Path) -> None:
    meta = json.loads((source / "meta.json").read_text())
    values = {
        "TID": dst.name,
        "REPO": meta["repo"],
        "PROJECT": meta["repo"].split("/")[1],
        "ISSUE": str(meta["issue"]),
        "PR": str(meta["pr"]),
        "BASE": meta["base"],
    }
    shutil.copytree(TEMPLATE, dst, ignore=shutil.ignore_patterns("__pycache__"))
    for name in FILLED:
        path = dst / name
        text = path.read_text()
        for key, value in values.items():
            text = text.replace(f"@{key}@", value)
        path.write_text(text)

    (dst / "instruction.md").write_text((source / "prompt.txt").read_text())
    config = {key: meta[key] for key in CONFIG_KEYS}
    (dst / "tests" / "config.json").write_text(json.dumps(config, indent=1) + "\n")
    clone = fetch(clones, meta["repo"], meta["base"])
    for files, patch in (
        ("hidden", "tests/hidden.patch"),
        ("fix", "solution/fix.patch"),
    ):
        (dst / patch).write_text(diff_against(clone, meta["base"], source / files))


def main(argv: list[str]) -> int:
    if len(argv) not in (2, 3):
        print(__doc__, file=sys.stderr)
        return 2
    sources = sorted(p for p in Path(argv[1]).iterdir() if (p / "meta.json").is_file())
    out = Path(argv[2]) if len(argv) == 3 else HERE / "tasks"
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    with tempfile.TemporaryDirectory() as clones:
        for source in sources:
            tid = task_id(source)
            if tid in EXCLUDED:
                print(f"skip {tid}: {EXCLUDED[tid]}")
                continue
            write_task(source, out / tid, Path(clones))
            print(f"wrote {tid}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
