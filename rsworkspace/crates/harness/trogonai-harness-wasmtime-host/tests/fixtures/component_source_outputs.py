"""Run the real provenance producer against an isolated source census fixture."""

import os
from pathlib import Path
import subprocess
import sys

task, root, named = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), sys.argv[3]
assert root.is_dir() and (root / named).is_file()
# The task runs in `$GITHUB_WORKSPACE/rsworkspace`, so the checkout is the
# workspace's parent and the task sits under its `.config`.
checkout = root.parent
copied_task = checkout / ".config/mise/tasks/harness/component-provenance"
copied_task.parent.mkdir(parents=True, exist_ok=True)
copied_task.write_bytes(task.read_bytes())
tools = root / ".provenance-fixture-tools"
tools.mkdir(exist_ok=True)
scripts = {
    "mise": (
        '#!/bin/sh\ncase "$1" in\n'
        '  current) printf "0.0.0-fixture\\n" ;;\n'
        '  which) printf "%s/wasm-tools\\n" "$(dirname "$0")" ;;\n'
        '  *) exit 2 ;;\nesac\n'
    ),
    "wasm-tools": '#!/bin/sh\n[ "$1" = --version ] || exit 2\nprintf "fixture-wasm-tools\\n"\n',
    "rustc": '#!/bin/sh\n[ "$1" = --version ] || exit 2\nprintf "fixture-rustc\\n"\n',
    "git": (
        '#!/bin/sh\ncase "$1" in\n'
        '  rev-parse) printf "0000000000000000000000000000000000000000\\n" ;;\n'
        '  diff|ls-files) exit 0 ;;\n'
        '  *) exit 2 ;;\nesac\n'
    ),
}
for name, source in scripts.items():
    path = tools / name
    path.write_text(source)
    path.chmod(0o755)
env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ["PATH"], GITHUB_WORKSPACE=str(checkout))
for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
    env.pop(key, None)
result = subprocess.run(
    ["bash", str(copied_task), "--output-directory", ".", named],
    cwd=root, env=env, capture_output=True,
)
sys.stdout.buffer.write(result.stdout)
sys.stderr.buffer.write(result.stderr)
raise SystemExit(result.returncode)
