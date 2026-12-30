"""Exercise an external registration on an already linked component."""

import argparse
import json
import os
import time
from pathlib import Path

import run

SESSION = "AAAAAAAAAAAA"
IDENTITY = {"agent", "plan", "checkpoint", "receipt"}


class Failure(Exception):
    """Only fixed messages from the observer may reach the console."""


def require(ok, message):
    if not ok:
        raise Failure(message)


def behavior(turns):
    return [{k: v for k, v in t.items() if k not in IDENTITY} for t in turns]


def effects(turns):
    return [
        (t["app"], [f for f in t["facts"] if f["type"] == "FileChanged"]) for t in turns
    ]


def required(turns):
    tools = turns[0]["requests"][0]["tools"]
    require(
        [t["name"] for t in tools] == ["read", "bash", "edit", "write"],
        "wrong file tool composition",
    )
    return tools[1]["input_schema"]["required"]


def experiment(registration, artifact, save):
    def invoke(label, payload, prefix=""):
        result = run.guest(payload, prefix=prefix, artifact=artifact)
        save({"label": label, "input": payload, "result": result})
        require("host_error" not in result, f"{label} runtime failure")
        return {k: v for k, v in result.items() if k != "elapsed_seconds"}

    def prepare(label, reg):
        result = invoke(
            f"prepare {label}",
            {
                "registration": reg,
                "session": SESSION,
                "cwd": "/work",
                "artifact": artifact,
            },
            "prepare-",
        )
        require(result.get("plan") and "error" not in result, "plan not issued")
        return {
            "registration": reg,
            "plan": result["plan"],
            "case": "edit",
            "artifact": artifact,
            "checkpoint": None,
            "receipt": None,
        }

    def exercise(label, launch):
        reg = launch["registration"]
        changes = launch["case"] in ("edit", "valid")
        turns = []
        for resume in [False, True] if changes else [False]:
            t = invoke(label, launch)
            require(
                t.get("passed") is True and "error" not in t, f"{label} guest check"
            )
            require(
                run.matches_plan(t, reg, launch["plan"])
                and t["case"] == launch["case"]
                and t["session"] == SESSION
                and t["resume"] is resume,
                f"{label} admission evidence",
            )
            require(
                t["checks"] == [changes] and t["workspace_verified"] is True,
                f"{label} completion gate",
            )
            require(
                bool(t["checkpoint"]) == bool(t["receipt"]) == (changes and not resume),
                f"{label} checkpoint boundary",
            )
            turns.append(t)
            launch = launch | {"checkpoint": t["checkpoint"], "receipt": t["receipt"]}
        require(
            [len(files) for _, files in effects(turns)] == ([1, 0] if changes else [0]),
            f"{label} mutation count",
        )
        return turns

    settings = registration["settings"]
    require(settings["command"] == "FreeHand", "expected FreeHand command presentation")
    alternate = registration | {"settings": settings | {"command": "Pi"}}
    renamed = registration | {
        "agent": "alias-" + run.digest(registration["agent"].encode())[:16]
    }
    original = prepare("external", registration)
    alias = prepare("rename", renamed)
    changed = prepare("command", alternate)
    require(
        len({original["plan"], alias["plan"], changed["plan"]}) == 3,
        "distinct registrations shared a plan",
    )

    trials = {
        "external": original,
        "rename": alias,
        "command": changed,
        **{
            case: original | {"case": case}
            for case in ("edit-denied", "valid", "early")
        },
    }
    previous = {}
    for order in (list(trials), list(reversed(trials))):
        results = {label: exercise(label, trials[label]) for label in order}
        require(not previous or previous == results, "repeat behavior changed")
        baseline = results["external"]
        require(
            behavior(baseline) == behavior(results["rename"]), "rename changed behavior"
        )
        require(
            required(baseline) == ["command", "description"]
            and required(results["command"]) == ["command"],
            "command schema unchanged",
        )
        require(
            effects(baseline) == effects(results["command"]),
            "command changed file effects",
        )
        previous = results
        print("PASS", *order, flush=True)

    first = previous["external"][0]
    invalid = {
        "stale revision": original
        | {"registration": registration | {"revision": registration["revision"] + 1}},
        "edited plan": original | {"plan": original["plan"] + "00"},
        "changed settings": original | {"registration": alternate},
        "wrong component": original | {"artifact": run.digest(bytes.fromhex(artifact))},
        "switched plan on resume": changed
        | {"checkpoint": first["checkpoint"], "receipt": first["receipt"]},
    }
    for label, payload in invalid.items():
        result = invoke(label, payload)
        expected = (
            "checkpoint belongs to another plan"
            if payload["checkpoint"]
            else "agent configuration or execution plan differs from the registered trial"
        )
        require(
            result.get("error") == expected
            and not any(
                result.get(k)
                for k in (
                    "passed",
                    "requests",
                    "events",
                    "captures",
                    "facts",
                    "checkpoint",
                    "receipt",
                )
            ),
            f"{label} accepted or effects present",
        )
        print("PASS refused", label, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "registration", type=Path, nargs="?", default=run.ROOT / "hybrid.json"
    )
    path = parser.parse_args().registration
    os.umask(0o077)
    directory = run.REPO / ".trogonai/analysis"
    directory.mkdir(parents=True, exist_ok=True)
    capture = directory / f"wasm-proof-{time.time_ns()}.internal.trogonai.md"
    print("Private capture", capture.name, flush=True)
    with capture.open("x", encoding="utf8") as log:

        def save(record):
            print(json.dumps(record, separators=(",", ":")), file=log, flush=True)

        try:
            raw = path.read_bytes()
            revision = run.output("git", "rev-parse", "HEAD")
            sources = run.sources()
            artifacts = run.inspect()
            artifact = artifacts[run.WASM.name]["sha256"]
            save(
                {
                    "started": time.time(),
                    "revision": revision,
                    "changes": sources,
                    "artifacts": artifacts,
                    "flags": run.FLAGS,
                    "concurrency": 1,
                    "registration_sha256": run.digest(raw),
                    "runtime": run.output("wasmtime", "--version"),
                }
            )
            experiment(run.load(path), artifact, save)
            require(
                raw == path.read_bytes()
                and revision == run.output("git", "rev-parse", "HEAD")
                and sources == run.sources()
                and artifact == run.digest(run.WASM.read_bytes()),
                "component, sources or registration changed",
            )
        except (
            Failure,
            KeyError,
            TypeError,
            ValueError,
            OSError,
            RuntimeError,
        ) as error:
            reason = str(error) if isinstance(error, Failure) else type(error).__name__
            save({"finished": time.time(), "passed": False, "reason": reason})
            print("FAIL", reason)
            return 1
        save({"finished": time.time(), "passed": True})
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
