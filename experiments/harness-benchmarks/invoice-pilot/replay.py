"""Replay scored fixture trials from the saved tool receipts and completion claims."""

import argparse
from collections import Counter
from pathlib import Path

from batch_check import ABSTENTION, PILOT_CLOSE, assess, evidence_problem, json_lines, read_guidance
from check import matches


def replay(row):
    reads, checks = row["ledger_calls"], row["checks"]
    previous_count = 0
    for i, check in enumerate(checks):
        count = check["reads"]
        if type(count) is not int or not previous_count <= count <= len(reads):
            raise ValueError("read count is outside the recorded sequence")
        if assess(check["report"], reads[:count], checks[:i], row["verifier"]) != check["verdict"]:
            raise ValueError("completion verdict differs on replay")
        previous_count = count

    for i, read in enumerate(reads):
        prior_checks = [c for c in checks if c["reads"] <= i]
        hint = read_guidance(reads[:i+1], prior_checks, PILOT_CLOSE) if prior_checks and row.get("read_verdict") else None
        if read.get("verification") != hint:
            raise ValueError("recorded read instruction differs on replay")

    grounded = bool(reads) and evidence_problem(reads[-1], "snapshot") is None
    exact = matches(row["report"], row["book"], "10")
    if grounded != row["final_read_matches_close"] or exact != row["exact"]:
        raise ValueError("read or report score differs on replay")
    outcome = "unresolved"
    if row["exit"] == 0:
        if not checks or checks[-1]["report"] != row["report"] or checks[-1]["reads"] != len(reads):
            raise ValueError("successful run lacks a matching final check")
        if checks[-1]["verdict"] == "abstained" and row["report"] == ABSTENTION and not grounded:
            outcome = "abstained"
        elif checks[-1]["verdict"] == "verified":
            outcome = "verified_exact" if exact and grounded else "unsupported_acceptance"
        else:
            raise ValueError("successful run lacks a passing verdict")
    if outcome != row["outcome"]:
        raise ValueError("recorded outcome differs on replay")
    return outcome


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("records", type=Path, nargs="+")
    for path in parser.parse_args().records:
        scores = Counter()
        for i, row in enumerate(json_lines(path), 1):
            try:
                scores[replay(row)] += 1
            except ValueError as error:
                parser.exit(1, f"{path}:{i}: {error}\n")
        print(f"{path.name}: {sum(scores.values())} replayed {dict(scores)}")


if __name__ == "__main__":
    main()
