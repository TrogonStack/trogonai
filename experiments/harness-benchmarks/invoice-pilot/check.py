"""Independent answer key run by the harness task-contract component."""

import json
import sys
from pathlib import Path

EXPECTED = {("north", "10"): ["N03", "N04", "N05"], ("north", "11"): ["N04"],
            ("south", "10"): ["S02"]}


def matches(report, book, tolerance):
    return (isinstance(report, list) and all(isinstance(item, str) for item in report)
            and sorted(report) == EXPECTED[book, tolerance])


if __name__ == "__main__":
    try:
        correct = matches(json.loads(Path("report.json").read_text()), *sys.argv[1:])
    except (OSError, ValueError):
        correct = False
    if not correct:
        sys.exit("The report must contain exactly the invoice IDs outside tolerance.")
