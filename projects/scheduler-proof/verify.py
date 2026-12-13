"""Run the production scheduler lifecycle proofs and their negative controls."""
import argparse
import json
import os
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

from setup import HERE, RUST, check, digest

REPO = HERE.parents[1]
DOMAIN = REPO / "rsworkspace/crates/scheduler/trogon-scheduler-domain"
SOURCE = DOMAIN / "src/commands/lifecycle.rs"
PROPERTIES = HERE / "Properties.lean"
OUTPUT = HERE / ".evidence"
RECEIPT = OUTPUT / "result.json"
THEOREMS = {
    "removedIsDeleted", "deletedStaysDeleted", "deletionSurvivesReplay",
    "deletedRejectsResume", "removalPreventsResume", "incompleteCanResume", "completedRejectsResume",
    "missingRejectsResume", "enabledRejectsResume", "pausedIsReachable", "resumedIsEnabled",
}
# Each variant changes one branch in a temporary copy. The last field is a
# concrete violation that Lean must independently confirm for the variant.
CONTROLS = {
    "deletedRejectsResume": (
        "Lifecycle::Deleted => ResumeDecision::Deleted",
        "Lifecycle::Deleted => ResumeDecision::EmitResumed",
        "resume .Deleted none = .ok .EmitResumed",
    ),
    "deletedStaysDeleted": (
        "(Lifecycle::Deleted, _) |",
        "(Lifecycle::Deleted, Change::Resumed) => Lifecycle::Enabled,\n        (Lifecycle::Deleted, _) |",
        "evolve .Deleted .Resumed = .ok .Enabled",
    ),
    "incompleteCanResume": (
        "Some(false) | None => ResumeDecision::EmitResumed",
        "Some(false) | None => ResumeDecision::AlreadyCompleted",
        "resume .Disabled (some false) = .ok .AlreadyCompleted",
    ),
}


def inputs(tools):
    files = [
        PROPERTIES, HERE / "setup.py", HERE / "verify.py", HERE / "toolchain.json",
        REPO / ".config/mise/tasks/verification/scheduler-proof",
        REPO / "rsworkspace/Cargo.lock", REPO / "rsworkspace/Cargo.toml",
        DOMAIN / "Cargo.toml", *sorted((DOMAIN / "src").rglob("*.rs")),
    ]
    backend = tools / "backends/lean"
    return {
        "revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip(),
        "source": str(SOURCE.relative_to(REPO)),
        "extraction": "rustc library, edition 2024, no Cargo features",
        "files_sha256": {str(p.relative_to(REPO)): digest(p) for p in files},
        "tools_sha256": {
            **{name: digest(tools / name) for name in ("aeneas", "charon", "charon-driver")},
            "lake-manifest.json": digest(backend / "lake-manifest.json"),
            "Aeneas.olean": digest(backend / ".lake/build/lib/lean/Aeneas.olean"),
            "lean": digest(Path(shutil.which("lean"))),
        },
        "rustc": subprocess.check_output(["rustup", "run", RUST, "rustc", "-Vv"], text=True),
        "lean": subprocess.check_output(["lean", "--version"], text=True).strip(),
    }


def run(command, cwd, env, *, expect_failure=False):
    result = subprocess.run(command, cwd=cwd, env=env, text=True, capture_output=True, timeout=300)
    if result.returncode != (1 if expect_failure else 0):
        raise SystemExit(f"Unexpected exit {result.returncode} for {command}\n{result.stdout}{result.stderr}")
    return result.stdout


def audit(messages):
    found = {}
    for message in messages:
        if message["severity"] != "information":
            raise SystemExit(f"Unexpected Lean diagnostic: {message}")
        match = re.fullmatch(r"'Scheduler\.(\w+)' depends on axioms: \[(.*)\]", message["data"])
        if match:
            name, axioms = match.groups()
            found[name] = axioms.split(", ")
            if set(found[name]) - {"propext", "Classical.choice", "Quot.sound"}:
                raise SystemExit(f"Unapproved axiom in {name}: {axioms}")
    if set(found) != THEOREMS:
        raise SystemExit(f"Unexpected theorem inventory: {sorted(found)}")
    return found


def prove(tools, directory, control=None):
    directory.mkdir()
    source = SOURCE.read_bytes()
    if control:
        old, new, witness = CONTROLS[control]
        if source.count(old.encode()) != 1:
            raise SystemExit(f"Update mutation for {control} to match the production source")
        source = source.replace(old.encode(), new.encode())
    (directory / "lifecycle.rs").write_bytes(source)
    shutil.copyfile(PROPERTIES, directory / PROPERTIES.name)
    backend = tools / "backends/lean/.lake"
    paths = [directory, backend / "build/lib/lean", *sorted(backend.glob("packages/*/.lake/build/lib/lean"))]
    env = dict(os.environ, RUSTUP_TOOLCHAIN=RUST, LEAN_PATH=os.pathsep.join(map(str, paths)))
    run([tools / "charon", "rustc", "--preset=aeneas", "--sysroot", "default",
         "--dest-file", "lifecycle.llbc", "--", "--edition=2024", "--crate-type=lib",
         "--crate-name", "lifecycle", "lifecycle.rs"], directory, env)
    run([tools / "aeneas", "-backend", "lean", "-dest", ".", "-checks",
         "-warnings-as-errors", "lifecycle.llbc"], directory, env)
    generated = (directory / "Lifecycle.lean").read_text()
    if re.search(r"\b(axiom|opaque|sorry)\b", generated):
        raise SystemExit("Unresolved definition in the extracted lifecycle")
    lean = ["lean", "-j", "2", "-M", "6144", "-DwarningAsError=true"]
    run([*lean, "-o", "Lifecycle.olean", "Lifecycle.lean"], directory, env)
    output = run([*lean, "--json", PROPERTIES.name], directory, env, expect_failure=bool(control))
    messages = [json.loads(line) for line in output.splitlines()]
    if not control:
        (directory / "lean.jsonl").write_text(output)
        return audit(messages)

    # A translation error or an unrelated proof failure is never a successful control.
    errors = [m for m in messages if m["severity"] == "error"]
    lines = PROPERTIES.read_text().splitlines()
    if not errors:
        raise SystemExit(f"No Lean error for {control}")
    for error in errors:
        before = lines[:error["pos"]["line"]]
        theorem = next((line.split()[1] for line in reversed(before) if line.startswith("theorem ")), None)
        if theorem != control or "Tactic `rfl` failed" not in error["data"]:
            raise SystemExit(f"Unexpected failure for {control}: {error}")
    (directory / "Witness.lean").write_text(
        f"import Lifecycle\nopen Aeneas.Std lifecycle\nexample : {witness} := by rfl\n"
    )
    run([*lean, "Witness.lean"], directory, env)
    print(f"Rejected {control}. Confirmed {witness}", flush=True)
    return witness


def result(identity, axioms, controls, directory):
    return {
        "schema": 1, "scope": "scheduler.lifecycle", "inputs": identity,
        "assumptions": [
            "One retained schedule stream, replayed in order from a known lifecycle state",
            "Wire conversion, completion flag and emitted payloads correspond to the lifecycle inputs and outputs",
            "The pinned extraction and Lean toolchain faithfully represent the source",
        ],
        "theorems": axioms, "rejected_variants": controls,
        "generated_sha256": {name: digest(directory / name) for name in ("Lifecycle.lean", "lifecycle.llbc", "lean.jsonl")},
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Check local evidence freshness without running Lean")
    args = parser.parse_args()
    tools = check()
    identity = inputs(tools)
    if args.check:
        return validate(identity)

    OUTPUT.mkdir(exist_ok=True)
    RECEIPT.unlink(missing_ok=True)
    with tempfile.TemporaryDirectory(dir=OUTPUT) as scratch:
        root = Path(scratch)
        production = root / "production"
        axioms = prove(tools, production)
        print(f"Lean accepted {len(axioms)} scheduler theorems", flush=True)
        controls = {name: prove(tools, root / name, name) for name in CONTROLS}
        if identity != inputs(tools):
            raise SystemExit("Proof inputs changed while checking")
        report = result(identity, axioms, controls, production)
        for name in report["generated_sha256"]:
            (production / name).replace(OUTPUT / name)
        tmp = root / RECEIPT.name
        tmp.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        tmp.replace(RECEIPT)
    validate(identity)


if __name__ == "__main__":
    main()
