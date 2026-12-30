"""Compare fresh WASM launches with unpaired upstream CLI recordings.

Guest paths and session identities are fresh. Pi uses the Linux fixture's
default shell path. Platform, clock, grants and provider scripts stay fixed.
"""

import json
import secrets
from collections import Counter
from pathlib import Path

import fixtures
import replay
import run

# isort: split
# fixtures adds the live and comparator packages to the import path.
from collect import has_follow_up
from compare_runs import (
    BODY_KEYS,
    SCOPE,
    changed_fields,
    completed,
    expected,
    request_diagnostics,
    requests,
)
from diff import first_diff
from tool_outputs import RECOVERY_CASES, outputs

MODE = "independent-wasm-vs-stock-cli-v2"


def launch(case):
    """Mint fresh inputs without access to the archived run or a pair seed."""
    return fixtures.pack(
        case,
        Path("/private/tmp") / ("tmp" + secrets.token_hex(16)),
        secrets.token_urlsafe(9),
        secrets.token_hex(16) + ".txt",
    )


def reference(root, trial, case, fixture, checks):
    """Reject paired, incomplete and differently configured recordings."""
    if trial not in range(1, 5) or case not in fixtures.cases():
        raise ValueError("unknown trial or case")
    row = run.load(root / f"ref-{trial}" / f"{case}.json")
    home = Path(row["home"])
    relative = Path(fixture["cwd"]).relative_to(fixture["project"])
    # Check the same *relative* fixture layout. No path in a request is altered.
    inputs = checks | {"cwd": str(home.parent / "workspace" / relative)}
    if (
        {"control_mode", "pair"} & row.keys()
        or row.get("image") != fixtures.REFERENCE_IMAGE
        or row.get("platform") != "Linux"
        or row.get("arch") != "aarch64"
        or not home.is_absolute()
        or ".." in home.parts
        or home.parts[-2:] != ("tree", "home")
        or home == Path(fixture["home"])
        or any(row.get(k) != v for k, v in inputs.items())
    ):
        raise ValueError("expected a stock reference with matching fixture inputs")
    calls = requests(case, row, "reference")
    if (
        not completed(case, row)
        or (
            case in fixtures.RESUMES
            and "first_request_count" not in row["continuation"]
        )
        or (case in RECOVERY_CASES and not row.get("session_recovery"))
        or any(
            not call.get("path")
            or not isinstance(call.get("body"), dict)
            or (case != fixtures.BUDGET_CASE and "input" not in call["body"])
            or "[redacted]" in json.dumps(call, allow_nan=False)
            for call in calls
        )
    ):
        raise ValueError("missing or incomplete stock evidence")
    return row


def diagnostics(left, right):
    """Describe retained differences without relaxing exact request equality."""
    details = request_diagnostics(left, right)
    items = outputs(left)
    differing = Counter(
        field if field in BODY_KEYS else "<other>"
        for a, b in zip(left, right)
        for field in changed_fields(a["body"], b["body"])
    )
    return {
        "requests_differing_by_field": differing,
        "request_diagnostics": details,
        "same_declarations": len(left) == len(right)
        and "tools" not in details["body_fields"],
        "same_output_items": first_diff(items, outputs(right)) is None
        if any(items)
        else None,
    }


def measure(trial, case, artifact, root):
    fixture, checks = launch(case)
    row = reference(root, trial, case, fixture, checks)
    result = replay.observe(trial, case, artifact, row, fixture)
    left = [event["payload"] for event in row["events"][::2]]
    right = [r for t in result["turns"] for r in t.get("requests", [])]
    result["comparison"].update(diagnostics(left, right))
    result["launch"] = {
        key: fixture[key] for key in ("home", "session_id", "recovery_name")
    }
    result["comparison"]["launch_digests"] = {
        key: run.digest(value.encode())
        for key, value in (result["launch"] | {"reference_home": row["home"]}).items()
    }
    return result


def summarize(scores):
    """Keep missing attempts in the frozen case, request and output denominators."""
    totals = {}
    seen = set()
    for spec in SCOPE["cases"]:
        case = spec["case_id"]
        if case not in scores:
            continue
        trials = scores[case]
        _, script = expected(case)
        counts = totals.setdefault(spec["style"], Counter())
        eligible = has_follow_up(case, script)
        counts.update(
            cases=1,
            critical=int(spec["critical"]),
            critical_passed=int(
                spec["critical"] and all(t.get("passed") for t in trials)
            ),
            output_cases=int(eligible),
            same_output_items=int(
                eligible and all(t.get("same_output_items") for t in trials)
            ),
            attempts=len(trials),
            script_requests=len(script) * len(trials),
        )
        for key in (
            "completed",
            "same_plan",
            "same_requests",
            "same_before",
            "same_workspace",
            "same_answer",
            "same_recovery",
            "same_declarations",
            "passed",
        ):
            counts[key] += all(t.get(key) for t in trials)
        for trial in trials:
            for key, value in trial.get("launch_digests", {}).items():
                if (key, value) in seen:
                    raise ValueError("reused recording or WASM launch inputs")
                seen.add((key, value))
            counts["execution_failures"] += not (
                trial.get("completed")
                and trial.get("same_plan")
                and not trial.get("command_errors")
            )
            for key in ("expected_requests", "actual_requests", "matched_requests"):
                counts[key] += trial.get(key, 0)
            for field, count in trial.get("requests_differing_by_field", {}).items():
                counts[f"requests_differing_in_{field}"] += count
    return {"styles": totals}


def main(argv=None):
    args = replay.arguments(argv, description=__doc__)
    if args.references is None:
        roots = list(
            (run.REPO / ".trogonai/misc").glob("fidelity.*/audited-2fbbe11f14")
        )
        if len(roots) != 1:
            raise ValueError("supply --references containing stock ref-1 to ref-4")
        args.references = roots[0]
    return replay.collect(args, measure, MODE, "stock", summarize=summarize)


if __name__ == "__main__":
    raise SystemExit(main())
