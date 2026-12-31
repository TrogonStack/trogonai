"""Measure fixed local verification workloads without issuing proof receipts."""

import argparse
import json
import os
import platform
import re
import subprocess
import time
from datetime import UTC, datetime
from pathlib import Path

import catalog
import evidence
import owner_evidence as owner

ROOT = catalog.ROOT
SCHEMA = 2
WORKLOADS = ("journal-tlc", "store-lean", "scheduler-proof", "hydro")
STORE_FILE = "projects/decider-store-contract/StoreLaws.lean"
SCHEDULER = "scheduler-proof"
TIMEOUT = 1800


def revision():
    return subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
    ).strip()


def workloads():
    entries = catalog.load_catalog()
    programs = evidence.programs()
    theorems = re.findall(
        r"^theorem (\w+)",
        (ROOT / owner.SOURCES[SCHEDULER] / "Properties.lean").read_text(),
        re.MULTILINE,
    )
    if not theorems:
        raise ValueError("missing scheduler theorem inventory")
    return [
        {
            "id": "journal-tlc",
            "command": entries["tla-check"]["command"].split(),
            "prerequisites": entries["tla-check"]["requires"],
            "expected": {
                "scope": "tlc-model",
                "inventory": [
                    cfg
                    for cfg, outcome in catalog.TLA_PAIR.items()
                    if outcome == "pass"
                ],
                "controls": {
                    cfg: outcome
                    for cfg, outcome in catalog.TLA_PAIR.items()
                    if outcome != "pass"
                },
            },
            "exclusions": entries["tla-check"]["limits"],
        },
        {
            "id": "store-lean",
            "command": [
                "mise",
                "exec",
                evidence.TOOLCHAIN,
                "--",
                "lean",
                "-DwarningAsError=true",
                STORE_FILE,
            ],
            "prerequisites": evidence.TOOLCHAIN,
            "expected": {
                "scope": "lean-model",
                "inventory": owner.LAWS[owner.STORE][1],
                "controls": ["axiom-free"],
            },
            "exclusions": "Store laws only, excluding Rust and trace conformance.",
        },
        {
            "id": SCHEDULER,
            "command": ["mise", "run", "verification:scheduler-proof", "--timings"],
            "prerequisites": entries[SCHEDULER]["requires"],
            "expected": {
                "scope": "lean-source",
                "inventory": sorted(theorems),
                "controls": sorted(owner.SCHEDULER_CONTROLS),
            },
            "exclusions": entries[SCHEDULER]["limits"],
        },
        {
            "id": "hydro",
            "build": [
                "mise",
                "-C",
                "projects/hydro-verification",
                "exec",
                "--",
                "cargo",
                "test",
                "--locked",
                "--test",
                "decisions",
                "--no-run",
            ],
            "command": list(programs["hydro"].argv),
            "prerequisites": entries["hydro"]["requires"],
            "expected": {
                "scope": "hydro-scenarios",
                "inventory": list(evidence.SCENARIOS.values()),
                "controls": ["typed-refusals"],
                "counts": evidence.ORDERS,
            },
            "exclusions": entries["hydro"]["limits"],
        },
    ]


def clean_revision():
    head = revision()
    if subprocess.check_output(
        ["git", "status", "--porcelain", "--untracked-files=normal"], cwd=ROOT
    ):
        raise ValueError("baseline requires a clean checkout")
    return head


def starter():
    return {
        "schema": SCHEMA,
        "revision": clean_revision(),
        "hardware": {
            "platform": platform.platform(),
            "python": platform.python_version(),
        },
        "workloads": workloads(),
    }


def load(path):
    return json.loads(path.read_bytes(), object_pairs_hook=catalog.unique_fields)


def validate(manifest):
    current = starter()
    if not isinstance(manifest, dict) or set(manifest) != set(current):
        raise ValueError("invalid baseline fields")
    for key in current:
        if evidence.encode(manifest[key]) != evidence.encode(current[key]):
            raise ValueError(
                f"{key} differs from this checkout or the reviewed workload definition"
            )


def observe(name, text, phases):
    if name == "journal-tlc":
        counts = {}
        for config, expected in catalog.TLA_PAIR.items():
            prefix = re.escape(f"{config}: {expected}")
            count = evidence.single(
                rf"^ok +{prefix} \(([0-9,]+) distinct states found\)$", text
            )
            counts[config] = int(count.replace(",", ""))
        if min(counts.values()) < 1 or len(
            re.findall(r"^(?:ok|FAIL) +.*\.cfg:", text, re.MULTILINE)
        ) != len(counts):
            raise ValueError("wrong TLC inventory")
        return {"counts": counts}
    if name == "store-lean":
        return {"inventory": owner.proofs(owner.STORE, text)}
    if name == "hydro":
        return evidence.observe("hydro", text)
    timings = json.loads(
        evidence.single(r"^phase_ns (.+)$", text),
        object_pairs_hook=catalog.unique_fields,
    )
    if (
        not isinstance(timings, dict)
        or set(timings) != {"build", "solver"}
        or any(type(n) is not int or n <= 0 for n in timings.values())
        or sum(timings.values()) > phases["combined"]
    ):
        raise ValueError("invalid scheduler phase durations")
    receipt = evidence.artifact(owner.source_receipt(name))
    if owner.decoded(receipt)["inputs"]["revision"] != revision():
        raise ValueError("wrong scheduler revision")
    checked = owner.freshness(name, text, receipt)
    phases["overhead"] = phases.pop("combined") - sum(timings.values())
    phases.update(timings)
    return {key: checked[key] for key in ("inventory", "controls", "tools")}


def attempt(name, number):
    phases = {}
    row = {"id": name, "attempt": number, "elapsed_ns": phases, "status": "failed"}
    start = time.monotonic_ns()
    phase = "discovery"
    try:
        workload = next(item for item in workloads() if item["id"] == name)
        env = os.environ.copy()
        env.pop(owner.EXPORT, None)
        env.pop("BUILD_WORKSPACE_DIRECTORY", None)
        if name == "hydro":
            if evidence.blocked(evidence.programs()["hydro"]):
                row["status"] = "unexecuted"
                row["reason"] = "Hydro requires a local environment with mise"
                return row
            env.pop("RUSTUP_TOOLCHAIN", None)
        if "build" in workload:
            phases[phase] = time.monotonic_ns() - start
            phase, start = "build", time.monotonic_ns()
            evidence.run_bounded(workload["build"], TIMEOUT, env)
        phases[phase] = time.monotonic_ns() - start
        phase = "solver" if name == "store-lean" else "combined"
        start = time.monotonic_ns()
        output = evidence.run_bounded(workload["command"], TIMEOUT, env)
        phases[phase] = time.monotonic_ns() - start
        phase, start = "reporting", time.monotonic_ns()
        row["output_sha256"] = evidence.digest(output)
        row["observation"] = observe(name, output.decode(), phases)
        row["status"] = "passed"
    except (
        ValueError,
        OSError,
        KeyError,
        TypeError,
        subprocess.SubprocessError,
    ) as error:
        row["failed_phase"] = phase
        row["reason"] = type(error).__name__
        if isinstance(error, ValueError) and re.fullmatch(
            r"producer (?:timed out|output too large|exited with status -?[0-9]+, expected 0)",
            str(error),
        ):
            row["reason"] = str(error)
    finally:
        phases[phase] = time.monotonic_ns() - start
    return row


def capture(manifest, repeats, cache):
    validate(manifest)
    if type(repeats) is not int or not 1 <= repeats <= 20:
        raise ValueError("repeats must be between one and twenty")
    rows = []
    for number in range(1, repeats + 1):
        for name in WORKLOADS:
            if clean_revision() != manifest["revision"]:
                raise ValueError("checkout changed during capture")
            row = attempt(name, number)
            row["cache"] = cache if number == 1 else "repeat"
            rows.append(row)
    if clean_revision() != manifest["revision"]:
        raise ValueError("checkout changed during capture")
    return {
        **manifest,
        "captured_at": datetime.now(UTC).isoformat(),
        "runs": rows,
    }


def write_new(path: Path, data: dict) -> None:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with open(
        path, "x", encoding="utf-8", opener=lambda p, flags: os.open(p, flags, 0o600)
    ) as output:
        json.dump(data, output, sort_keys=True, indent=2)
        output.write("\n")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    init = commands.add_parser("init")
    init.add_argument("--output", type=Path, required=True)
    run = commands.add_parser("run")
    run.add_argument("--manifest", type=Path, required=True)
    run.add_argument("--output", type=Path, required=True)
    run.add_argument("--cache", choices=["cold", "warm", "mixed"], required=True)
    run.add_argument("--repeats", type=int, default=1)
    args = parser.parse_args(argv)
    if args.action == "init":
        write_new(args.output, starter())
        return 0
    report = capture(load(args.manifest), args.repeats, args.cache)
    write_new(args.output, report)
    return int(any(row["status"] != "passed" for row in report["runs"]))


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        raise SystemExit(f"Baseline capture stopped. {error}") from None
