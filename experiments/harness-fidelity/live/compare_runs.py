"""Summarize repeated real CLI captures without exporting prompts or grading parity."""

import argparse
import hashlib
import json
import re
import sys
from collections import Counter
from pathlib import Path

from collect import has_follow_up
from controls import MODE, validate_controls
from observations import declaration_paths, facts
from observe import BASE, BUDGET_CASE, FIXTURE_USER, PINS, TASK, script_for
from variants import RESUMES

sys.path.insert(0, str(BASE / "comparator"))
from diff import first_diff
from tool_outputs import output_diagnostics, outputs

SCOPE = json.loads((BASE / "cases/openai-responses.json").read_text())
BODY_KEYS = {
    "include",
    "input",
    "instructions",
    "max_output_tokens",
    "metadata",
    "model",
    "parallel_tool_calls",
    "previous_response_id",
    "prompt_cache_key",
    "reasoning",
    "service_tier",
    "store",
    "stream",
    "temperature",
    "text",
    "tool_choice",
    "tools",
    "top_p",
    "truncation",
}
ENVELOPE_KEYS = {"path", "body_sha256", "input_count"}


def expected(case):
    raw = (BASE / "cases/fixtures" / case / "run.json").read_bytes()
    record = json.loads(raw)
    script = script_for(case, record)
    return {
        "case_id": case,
        "pin": PINS[case.split(".")[0]],
        "record_sha256": hashlib.sha256(raw).hexdigest(),
        "script_sha256": hashlib.sha256(
            json.dumps(script, sort_keys=True).encode()
        ).hexdigest(),
        "model": record["model"]["id"],
        "fixture": record["initial_filesystem"]["digest"],
        "trust_input": record["trust"],
        "task": TASK,
    }, script


def requests(case, row, side):
    keys, script = expected(case)
    validate_controls(row)
    if (
        case in RESUMES
        and row.get("continuation") is not None
        and not isinstance(row["continuation"], dict)
    ):
        raise ValueError(f"{case}: invalid continuation record")
    if "fixture_user" in row:
        keys["fixture_user"] = FIXTURE_USER
    if (
        side == "reference"
        and case.startswith("fh.")
        and (not row.get("home") or row.get("freehand_home") != row["home"])
    ):
        raise ValueError(f"{case}: reference did not select the restored FreeHand home")
    if (
        not script
        or row.get("side") != side
        or any(row.get(k) != v for k, v in keys.items())
    ):
        raise ValueError(f"{case}: mismatched {side} inputs")
    events = row["events"]
    if not events or len(events) % 2:
        raise ValueError(f"{case}: missing request or response")
    audit = row.get("audit")
    if (
        not isinstance(audit, dict)
        or type(audit.get("checked")) is not int
        or type(audit.get("blocked")) is not int
        or audit != {"checked": len(events) // 2, "blocked": 0}
    ):
        raise ValueError(f"{case}: missing or incomplete request audit")
    for n, e in enumerate(events):
        if (
            e["seq"] != n
            or e["case_id"] != case
            or e["kind"] != ("request", "response")[n % 2]
        ):
            raise ValueError(f"{case}: invalid event sequence")
    calls = [e["payload"] for e in events[::2]]
    for call in calls:
        if case == BUDGET_CASE and (
            not isinstance(call.get("body_sha256"), str)
            or not re.fullmatch("[0-9a-f]{64}", call["body_sha256"])
            or type(call.get("input_count")) is not int
            or call["input_count"] < 0
        ):
            raise ValueError(f"{case}: missing complete request digest or input count")
        if row.get("control_mode") == MODE and (
            not call.get("path")
            or not isinstance(call.get("body"), dict)
            or (case != BUDGET_CASE and "input" not in call["body"])
            or "[redacted]" in json.dumps(call)
        ):
            raise ValueError(f"{case}: incomplete or redacted request")
    return calls


def tools(request):
    return [t.get("name") for t in request["body"].get("tools", [])]


def tool_fields_changed(first, second):
    """Diagnose declarations independently of order without exporting values."""
    changes = {}
    for name in ("bash", "read", "edit", "write"):
        left, right = (
            [tool for tool in body.get("tools", []) if tool.get("name") == name]
            for body in (first, second)
        )
        if len(left) > 1 or len(right) > 1:
            changes[name] = ["duplicate"]
        elif left and right:
            changes[name] = changed_fields(left[0], right[0])
        elif left or right:
            changes[name] = ["missing" if left else "extra"]
    return changes


def changed_fields(first, second):
    return sorted(
        key
        for key in first.keys() | second.keys()
        if key not in first or key not in second or first_diff(first[key], second[key])
    )


def request_diagnostics(left, right):
    """Map each unequal field to its first one-based request in the shared prefix."""
    fields, envelope, declarations = {}, {}, {}
    for number, (a, b) in enumerate(zip(left, right), 1):
        for key in (a.keys() | b.keys()) - {"body"}:
            if key not in a or key not in b or first_diff(a[key], b[key]):
                envelope.setdefault(key if key in ENVELOPE_KEYS else "<other>", number)
        first, second = a["body"], b["body"]
        for key in changed_fields(first, second):
            fields.setdefault(key if key in BODY_KEYS else "<other>", number)
            if key == "tools":
                if key not in first or key not in second:
                    declarations.setdefault("tools", number)
                else:
                    for path in declaration_paths(first[key], second[key]):
                        declarations.setdefault(path, number)
    common = min(len(left), len(right))
    tail = left[common:] or right[common:]
    return {
        "paired_requests": common,
        "exact_requests": sum(first_diff(a, b) is None for a, b in zip(left, right)),
        "body_fields": fields,
        "envelope_fields": envelope,
        "declaration_paths": declarations,
        "left_only_requests": len(left) - common,
        "right_only_requests": len(right) - common,
        "unpaired_body_fields": sorted(
            {key if key in BODY_KEYS else "<other>" for r in tail for key in r["body"]}
        ),
    }


def completed(case, row):
    _, script = expected(case)
    if row["timeout"] or len(row["events"]) != len(script) * 2:
        return False
    if any(
        e["payload"]["status"]
        != (reply["status"] if reply["type"] == "http_error" else 200)
        for reply, e in zip(script, row["events"][1::2], strict=True)
    ):
        return False
    if case in RESUMES:
        resumed = row.get("continuation") or {}
        if (
            not isinstance(resumed, dict)
            or resumed.get("status") != "exited"
            or type(resumed.get("returncode")) is not int
            or resumed.get("returncode") != 0
            or resumed.get("timeout") is not False
            or (
                "first_request_count" in resumed
                and resumed["first_request_count"] != len(script) - 1
            )
        ):
            return False
    # A budget stop can be a non-zero process exit. Count the observed
    # exchanges and keep the answer, exit and actual stop evidence separate.
    return case == BUDGET_CASE or row["returncode"] == 0


def process_values(case, row, field):
    """Keep both prompts in order, with None for unavailable process evidence."""
    if case not in RESUMES:
        return row[field]
    resumed = row.get("continuation") or {}
    if resumed.get("status") != "exited" or type(resumed.get("timeout")) is not bool:
        return None
    values = [row.get(field), resumed.get(field)]
    expected_type = str if field == "answer" else int
    return values if all(type(value) is expected_type for value in values) else None


def same_observation(left, right):
    return left is not None and first_diff(left, right) is None


def compare(case, ref, candidate):
    left = requests(case, ref, "reference")
    right = requests(case, candidate, "candidate")
    if ref.get("pair") != candidate.get("pair") or ref.get(
        "control_mode"
    ) != candidate.get("control_mode"):
        raise ValueError(f"{case}: mismatched control inputs")
    if ref.get("fixture_user") != candidate.get("fixture_user"):
        raise ValueError(f"{case}: mismatched fixture user settings")
    if ref["before"] != candidate["before"]:
        raise ValueError(f"{case}: mismatched starting files")
    diff = first_diff(left, right, "requests")
    first, second = left[0]["body"], right[0]["body"]
    finished = completed(case, ref) and completed(case, candidate)
    result = {
        "first_request_fields_changed": changed_fields(first, second),
        "tool_fields_changed": tool_fields_changed(first, second),
        "both_completed": finished,
        "same_requests": finished and diff is None,
        "same_request_count": len(left) == len(right),
        "same_tool_order": tools(left[0]) == tools(right[0]),
        "same_declarations": first_diff(first.get("tools"), second.get("tools"))
        is None,
        "same_effort": first.get("reasoning", {}).get("effort")
        == second.get("reasoning", {}).get("effort"),
        "same_workspace": ref["after"] == candidate["after"],
        "same_answer": same_observation(
            process_values(case, ref, "answer"),
            process_values(case, candidate, "answer"),
        ),
        "same_exit": same_observation(
            process_values(case, ref, "returncode"),
            process_values(case, candidate, "returncode"),
        ),
        "same_output_items": first_diff(outputs(left), outputs(right)) is None
        if any(outputs(left))
        else None,
        "first_difference": diff.path if diff else None,
    }
    return result


def provenance(row, side):
    fields = (
        ("image",) if side == "reference" else ("candidate_revision", "binary_sha256")
    )
    for field in fields:
        pattern = {
            "image": "sha256:[a-f0-9]{64}",
            "candidate_revision": "[a-f0-9]{40}",
            "binary_sha256": "[a-f0-9]{64}",
        }[field]
        if not re.fullmatch(pattern, row[field]):
            raise ValueError("invalid build identity")
    if "control_mode" in row:
        fields = (*fields, "control_mode")
    if "fixture_user" in row:
        fields = (*fields, "fixture_user")
    return {k: row[k] for k in (*fields, "platform", "arch")}


def report(references, candidates, *, tool_outputs=False):
    if len(references) != len(candidates) or not references:
        raise ValueError("supply one candidate per reference")
    if len({p.resolve() for p in references + candidates}) != len(references) * 2:
        raise ValueError("use distinct run directories")
    for path in references + candidates:
        if not path.is_dir():
            raise ValueError("missing run directory")
    styles = {}
    families = {}
    details = {}
    builds = {}
    labels = {}
    modes = set()
    for spec in SCOPE["cases"]:
        case, style = spec["case_id"], spec["style"]
        _, script = expected(case)
        eligible = has_follow_up(case, script)
        if tool_outputs and not eligible:
            continue
        counts = Counter(
            output_cases=int(eligible),
            verified_output_items=0,
            cases=1,
            critical=int(spec["critical"]),
            paired=0,
            both_completed=0,
            same_requests=0,
            same_declarations=0,
            same_declaration_sequence=0,
            same_tool_order=0,
            same_effort=0,
            same_output_items=0,
            same_request_count=0,
            same_workspace=0,
            same_answer=0,
            same_exit=0,
            critical_paired=0,
            variable_comparison=0,
            with_reference_outputs=0,
            critical_completed=0,
        )
        trials = []
        repeated = {"reference": [], "candidate": []}
        for number, (reference, candidate) in enumerate(
            zip(references, candidates, strict=True)
        ):
            pair = {}
            trial = {}
            for side, directory in (("reference", reference), ("candidate", candidate)):
                path = directory / (case + ".json")
                if not path.exists():
                    trial[side] = {"status": "missing"}
                    continue
                row = json.loads(path.read_text())
                if row.get("side") != side or row.get("case_id") != case:
                    raise ValueError(f"{case}: invalid capture identity")
                if "collection_error" in row or not row.get("events"):
                    trial[side] = {
                        "status": "collection_error"
                        if "collection_error" in row
                        else "no_requests"
                    }
                    continue
                build = provenance(row, side)
                if builds.setdefault(style, {}).setdefault(side, build) != build:
                    raise ValueError(
                        f"{case}: mixed builds, platforms or fixture users"
                    )
                calls = requests(case, row, side)
                modes.add(row.get("control_mode"))
                if len(modes) > 1:
                    raise ValueError("cannot pool stock and controlled trials")
                if "pair" in row:
                    if labels.setdefault(number, row["pair"]) != row["pair"]:
                        raise ValueError("mixed control inputs within one trial")
                    if len(set(labels.values())) != len(labels):
                        raise ValueError("reused control inputs across trials")
                trial[side] = {
                    "status": "completed" if completed(case, row) else "observed",
                    "facts": facts(row, calls),
                    "exit": row["returncode"],
                    "timeout": row["timeout"],
                    "requests": len(calls),
                    "audit": row["audit"],
                    "tool_free": [n for n, r in enumerate(calls, 1) if not tools(r)],
                    "seconds": round(row["seconds"], 3),
                }
                repeated[side].append(
                    {
                        "requests": calls,
                        "request_count": len(calls),
                        "workspace": row["after"],
                        "exit": process_values(case, row, "returncode"),
                        "answer": process_values(case, row, "answer"),
                        "follow_up_outputs": outputs(calls),
                    }
                )
                pair[side] = row
            if len(pair) == 2:
                trial["comparison"] = compare(
                    case, pair["reference"], pair["candidate"]
                )
                # Keep diagnostics outside comparison, including its variability count.
                trial["request_diagnostics"] = request_diagnostics(
                    repeated["reference"][-1]["requests"],
                    repeated["candidate"][-1]["requests"],
                )
                if eligible and trial["comparison"]["both_completed"]:
                    trial["output_diagnostics"] = output_diagnostics(
                        pair["reference"], pair["candidate"], script
                    )
            trials.append(trial)
        if all("comparison" in trial for trial in trials):
            counts["verified_output_items"] = int(
                all(t.get("output_diagnostics", {}).get("verified") for t in trials)
            )
            counts["paired"] = 1
            counts["critical_paired"] = counts["critical"]
            # Count the ordered declaration sequence separately so variation
            # in later calls never changes the original first-call metric.
            counts["same_declaration_sequence"] = int(
                all(
                    trial["comparison"]["same_request_count"]
                    and "tools" not in trial["request_diagnostics"]["body_fields"]
                    for trial in trials
                )
            )
            comparisons = [trial["comparison"] for trial in trials]
            for k, v in comparisons[0].items():
                if isinstance(v, bool) and all(row[k] is True for row in comparisons):
                    counts[k] = 1
            if any(row["same_output_items"] is not None for row in comparisons):
                counts["with_reference_outputs"] = 1
            if len(trials) > 1 and any(
                row != comparisons[0] for row in comparisons[1:]
            ):
                counts["variable_comparison"] = 1
            counts["critical_completed"] = counts["critical"] * counts["both_completed"]
        styles.setdefault(style, Counter()).update(counts)
        by_family = families.setdefault(style, {})
        by_family.setdefault(spec["family"], Counter()).update(counts)
        repeat = {}
        for side, observations in repeated.items():
            if len(observations) == len(trials) and len(trials) > 1:
                repeat[side] = {
                    key: all(
                        same_observation(observations[0][key], trial[key])
                        for trial in observations[1:]
                    )
                    for key in observations[0]
                }
        variation = {
            side: [
                request_diagnostics(rows[0]["requests"], row["requests"])
                for row in rows[1:]
            ]
            for side, rows in repeated.items()
            if side in repeat
        }
        details[case] = {
            "repeat": repeat,
            "request_variation": variation,
            "family": spec["family"],
            "critical": spec["critical"],
            "trials": trials,
        }
    return {
        "version": SCOPE["comparison_version"],
        "strict_score": None,
        "builds": builds,
        "styles": styles,
        "families": families,
        "cases": details,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for side in ("reference", "candidate"):
        parser.add_argument("--" + side, type=Path, action="append", required=True)
    parser.add_argument("--tool-outputs", action="store_true")
    args = parser.parse_args()
    print(
        json.dumps(
            report(args.reference, args.candidate, tool_outputs=args.tool_outputs),
            indent=2,
            sort_keys=True,
        )
    )
