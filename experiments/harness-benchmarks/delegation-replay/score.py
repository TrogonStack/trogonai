"""Turns delegation replay results into a scorecard.

Usage: python3 score.py <results.jsonl> [--tag TAG]

One row per case (and tag): how many runs finished, how many results reached
the final answer, how many were lost or duplicated, how many polling calls and
wasted wakes the runs spent, and the median wall time.
"""

import argparse
import json
import statistics
from collections import defaultdict


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("results")
    parser.add_argument("--tag")
    args = parser.parse_args()
    groups = defaultdict(list)
    with open(args.results) as source:
        for line in source:
            row = json.loads(line)
            if args.tag is None or row.get("tag") == args.tag:
                groups[(row["case"], row.get("tag", ""))].append(row)
    print("| Case | Tag | Runs | Errors | Results used | Lost | Duplicated | Polling calls | Wasted wakes | Malformed / failed calls | Median wall |")
    print("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    refusals = []
    for (case, tag), rows in sorted(groups.items()):
        done = [r for r in rows if not r.get("error")]

        def total(key):
            return sum(r.get(key, 0) for r in done)

        wall = statistics.median(r["wall_s"] for r in rows)
        print(f"| {case} | {tag or '-'} | {len(rows)} | {len(rows) - len(done)} "
              f"| {total('results_used')}/{total('results_expected')} | {total('results_lost')} "
              f"| {total('results_duplicated')} | {total('polling_calls')} | {total('wasted_wakes')} "
              f"| {total('malformed_calls')} / {total('failed_calls')} | {wall:.0f}s |")
        codes = defaultdict(int)
        for row in done:
            for code, count in (row.get("failed_codes") or {}).items():
                codes[code] += count
        if codes:
            refusals.append(f"- {case}: " + ", ".join(f"`{c}` x{n}" for c, n in sorted(codes.items())))
    if refusals:
        print("\nFailed calls by error code:\n")
        print("\n".join(refusals))


if __name__ == "__main__":
    main()
