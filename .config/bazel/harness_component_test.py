"""Checks the harness components a guest crate builds.

Every artifact must print as a component, validate with the async features the
host enables, and import nothing from `wasi:filesystem`. `HARNESS_CHECKS` maps an
artifact name to extra rules from the crate's BUILD file:

- `forbid`: regular expressions that must match nothing in the printed WIT.
- `allow_imports`: the only import lines the component may have, as a regex.
- `require`: strings the printed WIT must contain.
"""

import json
import os
import re
import subprocess
import sys
from pathlib import Path


def run(wasm_tools, *arguments):
    completed = subprocess.run([wasm_tools, *arguments], capture_output=True, text=True)
    if completed.returncode != 0:
        sys.exit(f"wasm-tools {' '.join(arguments)} failed:\n{completed.stderr}")
    return completed.stdout


def main():
    wasm_tools = sys.argv[1]
    checks = json.loads(os.environ["HARNESS_CHECKS"])
    failures = []
    for path in sys.argv[2:]:
        name = Path(path).stem
        rules = checks.get(name, {})
        printed = run(wasm_tools, "component", "wit", path)
        run(wasm_tools, "validate", "--features", "cm-async", path)
        if re.search(r"wasi:filesystem", printed):
            failures.append(f"{name} imports wasi:filesystem")
        for pattern in rules.get("forbid", []):
            if re.search(pattern, printed):
                failures.append(f"{name} matches forbidden /{pattern}/")
        allowed = rules.get("allow_imports")
        if allowed:
            unexpected = [
                line for line in printed.splitlines()
                if re.match(r"^\s*import ", line) and not re.match(allowed, line)
            ]
            if unexpected:
                failures.append(f"{name} imports authority beyond its allowance:\n" + "\n".join(unexpected))
        for needle in rules.get("require", []):
            if needle not in printed:
                failures.append(f"{name} is missing {needle}")
    if failures:
        sys.exit("\n".join(failures))
    print(f"{len(sys.argv) - 2} components checked")


if __name__ == "__main__":
    main()
