"""Verify the original scheduler decision, replay and event serialization."""
import argparse
import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import tomllib
from pathlib import Path

from extract import (
    CRATES, DECIDE, DOMAIN, ENCODER, EVOLVE, EXCLUDED, REPO, SNAPSHOT_TREES, WIRE, WORKSPACE,
    check_admission, extract, mutation, prepare,
)
from project import project
from setup import HERE, RUST, check, digest

PROPERTIES = HERE / "Properties.lean"
OUTPUT = HERE / ".evidence"
RECEIPT = OUTPUT / "result.json"
THEOREMS = {
    "removedIsDeleted", "deletedStaysDeleted", "deletionSurvivesReplay",
    "deletedRejectsResume", "removalPreventsResume", "incompleteCanResume", "resumedWireBytes",
    "completedRejectsResume", "missingRejectsResume", "enabledRejectsResume",
    "pausedIsReachable", "resumedIsEnabled", "pausedReplayWireBytes", "completionMarksDisabledSchedule",
}
CONTROLS = {
    "admitDeleted": ((EVOLVE,), "deletedRejectsResume", "resume id .Deleted (some true) = .reject .AlreadyCompleted id"),
    "acceptDeleted": ((EVOLVE, DECIDE), "deletedRejectsResume",
                      'resume id .Deleted (some true) = .append "trogonai.scheduler.schedules.v1.ScheduleResumed" (stringField 1 id)'),
    "reviveDeleted": ((EVOLVE,), "deletedStaysDeleted",
                      "(evolve .Deleted none .Resumed).1 = .Enabled"),
    "rejectAll": ((EVOLVE,), "incompleteCanResume",
                  "resume id .Disabled (some false) = .reject .AlreadyCompleted id"),
    "wrongField": ((ENCODER,), "incompleteCanResume",
                   'resume id .Disabled none = .append "trogonai.scheduler.schedules.v1.ScheduleResumed" (stringField 2 id)'),
}


def extraction_hashes(workspace):
    paths = [workspace / name for name in ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml")]

    def collect(directory):
        for path in directory.iterdir():
            if path.name in EXCLUDED:
                continue
            if path.is_dir():
                collect(path)
            else:
                paths.append(path)

    for tree in SNAPSHOT_TREES:
        collect(workspace / tree)
    for crate in CRATES:
        manifest = workspace / crate / "Cargo.toml"
        build = tomllib.loads(manifest.read_text())["package"].get("build")
        if isinstance(build, str) and (manifest.parent / build).resolve() not in paths:
            raise SystemExit(f"Build script outside the proof snapshot for {crate.name}")
    return {str(Path("rsworkspace") / path.relative_to(workspace)): digest(path) for path in sorted(paths)}


def inputs(tools, snapshot=None):
    workspace = snapshot / "rsworkspace" if snapshot else WORKSPACE
    check_admission(workspace)
    properties = snapshot / PROPERTIES.name if snapshot else PROPERTIES
    files = [
        HERE / "toolchain.json", *sorted(HERE.glob("*.py")),
        REPO / ".config/mise/tasks/verification/scheduler-proof",
        WORKSPACE / "crates/decider/trogon-decider-runtime/src/execution.rs",
        WORKSPACE / "crates/decider/trogon-decider-nats/src/store.rs",
        WORKSPACE / "crates/decider/trogon-decider-nats/src/stream_store.rs",
        WORKSPACE / "crates/scheduler/trogon-scheduler/src/nats.rs",
        WORKSPACE / "crates/scheduler/trogon-scheduler/src/store/event_store.rs",
        WORKSPACE / "crates/scheduler/trogon-scheduler/src/mocks/tests.rs",
        REPO / "proto/trogonai/scheduler/schedules/v1/schedule_resumed.proto",
    ]
    hashes = {str(p.relative_to(REPO)): digest(p) for p in files}
    hashes[str(PROPERTIES.relative_to(REPO))] = digest(properties)
    hashes.update(extraction_hashes(workspace))
    return {
        "revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip(),
        "extraction": {"trogon-scheduler-domain": ["default"], "trogonai-scheduler-proto": []},
        "files_sha256": hashes,
        "tools_sha256": {
            "charon": digest(tools / "charon"),
            "charon-driver": digest(tools / "charon-driver"),
            "lean": digest(Path(shutil.which("lean"))),
        },
        "rustc": subprocess.check_output(["rustup", "run", RUST, "rustc", "-Vv"], text=True),
        "lean": subprocess.check_output(["lean", "--version"], text=True).strip(),
    }


def audit(messages):
    found = {}
    for message in messages:
        match = re.fullmatch(r"'Scheduler\.(\w+)' does not depend on any axioms", message["data"])
        if message["severity"] != "information" or not match:
            raise SystemExit(f"Unapproved axiom or unexpected Lean diagnostic: {message}")
        found[match[1]] = []
    if set(found) != THEOREMS:
        raise SystemExit(f"Unexpected theorem inventory: {sorted(found)}")
    return found


def prove(directory, domain, wire, control=None):
    (directory / "Replay.lean").write_text(project(domain, wire))
    if control:
        shutil.copyfile(directory.parent / PROPERTIES.name, directory / PROPERTIES.name)
    env = dict(os.environ, LEAN_PATH=str(directory))

    def lean(*args, expected=0):
        proc = subprocess.run(["lean", "-j", "2", "-M", "6144", "-DwarningAsError=true", *args],
                              cwd=directory, env=env, text=True, capture_output=True, timeout=300)
        if proc.returncode != expected:
            raise SystemExit(f"Unexpected Lean exit {proc.returncode}\n{proc.stdout}{proc.stderr}")
        return proc.stdout

    lean("-o", "Replay.olean", "Replay.lean")
    output = lean("--json", PROPERTIES.name, expected=1 if control else 0)
    messages = [json.loads(line) for line in output.splitlines()]
    if not control:
        (directory / "lean.jsonl").write_text(output)
        return audit(messages)

    _, target, witness = CONTROLS[control]
    errors = [m for m in messages if m["severity"] == "error"]
    lines = (directory / PROPERTIES.name).read_text().splitlines()
    if not errors:
        raise SystemExit(f"No Lean error for {control}")
    for error in errors:
        before = lines[:error["pos"]["line"]]
        theorem = next((line.split()[1] for line in reversed(before) if line.startswith("theorem ")), None)
        if theorem != target or "Tactic `rfl` failed" not in error["data"]:
            raise SystemExit(f"Unexpected failure for {control}: {error}")
    binder = " (id : List UInt8)" if "resume id" in witness else ""
    (directory / "Witness.lean").write_text(
        f"import Replay\nopen Scheduler\nexample{binder} : {witness} := by rfl\n"
    )
    lean("Witness.lean")
    print(f"Rejected {control} in {target}. Confirmed {witness}", flush=True)
    return witness


def result(identity, axioms, controls, directory):
    return {
        "schema": 2, "scope": "scheduler.resume.marshalling", "inputs": identity,
        "assumptions": [
            "One ordered stream, known lifecycle state and well-formed event cases",
            "Charon and the reviewed LLBC evaluator preserve the relevant Rust semantics",
            "Generic admission follows the source-checked TerminalCheck, Active and evaluate_decision contracts",
            "Schedule ID rendering yields the supplied 40 bytes and modeled library calls obey their contracts",
            "Buffa encodes the observed string field using standard protobuf framing",
        ],
        "theorems": axioms, "rejected_variants": controls,
        "generated_sha256": {name: digest(directory / name) for name in
                             ("Replay.lean", "domain.llbc", "wire.llbc", "lean.jsonl")},
    }


def validate(identity, directory=OUTPUT):
    try:
        saved = json.loads((directory / "result.json").read_text())
        if not isinstance(saved, dict) or saved.get("inputs") != identity:
            raise SystemExit("Stale scheduler proof inputs")
        log = (directory / "lean.jsonl").read_text().splitlines()
        axioms = audit([json.loads(line) for line in log])
        expected = result(identity, axioms, {k: v[2] for k, v in CONTROLS.items()}, directory)
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise SystemExit(f"Missing or invalid scheduler proof evidence: {error}") from error
    if saved != expected:
        raise SystemExit("Stale or inconsistent scheduler proof evidence")
    print(f"Evidence matches current inputs in {directory}")


def verify(tools, root, durations):
    def measure(phase, operation, *args):
        start = time.monotonic_ns()
        result = operation(*args)
        durations[phase] += time.monotonic_ns() - start
        return result

    workspace = root / "rsworkspace"
    domain, wire = root / "domain.llbc", root / "wire.llbc"
    measure("build", extract, tools, workspace, DOMAIN, domain)
    measure("build", extract, tools, workspace, WIRE, wire)
    axioms = measure("solver", prove, root, domain, wire)
    print(f"Lean accepted {len(axioms)} scheduler theorems", flush=True)
    controls = {}
    for control, (files, _, _) in CONTROLS.items():
        directory = root / control
        directory.mkdir()
        changed = directory / "mutant.llbc"
        originals = {}
        try:
            for file in files:
                path = workspace / file
                if path.is_symlink() or not path.resolve().is_relative_to(workspace):
                    raise SystemExit("Mutation outside disposable workspace")
                originals[path] = path.read_bytes()
                path.write_text(mutation(path, control))
            if files == (ENCODER,):
                measure("build", extract, tools, workspace, WIRE, changed)
                controls[control] = measure("solver", prove, directory, domain, changed, control)
            else:
                measure("build", extract, tools, workspace, DOMAIN, changed)
                controls[control] = measure("solver", prove, directory, changed, wire, control)
        finally:
            for path, original in originals.items():
                path.write_bytes(original)
    return axioms, controls


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check evidence freshness without re-proving")
    parser.add_argument("--timings", action="store_true", help="Print extraction and proof durations")
    args = parser.parse_args()
    tools = check()
    identity = inputs(tools)
    if args.check:
        return validate(identity)

    OUTPUT.mkdir(exist_ok=True)
    RECEIPT.unlink(missing_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT) as scratch:
        root = Path(scratch)
        prepare(root / "rsworkspace")
        shutil.copyfile(PROPERTIES, root / PROPERTIES.name)
        snapshot = inputs(tools, root)
        if snapshot != identity:
            raise SystemExit("Proof snapshot differs from the checkout")
        durations = {"build": 0, "solver": 0}
        axioms, controls = verify(tools, root, durations)
        if inputs(tools, root) != snapshot or inputs(tools) != snapshot:
            raise SystemExit("Proof snapshot or checkout changed while checking")
        report = result(snapshot, axioms, controls, root)
        for name in report["generated_sha256"]:
            (root / name).replace(OUTPUT / name)
        tmp = root / RECEIPT.name
        tmp.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        tmp.replace(RECEIPT)
    validate(identity)
    if args.timings:
        print("phase_ns " + json.dumps(durations, sort_keys=True))


if __name__ == "__main__":
    main()
