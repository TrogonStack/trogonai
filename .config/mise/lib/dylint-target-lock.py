#!/usr/bin/env python3
"""Run a `cargo dylint` command while holding its target directory's lock.

Usage, from the Cargo workspace root: dylint-target-lock.py <command> [args...]

Dylint builds the lint libraries, then loads them into a driver process for
each crate. Cargo's own locks cover those two steps separately, so a second run
that shares the target directory (through `CARGO_TARGET_DIR`) from another
checkout rebuilds a library while the first run uses it. `dylint-link` copies
the new library over the loaded file in place, which crashes the first run's
driver with SIGSEGV or SIGBUS. Had it not crashed, its remaining crates would
have been linted with the other checkout's rules.

This process becomes the command, which inherits the lock, so the lock lasts
until the command and every process it started have exited.
"""

import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys


def target_directory():
    metadata = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        check=True,
        stdout=subprocess.PIPE,
    )
    return Path(json.loads(metadata.stdout)["target_directory"])


def main():
    command = sys.argv[1:]
    if not command:
        sys.exit("usage: dylint-target-lock.py <command> [args...]")
    try:
        directory = target_directory() / "dylint"
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)
    directory.mkdir(parents=True, exist_ok=True)
    lock = os.open(directory / ".run-lock", os.O_RDWR | os.O_CREAT, 0o666)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print(f"Waiting for another Dylint run in {directory}", file=sys.stderr, flush=True)
        fcntl.flock(lock, fcntl.LOCK_EX)
    os.set_inheritable(lock, True)
    os.execvp(command[0], command)


if __name__ == "__main__":
    main()
