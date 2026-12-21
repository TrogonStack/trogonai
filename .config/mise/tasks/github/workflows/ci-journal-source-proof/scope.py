#!/usr/bin/env python3

import os
from pathlib import Path
import json
import re
import subprocess


PREFIXES = (
    ".cargo/",
    "projects/.cargo/",
    "rsworkspace/",
    "proto/",
    "projects/scheduler-journal-proof/",
    "projects/scheduler-journal-rust-proof/",
    "projects/scheduler-journal-native-checks/",
    "projects/scheduler-proof/",
    ".config/mise/",
    ".github/workflows/",
)
FILES = {
    ".cargo",
    "projects/.cargo",
    "mise.toml",
    ".mise.toml",
    "mise.lock",
}


def needs_proof(paths):
    return any(path in FILES or path.startswith(PREFIXES) for path in paths)


def has_configuration_symlinks(root):
    extraction = Path(root).absolute() / "projects/scheduler-journal-proof/.evidence"
    home = Path(os.environ["CARGO_HOME"]) if "CARGO_HOME" in os.environ else Path.home() / ".cargo"
    if not home.is_absolute():
        return True
    directories = [Path(root) / "rsworkspace/.cargo", home]
    directories.extend(ancestor / ".cargo" for ancestor in (extraction, *extraction.parents))
    try:
        return any((path.exists() or path.is_symlink()) and path.resolve() != path.absolute()
                   for directory in directories for path in (directory / "config", directory / "config.toml"))
    except (OSError, RuntimeError):
        return True


def selection(event_name, event, root):
    if event_name != "pull_request":
        return True, "full verification event"
    try:
        base = event["pull_request"]["base"]["sha"]
    except (KeyError, TypeError):
        return True, "base revision unavailable"
    if not isinstance(base, str) or not re.fullmatch(r"(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})", base):
        return True, "base revision invalid"
    try:
        available = subprocess.run(
            ["git", "cat-file", "-e", base + "^{commit}"],
            cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
        )
        if available.returncode:
            return True, "base revision not present in checkout"
        changed = subprocess.run(
            ["git", "diff", "--name-only", "--no-renames", "-z", base, "HEAD", "--"],
            cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
        )
        if changed.returncode or (changed.stdout and not changed.stdout.endswith(b"\0")):
            return True, "change inventory unavailable"
    except OSError:
        return True, "change inventory unavailable"
    paths = changed.stdout.decode("utf-8", errors="surrogateescape").split("\0")
    if has_configuration_symlinks(root):
        return True, "Cargo configuration symlink dependencies may have changed"
    return needs_proof(paths), "source inventory checked"


def main():
    root = Path(os.environ.get("MISE_PROJECT_ROOT") or os.environ.get("GITHUB_WORKSPACE")
                or Path(__file__).resolve().parents[6])
    try:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    except (KeyError, OSError, ValueError):
        selected, reason = True, "event payload unavailable"
    else:
        selected, reason = selection(os.environ.get("GITHUB_EVENT_NAME", ""), event, root)
    result = "true" if selected else "false"
    if output := os.environ.get("GITHUB_OUTPUT"):
        with Path(output).open("a") as stream:
            stream.write("run=" + result + "\n")
    print("Journal source proof selection " + result + " (" + reason + ")")


if __name__ == "__main__":
    main()
