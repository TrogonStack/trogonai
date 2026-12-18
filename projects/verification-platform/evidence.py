"""Collect local verification evidence using fixed repository entry points."""

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import time
from dataclasses import asdict, dataclass
from hashlib import sha256
from pathlib import Path

from catalog import ROOT, load_catalog, unique_fields

TLC = {
    "ProjectGuard": "pass",
    "TargetOnly": "violation NoStaleApproval",
    "RefreshAfterLoss": "violation OneResultPerCommand",
    "SplitIntent": "violation IntentMatchesDecision",
    "WitnessRecovery": "violation NoRecoveredApproval",
}
LAWS = ("stale", "retry", "competing", "recover")
SCENARIOS = {
    "removal": "removal_stays_terminal_across_client_interleavings",
    "duplicate creation": "duplicate_creation_keeps_one_event_history",
    "missing schedule": "missing_schedule_commands_return_typed_rejections",
}
MODEL = "tlaworkspace/verification-journal"
LEAN = "projects/verification-platform/Journal.lean"
TOOLCHAIN = "github:leanprover/lean4@4.35.0-rc4"
RUNNER = "projects/verification-platform/evidence.py"
MAX_OUTPUT = 8 * 1024 * 1024


@dataclass(frozen=True)
class Program:
    method: str
    argv: tuple[str, ...]
    inputs: tuple[str, ...]
    limits: str


def programs():
    hydro = load_catalog()["hydro"]
    cfg = tuple(f"{MODEL}/{name}.cfg" for name in TLC)
    return {
        "journal-tlc": Program(
            "tlc",
            ("mise", "run", "--skip-tools", "tla:check", *cfg),
            (*cfg, f"{MODEL}/VerificationJournal.tla", ".config/mise/tasks/tla/check"),
            "One withdrawal and one approval with at most one lost response.",
        ),
        "journal-lean": Program(
            "lean",
            ("mise", "exec", TOOLCHAIN, "--", "lean", "-DwarningAsError=true", LEAN),
            (LEAN,),
            "Abstract list model, with no correspondence to a compiled writer.",
        ),
        "hydro": Program(
            "hydro",
            ("mise", "run", "verification:hydro"),
            (
                *hydro["sources"],
                hydro["entrypoint"],
                "projects/hydro-verification/Cargo.toml",
            ),
            hydro["limits"],
        ),
    }


def blocked(program):
    if program.method == "hydro" and any(
        os.environ.get(k) for k in ("CI", "GITHUB_ACTIONS")
    ):
        return "Hydro is local only"
    for tool in ("mise", "docker") if program.method == "tlc" else ("mise",):
        if not shutil.which(tool):
            return f"missing {tool}"
    return None


def digest(data):
    return sha256(data).hexdigest()


def fingerprint(program):
    return {p: digest((ROOT / p).read_bytes()) for p in (*program.inputs, RUNNER)}


def single(pattern, text):
    matches = re.findall(pattern, text, re.MULTILINE)
    if len(matches) != 1:
        raise ValueError(f"expected one result for {pattern}")
    return matches[0]


def observe(method, text):
    if method == "tlc":
        counts = {}
        for case, expected in TLC.items():
            prefix = re.escape(f"{MODEL}/{case}.cfg: {expected}")
            count = single(rf"^ok +{prefix} \(([0-9,]+) distinct states found\)$", text)
            counts[case] = int(count.replace(",", ""))
        if min(counts.values()) < 1 or len(
            re.findall(r"^ok +.*\.cfg:", text, re.MULTILINE)
        ) != len(TLC):
            raise ValueError("unexpected TLC inventory")
        return {
            "inventory": ["ProjectGuard"],
            "controls": list(TLC)[1:],
            "counts": counts,
        }
    if method == "lean":
        for law in LAWS:
            single(
                rf"^'VerificationJournal\.{law}' does not depend on any axioms$", text
            )
        if "depends on axioms:" in text or "sorry" in text:
            raise ValueError("unapproved axioms")
        return {"inventory": list(LAWS), "controls": ["fresh-append"]}
    if method != "hydro":
        raise ValueError("unrecognized method")
    counts = {}
    for label, test in SCENARIOS.items():
        single(rf"^test {test} \.\.\. ok$", text)
        counts[label] = int(
            single(rf"^{label}: (\d+) Hydro executions of production deciders$", text)
        )
    single(
        r"^test result: ok\. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;.*$",
        text,
    )
    if min(counts.values()) < 2:
        raise ValueError("insufficient exploration")
    return {
        "inventory": list(SCENARIOS.values()),
        "controls": ["typed-refusals"],
        "counts": counts,
    }


def execute(program, timeout):
    reason = blocked(program)
    if reason:
        raise ValueError(reason)
    with subprocess.Popen(
        program.argv,
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    ) as child:
        try:
            output, _ = child.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(child.pid, signal.SIGTERM)
            try:
                child.wait(5)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
            raise ValueError("producer timed out") from None
        if child.returncode:
            raise ValueError(f"producer exited with status {child.returncode}")
        if len(output) > MAX_OUTPUT:
            raise ValueError("producer output too large")
        return output


def encode(data):
    return json.dumps(
        data, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode()


def put(store, data):
    store.mkdir(mode=0o700, parents=True, exist_ok=True)
    key = digest(data)
    path = store / key
    try:
        with path.open("xb") as out:
            out.write(data)
    except FileExistsError:
        pass
    get(store, key)
    return key


def get(store, key):
    if not isinstance(key, str) or not re.fullmatch("[a-f0-9]{64}", key):
        raise ValueError("invalid object key")
    path = store / key
    if path.is_symlink() or path.stat().st_size > MAX_OUTPUT:
        raise ValueError("invalid object")
    data = path.read_bytes()
    if digest(data) != key:
        raise ValueError("corrupt object")
    return data


def collect(store, name, timeout):
    program = programs()[name]
    before = fingerprint(program)
    start = time.monotonic_ns()
    output = execute(program, timeout)
    elapsed = time.monotonic_ns() - start
    result = observe(program.method, output.decode())
    if before != fingerprint(program):
        raise ValueError("inputs changed during execution")
    packet = {
        "schema": 1,
        "producer": name,
        "program": asdict(program),
        "inputs": before,
        "observation": result,
        "output": put(store, output),
        "duration_ns": elapsed,
    }
    return put(store, encode(packet))


def inspect(store, key):
    packet = json.loads(get(store, key), object_pairs_hook=unique_fields)
    program = programs().get(packet["producer"])
    if (
        not program
        or packet["schema"] != 1
        or encode(packet["program"]) != encode(asdict(program))
    ):
        raise ValueError("unexpected program or schema")
    observed = observe(program.method, get(store, packet["output"]).decode())
    if observed != packet["observation"]:
        raise ValueError("observations do not match retained output")
    now = fingerprint(program)
    changed = sorted(
        k
        for k in now.keys() | packet["inputs"].keys()
        if now.get(k) != packet["inputs"].get(k)
    )
    return dict(packet, changed=changed, receipt=key, advisory=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--store", type=Path, default=ROOT / ".trogonai/verification/evidence"
    )
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("preflight")
    run = commands.add_parser("run")
    run.add_argument("producer", choices=programs().keys())
    run.add_argument("--timeout", type=int, default=900)
    show = commands.add_parser("inspect")
    show.add_argument("receipt")
    args = parser.parse_args()
    try:
        if args.action == "preflight":
            result = {
                name: dict(asdict(p), blocked=blocked(p), fingerprints=fingerprint(p))
                for name, p in programs().items()
            }
        else:
            if args.action == "run" and args.timeout < 1:
                raise ValueError("timeout must be positive")
            key = (
                collect(args.store, args.producer, args.timeout)
                if args.action == "run"
                else args.receipt
            )
            result = inspect(args.store, key)
        print(json.dumps(result, indent=2))
    except (KeyError, TypeError, OSError, ValueError) as error:
        parser.exit(1, f"Evidence unavailable: {error}\n")


if __name__ == "__main__":
    main()
