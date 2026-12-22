"""Collect local verification evidence using fixed repository entry points."""

import argparse
import json
import os
import re
import selectors
import shutil
import signal
import subprocess
import time
from dataclasses import asdict, dataclass
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

import owner_evidence as owner
from catalog import ROOT, load_catalog, unique_fields

TLC = {
    "ProjectGuard": "pass",
    "TargetOnly": "violation NoStaleApproval",
    "RefreshAfterLoss": "violation OneResultPerCommand",
    "SplitIntent": "violation IntentMatchesDecision",
    "WitnessRecovery": "violation NoRecoveredApproval",
    "WorkGuard": "pass",
    "SlotOnly": "violation WithinAllowance",
    "HolderOnly": "violation ExclusiveLease",
    "ObsoleteTimer": "violation CurrentTimer",
    "InclusiveEnd": "violation CurrentSubmission",
    "IgnoreGeneration": "violation CurrentSubmission",
    "IdOnly": "violation OriginalReceipt",
    "RecheckExpiry": "violation OriginalReceipt",
    "ClaimOnly": "violation NoWithdrawnPublication",
    "DispatchOnReplay": "violation ReplayHasNoEffects",
    "WitnessTakeover": "violation NoRecoveredTakeover",
}
LAWS = (
    "stale",
    "retry",
    "competing",
    "recover",
    "replayReceipt",
    "conflictingIntent",
    "reservationBalance",
    "overspendRefused",
    "deadlineExcludesSubmission",
    "renewedIgnoresTimer",
    "replacementFencesLease",
    "withdrawnBlocksPublication",
)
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
    catalog = load_catalog()
    hydro = catalog["hydro"]
    cfg = tuple(f"{MODEL}/{name}.cfg" for name in TLC)
    return {
        **{
            name: Program(
                name,
                (
                    "mise",
                    "run",
                    "verification:" + name,
                    *(("--check",) if name in owner.SOURCES else ()),
                ),
                owner.inputs(name, catalog[name]),
                catalog[name]["limits"],
            )
            for name in (*owner.MODELS, *owner.SOURCES)
        },
        "journal-tlc": Program(
            "tlc",
            ("mise", "run", "--skip-tools", "tla:check", *cfg),
            (
                *cfg,
                f"{MODEL}/VerificationJournal.tla",
                f"{MODEL}/VerificationWork.tla",
                ".config/mise/tasks/tla/check",
            ),
            "One release approval with a possible lost reply. Separately, one claim, "
            "two slots, two holders, two lease attempts and one submission retry. "
            "The journal assumes atomic append and a complete retained prefix.",
        ),
        "journal-lean": Program(
            "lean",
            ("mise", "exec", TOOLCHAIN, "--", "lean", "-DwarningAsError=true", LEAN),
            (LEAN,),
            "Complete list of authenticated decisions, natural numbers for time and budget, "
            "one required pin and all other admission checks satisfied. "
            "Rust correspondence and broker behavior remain separate.",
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
    if (
        program.method in owner.SOURCES
        and not owner.source_receipt(program.method).is_file()
    ):
        return "missing owner proof receipt, run the source producer first"
    tools = ["mise"]
    if program.method == "tlc" or program.method in owner.MODELS:
        tools.append("docker")
    for tool in tools:
        if not shutil.which(tool):
            return f"missing {tool}"
    return None


def digest(data):
    return sha256(data).hexdigest()


def fingerprint(program):
    return {
        p: digest((ROOT / p).read_bytes())
        for p in (
            *program.inputs,
            RUNNER,
            "projects/verification-platform/owner_evidence.py",
        )
    }


def single(pattern, text):
    matches = re.findall(pattern, text, re.MULTILINE)
    if len(matches) != 1:
        raise ValueError(f"expected one result for {pattern}")
    return matches[0]


def observe(method, text, files=None):
    files = files or {}
    if method in owner.MODELS:
        return owner.mixed(method, text, files)
    if method in owner.SOURCES:
        return owner.freshness(method, text, files["result.json"])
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
            "inventory": [case for case, expected in TLC.items() if expected == "pass"],
            "controls": [case for case, expected in TLC.items() if expected != "pass"],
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


def stop_group(child):
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(child.pid, sig)
        except ProcessLookupError:
            break
        try:
            child.wait(2)
        except subprocess.TimeoutExpired:
            continue


def run_bounded(argv, timeout, env, expected=0):
    end = time.monotonic() + timeout
    with (
        subprocess.Popen(
            argv,
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            env=env,
            start_new_session=True,
        ) as child,
        selectors.DefaultSelector() as selector,
    ):
        selector.register(child.stdout, selectors.EVENT_READ)
        output = bytearray()
        try:
            while True:
                remaining = end - time.monotonic()
                if remaining <= 0 or not selector.select(remaining):
                    raise subprocess.TimeoutExpired(argv, timeout)
                chunk = os.read(child.stdout.fileno(), 65536)
                if not chunk:
                    break
                output.extend(chunk)
                if len(output) > MAX_OUTPUT:
                    raise ValueError("producer output too large")
            status = child.wait(timeout=max(0, end - time.monotonic()))
        except subprocess.TimeoutExpired:
            stop_group(child)
            raise ValueError("producer timed out") from None
        except (ValueError, OSError, KeyboardInterrupt):
            stop_group(child)
            raise
        if status != expected:
            raise ValueError(
                f"producer exited with status {status}, expected {expected}"
            )
        return bytes(output)


def execute(program, timeout, export=None):
    reason = blocked(program)
    if reason:
        raise ValueError(reason)
    env = os.environ.copy()
    env.pop(owner.EXPORT, None)
    if export is not None:
        env[owner.EXPORT] = str(export)
    return run_bounded(program.argv, timeout, env)


def artifact(path):
    if path.is_symlink() or not path.is_file() or path.stat().st_size > MAX_OUTPUT:
        raise ValueError("invalid producer artifact")
    with path.open("rb") as source:
        data = source.read(MAX_OUTPUT + 1)
    if len(data) > MAX_OUTPUT:
        raise ValueError("oversized producer artifact")
    return data


def capture(program, timeout):
    if program.method == owner.STORE:
        with TemporaryDirectory() as tmp:
            export = Path(tmp) / "export"
            output = execute(program, timeout, export)
            if export.is_symlink() or {
                p.name for p in export.iterdir()
            } != owner.ARTIFACTS | {"manifest.json"}:
                raise ValueError("missing or unexpected export artifact")
            return output, {p.name: artifact(p) for p in export.iterdir()}
    if program.method in owner.SOURCES:
        path = owner.source_receipt(program.method)
        raw = artifact(path)
        output = execute(program, timeout)
        if artifact(path) != raw:
            raise ValueError("owner receipt changed during validation")
        return output, {"result.json": raw}
    return execute(program, timeout), {}


def recheck_store(store, key):
    packet = inspect(store, key)
    if packet["producer"] != owner.STORE:
        raise ValueError("expected decider-store receipt")
    with TemporaryDirectory() as tmp:
        for name in ("jetstream.json", "omitted.json"):
            (Path(tmp) / name).write_bytes(get(store, packet["artifacts"][name]))
        model = ROOT / "tlaworkspace/decider-store"
        for trace, status in (("jetstream.json", 0), ("omitted.json", 20)):
            message = run_bounded(
                (
                    "mise",
                    "exec",
                    "--",
                    "everystate",
                    "conform",
                    "-hidden",
                    "1",
                    "-trace",
                    str(Path(tmp) / trace),
                    "-config",
                    str(model / "Guarded.cfg"),
                    str(model / "DeciderStore.tla"),
                ),
                60,
                os.environ.copy(),
                status,
            )
            owner.diagnostic(message, status)
    return {
        "receipt": key,
        "advisory": True,
        "trace_exit": 0,
        "omitted_suffix_exit": 20,
    }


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
    data = artifact(store / key)
    if digest(data) != key:
        raise ValueError("corrupt object")
    return data


def collect(store, name, timeout):
    program = programs()[name]
    before = fingerprint(program)
    start = time.monotonic_ns()
    output, files = capture(program, timeout)
    elapsed = time.monotonic_ns() - start
    result = observe(program.method, output.decode(), files)
    if before != fingerprint(program):
        raise ValueError("inputs changed during execution")
    packet = {
        "schema": 1,
        "producer": name,
        "program": asdict(program),
        "inputs": before,
        "observation": result,
        "output": put(store, output),
        "artifacts": {name: put(store, data) for name, data in files.items()},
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
    required = set()
    if program.method == owner.STORE:
        required = owner.ARTIFACTS | {"manifest.json"}
    elif program.method in owner.SOURCES:
        required = {"result.json"}
    refs = packet.get("artifacts", {})
    if not isinstance(refs, dict) or refs.keys() != required:
        raise ValueError("invalid evidence artifact inventory")
    artifacts = {name: get(store, value) for name, value in refs.items()}
    observed = observe(program.method, get(store, packet["output"]).decode(), artifacts)
    if encode(observed) != encode(packet["observation"]):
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
    commands.add_parser("recheck-store").add_argument("receipt")
    args = parser.parse_args()
    try:
        if args.action == "recheck-store":
            result = recheck_store(args.store, args.receipt)
        elif args.action == "preflight":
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
    except (KeyError, TypeError, OSError, ValueError, AttributeError) as error:
        parser.exit(1, f"Evidence unavailable: {error}\n")


if __name__ == "__main__":
    main()
