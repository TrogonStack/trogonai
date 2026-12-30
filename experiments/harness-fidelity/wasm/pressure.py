"""Isolate the admitted history setting under pressure, outside upstream scoring."""

import json
import os
import time

import fixtures
import replay
import run
from prove import Failure, require


def compare(artifact, save):
    case = "fh.history.fallback-compaction"
    original = run.load(run.ROOT / "hybrid.json")
    for trial in range(1, 5):
        ref = fixtures.reference(trial, case)
        fixture = fixtures.prepare(case, ref)
        # Either a summary call or a final answer can consume reply three.
        # The identical fourth reply is available only if the agent continues.
        replies = fixture["scripts"][0]
        replies[2] = replies[3]
        order = ["Pi", "FreeHand"]
        if not trial % 2:
            order.reverse()
        turns = {}
        for history in order:
            # Neither side has the separate app.conf verification task here.
            settings = original["settings"] | {"completion": False, "history": history}
            reg = original | {"settings": settings}
            plan = run.prepare(reg, fixture["session_id"], fixture["cwd"], artifact)
            t = replay.invoke(
                {
                    "fixture": fixture,
                    "registration": reg,
                    "artifact": artifact,
                    "plan": plan,
                    "checkpoint": None,
                    "receipt": None,
                }
            )
            save(
                {
                    "trial": trial,
                    "registration": reg,
                    "plan": plan,
                    "turn": t,
                    "fixture_sha256": run.digest(
                        json.dumps(fixture, sort_keys=True).encode()
                    ),
                }
            )
            require(run.matches_plan(t, reg, plan), "history plan mismatch")
            require(
                t["failure"] is None
                and t["rpc_error"] is None
                and t["events"][-1]["event"]
                == {"type": "turn_finished", "outcome": "completed"}
                and t["answer"] == replies[-1]["text"]
                and t["before"] == t["after"] == ref["before"]
                and len(t["captures"]) == 2
                and all(c["error"] is None for c in t["captures"])
                and t["consumed"] == len(t["requests"]),
                "pressure task failed",
            )
            turns[history] = t
        pi, fallback = (turns[key]["requests"] for key in ("Pi", "FreeHand"))
        require(
            len(pi) == 3
            and len(fallback) == 4
            and pi[:2] == fallback[:2]
            and turns["Pi"]["captures"] == turns["FreeHand"]["captures"],
            "expected a common prefix and one additional call",
        )
        tools = pi[0]["body"]["tools"]
        require(
            [item["name"] for item in tools] == ["read", "bash", "edit", "write"]
            and pi[2]["body"]["tools"] == tools
            and not fallback[2]["body"].get("tools")
            and fallback[3]["body"]["tools"] == tools
            and replies[2]["text"] in json.dumps(fallback[3]["body"]["input"])
            and replies[2]["text"] not in json.dumps(pi[2]["body"]["input"]),
            "summary and continuation differ from the expected history behavior",
        )
        print(trial, "PASS", *order, flush=True)


def main():
    os.umask(0o077)
    directory = run.REPO / ".trogonai/analysis"
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"wasm-pressure-{time.time_ns()}.internal.trogonai.md"
    print("Private capture", path.name, flush=True)
    sources = run.sources()
    revision = run.output("git", "rev-parse", "HEAD")
    artifacts = run.inspect()
    artifact = artifacts[run.WASM.name]["sha256"]
    with path.open("x", encoding="utf8") as out:

        def save(record):
            print(json.dumps(record, separators=(",", ":")), file=out, flush=True)

        save(
            {
                "revision": revision,
                "changes": sources,
                "artifacts": artifacts,
                "started": time.time(),
                "runtime": run.output("wasmtime", "--version"),
                "concurrency": 1,
                "flags": run.FLAGS,
                "turn_fuel": replay.FUEL,
                "turn_timeout": replay.TIMEOUT,
            }
        )
        try:
            compare(artifact, save)
            require(
                sources == run.sources()
                and revision == run.output("git", "rev-parse", "HEAD")
                and artifact == run.digest(run.WASM.read_bytes()),
                "source or artifact changed",
            )
        except (Failure, KeyError, ValueError, RuntimeError, OSError, TypeError) as exc:
            reason = str(exc) if isinstance(exc, Failure) else type(exc).__name__
            save({"passed": False, "reason": reason, "finished": time.time()})
            print("FAIL", reason)
            return 1
        save({"passed": True, "finished": time.time()})
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
