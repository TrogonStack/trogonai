"""Qualify the reviewed ResumeSchedule change on a clean merged checkout."""

import argparse
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from tempfile import TemporaryDirectory

import evidence as ev
from catalog import unique_fields

sys.path.insert(0, str(Path(__file__).resolve().parent / "integrations"))
try:
    import candidate
    import implementation
    from build_component import RESUME, git
    from local import Rejected, require, run
finally:
    sys.path.pop(0)

REQUIRED = (
    "scheduler-proof",
    "journal-source-proof",
    "decider-store",
    "scheduler-journal",
    "journal-tlc",
    "journal-lean",
    "hydro",
)
TIMEOUT = 3600
STORE = ev.ROOT / ".trogonai/verification/merged"


def repository(*args):
    return git(ev.ROOT, *args)


@dataclass(frozen=True)
class Revision:
    base: str
    merged: str
    candidate: str

    def clean(self):
        require(
            repository("rev-parse", "HEAD").decode().strip() == self.merged,
            "HEAD differs from the approved merge",
        )
        require(
            not repository("status", "--porcelain=v1", "--untracked-files=normal"),
            "use a clean checkout of the approved merge",
        )

    def plan(self):
        require(
            all(re.fullmatch("[0-9a-f]{40}", ref) for ref in (self.base, self.merged))
            and re.fullmatch("[0-9a-f]{64}", self.candidate),
            "expected full Git commits and a lowercase candidate SHA-256",
        )
        self.clean()
        repository("merge-base", "--is-ancestor", self.base, self.merged)
        changed = repository(
            "diff-tree",
            "-r",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            "-z",
            self.base,
            self.merged,
        )
        require(
            changed == RESUME.encode() + b"\0",
            "expected only the reviewed ResumeSchedule change",
        )
        for revision in (self.base, self.merged):
            entry = repository("ls-tree", revision, "--", RESUME)
            require(
                entry.startswith(b"100644 blob "), "unexpected ResumeSchedule file mode"
            )
        source = repository("cat-file", "blob", f"{self.merged}:{RESUME}")
        require(
            ev.digest(source) == self.candidate
            and source == ev.artifact(ev.ROOT / RESUME),
            "merged bytes differ from the reviewed candidate",
        )
        implementation.check_scope(
            repository("cat-file", "blob", f"{self.base}:{RESUME}"), source
        )
        programs = ev.programs()
        require(
            programs.keys() == set(REQUIRED), "review the changed producer inventory"
        )
        paths = repository("ls-files", "-v", "-z").split(b"\0")[:-1]
        require(
            all(item.startswith(b"H ") for item in paths),
            "hidden or sparse index entries",
        )
        tracked = {item[2:].decode() for item in paths}
        inputs = {name: ev.fingerprint(program) for name, program in programs.items()}
        require(
            all(files.keys() <= tracked for files in inputs.values()),
            "untracked producer input",
        )
        require(
            inputs["scheduler-proof"].get(RESUME) == self.candidate,
            "candidate outside proof inputs",
        )
        return {
            "schema": 1,
            "base": self.base,
            "merged": self.merged,
            "tree": repository("rev-parse", "HEAD^{tree}").decode().strip(),
            "candidate": self.candidate,
            "changed": [RESUME],
            "required": list(REQUIRED),
            "direct": sorted(name for name, files in inputs.items() if RESUME in files),
            "fingerprints": {
                name: ev.digest(ev.encode(files)) for name, files in inputs.items()
            },
        }


def regress(revision):
    with TemporaryDirectory() as temp:
        workspace = Path(temp) / "rsworkspace"
        candidate.prepare(workspace)
        source = workspace / candidate.DECIDE
        tests = source.with_suffix("") / "tests.rs"
        original = repository(
            "cat-file",
            "blob",
            f"{revision.merged}:{candidate.TESTS.relative_to(ev.ROOT)}",
        )
        require(
            tests.read_bytes() == original
            and ev.digest(source.read_bytes()) == revision.candidate,
            "unexpected Scheduler regression inputs",
        )
        run(
            ["rustfmt", "--edition", "2024", "--check", candidate.DECIDE], cwd=workspace
        )
        tests.write_bytes(original + implementation.ORACLE)
        outcomes = candidate.regression(workspace, "candidate")
        implementation.check_regressions(outcomes)
        require(
            tests.read_bytes() == original + implementation.ORACLE
            and ev.digest(source.read_bytes()) == revision.candidate,
            "regression inputs changed",
        )
        return outcomes


def read(store, key):
    raw = ev.get(store, key)
    value = json.loads(raw, object_pairs_hook=unique_fields)
    require(
        isinstance(value, dict) and ev.encode(value) == raw,
        "invalid merged evidence object",
    )
    return value


def collect(store, name, binding):
    if name in ev.owner.SOURCES:
        ev.run_bounded(
            ("mise", "run", "verification:" + name), TIMEOUT, os.environ.copy()
        )
    key = ev.collect(store, name, TIMEOUT)
    packet = read(store, key)
    return ev.put(store, ev.encode(dict(packet, qualification=binding)))


def verify_packet(store, name, key, plan, binding):
    packet = ev.inspect(store, key)
    require(
        packet["producer"] == name
        and packet.get("qualification") == binding
        and not packet["changed"]
        and ev.digest(ev.encode(packet["inputs"])) == plan["fingerprints"][name],
        "receipt belongs to different inputs or a different merge",
    )
    if name == ev.owner.STORE:
        ev.recheck_store(store, key)
    if name not in ev.owner.SOURCES:
        return
    owner = ev.get(store, packet["artifacts"]["result.json"])
    data = ev.owner.decoded(owner)
    identity = data["inputs"]
    revision = (
        identity["revision"] if name == "scheduler-proof" else data["verified_revision"]
    )
    require(
        revision == plan["merged"]
        and identity["files_sha256"][RESUME] == plan["candidate"],
        "owner proof covers another revision or candidate",
    )
    require(
        identity["files_sha256"].keys()
        <= set(repository("ls-files", "-z").decode().split("\0")),
        "owner proof includes untracked source inputs",
    )
    if name == "scheduler-proof":
        require(
            {"removalPreventsResume", "incompleteCanResume"}
            <= set(packet["observation"]["inventory"]),
            "missing removal or successful resume theorem",
        )
    program = ev.programs()[name]
    output, files = ev.capture(program, TIMEOUT)
    require(files["result.json"] == owner, "owner proof was replaced")
    observed = ev.observe(program.method, output.decode(), files)
    require(
        ev.encode(observed) == ev.encode(packet["observation"]),
        "proof controls changed",
    )


def qualify(revision, store, receipt=None):
    plan = revision.plan()
    require(
        not any(os.environ.get(k) for k in ("CI", "GITHUB_ACTIONS")),
        "Hydro is local only",
    )
    require(
        not os.environ.get("BUILD_WORKSPACE_DIRECTORY"),
        "Hydro requires the merged mise checkout",
    )
    require(not store.is_symlink(), "expected an evidence directory without links")
    if receipt is None:
        store.mkdir(parents=True, mode=0o700, exist_ok=True)
    permissions = store.stat()
    require(
        store.is_dir()
        and permissions.st_uid == os.getuid()
        and not permissions.st_mode & 0o077,
        "use a private evidence directory (0700)",
    )
    binding = ev.digest(ev.encode(plan))
    if receipt is None:
        print("Checking merged Scheduler regressions", file=sys.stderr, flush=True)
        results = ev.put(
            store, ev.encode({"qualification": binding, "tests": regress(revision)})
        )
        receipts = {}
        for name in REQUIRED:
            print(f"Running {name}", file=sys.stderr, flush=True)
            revision.clean()
            receipts[name] = collect(store, name, binding)
    else:
        report = read(store, receipt)
        results, receipts = report["regressions"], report["receipts"]
        require(
            ev.encode(report)
            == ev.encode(dict(plan, regressions=results, receipts=receipts))
            and receipts.keys() == set(REQUIRED),
            "merged report does not match the required checks for this revision",
        )
    regression = read(store, results)
    require(
        regression["qualification"] == binding, "regressions belong to another merge"
    )
    implementation.check_regressions(regression["tests"])
    for name in REQUIRED:
        print(f"Checking {name}", file=sys.stderr, flush=True)
        verify_packet(store, name, receipts[name], plan, binding)
    require(revision.plan() == plan, "inputs changed during merged qualification")
    report = dict(plan, regressions=results, receipts=receipts)
    return dict(report, receipt=receipt or ev.put(store, ev.encode(report)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("plan", "run", "check"))
    parser.add_argument("--base", required=True)
    parser.add_argument("--merged", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--store", type=Path, default=STORE)
    parser.add_argument("--receipt")
    args = parser.parse_args()
    if (args.action == "check") != (args.receipt is not None):
        parser.error("supply --receipt only and always with check")
    os.umask(0o077)
    revision = Revision(args.base, args.merged, args.candidate)
    try:
        result = (
            revision.plan()
            if args.action == "plan"
            else qualify(revision, args.store.absolute(), args.receipt)
        )
        print(ev.encode(result).decode())
    except Rejected as error:
        parser.exit(1, f"Merged verification blocked: {error}\n")
    except (
        KeyError,
        AttributeError,
        RecursionError,
        TypeError,
        OSError,
        ValueError,
        subprocess.SubprocessError,
    ) as error:
        parser.exit(
            1,
            f"Merged verification blocked ({type(error).__name__}). Check inputs and producer evidence.\n",
        )


if __name__ == "__main__":
    main()
