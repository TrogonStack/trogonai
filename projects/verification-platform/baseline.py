"""Capture reproducible, phase-labelled verification workload measurements."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

import evidence

ROOT = Path(__file__).resolve().parents[2]
PHASES = ("discovery", "build", "solver", "reporting")
SCHEMA = 1
WORKLOADS = ("journal-tlc", "journal-lean", "hydro", "scheduler-proof")
EXPECTED = {
    "journal-tlc": {
        "scope": "tlc-model",
        "inventory": [name for name, outcome in evidence.TLC.items() if outcome == "pass"],
        "controls": [name for name, outcome in evidence.TLC.items() if outcome != "pass"],
    },
    "journal-lean": {"scope": "lean-model", "inventory": list(evidence.LAWS), "controls": ["fresh-append"]},
    "hydro": {"scope": "hydro-scenarios", "inventory": list(evidence.SCENARIOS.values()), "controls": ["typed-refusals"]},
    "scheduler-proof": {
        "scope": "lean-source",
        "inventory": [
            "removalPreventsResume", "pausedReplayWireBytes", "resumedWireBytes", "resumedIsEnabled",
            "completionMarksDisabledSchedule", "completedRejectsResume", "missingRejectsResume", "enabledRejectsResume",
        ],
        "controls": ["accept_deleted", "revive_on_replay", "reject_every_resume", "change_protobuf_field"],
    },
}


def fail(message: str) -> None:
    raise ValueError(message)


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def revision(root: Path) -> str:
    value = subprocess.check_output(
        ("git", "-C", str(root), "rev-parse", "HEAD"),
        text=True,
        stderr=subprocess.STDOUT,
    ).strip()
    if len(value) != 40 or any(char not in "0123456789abcdef" for char in value):
        fail("expected a full Git revision")
    return value


def _command(value, label: str) -> list[str]:
    if not isinstance(value, list) or not value or any(
        not isinstance(item, str) or not item or "\x00" in item for item in value
    ):
        fail(f"{label}: expected a nonempty command list")
    return value


def _phase(value, label: str) -> dict:
    if not isinstance(value, dict) or set(value) not in ({"command"}, {"unavailable"}):
        fail(f"{label}: use command or unavailable")
    if "command" in value:
        return {"command": _command(value["command"], label)}
    reason = value["unavailable"]
    if not isinstance(reason, str) or not reason.strip() or not reason.isprintable():
        fail(f"{label}: provide a printable unavailable reason")
    return {"unavailable": reason}


def validate(manifest: dict) -> dict:
    if not isinstance(manifest, dict) or set(manifest) != {"schema", "revision", "hardware", "workloads"}:
        fail("manifest requires schema, revision, hardware and workloads")
    if manifest["schema"] != SCHEMA:
        fail("unsupported baseline schema")
    commit = manifest["revision"]
    if not isinstance(commit, str) or len(commit) != 40 or any(
        char not in "0123456789abcdef" for char in commit
    ):
        fail("revision must be a full lowercase Git SHA")
    hardware = manifest["hardware"]
    if not isinstance(hardware, dict) or set(hardware) != {"platform", "python"}:
        fail("hardware requires platform and python")
    if any(
        not isinstance(hardware[key], str) or not hardware[key].strip()
        for key in ("platform", "python")
    ):
        fail("hardware values must be nonempty strings")
    workloads = manifest["workloads"]
    if not isinstance(workloads, list) or not 1 <= len(workloads) <= len(WORKLOADS):
        fail("workloads must contain one to four entries")
    seen = set()
    for workload in workloads:
        if not isinstance(workload, dict) or set(workload) != {
            "id", "prerequisites", "expected", "exclusions", "phases"
        }:
            fail("each workload requires id, prerequisites, expected, exclusions and phases")
        name = workload["id"]
        if name not in WORKLOADS or name in seen:
            fail(f"unknown or repeated workload {name!r}")
        seen.add(name)
        for key in ("prerequisites", "exclusions"):
            values = workload[key]
            if not isinstance(values, list) or any(
                not isinstance(item, str) or not item.strip() for item in values
            ):
                fail(f"{name}: {key} must be a list of nonempty strings")
        if not isinstance(workload["expected"], dict) or not workload["expected"]:
            fail(f"{name}: expected must be a nonempty object")
        phases = workload["phases"]
        if not isinstance(phases, dict) or set(phases) != set(PHASES):
            fail(f"{name}: provide all phases {', '.join(PHASES)}")
        for phase in PHASES:
            _phase(phases[phase], f"{name}.{phase}")
    return manifest


def _program(name: str) -> list[str]:
    if name == "scheduler-proof":
        return ["mise", "run", "--skip-tools", "verification:scheduler-proof"]
    programs = evidence.programs()
    try:
        return list(programs[name].argv)
    except KeyError:
        fail(f"no repository producer for {name}")


def starter(root: Path) -> dict:
    return {
        "schema": SCHEMA,
        "revision": revision(root),
        "hardware": {"platform": platform.platform(), "python": platform.python_version()},
        "workloads": [
            {
                "id": name,
                "prerequisites": ["fresh checkout", "pinned repository tools"],
                "expected": EXPECTED[name],
                "exclusions": ["external effects", "production authority"],
                "phases": {
                    "discovery": {"unavailable": "The producer does not expose a separate discovery command"},
                    "build": {"unavailable": "The producer launcher combines build setup with execution"},
                    "solver": {"command": _program(name)},
                    "reporting": {"unavailable": "The evidence parser runs inside the producer wrapper"},
                },
            }
            for name in WORKLOADS
        ],
    }


def _run(command: list[str], root: Path) -> dict:
    started = time.monotonic_ns()
    completed = subprocess.run(
        command,
        cwd=root,
        env={
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("NATS_", "SSH_"))
        },
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        check=False,
    )
    elapsed = time.monotonic_ns() - started
    return {
        "status": "passed" if completed.returncode == 0 else "failed",
        "elapsed_ns": elapsed,
        "exit_code": completed.returncode,
        "output_sha256": sha256(completed.stdout),
    }


def capture(manifest: dict, root: Path, repeats: int) -> dict:
    validate(manifest)
    if revision(root) != manifest["revision"]:
        fail("manifest revision does not match the checkout")
    if type(repeats) is not int or not 1 <= repeats <= 20:
        fail("repeats must be between one and twenty")
    rows = []
    for workload in manifest["workloads"]:
        for attempt in range(1, repeats + 1):
            phases = {}
            for phase in PHASES:
                spec = workload["phases"][phase]
                phases[phase] = (
                    _run(spec["command"], root)
                    if "command" in spec
                    else {"status": "unavailable", "reason": spec["unavailable"]}
                )
            rows.append({"id": workload["id"], "attempt": attempt, "phases": phases})
    return {
        "schema": SCHEMA,
        "revision": manifest["revision"],
        "captured_at": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
        "hardware": manifest["hardware"],
        "workloads": manifest["workloads"],
        "runs": rows,
    }


def write_new(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(data, sort_keys=True, indent=2) + "\n"
    with path.open("x", encoding="utf-8") as output:
        os.chmod(path, 0o600)
        output.write(payload)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="action", required=True)
    init = subparsers.add_parser("init")
    init.add_argument("--output", type=Path, required=True)
    run = subparsers.add_parser("run")
    run.add_argument("--manifest", type=Path, required=True)
    run.add_argument("--output", type=Path, required=True)
    run.add_argument("--repeats", type=int, default=1)
    args = parser.parse_args(argv)
    root = ROOT
    if args.action == "init":
        write_new(args.output, starter(root))
        return 0
    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    write_new(args.output, capture(manifest, root, args.repeats))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, subprocess.SubprocessError, ValueError, json.JSONDecodeError) as error:
        raise SystemExit(f"Baseline capture stopped. {error}") from None
