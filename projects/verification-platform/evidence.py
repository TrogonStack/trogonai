"""Collect local verification evidence using fixed repository entry points."""

import argparse
import fcntl
import json
import os
import re
import selectors
import shutil
import signal
import stat
import subprocess
import time
from dataclasses import asdict, dataclass
from hashlib import sha256
from math import comb
from pathlib import Path
from tempfile import NamedTemporaryFile, TemporaryDirectory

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
# Each scenario merges two ordered streams. Count client orderings even when
# commands from different clients carry the same value.
ORDERS = {
    "removal": comb(4 + 4, 4),
    "duplicate creation": comb(3 + 3, 3),
    "missing schedule": comb(2 + 3, 2),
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


def hydro_inputs():
    for name in (
        "scheduler/trogon-scheduler-domain",
        "scheduler/trogonai-scheduler-proto",
        "decider/trogon-decider",
        "decider/trogon-decider-codec",
        "decider/trogon-decider-engine",
        "decider/trogon-decider-testing",
        "platform/trogonai-base-proto",
    ):
        crate = ROOT / "rsworkspace/crates" / name
        yield str((crate / "Cargo.toml").relative_to(ROOT))
        for path in sorted((crate / "src").rglob("*.rs")):
            yield str(path.relative_to(ROOT))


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
            ("mise", "run", "verification:hydro", "--", "--test-threads=1"),
            (
                *hydro["sources"],
                hydro["entrypoint"],
                "projects/hydro-verification/Cargo.toml",
                "rsworkspace/Cargo.toml",
                *hydro_inputs(),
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
        p: digest(artifact(ROOT / p))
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
        # Serial libtest output can include a cold build after the test name.
        # Older runs put the test name after the two adjacent Hydro lines.
        name = rf"test {re.escape(test)} \.\.\."
        block = (
            rf"test <unknown> \.\.\.[^\n]*exhaustive inputs: ([0-9]+)\n"
            rf"{re.escape(label)}: ([0-9]+) Hydro executions of production deciders"
        )
        single(rf"^{name} ", text)
        if re.search(rf"^{name} ok$", text, re.MULTILINE):
            exhaustive, reported = single(rf"^{block}\n{name} ok$", text)
        else:
            section = single(rf"^{name} ((?s:.*?))\nok$", text)
            if re.search(r"^test (?!<unknown>)", section, re.MULTILINE):
                raise ValueError("ambiguous Hydro scenario")
            exhaustive, reported = single(rf"^{block}\Z", section)
        if int(exhaustive) != int(reported):
            raise ValueError("Hydro scenario count mismatch")
        counts[label] = int(reported)
    single(
        r"^test result: ok\. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;.*$",
        text,
    )
    if (
        counts != ORDERS
        or text.count("exhaustive inputs:") != len(ORDERS)
        or text.count(" Hydro executions of production deciders") != len(ORDERS)
        or len(re.findall(r"^test result:", text, re.MULTILINE)) != 1
    ):
        raise ValueError("incomplete or unexpected Hydro exploration")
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
    def regular(name, flags):
        return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK)

    if path.is_relative_to(ROOT) and path.resolve() != path:
        raise ValueError("linked producer artifact")
    try:
        with open(path, "rb", opener=regular) as source:
            info = os.fstat(source.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_OUTPUT:
                raise ValueError("invalid producer artifact")
            data = source.read(MAX_OUTPUT + 1)
            if len(data) != info.st_size or not os.path.samestat(info, path.lstat()):
                raise ValueError("changed producer artifact")
            return data
    except OSError as error:
        raise ValueError("invalid producer artifact") from error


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


def put(store, data, *, before_publish=None):
    if len(data) > MAX_OUTPUT or store.is_symlink():
        raise ValueError("invalid evidence directory or object size")
    store.mkdir(mode=0o700, parents=True, exist_ok=True)
    key = digest(data)
    path = store / key
    if path.exists() and before_publish is None:
        if get(store, key) != data:
            raise ValueError("conflicting evidence object")
        return key
    with NamedTemporaryFile(dir=store, prefix=".pending-") as staged:
        staged.write(data)
        staged.flush()
        os.fsync(staged.fileno())
        if artifact(Path(staged.name)) != data:
            raise ValueError("corrupt staged object")
        directory = os.open(store, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            if before_publish:
                fcntl.flock(directory, fcntl.LOCK_EX)
                before_publish(os.fstat(staged.fileno()).st_mtime_ns)
            # Link is create-only. A concurrent writer may win with the same bytes.
            try:
                os.link(staged.name, path, follow_symlinks=False)
            except FileExistsError:
                pass
            if get(store, key) != data:
                raise ValueError("conflicting evidence object")
            os.fsync(directory)
        finally:
            os.close(directory)
    return key


def get(store, key):
    if not isinstance(key, str) or not re.fullmatch("[a-f0-9]{64}", key):
        raise ValueError("invalid object key")
    if store.is_symlink():
        raise ValueError("linked evidence directory")
    data = artifact(store / key)
    if digest(data) != key:
        raise ValueError("corrupt object")
    return data


def _latest(store, name):
    from diagnostics import newest

    latest, truncated = newest(store)
    if truncated:
        raise ValueError("incomplete evidence index")
    return latest.get(name)


def collect(store, name, timeout, *, qualification=None):
    program = programs()[name]
    previous = _latest(store, name)
    before = fingerprint(program)
    start = time.monotonic_ns()
    output, files = capture(program, timeout)
    elapsed = time.monotonic_ns() - start
    result = observe(program.method, output.decode(), files)
    if before != fingerprint(program):
        raise ValueError("inputs changed during execution")
    # Keep source files outside the receipt scan, including arbitrary JSON inputs.
    if store.is_symlink():
        raise ValueError("linked evidence directory")
    store.mkdir(mode=0o700, parents=True, exist_ok=True)
    for path, expected in before.items():
        if put(store / "inputs", artifact(ROOT / path)) != expected:
            raise ValueError("inputs changed during retention")
    packet = {
        "schema": 2,
        "producer": name,
        "program": asdict(program),
        "inputs": before,
        "observation": result,
        "output": put(store, output),
        "artifacts": {name: put(store, data) for name, data in files.items()},
        "duration_ns": elapsed,
    }

    if qualification is not None:
        if not isinstance(qualification, str) or not re.fullmatch(
            "[a-f0-9]{64}", qualification
        ):
            raise ValueError("invalid merge qualification")
        packet["qualification"] = qualification

    def confirm(stamp):
        if _latest(store, name) != previous:
            raise ValueError("a newer receipt was published during execution")
        if previous and stamp <= previous[0]:
            raise ValueError("cannot order receipt after its predecessor")
        if _validate(store, packet):
            raise ValueError("inputs changed before publication")

    from diagnostics import MAX_PACKET

    raw = encode(packet)
    if len(raw) > MAX_PACKET:
        raise ValueError("receipt exceeds the evidence index limit")
    return put(store, raw, before_publish=confirm)


def _validate(store, packet):
    fields = {
        "schema", "producer", "program", "inputs", "observation",
        "output", "artifacts", "duration_ns",
    }
    if not isinstance(packet, dict) or packet.keys() - {"qualification"} != fields:
        raise ValueError("unexpected or missing receipt fields")
    if type(packet["schema"]) is not int or packet["schema"] not in (1, 2):
        raise ValueError("unsupported receipt schema")
    if type(packet["duration_ns"]) is not int or not 0 <= packet["duration_ns"] < 2**63:
        raise ValueError("invalid duration_ns")
    if "qualification" in packet and (
        not isinstance(packet["qualification"], str)
        or not re.fullmatch("[a-f0-9]{64}", packet["qualification"])
    ):
        raise ValueError("invalid merge qualification")
    name = packet["producer"]
    program = programs().get(name) if isinstance(name, str) else None
    if not program or encode(packet["program"]) != encode(asdict(program)):
        raise ValueError("unexpected producer or program")
    inputs = packet["inputs"]
    if not isinstance(inputs, dict) or not all(
        isinstance(value, str) and re.fullmatch("[a-f0-9]{64}", value)
        for value in inputs.values()
    ):
        raise ValueError("invalid direct input digests")
    required = set()
    if program.method == owner.STORE:
        required = owner.ARTIFACTS | {"manifest.json"}
    elif program.method in owner.SOURCES:
        required = {"result.json"}
    refs = packet["artifacts"]
    if not isinstance(refs, dict) or refs.keys() != required:
        raise ValueError("invalid evidence artifact inventory")
    artifacts = {name: get(store, value) for name, value in refs.items()}
    output = get(store, packet["output"]).decode()
    if packet["schema"] == 2:
        for key in inputs.values():
            get(store / "inputs", key)
    now = fingerprint(program)
    if inputs.keys() != now.keys():
        raise ValueError("invalid direct input inventory")
    if packet["schema"] == 1 and inputs[RUNNER] == now[RUNNER]:
        raise ValueError("current receipts require retained direct inputs")
    observed = observe(program.method, output, artifacts)
    if encode(observed) != encode(packet["observation"]):
        raise ValueError("observations do not match retained output")
    return sorted(k for k in now if now[k] != inputs[k])


def inspect(store, key):
    raw = get(store, key)
    packet = json.loads(raw, object_pairs_hook=unique_fields)
    if encode(packet) != raw:
        raise ValueError("noncanonical receipt encoding")
    changed = _validate(store, packet)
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
