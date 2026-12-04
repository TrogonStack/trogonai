"""Single-file rustfmt receipt experiment. Run inside the acceptance workspace only."""

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path


# The driver pins a concrete toolchain binary and supplies a private receipt
# copied from the tool result of this session's successful initial check.
workspace = Path.cwd()
profile = workspace.parent


def observe(mode):
    try:
        source = (workspace / "sample.rs").read_bytes()
        config = (workspace / "rustfmt.toml").read_bytes()
        if not re.fullmatch(rb"max_width = [1-9][0-9]{0,2}\n", config):
            return {"result": "unknown", "reason": "unsupported config"}
        checker = Path((profile / "formatter-path").read_text().strip())
        if not os.access(checker, os.X_OK) or not checker.is_file():
            return {"result": "unknown", "reason": "input unavailable", "input": "formatter"}
        facts = {} if mode == "check" else {
            name: hashlib.sha256(content).hexdigest()
            for name, content in (("source", source), ("config", config),
                                  ("formatter", checker.read_bytes()))
        }
    except OSError:
        return {"result": "unknown", "reason": "input unavailable"}

    prior = None
    if mode in ("resume", "validate"):
        try:
            prior = json.loads((profile / "format-receipt.json").read_bytes())
        except (OSError, ValueError, UnicodeError):
            pass
        if prior == facts:
            return {"result": "pass", "reason": "matched prior pass"}
        if mode == "validate":
            return {"result": "no_match", "reason": "prior pass does not cover this snapshot"}

    # Check exactly the bytes measured above, even if the originals change
    # mid-run. An isolated directory also excludes ambient formatter config.
    with tempfile.TemporaryDirectory() as tmp:
        config_path = Path(tmp) / "rustfmt.toml"
        config_path.write_bytes(config)
        # rustfmt --check on stdin can print a diff and still exit zero.
        snapshot = Path(tmp) / "sample.rs"
        snapshot.write_bytes(source)
        try:
            checked = subprocess.run(
                [checker, "--edition", "2021", "--check", "--config-path", config_path, snapshot],
                stdin=subprocess.DEVNULL, cwd=tmp, env={}, capture_output=True, timeout=10,
                check=False,
            )
        except (OSError, subprocess.TimeoutExpired):
            return {"result": "unknown", "reason": "formatter unavailable"}
    result = "pass" if checked.returncode == 0 else "failed"
    answer = {"result": result, "reason": "ran formatter"}
    if mode == "resume" and isinstance(prior, dict):
        answer["changed"] = sorted(key for key in facts if prior.get(key) != facts[key])
    if mode == "record" and result == "pass":
        answer["receipt"] = facts
    return answer


if __name__ == "__main__":
    mode, = sys.argv[1:]
    if mode not in ("record", "resume", "check", "validate"):
        raise SystemExit("expected record, resume, check or validate")
    print("FORMAT_OBSERVATION=" + json.dumps(observe(mode), separators=(",", ":")))
