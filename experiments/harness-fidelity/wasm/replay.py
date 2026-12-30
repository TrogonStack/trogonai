"""Replay paired, frozen Responses inputs in a closed WASM component."""

import argparse
import itertools
import json
import os
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

import fixtures
import run

# isort: split
# fixtures exposes the live comparator and recorder modules on sys.path.
from compare_runs import first_diff
from observe import BUDGET_CASE
from privacy import audited_body
from runner import SYNTHETIC_API_KEY

FUEL = 30_000_000_000
BUDGET_FUEL = 20_000_000_000_000
TIMEOUT = 180
BUDGET_TIMEOUT = 1800


def _audit(case, requests):
    """Guard every retained body before it can reach a capture."""
    budget = case == BUDGET_CASE
    for request in requests:
        body = audited_body(
            json.dumps(request["body"]).encode(), (case, SYNTHETIC_API_KEY)
        )
        if budget and "input" in body:
            request["body_sha256"] = run.digest(
                json.dumps(body, sort_keys=True).encode()
            )
            request["input_count"] = len(body.pop("input"))
            request["body"] = body
        if budget and not (
            type(request.get("input_count")) is int
            and isinstance(request.get("body_sha256"), str)
            and len(request["body_sha256"]) == 64
        ):
            raise ValueError("missing budget digest")


def invoke(payload):
    """Run one prompt in a fresh process. Never log argv or unguarded stderr."""
    case = payload["fixture"]["case"]
    budget = case == BUDGET_CASE
    turn = run.guest(
        payload,
        prefix="replay-",
        flags=[
            "-C",
            "cache=y",
            "-W",
            f"fuel={BUDGET_FUEL if budget else FUEL}",
            "-W",
            "max-wasm-stack=8388608",
        ],
        timeout=BUDGET_TIMEOUT if budget else TIMEOUT,
    )
    if "host_error" in turn or "error" in turn:
        return turn
    try:
        if turn["case"] != case:
            raise ValueError("case identity mismatch")
        _audit(case, turn["requests"])
    except (KeyError, TypeError, ValueError):
        return {
            "error": "invalid or withheld guest capture",
            "elapsed_seconds": turn["elapsed_seconds"],
        }
    return turn


def compare(row, turns):
    """Keep request equality independent of effects and completion."""
    expected = [event["payload"] for event in row["events"][::2]]
    actual = [request for turn in turns for request in turn.get("requests", [])]
    diff = first_diff(expected, actual, "requests")
    continuation = row.get("continuation")
    ends = [len(expected)]
    answers = [row["answer"]]
    if continuation:
        ends.insert(0, continuation.get("first_request_count"))
        answers.append(continuation.get("answer"))
    complete_turns = len(turns) == len(ends) and all(
        t.get("case") == row["case_id"] and "error" not in t and "host_error" not in t
        for t in turns
    )
    boundary = complete_turns and all(
        type(end) is int
        and type(t.get("consumed")) is int
        and t["consumed"] == end
        and len(t.get("requests", [])) == end - previous
        for t, end, previous in zip(turns, ends, [0, *ends[:-1]], strict=True)
    )
    completed = (
        boundary
        and row.get("timeout") is False
        and row.get("returncode") == 0
        and (
            not continuation
            or (
                continuation.get("status") == "exited"
                and continuation.get("returncode") == 0
                and continuation.get("timeout") is False
            )
        )
        and all(
            "failure" in t
            and t["failure"] is None
            and "rpc_error" in t
            and t["rpc_error"] is None
            and bool(t.get("events"))
            and t["events"][-1]["event"]
            == {"type": "turn_finished", "outcome": "completed"}
            for t in turns
        )
    )
    before = complete_turns and turns[0].get("before") == row["before"]
    after = (
        complete_turns
        and turns[-1].get("after") == row["after"]
        and all(
            left.get("after") == right.get("before")
            for left, right in itertools.pairwise(turns)
        )
    )
    recovery = complete_turns and turns[-1].get("session_recovery", {}) == row.get(
        "session_recovery", {}
    )
    answer = complete_turns and [t.get("answer") for t in turns] == answers
    errors = sum(
        c.get("error") is not None for t in turns for c in t.get("captures", [])
    )
    same_requests = bool(expected) and diff is None
    effects = before and after and recovery and answer
    return {
        "same_requests": same_requests,
        "first_difference": diff.path if diff else None,
        "expected_requests": len(expected),
        "actual_requests": len(actual),
        "matched_requests": sum(
            first_diff(a, b) is None for a, b in zip(expected, actual)
        ),
        "completed": completed,
        "same_before": before,
        "same_workspace": after,
        "same_recovery": recovery,
        "same_answer": answer,
        "same_boundary": boundary,
        "same_effects": effects,
        "command_errors": errors,
        "passed": same_requests and effects and completed and not errors,
    }


def measure(trial, case_id, artifact, root=None):
    row = fixtures.reference(trial, case_id, root)
    fixture = fixtures.prepare(case_id, row)
    result = observe(trial, case_id, artifact, row, fixture)
    result["pair_digest"] = run.digest(row["pair"].encode())
    return result


def observe(trial, case_id, artifact, row, fixture):
    """Run the same admitted guest for paired and independent launches."""
    inventory = run.load(fixtures.BASE / "cases/openai-responses.json")
    styles = {
        c["case_id"]: c["style"]
        for c in inventory["cases"]
        if c["protocol"] == "openai-responses"
    }
    registration = run.catalog()["agents"][styles[case_id]]
    plan = run.prepare(registration, fixture["session_id"], fixture["cwd"], artifact)
    payload = {
        "registration": registration,
        "plan": plan,
        "fixture": fixture,
        "artifact": artifact,
        "checkpoint": None,
        "receipt": None,
    }
    turns = [invoke(payload)]
    if (
        len(fixture["prompts"]) > 1
        and run.matches_plan(turns[0], registration, plan)
        and turns[0].get("checkpoint")
        and turns[0].get("receipt")
    ):
        turns.append(
            invoke(
                {
                    **payload,
                    "checkpoint": turns[0]["checkpoint"],
                    "receipt": turns[0]["receipt"],
                }
            )
        )
    score = compare(row, turns)
    score["same_plan"] = len(turns) == len(fixture["prompts"]) and all(
        run.matches_plan(turn, registration, plan) for turn in turns
    )
    score["passed"] = score["passed"] and score["same_plan"]
    return {
        "registration": registration,
        "plan": plan,
        "trial": trial,
        "case": case_id,
        "pin": row["pin"],
        "record_sha256": row["record_sha256"],
        "script_sha256": row["script_sha256"],
        "fixture": row["fixture"],
        "model": fixture["model"],
        "trust": fixture["trust"],
        "reference_sha256": run.digest(json.dumps(row, sort_keys=True).encode()),
        "comparison": score,
        "turns": turns,
    }


def arguments(argv=None, *, description=__doc__):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("cases", nargs="*", help="case IDs, default all 51")
    parser.add_argument(
        "--trials", type=int, nargs="+", choices=range(1, 5), default=[1, 2, 3, 4]
    )
    parser.add_argument(
        "--skip-budget", action="store_true", help="omit the 1,000-step probe"
    )
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument("--references", type=Path, help="directory with ref-1 to ref-4")
    args = parser.parse_args(argv)
    inventory = fixtures.cases()
    if args.jobs < 1 or len(set(args.trials)) != len(args.trials):
        parser.error("use positive concurrency and distinct trial numbers")
    if not args.cases:
        args.cases = inventory
    if set(args.cases) - set(inventory) or len(set(args.cases)) != len(args.cases):
        parser.error("supply distinct frozen case IDs")
    if args.skip_budget:
        args.cases = [case for case in args.cases if case != BUDGET_CASE]
    if not args.cases:
        parser.error("no cases selected")
    return args


def main(argv=None):
    return collect(arguments(argv), measure, fixtures.MODE, "replay")


def collect(args, measure_case, mode, name, *, summarize=None):
    """Use identical ordering, capture privacy and runtime checks for each mode."""
    os.umask(0o077)
    directory = run.REPO / ".trogonai/analysis"
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"wasm-{name}-{time.time_ns()}.internal.trogonai.md"
    revision, sources = run.output("git", "rev-parse", "HEAD"), run.sources()
    artifacts = run.inspect()
    artifact = artifacts[run.WASM.name]["sha256"]
    print("Private capture", path.name, flush=True)
    scores = {name: [] for name in args.cases}
    pairs = {}
    with path.open("x", encoding="utf8") as stream:

        def save(record):
            stream.write(json.dumps(record, separators=(",", ":")) + "\n")
            stream.flush()

        save(
            {
                "started": time.time(),
                "revision": revision,
                "changes": sources,
                "artifacts": artifacts,
                "runtime": run.output("wasmtime", "--version"),
                "plan_flags": run.FLAGS,
                "fuel": FUEL,
                "budget_fuel": BUDGET_FUEL,
                "timeout": TIMEOUT,
                "budget_timeout": BUDGET_TIMEOUT,
                "stack": 8388608,
                "cache": True,
                "reference_image": fixtures.REFERENCE_IMAGE,
                "mode": mode,
                "audit": "retained request bodies only, guest digests budget input before export",
                "concurrency": args.jobs,
                "trials": args.trials,
                "cases": args.cases,
            }
        )
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            pending = {
                pool.submit(measure_case, trial, case, artifact, args.references): (
                    trial,
                    case,
                )
                for trial in args.trials
                for case in (args.cases if trial % 2 else reversed(args.cases))
            }
            for future in as_completed(pending):
                trial, case = pending[future]
                try:
                    result = future.result()
                except (
                    ValueError,
                    TypeError,
                    KeyError,
                    OSError,
                    RuntimeError,
                ) as error:
                    # Diagnostics must never print a full command or a rejected body.
                    result = {
                        "trial": trial,
                        "case": case,
                        "error": type(error).__name__,
                    }
                save(result)
                if "pair_digest" in result and (
                    pairs.setdefault(trial, result["pair_digest"])
                    != result["pair_digest"]
                    or len(set(pairs.values())) != len(pairs)
                ):
                    raise RuntimeError(
                        "reference pairing changed within or across trials"
                    )
                score = result.get("comparison", {})
                scores[case].append(score)
                print(
                    trial,
                    case,
                    "PASS" if score.get("passed") else "FAIL",
                    score.get("first_difference") or result.get("error") or "",
                    flush=True,
                )
        if (
            run.sources() != sources
            or run.output("git", "rev-parse", "HEAD") != revision
            or run.digest(run.WASM.read_bytes()) != artifact
        ):
            raise RuntimeError("source or component changed during measurement")
        summary = {
            key: sum(
                all(score.get(key, False) for score in trials)
                for trials in scores.values()
            )
            for key in (
                "completed",
                "same_requests",
                "same_effects",
                "same_plan",
                "passed",
            )
        }
        summary.update(selected=len(scores), inventory=len(fixtures.cases()))
        if summarize is not None:
            summary.update(summarize(scores))
        save({"finished": time.time(), "summary": summary})
        print(json.dumps(summary))
        return int(summary["passed"] != len(scores))


if __name__ == "__main__":
    raise SystemExit(main())
