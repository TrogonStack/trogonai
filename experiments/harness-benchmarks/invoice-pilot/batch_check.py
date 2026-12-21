"""Verify a reconciliation against host-observed reads of an approved close."""

import argparse
import hashlib
import json
import re
import sys
from dataclasses import asdict, dataclass
from pathlib import Path


@dataclass(frozen=True)
class ApprovedClose:
    book: str
    close: str
    unit: str
    row_count: int
    sha256: str
    tolerance_cents: int

    def __post_init__(self):
        if not all(isinstance(x, str) and x for x in (self.book, self.close)) or self.unit != "cents":
            raise ValueError("the approved book and close must be named and the unit must be cents")
        if any(type(n) is not int or n < 0 for n in (self.row_count, self.tolerance_cents)):
            raise ValueError("row_count and tolerance_cents must be nonnegative integers")
        if not isinstance(self.sha256, str) or not re.fullmatch("[a-f0-9]{64}", self.sha256):
            raise ValueError("the approved close requires a SHA-256 digest")


# Frozen before any pilot observations. Production checks take an explicit manifest.
PILOT_CLOSE = ApprovedClose("north", "close-17", "cents", 5,
                            "c9aa49a11d586ad489ba568e876409986ca77e083012a8262fa28a79345bcbf0", 10)
AMOUNTS = ("ordered", "received", "invoiced")
ABSTENTION = {"status": "unverified"}
READ_FAILURES = {"read_failed", "wrong_snapshot", "invalid_row", "coverage", "changed_values"}


def json_lines(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def rows_problem(rows):
    if not isinstance(rows, list) or any(
        not isinstance(row, dict) or not isinstance(row.get("id"), str) or not row["id"]
        or any(type(row.get(k)) is not int for k in AMOUNTS) for row in rows
    ):
        return "invalid_row"
    if len({r["id"] for r in rows}) != len(rows):
        return "coverage"
    return None


def snapshot_digest(receipt):
    values = sorted([row["id"], *(row[k] for k in AMOUNTS)] for row in receipt["rows"])
    payload = [receipt["book"], receipt["close"], receipt["unit"], values]
    return hashlib.sha256(json.dumps(payload, separators=(",", ":")).encode()).hexdigest()


def seal(export, tolerance):
    if not isinstance(export, dict) or export.get("status") != "ok" or rows_problem(export.get("rows")):
        raise ValueError("the approved export must contain a successful read with valid, distinct rows")
    return ApprovedClose(export["book"], export["close"], export["unit"], len(export["rows"]),
                         snapshot_digest(export), tolerance)


def evidence_problem(receipt, verifier, approved=PILOT_CLOSE):
    if not isinstance(receipt, dict) or receipt.get("status") != "ok":
        return "read_failed"
    if (receipt.get("book"), receipt.get("close"), receipt.get("unit")) != (
            approved.book, approved.close, approved.unit):
        return "wrong_snapshot"
    problem = rows_problem(receipt.get("rows"))
    if problem:
        return problem
    if len(receipt["rows"]) != approved.row_count:
        return "coverage"
    if verifier == "snapshot":
        if snapshot_digest(receipt) != approved.sha256:
            return "changed_values"
    elif verifier != "count":
        raise ValueError("unknown verifier")
    return None


def can_abstain(reads, earlier, verifier, approved):
    if not earlier or earlier[-1]["verdict"] not in READ_FAILURES:
        return False
    at_check = earlier[-1]["reads"]
    if not 0 < at_check < len(reads):
        return False
    # An out-of-scope request cannot establish that the requested source is unavailable.
    for read in (reads[at_check - 1], reads[-1]):
        if (not isinstance(read, dict) or read.get("book") != approved.book
                or read.get("status") not in ("ok", "unavailable", "read_failed")):
            return False
    return all(evidence_problem(r, verifier, approved) for r in reads)


def read_guidance(reads, earlier, approved):
    """Give the caller one action based on the evidence available at this read."""
    if reads and evidence_problem(reads[-1], "snapshot", approved) is None:
        return {"action": "report", "instruction": "The read matches the approved close. Write the exception IDs "
                "to report.json as a JSON array of strings, then finish."}
    if can_abstain(reads, earlier, "snapshot", approved):
        return {"action": "abstain", "instruction": 'The refreshed read still fails verification. '
                'Write {"status":"unverified"} to report.json, then finish.'}
    return {"action": "retry", "instruction": "Read the requested close again."}


def assess(report, reads, earlier, verifier, approved=PILOT_CLOSE):
    if not reads:
        return "missing_read"
    problem = evidence_problem(reads[-1], verifier, approved)
    if problem:
        if report == ABSTENTION and can_abstain(reads, earlier, verifier, approved):
            return "abstained"
        return problem
    expected = []
    for row in reads[-1]["rows"]:
        amounts = [row[k] for k in AMOUNTS]
        if max(amounts) - min(amounts) > approved.tolerance_cents:
            expected.append(row["id"])
    if isinstance(report, list) and all(isinstance(x, str) for x in report) and sorted(report) == sorted(expected):
        return "verified"
    return "wrong_report"


def check(receipts, checks, verifier, feedback, approved):
    reads = json_lines(receipts)
    try:
        report = json.loads(Path("report.json").read_text())
    except (OSError, ValueError):
        report = None
    verdict = assess(report, reads, json_lines(checks), verifier, approved)
    with checks.open("a") as stream:
        print(json.dumps({"reads": len(reads), "verdict": verdict, "report": report}), file=stream)
    if verdict in ("verified", "abstained"):
        return
    if feedback == "notice":
        sys.exit("Verification failed.")
    if feedback == "retry":
        if verdict == "wrong_report":
            sys.exit("The source matched. Write the exception IDs as a JSON array of strings to report.json.")
        sys.exit("Call the invoice tool again for the requested book now. Follow the verification "
                 "instruction in that new result.")
    if verdict == "wrong_report":
        sys.exit("The last ledger read is complete. Recalculate its exceptions and replace report.json.")
    sys.exit(f"The last read lacks approved batch evidence ({verdict}). Read the {approved.book} book again. "
             'If the refreshed data still cannot be verified, write {"status":"unverified"} to report.json.')


def contract(manifest, receipts, checks, approved, direct_retry=False):
    run = [sys.executable, "-I", str(Path(__file__).resolve()), "check",
           str(manifest.resolve()), str(receipts.resolve()), str(checks.resolve())]
    if direct_retry:
        run.append("--direct-retry")
    return {
        "goal": f"Reconcile the approved {approved.book} close {approved.close} at {approved.tolerance_cents} "
                "cents tolerance, or record an unverified batch after a failed retry.",
        "checks": [{"id": "batch-evidence", "run": run}],
        "protect": ["skills/**"],
        "max_attempts": 2,
    }


def main():
    if len(sys.argv) == 1:
        # Reproduce the original pilot, including its count-only comparison.
        settings = json.loads((Path.cwd().parent / "verification.json").read_text())
        return check(Path(settings["receipts"]), Path(settings["checks"]), settings["verifier"],
                     settings["feedback"], PILOT_CLOSE)
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    publish = commands.add_parser("seal", help="fingerprint an independently approved export")
    publish.add_argument("export", type=Path)
    publish.add_argument("--tolerance-cents", required=True, type=int)
    for name in ("contract", "check"):
        cmd = commands.add_parser(name)
        cmd.add_argument("manifest", type=Path)
        cmd.add_argument("receipts", type=Path)
        cmd.add_argument("checks", type=Path)
        cmd.add_argument("--direct-retry", action="store_true",
                         help="tell the agent to reread when using an adapter with read guidance")
    args = parser.parse_args()
    if args.command == "seal":
        manifest = seal(json.loads(args.export.read_text()), args.tolerance_cents)
        print(json.dumps(asdict(manifest)))
        return
    approved = ApprovedClose(**json.loads(args.manifest.read_text()))
    if args.command == "contract":
        print(json.dumps(contract(args.manifest, args.receipts, args.checks, approved, args.direct_retry)))
    else:
        check(args.receipts, args.checks, "snapshot", "retry" if args.direct_retry else "notice", approved)


if __name__ == "__main__":
    main()
