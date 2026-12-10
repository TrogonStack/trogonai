"""Summarize a ``bench.py`` run: pass rates with error bars that fit the suite.

Trials of one task are correlated, so the task is the unit: each arm's score
is the mean over tasks of its per-task pass rate, with a standard error
clustered by task. Arms are compared on the tasks both ran, task by task,
which is tighter than comparing two separate intervals because the arms
share which tasks are hard. Intervals are mean ± t·SE at 95%, as in Miller,
"Adding Error Bars to Evals" (arXiv:2411.00640).

Usage::

    python realrepo/summarize.py runs/<name>/results.jsonl

Tasks in ``generate.EXCLUDED`` are left out, so older runs that still
include them are scored like current ones.
"""

from __future__ import annotations

import argparse
import itertools
import json
import statistics
from pathlib import Path
from typing import NamedTuple

# Two-sided 95% Student t quantiles by degrees of freedom; past 30 the
# normal quantile is within 2%.
T_975 = {
    1: 12.706, 2: 4.303, 3: 3.182, 4: 2.776, 5: 2.571, 6: 2.447, 7: 2.365,
    8: 2.306, 9: 2.262, 10: 2.228, 11: 2.201, 12: 2.179, 13: 2.160,
    14: 2.145, 15: 2.131, 16: 2.120, 17: 2.110, 18: 2.101, 19: 2.093,
    20: 2.086, 21: 2.080, 22: 2.074, 23: 2.069, 24: 2.064, 25: 2.060,
    26: 2.056, 27: 2.052, 28: 2.048, 29: 2.045, 30: 2.042,
}  # fmt: skip

# arm -> task -> one 0/1 outcome per trial
Outcomes = dict[str, dict[str, list[float]]]


class Estimate(NamedTuple):
    mean: float
    se: float
    low: float
    high: float
    tasks: int


def load(lines: list[str], excluded: set[str]) -> tuple[Outcomes, dict[str, int]]:
    """Return the outcomes and how many trials of each excluded task were dropped."""
    outcomes: Outcomes = {}
    dropped: dict[str, int] = {}
    for line in lines:
        row = json.loads(line)
        if row["task"] in excluded:
            dropped[row["task"]] = dropped.get(row["task"], 0) + 1
            continue
        # A trial that crashed before grading has no reward; it failed.
        passed = float((row["reward"] or 0) >= 1)
        outcomes.setdefault(row["harness"], {}).setdefault(row["task"], []).append(
            passed
        )
    return outcomes, dropped


def estimate(values: list[float], floor: float) -> Estimate:
    """Mean of per-task ``values`` with a 95% t interval clipped to [``floor``, 1]."""
    mean = statistics.fmean(values)
    se = statistics.stdev(values) / len(values) ** 0.5
    margin = T_975.get(len(values) - 1, 1.96) * se
    return Estimate(
        mean,
        se,
        max(mean - margin, floor),
        min(mean + margin, 1.0),
        len(values),
    )


def rates(tasks: dict[str, list[float]], names: list[str]) -> list[float]:
    return [statistics.fmean(tasks[name]) for name in names]


def arms(outcomes: Outcomes) -> dict[str, Estimate]:
    return {
        arm: estimate(rates(tasks, sorted(tasks)), floor=0.0)
        for arm, tasks in sorted(outcomes.items())
        if len(tasks) > 1
    }


def pairs(outcomes: Outcomes) -> dict[tuple[str, str], Estimate]:
    """Paired difference of every two arms over the tasks both ran."""
    result = {}
    for a, b in itertools.combinations(sorted(outcomes), 2):
        shared = sorted(outcomes[a].keys() & outcomes[b].keys())
        if len(shared) > 1:
            gaps = [
                x - y
                for x, y in zip(rates(outcomes[a], shared), rates(outcomes[b], shared))
            ]
            result[(a, b)] = estimate(gaps, floor=-1.0)
    return result


def report(outcomes: Outcomes, dropped: dict[str, int]) -> str:
    lines = ["arm  pass  [95% CI]  SE  tasks"]
    for arm, e in arms(outcomes).items():
        lines.append(
            f"{arm}  {e.mean:.1%}  [{e.low:.1%}, {e.high:.1%}]  {e.se:.1%}  {e.tasks}"
        )
    lines += ["", "paired difference  [95% CI]  SE  shared tasks"]
    for (a, b), e in pairs(outcomes).items():
        clear = e.low > 0 or e.high < 0
        lines.append(
            f"{a} - {b}: {e.mean:+.1%}  [{e.low:+.1%}, {e.high:+.1%}]  {e.se:.1%}"
            f"  {e.tasks}" + ("" if clear else "  (no clear difference)")
        )
    if dropped:
        summary = ", ".join(f"{task} ({n})" for task, n in sorted(dropped.items()))
        lines += ["", f"excluded tasks, trials dropped: {summary}"]
    return "\n".join(lines)


if __name__ == "__main__":
    from generate import EXCLUDED

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path, help="a bench.py results.jsonl")
    args = parser.parse_args()
    print(report(*load(args.results.read_text().splitlines(), set(EXCLUDED))))
