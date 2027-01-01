"""Compile only the approved schedules guest from a new snapshot of the reviewed Git tree."""

import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

from local import ROOT, digest, encode, require, run, save

RESUME = "rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs"
CRATE = "trogon-schedules-decider"
TARGET = "wasm32-unknown-unknown"
CORE = f"target/{TARGET}/release/trogon_schedules_decider.wasm"
COMPONENT = "target/schedules.wasm"
RECIPE = [
    ["cargo", "build", "--frozen", "-p", CRATE, "--target", TARGET, "--release"],
    ["wasm-tools", "component", "new", CORE, "-o", COMPONENT],
    ["wasm-tools", "validate", COMPONENT],
]
INPUTS = ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml", ".cargo/config.toml",
          "wasm-components/trogon-schedules-decider/Cargo.toml")


def environment():
    names = ("HOME", "PATH", "CARGO_HOME", "RUSTUP_HOME", "TMPDIR", "CARGO_BUILD_JOBS")
    return {k: os.environ[k] for k in names if k in os.environ}


def git(root, *args):
    return run(["git", "--no-replace-objects", "-c", "core.fsmonitor=false", *args],
               env=environment(), cwd=root)


def file_bytes(path, limit):
    require(not path.is_symlink() and path.is_file() and 0 < path.stat().st_size <= limit,
            "missing, linked or oversized build input")
    data = path.read_bytes()
    require(0 < len(data) <= limit, "invalid build input size")
    return data


def committed(checkout, products, revision, candidate_digest):
    require(re.fullmatch("[a-f0-9]{40}", revision) and re.fullmatch("[a-f0-9]{64}", candidate_digest),
            "expected full Git revision and candidate SHA-256")
    require(git(ROOT, "rev-parse", "HEAD").decode().strip() == revision, "trusted release base changed")
    require(not git(ROOT, "status", "--porcelain=v1", "--untracked-files=normal", "--",
                    "rsworkspace", "proto", "projects/scheduler-proof", ".config/mise",
                    "projects/verification-platform/evidence.py", "projects/verification-platform/owner_evidence.py",
                    "projects/verification-platform/catalog.py", "projects/verification-platform/catalog.json"),
            "trusted proof or build inputs are dirty")
    commit = git(checkout, "rev-parse", "HEAD").decode().strip()
    require(re.fullmatch("[a-f0-9]{40}", commit), "missing candidate commit")
    require(not git(checkout, "status", "--porcelain=v1", "--untracked-files=normal"),
            "candidate checkout must be clean")
    git(checkout, "merge-base", "--is-ancestor", revision, commit)
    changed = git(checkout, "diff-tree", "-r", "--no-renames", "--no-ext-diff", "--no-textconv",
                  "--name-only", "-z", revision, commit)
    require(changed == RESUME.encode() + b"\x00", "expected only the reviewed ResumeSchedule change")
    entry = git(checkout, "ls-tree", commit, "--", RESUME)
    require(entry.startswith(b"100644 blob "), "invalid candidate source mode")
    raw = file_bytes(products / "candidate.rs", 1 << 20)
    require(digest(raw) == candidate_digest and raw == file_bytes(checkout / RESUME, 1 << 20)
            and raw == git(checkout, "cat-file", "blob", f"{commit}:{RESUME}"),
            "candidate does not match the submitted source")
    return commit


def dependencies(root, revision):
    return {path: digest(git(root, "cat-file", "blob", f"{revision}:rsworkspace/{path}")) for path in INPUTS}


def extract(base, target):
    with tempfile.TemporaryFile() as archive:
        subprocess.run(["git", "--no-replace-objects", "archive", "--format=tar", base, "rsworkspace", "proto"],
                       cwd=ROOT, env=environment(), check=True, timeout=120,
                       stdout=archive, stderr=subprocess.DEVNULL)
        archive.seek(0)
        with tarfile.open(fileobj=archive, mode="r:") as source:
            source.extractall(target, filter="data")


def compile_guest(root, expected):
    workspace = root / "rsworkspace"
    env = dict(environment(), CARGO_NET_OFFLINE="true", CARGO_INCREMENTAL="0")

    def check():
        require(expected == {p: digest(file_bytes(workspace / p, 8 << 20)) for p in INPUTS},
                "build inputs differ from the trusted revision")

    check()
    tools = {tool: run(cmd, cwd=workspace, env=env).decode().strip()
             for tool, cmd in (("cargo", ["cargo", "-V"]), ("component", ["wasm-tools", "--version"]),
                               ("rustc", ["rustc", "-Vv"]))}
    for command in RECIPE:
        run(command, cwd=workspace, env=env, timeout=2400)
    check()
    binary = file_bytes(workspace / COMPONENT, 64 << 20)
    require(binary.startswith(b"\0asm\r\0\1\0"), "build did not produce a WebAssembly component")
    return binary, tools


def build(revision, candidate, output):
    expected = dependencies(ROOT, revision)
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        extract(revision, root)
        (root / RESUME).write_bytes(candidate)
        binary, tools = compile_guest(root, expected)
        require((root / RESUME).read_bytes() == candidate, "candidate changed during compilation")
        save(output, binary)
    return {"artifact": digest(binary), "tools": tools}


if __name__ == "__main__":
    request = json.load(sys.stdin)
    candidate = file_bytes(Path(sys.argv[1]), 1 << 20)
    require(digest(candidate) == request["candidate_digest"], "wrong build input")
    print(encode(build(request["revision"], candidate, Path(sys.argv[2]))).decode())
