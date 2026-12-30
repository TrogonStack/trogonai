"""Compare an uninterrupted WASM edit with the same edit cut off before its reply."""

import json
import os
import time

import run
from prove import SESSION, Failure, effects, require


def experiment(registration, artifact, log):
    def launch(reg):
        return {
            "registration": reg,
            "plan": run.prepare(reg, SESSION, "/work", artifact),
            "artifact": artifact,
        }

    original = launch(registration)

    def invoke(label, payload, *, refusal=None):
        result = run.guest(payload)
        offset = log.tell()
        print(
            json.dumps({"label": label, "input": payload, "result": result}), file=log
        )
        log.flush()
        require("host_error" not in result, f"{label} runtime failure")
        if refusal:
            require(
                result.get("error") == refusal
                and not any(
                    result.get(key)
                    for key in ("requests", "events", "facts", "checkpoint", "passed")
                ),
                f"{label} unexpected admission",
            )
            return
        require(
            result.get("passed") is True
            and run.matches_plan(result, registration, original["plan"])
            and result.get("session") == SESSION
            and result.get("case") == payload["case"]
            and result.get("resume") is (payload["case"] == "recover"),
            f"{label} guest evidence",
        )
        if payload["case"] in ("interrupt", "recover"):
            # The producer process has exited. Reopen durable storage and relay only
            # the guest's opaque checkpoint and independent receipt to a new process.
            os.fsync(log.fileno())
            with open(log.name, encoding="ascii") as durable:
                durable.seek(offset)
                result = json.loads(durable.readline(), object_pairs_hook=run._unique)[
                    "result"
                ]
        result.pop("elapsed_seconds")
        return result

    def saved(turn):
        return {key: turn[key] for key in ("checkpoint", "receipt")}

    previous = {}
    for order in [("edit", "interrupt"), ("interrupt", "edit")]:
        results = {}
        for case in order:
            results[case] = invoke(case, original | {"case": case})
            if case == "interrupt":
                resume = original | {"case": "recover"} | saved(results[case])
                results["recover"] = invoke("recover", resume)
        baseline, cut, resumed = (results[c] for c in ("edit", "interrupt", "recover"))
        require(
            baseline["requests"] == cut["requests"]
            and baseline["facts"] == cut["facts"]
            and baseline["captures"] == cut["captures"]
            and baseline["app"] == cut["app"] == resumed["app"]
            and baseline["reply"] == resumed["reply"]
            and cut["interrupted"] is True
            and cut["reply"] is None
            and not cut["checks"]
            and cut["claims"] == resumed["prior_claims"] == 0
            and baseline["claims"] == resumed["claims"] == 1
            and baseline["checks"] == resumed["checks"] == [True]
            and [len(changes) for _, changes in effects([cut, resumed])] == [1, 0]
            and resumed["file_rule"] == "deny"
            and resumed["receipt"] != cut["receipt"]
            and not resumed["captures"]
            and len(resumed["requests"]) == 1,
            "recovered edit differs from uninterrupted execution",
        )
        require(not previous or previous == results, "repeat behavior changed")
        previous = results
        print("PASS", *order, flush=True)

    changed = launch(registration | {"revision": registration["revision"] + 1})
    refusals = [
        (
            "missing state",
            original | {"case": "recover"},
            "interruption checkpoint required only for recovery",
        ),
        ("missing receipt", resume | {"receipt": None}, "incomplete checkpoint"),
        (
            "damaged state",
            resume | {"checkpoint": cut["checkpoint"] + "00"},
            "checkpoint digest mismatch",
        ),
        ("another plan", resume | changed, "checkpoint belongs to another plan"),
        (
            "settled turn",
            resume | saved(resumed),
            "restored contract differs from previous turn",
        ),
    ]
    for label, payload, reason in refusals:
        invoke(label, payload, refusal=reason)
        print("PASS refused", label, flush=True)


def main():
    os.umask(0o077)
    directory = run.REPO / ".trogonai/analysis"
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"wasm-recovery-{time.time_ns()}.internal.trogonai.md"
    print("Private capture", path.name, flush=True)
    with path.open("x", encoding="ascii") as log:
        try:
            revision = run.output("git", "rev-parse", "HEAD")
            changes = run.sources()
            artifacts = run.inspect()
            artifact = artifacts[run.WASM.name]["sha256"]
            metadata = {
                "started": time.time(),
                "revision": revision,
                "changes": changes,
                "artifacts": artifacts,
                "flags": run.FLAGS,
                "runtime": run.output("wasmtime", "--version"),
                "concurrency": 1,
            }
            print(json.dumps(metadata), file=log, flush=True)
            experiment(run.load(run.ROOT / "hybrid.json"), artifact, log)
            require(
                revision == run.output("git", "rev-parse", "HEAD")
                and changes == run.sources()
                and artifact == run.digest(run.WASM.read_bytes()),
                "source or component changed",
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
            print(
                json.dumps(
                    {"finished": time.time(), "passed": False, "reason": reason}
                ),
                file=log,
            )
            print("FAIL", reason)
            return 1
        print(json.dumps({"finished": time.time(), "passed": True}), file=log)
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
