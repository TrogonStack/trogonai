"""Collect and inspect local product receipts for the Scheduler gate."""

import argparse
import fcntl
import json
import os
import re
import subprocess
import sys
import time
from contextlib import contextmanager
from http.client import HTTPException
from pathlib import Path

import assignment
import candidate
import design
from local import Rejected, broker, digest, read, ref, require, run, save, write

STAGES = {
    "design": ("atlas.json", "issuer.pem", "verification.json", "source.json"),
    "issue": ("issue.json", "link.json"),
    "claim": ("claim.json",),
    "patch": ("change.patch", "candidate.rs", "harness.json", "controls.json"),
    "complete": ("completion.json",),
}
MANIFEST = "product-receipts.json"


@contextmanager
def locked(state, create):
    if create:
        state.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(not state.is_symlink() and state.is_dir() and state.stat().st_uid == os.getuid()
            and not state.stat().st_mode & 0o077, "use an empty private state directory (0700)")
    handle = os.open(state, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(handle, (fcntl.LOCK_EX if create else fcntl.LOCK_SH) | fcntl.LOCK_NB)
        require(all(not path.is_symlink() for path in state.iterdir()), "unexpected state symlink")
        yield
    finally:
        os.close(handle)


def hashes(state, stages):
    files = {}
    for stage in stages:
        for name in STAGES[stage]:
            path = state / name
            require(path.is_file() and 0 < path.stat().st_size <= 4_000_000, "invalid receipt file")
            files[name] = digest(path.read_bytes())
    return files


def load(state, project=None, *, initialize=False):
    if not (state / MANIFEST).exists():
        require(initialize and project and not any(state.iterdir()), "missing product manifest or nonempty state")
        write(state / MANIFEST, {"format": 1, "project": project, "stages": [], "files": {}, "elapsed_ms": {}})
    journal = read(state / MANIFEST)
    name = journal["project"]
    require(journal["format"] == 1 and re.fullmatch(r"[a-z][a-z0-9-]{0,62}", name)
            and (project is None or project == name), "invalid product project")
    stages = journal["stages"]
    require(list(STAGES)[:len(stages)] == stages and journal["files"] == hashes(state, stages)
            and set(journal["elapsed_ms"]) == set(stages)
            and all(type(ms) is int and ms >= 0 for ms in journal["elapsed_ms"].values()),
            "product receipt has changed")
    return journal


def inspect(state, journal, until="complete"):
    project = journal["project"]
    complete = journal["stages"] == list(STAGES)
    require(complete or until == "design" and "design" in journal["stages"], "product run incomplete")
    source = read(state / "source.json")
    require(source == candidate.identity(source["revision"]), "source receipt changed")
    scope = candidate.scope(project, design.verify(state, project), source)
    observed = {**scope, "local": True, "complete": complete,
                "rehearsal": project.startswith("rehearsal-"), "provider": candidate.PROVIDER,
                "source_ref": ref(source), "resume_digest": source["resume_digest"],
                "elapsed_ms": journal["elapsed_ms"]}
    if not complete:
        return observed
    task = assignment.inspect(state, scope)
    outputs = candidate.inspect(state, task["launch_key"], source)
    completion = assignment.confirm(state, task, {**task, **outputs})
    return {**observed, **task, **outputs, "completion_ref": completion,
            "board_issue": int(read(state / "issue.json")["number"])}


def collect(state, project, atlas, until):
    journal = load(state, project, initialize=True)

    @contextmanager
    def stage(name):
        start = time.monotonic_ns()
        yield
        journal["elapsed_ms"][name] = (time.monotonic_ns() - start) // 1_000_000
        require(journal["files"] == hashes(state, journal["stages"]), "receipt changed during run")
        journal["stages"].append(name)
        journal["files"] = hashes(state, journal["stages"])
        write(state / MANIFEST, journal)

    done = journal["stages"]
    if "complete" in done:
        return inspect(state, journal)
    with broker(state) as nats:
        if "design" not in done:
            require(atlas is not None, "--atlas must point to the built Atlas checkout")
            with stage("design"):
                source = candidate.identity(run(["git", "rev-parse", "HEAD"]).decode().strip())
                bundle, public, checked = design.export(state, project, atlas, nats)
                write(state / "atlas.json", bundle)
                save(state / "issuer.pem", public)
                write(state / "verification.json", checked)
                write(state / "source.json", source)
                design.verify(state, project)
        source = read(state / "source.json")
        require(source == candidate.identity(source["revision"]), "source has changed")
        scope = candidate.scope(project, design.verify(state, project), source)
        if until == "design":
            return inspect(state, journal, "design")
        with assignment.gateway(state, project, nats) as board:
            if "issue" not in done:
                with stage("issue"):
                    assignment.assign(state, board, scope)
            if until == "issue":
                return {**inspect(state, journal, "design"), "issue_ref": ref(read(state / "issue.json"))}
            if "claim" not in done:
                with stage("claim"):
                    assignment.claim(state, board)
            task = assignment.inspect(state, scope)
            if "patch" not in done:
                with stage("patch"):
                    marker = state / "launch.json"
                    launch = task["launch_key"]
                    if marker.exists():
                        require(read(marker) == launch and all((state / f).is_file() for f in STAGES["patch"]),
                                "Harness outcome unknown, preserve this run and start a new project")
                        candidate.inspect(state, launch, source)
                    else:
                        def authorize():
                            assignment.check_lease(state, board)
                            write(marker, launch)

                        candidate.execute(state, launch, authorize)
            outputs = candidate.inspect(state, task["launch_key"], source)
            with stage("complete"):
                assignment.complete(state, board, {**task, **outputs})
                assignment.confirm(state, task, {**task, **outputs})
    return inspect(state, load(state, project))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("design", "issue", "run", "inspect"))
    parser.add_argument("--state", type=Path, required=True)
    parser.add_argument("--atlas", type=Path)
    parser.add_argument("--project")
    parser.add_argument("--until", choices=("design", "complete"), default="complete")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        with locked(args.state, args.operation != "inspect"):
            state = args.state.resolve()
            if args.operation == "inspect":
                result = inspect(state, load(state, args.project), args.until)
            else:
                require(args.until == "complete", "only inspect accepts --until")
                require(args.project and re.fullmatch(r"[a-z][a-z0-9-]{0,62}", args.project),
                        "supply a lowercase Atlas project slug")
                atlas = args.atlas.resolve() if args.atlas else None
                result = collect(state, args.project, atlas, args.operation)
        print(json.dumps(result, sort_keys=True))
    except (OSError, ValueError, KeyError, TypeError, HTTPException, subprocess.SubprocessError) as error:
        message = str(error) if isinstance(error, Rejected) else type(error).__name__
        print(f"Product receipts unavailable ({message})", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
