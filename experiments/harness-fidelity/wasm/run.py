"""Link checks and opaque I/O for the WASM trial. All task verdicts come from the guest."""

import argparse
import hashlib
import json
import os
import subprocess
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[2]
OUT = ROOT / "target/wasm32-unknown-unknown/debug"
WASM = OUT / "linked.wasm"
TRIAL = OUT / "composition_trial.component.wasm"
PLUGS = {
    "provider": OUT / "trial_provider.component.wasm",
    "utility": OUT / "composition_utility.component.wasm",
}
FLAGS = ["-C", "cache=y", "-W", "fuel=800000000", "-W", "max-wasm-stack=8388608"]
# The two orders share no guest or checkpoint. Time includes process startup and JIT.
PAIRS = [
    ("mixed", "pi-command"),
    ("long-mixed", "long-pi"),
    ("mixed", "user-guidance"),
    ("valid", "malformed"),
    ("file-allowed", "file-denied"),
    ("unchecked", "early"),
    ("pi", "overlap"),
    ("mixed", "missing-tool"),
    ("mixed", "bad-plan"),
    ("mixed", "bad-pin"),
    *[(name, name + "-denied") for name in ("ordinary", "pi", "freehand", "mixed")],
]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def sources():
    """Hash local source changes including new, untracked source files."""
    changes = {}
    for args in (
        ("diff", "--name-only", "HEAD"),
        ("ls-files", "-o", "--exclude-standard"),
    ):
        files = (
            subprocess.check_output(["git", *args, "-z"], cwd=REPO).decode().split("\0")
        )
        for name in filter(None, files):
            path = REPO / name
            if name.endswith(
                (".rs", ".toml", ".lock", ".py", ".wit", ".sh", ".proto")
            ) or (path.parent == ROOT and path.suffix == ".json"):
                changes[name] = digest(path.read_bytes()) if path.is_file() else None
    return digest(json.dumps(changes, sort_keys=True).encode())


def world(path):
    wit = output("wasm-tools", "component", "wit", path)
    body = wit.split("world root {", 1)[1].split("}", 1)[0]
    return [line.strip() for line in body.splitlines() if line.strip()]


def inspect():
    run = "export run: func(input: string) -> string;"
    expected = {WASM: [run], TRIAL: []}
    for name, path in PLUGS.items():
        interface = f"trogon:trial/{name}@0.1.0;"
        expected[TRIAL].append("import " + interface)
        expected[path] = ["export " + interface]
    expected[TRIAL].append(run)
    artifacts = {}
    for path, declarations in expected.items():
        actual = world(path)
        if actual != declarations:
            raise RuntimeError(f"unexpected WIT surface in {path.name}")
        artifacts[path.name] = {"sha256": digest(path.read_bytes()), "world": actual}
    relinked = OUT / "relinked.wasm"
    args = ["wac", "plug", TRIAL]
    for path in PLUGS.values():
        args.extend(["--plug", path])
    output(*args, "-o", relinked)
    if relinked.read_bytes() != WASM.read_bytes():
        raise RuntimeError("loaded component differs from the inspected bindings")
    return artifacts


def missing_import(name):
    partial = OUT / f"without-{name}.wasm"
    (other,) = (path for key, path in PLUGS.items() if key != name)
    output("wac", "plug", TRIAL, "--plug", other, "-o", partial)
    result = subprocess.run(
        ["wasmtime", "run", *FLAGS, "--invoke", 'run("")', partial],
        capture_output=True,
        text=True,
        timeout=90,
        check=False,
    )
    reason = f"component imports instance `trogon:trial/{name}@0.1.0`"
    if not result.returncode or reason not in result.stderr:
        raise RuntimeError(f"missing {name} did not cause the expected link failure")
    return {
        "missing": name,
        "refused": reason,
        "world": world(partial),
        "sha256": digest(partial.read_bytes()),
    }


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON key")
    return result


def load(path):
    return json.loads(path.read_bytes(), object_pairs_hook=_unique)


def catalog():
    return load(ROOT / "agents.json")


def guest(payload, *, prefix="", artifact=None, flags=FLAGS, timeout=180):
    """One closed guest call. Keep runtime errors distinct from guest refusals."""
    if digest(WASM.read_bytes()) != (
        payload["artifact"] if artifact is None else artifact
    ):
        raise RuntimeError("loaded component changed")
    raw = json.dumps(payload, separators=(",", ":"), allow_nan=False).encode()
    if prefix == "replay-":
        raw = zlib.compress(raw)
    wave = 'run("' + prefix + raw.hex() + '")'
    started = time.monotonic()
    try:
        result = subprocess.run(
            ["wasmtime", "run", *flags, "--invoke", wave, WASM],
            text=True,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
        if result.returncode:
            record = {
                "host_error": "Wasmtime invocation failed",
                "exit": result.returncode,
            }
        else:
            record = json.loads(
                bytes.fromhex(json.loads(result.stdout)), object_pairs_hook=_unique
            )
            if not isinstance(record, dict):
                raise TypeError("invalid guest result")
    except subprocess.TimeoutExpired:
        record = {"host_error": "Wasmtime timeout"}
    except (TypeError, ValueError, OSError):
        record = {"host_error": "invalid runtime response"}
    record["elapsed_seconds"] = time.monotonic() - started
    return record


def prepare(registration, session, cwd, artifact):
    response = guest(
        {
            "registration": registration,
            "session": session,
            "cwd": cwd,
            "artifact": artifact,
        },
        prefix="prepare-",
    )
    plan = response.get("plan")
    if (
        "error" in response
        or "host_error" in response
        or not isinstance(plan, str)
        or not plan
        or len(plan) % 2
        or any(c not in "0123456789abcdef" for c in plan)
    ):
        raise RuntimeError("guest plan preparation failed")
    return plan


def matches_plan(record, registration, plan):
    if "error" in record or "host_error" in record or record.get("plan") != plan:
        return False
    # Distinguish JSON true, 1 and 1.0 when checking the echoed configuration.
    fields = {key: record.get(key) for key in ("agent", "revision", "settings")}
    return json.dumps(fields, sort_keys=True) == json.dumps(
        registration, sort_keys=True
    )


def _workload(name, config):
    trial = config["trials"][name]
    return trial["case"], config["agents"][trial["agent"]]


def _turn(workload, registration, plan, artifact, checkpoint=None, receipt=None):
    record = guest(
        {
            "case": workload,
            "registration": registration,
            "plan": plan,
            "artifact": artifact,
            "checkpoint": checkpoint,
            "receipt": receipt,
        }
    )
    refusal = workload in {"bad-plan", "bad-pin", "missing-tool"}
    if (
        record.get("case") != workload
        or bool(record.get("refused")) != refusal
        or not matches_plan(record, registration, None if refusal else plan)
    ):
        record["passed"] = False
        record["observer_error"] = "unexpected workload or plan evidence"
    return record


def invoke(case, artifact, checkpoint=None, receipt=None):
    workload, registration = _workload(case, catalog())
    plan = prepare(registration, "AAAAAAAAAAAA", "/work", artifact)
    return _turn(workload, registration, plan, artifact, checkpoint, receipt)


def exercise(workload, registration, artifact):
    plan = prepare(registration, "AAAAAAAAAAAA", "/work", artifact)
    first = _turn(workload, registration, plan, artifact)
    turns = [first]
    if first.get("passed") is True and first.get("checkpoint"):
        turns.append(
            _turn(
                workload,
                registration,
                plan,
                artifact,
                first["checkpoint"],
                first.get("receipt"),
            )
        )
    return {
        "workload": workload,
        "registration": registration,
        "plan": plan,
        "turns": turns,
    }


def suite():
    for pair in PAIRS:
        yield from pair
        yield from reversed(pair)
    yield from ("compact", "long-freehand", "long-freehand", "compact")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("names", nargs="*", help="trial names from agents.json")
    parser.add_argument(
        "--agent", type=Path, help="external registration for an edit and restart"
    )
    parser.add_argument(
        "--no-build", action="store_true", help="reuse the linked component"
    )
    args = parser.parse_args(argv)
    if args.agent and args.names:
        parser.error(
            "--agent selects the standard edit workload and takes no trial names"
        )
    os.umask(0o077)
    directory = REPO / ".trogonai/analysis"
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"wasm-trial-{time.time_ns()}.internal.trogonai.md"
    print("Private capture", path.name, flush=True)
    with path.open("x", encoding="utf8") as log:

        def save(row):
            log.write(json.dumps(row, separators=(",", ":")) + "\n")
            log.flush()

        revision = output("git", "rev-parse", "HEAD")
        fingerprint = sources()
        if args.agent:
            registration = load(args.agent)
            selections = [("external", "edit", registration)]
        else:
            config = catalog()
            if set(args.names) - config["trials"].keys():
                parser.error("unknown trial name")
            selections = [
                (name, *_workload(name, config)) for name in args.names or suite()
            ]
        if not args.no_build:
            subprocess.run([ROOT / "build.sh"], cwd=ROOT, check=True)
        artifacts = inspect()
        artifact = artifacts[WASM.name]["sha256"]
        save(
            {
                "revision": revision,
                "changes": fingerprint,
                "artifacts": artifacts,
                "runtime": output("wasmtime", "--version"),
                "flags": FLAGS,
                "concurrency": 1,
                "started": time.time(),
                "mode": "selected" if args.names or args.agent else "paired",
            }
        )
        for name in PLUGS:
            save(missing_import(name))
            print("Link refused without", name, flush=True)
        failed = 0
        for index, (case, workload, registration) in enumerate(selections, 1):
            try:
                result = exercise(workload, registration, artifact)
            except RuntimeError as error:
                result = {"error": str(error), "workload": workload, "turns": []}
            save({"index": index, "case": case, **result})
            turns = result["turns"]
            passed = bool(turns) and all(t.get("passed") is True for t in turns)
            if workload == "edit":
                passed = passed and len(turns) == 2 and turns[1].get("resume") is True
            failed += int(not passed)
            print(index, case, "PASS" if passed else "FAIL", len(turns), flush=True)
        if (
            sources() != fingerprint
            or output("git", "rev-parse", "HEAD") != revision
            or digest(WASM.read_bytes()) != artifact
        ):
            raise RuntimeError("source changed during measurement")
        save({"failed": failed, "finished": time.time()})
        return int(bool(failed))


if __name__ == "__main__":
    raise SystemExit(main())
