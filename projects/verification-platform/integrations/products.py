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
import harness_failure
import implementation
from local import Rejected, broker, digest, read, ref, require, run, write

STAGES = {
    "design": ("atlas.json", "issuer.pem", "verification.json", "source.json"),
    "issue": ("issue.json", "link.json"),
    "claim": ("claim.json",),
    "patch": harness_failure.OUTPUTS,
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


def manifest_version(project):
    require(isinstance(project, str) and re.fullmatch(r"[a-z][a-z0-9-]{0,62}", project),
            "invalid product project")
    return 1 if project.startswith("rehearsal-") else 2


def load(state, project=None, *, initialize=False):
    if not (state / MANIFEST).exists():
        require(initialize and project and not any(state.iterdir()), "missing product manifest or nonempty state")
        write(state / MANIFEST, {"format": manifest_version(project), "project": project,
                                 "stages": [], "files": {}, "elapsed_ms": {}})
    journal = read(state / MANIFEST)
    name = journal["project"]
    require(type(journal["format"]) is int and journal["format"] == manifest_version(name)
            and (project is None or project == name), "wrong product format or project")
    stages = journal["stages"]
    require(list(STAGES)[:len(stages)] == stages and journal["files"] == hashes(state, stages)
            and set(journal["elapsed_ms"]) == set(stages)
            and all(type(ms) is int and ms >= 0 for ms in journal["elapsed_ms"].values()),
            "product receipt has changed")
    return journal


def adapter(project):
    return candidate if project.startswith("rehearsal-") else implementation


def inputs(state, project):
    source = read(state / "source.json")
    identity = candidate.identity(source["revision"])
    if adapter(project) is implementation:
        identity["request"] = source["request"]
    require(source == identity, "source receipt changed")
    return source, adapter(project).scope(project, design.verify(state, project), source)


def inspect(state, journal, until="complete"):
    project = journal["project"]
    complete = journal["stages"] == list(STAGES)
    require(complete or until == "design" and "design" in journal["stages"], "product run incomplete")
    source, scope = inputs(state, project)
    mode = adapter(project)
    observed = {**scope, "local": True, "complete": complete,
                "rehearsal": mode is candidate, "provider": mode.PROVIDER,
                "source_ref": ref(source), "resume_digest": source["resume_digest"],
                "elapsed_ms": journal["elapsed_ms"]}
    if mode is implementation:
        observed.update(revision=source["revision"], issuer_digest=design.issuer_digest(state / "issuer.pem"))
        if "issue" in journal["stages"]:
            scope = implementation.bound_scope(state, scope)
            observed["request_ref"] = scope["request_ref"]
    if not complete:
        return observed
    task = assignment.inspect(state, scope)
    if mode is implementation:
        require(read(state / "launch.json") == task["launch_key"], "wrong Harness operation")
    outputs = mode.inspect(state, task["launch_key"], source)
    completion = assignment.confirm(state, task, {**task, **outputs})
    return {**observed, **task, **outputs, "completion_ref": completion,
            "board_issue": int(read(state / "issue.json")["number"])}


def collect(state, args):
    project, until = args.project, args.operation
    atlas = args.atlas.resolve() if args.atlas else None
    mode = adapter(project)
    if mode is candidate:
        require(not any((args.bundle, args.issuer, args.model_file, args.request)),
                "use a project outside rehearsal- for an offline implementation")
    elif until != "design":
        require(args.request and re.fullmatch("[a-f0-9]{64}", args.request),
                "supply --request from the implementation decision")
    journal = load(state, project, initialize=mode is candidate or until == "design")
    if mode is implementation and until != "design":
        require(not harness_failure.interrupted(state),
                "Harness outcome unknown, preserve this run and inspect the Board assignment. Do not replay this launch.")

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
    if mode is implementation and until == "design" and "design" in done:
        if args.bundle:
            require(read(args.bundle) == read(state / "atlas.json"), "Atlas export changed")
        if args.issuer:
            require(design.issuer_digest(args.issuer) == design.issuer_digest(state / "issuer.pem"),
                    "Atlas issuer changed")
        if args.model_file:
            require(implementation.profile(args.model_file) == read(state / "source.json")["request"]["profile"],
                    "model or implementation tools changed since design")
    if "complete" in done:
        packet = inspect(state, journal)
        require(not args.request or packet["request_ref"] == args.request, "wrong implementation request")
        return packet
    with broker(state) as nats:
        if "design" not in done:
            require(atlas is not None, "--atlas must point to the built Atlas checkout")
            with stage("design"):
                source = candidate.identity(run(["git", "rev-parse", "HEAD"]).decode().strip())
                if mode is candidate:
                    design.publish_local(state, project, atlas, nats)
                else:
                    source["request"] = {"task": implementation.task_for(candidate.SOURCE.read_bytes()),
                                         "profile": implementation.profile(args.model_file)}
                    design.import_signed(state, project, atlas, args.bundle, args.issuer)
                write(state / "source.json", source)
        source, scope = inputs(state, project)
        if until == "design":
            return inspect(state, journal, "design")
        if mode is implementation:
            scope = implementation.bound_scope(state, scope, args.request)
            if "issue" in done:
                require(assignment.brief(scope) == read(state / "issue.json")["body"],
                        "wrong implementation request")
            if until == "run" and "patch" not in done and not (state / "launch.json").exists():
                require(implementation.profile(args.model_file) == source["request"]["profile"],
                        "model or implementation tools changed since design")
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
                        mode.inspect(state, launch, source)
                    else:
                        def authorize():
                            assignment.check_lease(state, board)
                            write(marker, launch)

                        if mode is candidate:
                            candidate.execute(state, launch, authorize)
                        else:
                            implementation.execute(state, launch, authorize, source, args.model_file)
            outputs = mode.inspect(state, task["launch_key"], source)
            with stage("complete"):
                assignment.complete(state, board, {**task, **outputs})
                assignment.confirm(state, task, {**task, **outputs})
    return inspect(state, load(state, project))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("export", "design", "issue", "run", "inspect"))
    parser.add_argument("--state", type=Path, required=True)
    parser.add_argument("--atlas", type=Path)
    parser.add_argument("--project")
    parser.add_argument("--bundle", type=Path, help="signed Atlas model")
    parser.add_argument("--issuer", type=Path, help="trusted Atlas public key")
    parser.add_argument("--model-file", type=Path, help="local GGUF model supporting tool calls")
    parser.add_argument("--request", help="committed implementation request digest")
    parser.add_argument("--until", choices=("design", "complete"), default="complete")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        with locked(args.state, args.operation != "inspect"):
            state = args.state.resolve()
            if args.operation == "inspect":
                result = inspect(state, load(state, args.project), args.until)
                require(args.request is None or result.get("request_ref") == args.request,
                        "wrong implementation request")
            else:
                require(args.until == "complete", "only inspect accepts --until")
                require(args.project and re.fullmatch(r"[a-z][a-z0-9-]{0,62}", args.project),
                        "supply a lowercase Atlas project slug")
                if args.operation == "export":
                    require(args.atlas and not any(state.iterdir()), "export needs --atlas and a fresh directory")
                    with broker(state) as nats:
                        result = design.publish_local(state, args.project, args.atlas.resolve(), nats)
                else:
                    result = collect(state, args)
        print(json.dumps(result, sort_keys=True))
    except (OSError, ValueError, KeyError, TypeError, HTTPException, subprocess.SubprocessError) as error:
        message = str(error) if isinstance(error, Rejected) else type(error).__name__
        print(f"Product receipts unavailable ({message})", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
