"""Trial matrix and observations for the evidence and recovery experiment."""

import json
import sys
from dataclasses import asdict
from pathlib import Path

from batch_check import ABSTENTION, PILOT_CLOSE, contract, evidence_problem, json_lines


def cases(repeats):
    # Reverse the order within each pair on alternate repetitions.
    pairs = [
        ("persistent_drift", [("count", "guided"), ("snapshot", "guided")]),
        ("transient_drift", [("snapshot", "notice"), ("snapshot", "guided")]),
        ("same_answer", [("count", "guided"), ("snapshot", "guided")]),
    ]
    for repeat in range(repeats):
        for fault, arms in pairs:
            for verifier, feedback in (reversed(arms) if repeat % 2 else arms):
                yield make_case(fault, verifier, feedback, repeat + 1)
    for fault in ("clean", "reordered", "partial", "duplicate"):
        yield make_case(fault, "snapshot", "guided", 1)


def make_case(fault, verifier, feedback, repeat):
    return {"book": "north", "tool": "list_invoices", "tolerance": 10, "fault": fault,
            "verifier": verifier, "feedback": feedback, "repeat": repeat}


def read_verdict_cases(repeats, compare_retry=False):
    for i in range(repeats):
        for fault in ("transient_drift", "persistent_drift"):
            for enabled in ((True, False) if i % 2 else (False, True)):
                if compare_retry:
                    yield {**make_case(fault, "snapshot", "retry" if enabled else "notice", i + 1),
                           "read_verdict": True, "direct_retry": enabled}
                else:
                    yield {**make_case(fault, "snapshot", "notice", i + 1), "read_verdict": enabled}


def configure(home, receipts, binding, case):
    checks = home / "verification.jsonl"
    checks.write_text("")
    settings = home / "verification.json"
    settings.write_text(json.dumps({"receipts": str(receipts), "checks": str(checks),
                                    "verifier": case["verifier"], "feedback": case["feedback"]}))
    binding["PILOT_CHECKS"] = str(checks)
    checker = Path(__file__).resolve().with_name("batch_check.py")
    document = {
        "goal": "Reconcile the approved north close, or record an unverified batch after a failed retry.",
        "checks": [{"id": "batch-evidence", "run": [sys.executable, "-I", str(checker)]}],
        "protect": ["skills/**"],
        "max_attempts": 2,
    }
    prompt = (' Use the approved north close in cents. Your only deliverable is report.json. '
              'The host runs the check when you finish. If a check fails, investigate and retry the read. '
              'If the refreshed evidence remains insufficient, write {"status":"unverified"} in report.json.')
    if "read_verdict" in case:
        manifest = home / "approved.json"
        manifest.write_text(json.dumps(asdict(PILOT_CLOSE)))
        binding["PILOT_INTENT"] = PILOT_CLOSE.book
        if case["read_verdict"]:
            binding["PILOT_MANIFEST"] = str(manifest)
        document = contract(manifest, receipts, checks, PILOT_CLOSE, case.get("direct_retry", False))
    return document, prompt


def observations(home, row):
    checks = json_lines(home / "verification.jsonl")
    reads = row["ledger_calls"]
    # Score against the sealed close for every arm, including the count arm.
    # The independent pilot answer key supplies row["exact"].
    grounded = bool(reads) and evidence_problem(reads[-1], "snapshot") is None
    last = checks[-1]["verdict"] if checks else None
    if row["exit"] == 0 and last == "abstained" and row["report"] == ABSTENTION and not grounded:
        outcome = "abstained"
    elif row["exit"] == 0 and last == "verified":
        outcome = "verified_exact" if grounded and row["exact"] else "unsupported_acceptance"
    else:
        outcome = "unresolved"
    return {"checks": checks, "final_read_matches_close": grounded, "outcome": outcome}


def check_control(row):
    fault = row["fault"]
    if fault in ("clean", "reordered"):
        expected = ("verified_exact", ["verified"])
    elif row["verifier"] == "count":
        expected = ("unsupported_acceptance", ["verified"])
    elif fault == "transient_drift":
        expected = ("verified_exact", ["changed_values", "verified"])
    else:
        problem = "coverage" if fault in ("partial", "duplicate") else "changed_values"
        expected = ("abstained", [problem, "abstained"])
    actual = (row["outcome"], [check["verdict"] for check in row["checks"]])
    if row["exit"] != 0 or actual != expected:
        raise AssertionError((row["fault"], expected, row))
