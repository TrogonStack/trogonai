"""Compare a trusted executable's JSON-lines answers with generated Event Model scenarios."""

import argparse
import json
import subprocess
from pathlib import Path

from authoring.model import generate, load_profile, require, unique


def explore(profile):
    model = generate(profile)
    edges = {(s, c): (e, t) for s, c, e, t in profile["transitions"]}
    rows = []

    def walk(state, history, visited):
        for command in model["commands"]:
            event, target = edges.get((state, command), (None, state))
            row = {"given": history, "when": command, "then": event, "state": target}
            require(len(rows) < 4096, "Exploration exceeds the supported history bound")
            rows.append(row)
            if event and target not in visited:
                walk(target, [*history, event], visited | {target})

    start = model["states"][0]
    walk(start, [], {start})
    return rows


def compare(rows, lines):
    require(
        len(lines) == len(rows) and rows, "Missing or extra implementation outcomes"
    )
    contradictions = []
    for case, line in zip(rows, lines, strict=True):
        actual = json.loads(line, object_pairs_hook=unique)
        expected = {"event": case["then"], "state": case["state"]}
        if actual != expected:
            contradictions.append({"scenario": case, "observed": actual})
    return contradictions


def execute(binary, rows):
    inputs = "".join(
        json.dumps({"order": "order-1", "given": r["given"], "when": r["when"]}) + "\n"
        for r in rows
    )
    run = subprocess.run(
        [binary],
        input=inputs,
        stdout=subprocess.PIPE,
        text=True,
        check=True,
        timeout=90,
    )
    return compare(rows, run.stdout.splitlines())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("adapter", type=Path, help="Trusted local scenario executable")
    parser.add_argument("--profile", type=Path, required=True)
    args = parser.parse_args()
    profile = load_profile(args.profile)
    rows = generate(profile)["scenarios"]
    issues = execute(args.adapter.resolve(strict=True), rows)
    print(
        json.dumps(
            {
                "cases": len(rows),
                "contradictions": issues,
                "scope": "Finite scenario comparison only. Domain approval remains separate.",
            },
            indent=2,
        )
    )
    if issues:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
