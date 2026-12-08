"""Write the real-repo bug-fix suite as Harbor tasks.

Each source task directory holds what the original benchmark rig used:

- ``meta.json``: upstream repo, PR, issue, base and merge commits, the
  pytest arguments, the source directory to put on ``PYTHONPATH``, and the
  ``fail_to_pass`` / ``pass_to_pass`` test ids recorded by running the
  hidden tests against the base tree and against the base tree plus the fix.
- ``prompt.txt``: the issue text the agent receives.
- ``hidden/``: the fix's test files at the merge commit.
- ``fix/``: the fix's non-test files at the merge commit.

Usage: ``python realrepo/generate.py <source dir> [<out dir>]``. The output
defaults to ``realrepo/tasks`` beside this script and is rewritten in full.
"""

from __future__ import annotations

import json
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
TEMPLATE = HERE / "template"

# Both tasks fail in every arm because the hidden test checks a detail the
# issue never states, so they measure guessing rather than fixing.
EXCLUDED = {
    "more-itertools-1383": "hidden test expects a deque back; the issue does not say so",
    "networkx-8936": "hidden test matches an exact error message the issue never gives",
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


def write_task(source: Path, dst: Path) -> None:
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
    shutil.copytree(source / "hidden", dst / "tests" / "hidden")
    shutil.copytree(source / "fix", dst / "solution" / "fix")


def main(argv: list[str]) -> int:
    if len(argv) not in (2, 3):
        print(__doc__, file=sys.stderr)
        return 2
    sources = sorted(p for p in Path(argv[1]).iterdir() if (p / "meta.json").is_file())
    out = Path(argv[2]) if len(argv) == 3 else HERE / "tasks"
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    for source in sources:
        tid = task_id(source)
        if tid in EXCLUDED:
            print(f"skip {tid}: {EXCLUDED[tid]}")
            continue
        write_task(source, out / tid)
        print(f"wrote {tid}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
