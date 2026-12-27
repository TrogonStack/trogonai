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
include them are scored like current ones. That list names real-repo tasks
only, so a results directory whose ``run.json`` names a registry ``dataset``,
such as Terminal-Bench, is scored as it stands. ``results`` may also be a
``results/<name>`` directory.

For every pair of arms it also lists the regressions: tasks one arm passed
and the other failed on every trial, in both directions, over the tasks both
ran. A net pass-rate gain never hides a previously solved task that now fails.

When the rows carry token counts, as ``export.py`` writes them, it also
reports tokens per solved task and compares arms on the same trials: pairs
match by task and attempt, a pair where either side has no count is skipped,
and the sign test is exact and two-sided with ties left out.
"""

from __future__ import annotations

import argparse
import itertools
import json
import math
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


# arm -> (task, attempt) -> (input tokens, output tokens, passed)
Usage = dict[str, dict[tuple[str, int], tuple[int | None, int | None, bool]]]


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


def regressions(outcomes: Outcomes) -> dict[tuple[str, str], list[str]]:
    """Tasks that passed in the first arm and failed in the second, over the
    tasks both ran. A task counts as passed when any trial passed and failed
    when no trial passed. Both directions are listed for every pair."""
    result = {}
    for a, b in itertools.combinations(sorted(outcomes), 2):
        shared = sorted(outcomes[a].keys() & outcomes[b].keys())
        result[(a, b)] = [
            task
            for task in shared
            if any(outcomes[a][task]) and not any(outcomes[b][task])
        ]
        result[(b, a)] = [
            task
            for task in shared
            if any(outcomes[b][task]) and not any(outcomes[a][task])
        ]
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
    lines += ["", "regressions (passed in first, failed in second)  tasks"]
    for (a, b), tasks in regressions(outcomes).items():
        lines.append(f"{a} -> {b}: {', '.join(tasks) if tasks else 'none'}")
    if dropped:
        summary = ", ".join(f"{task} ({n})" for task, n in sorted(dropped.items()))
        lines += ["", f"excluded tasks, trials dropped: {summary}"]
    return "\n".join(lines)


class Paired(NamedTuple):
    pairs: int
    median_ratio: float | None  # over the pairs whose b side is above zero
    fewer: int
    more: int
    ties: int
    p: float
    ratios: int


def load_usage(lines: list[str], excluded: set[str]) -> Usage:
    usage: Usage = {}
    for line in lines:
        row = json.loads(line)
        if row["task"] in excluded or "input_tokens" not in row:
            continue
        passed = (row["reward"] or 0) >= 1
        usage.setdefault(row["harness"], {})[(row["task"], row["attempt"])] = (
            row["input_tokens"],
            row["output_tokens"],
            passed,
        )
    return usage


def sign_test(wins: int, losses: int) -> float:
    """Exact two-sided sign test p-value; ties are left out before calling."""
    n = wins + losses
    if n == 0:
        return 1.0
    tail = sum(math.comb(n, i) for i in range(min(wins, losses) + 1)) / 2**n
    return min(1.0, 2 * tail)


# arm -> (task, attempt) -> a count, or None when the trial reported none
Counts = dict[str, dict[tuple[str, int], int | None]]


def load_turns(lines: list[str], excluded: set[str]) -> Counts:
    """Model calls per trial, which every ``bench.py`` row carries."""
    turns: Counts = {}
    for line in lines:
        row = json.loads(line)
        if row["task"] not in excluded:
            key = (row["task"], row["attempt"])
            turns.setdefault(row["harness"], {})[key] = row.get("turns")
    return turns


def paired_input(usage: Usage) -> dict[tuple[str, str], Paired]:
    """Input tokens of every two arms on the trials both counted."""
    return paired(
        {arm: {k: v[0] for k, v in trials.items()} for arm, trials in usage.items()}
    )


def paired(counts: Counts) -> dict[tuple[str, str], Paired]:
    """One count of every two arms on the trials both reported it for."""
    result = {}
    for a, b in itertools.combinations(sorted(counts), 2):
        shared = sorted(
            key
            for key in counts[a].keys() & counts[b].keys()
            if counts[a][key] is not None and counts[b][key] is not None
        )
        if not shared:
            continue
        x = [counts[a][key] for key in shared]
        y = [counts[b][key] for key in shared]
        fewer = sum(i < j for i, j in zip(x, y))
        more = sum(i > j for i, j in zip(x, y))
        # A zero count still pairs and signs; it only has no ratio.
        ratios = [i / j for i, j in zip(x, y) if j > 0]
        result[(a, b)] = Paired(
            len(shared),
            statistics.median(ratios) if ratios else None,
            fewer,
            more,
            len(shared) - fewer - more,
            sign_test(fewer, more),
            len(ratios),
        )
    return result


def per_solve(
    trials: list[tuple[int | None, int | None, bool]], i: int
) -> tuple[float | None, int, int]:
    """Tokens per solved trial over the trials that report count ``i``, the
    trials it counted and the solves that make the denominator. Unknown counts
    are left out, not 0; with no solve there is no figure."""
    counted = [t for t in trials if t[i] is not None]
    solved = sum(t[2] for t in counted)
    if not solved:
        return None, len(counted), 0
    return sum(t[i] for t in counted) / solved, len(counted), solved


def _per_solve(trials: list[tuple[int | None, int | None, bool]], i: int) -> str:
    value, counted, solved = per_solve(trials, i)
    if value is None:
        return f"-  ({counted} counted, 0 solved)"
    return f"{value:,.0f}  ({counted} counted, {solved} solved)"


def token_report(usage: Usage) -> str:
    lines = ["arm  solved/trials  input per solve  output per solve"]
    for arm, trials in sorted(usage.items()):
        values = list(trials.values())
        solved = sum(t[2] for t in values)
        lines.append(
            f"{arm}  {solved}/{len(values)}"
            f"  {_per_solve(values, 0)}  {_per_solve(values, 1)}"
        )
    return "\n".join([*lines, "", paired_report("input tokens", paired_input(usage))])


def paired_report(what: str, pairs: dict[tuple[str, str], Paired]) -> str:
    lines = [f"{what} a/b  median  a fewer  a more  ties  sign-test p  pairs  ratios"]
    for (a, b), e in pairs.items():
        median = "-" if e.median_ratio is None else f"{e.median_ratio:.2f}x"
        lines.append(
            f"{a} / {b}: {median}  {e.fewer}  {e.more}  {e.ties}"
            f"  {e.p:.3f}  {e.pairs}  {e.ratios}"
        )
    return "\n".join(lines)


def excluded_for(directory: Path) -> set[str]:
    """The tasks to leave out of a results directory: the real-repo
    exclusions, unless its ``run.json`` names a registry dataset."""
    from generate import EXCLUDED

    try:
        settings = json.loads((directory / "run.json").read_text())
    except (OSError, ValueError):
        return set(EXCLUDED)
    if isinstance(settings, dict) and settings.get("dataset") is not None:
        return set()
    return set(EXCLUDED)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "results", type=Path, help="a bench.py results.jsonl or a directory holding one"
    )
    args = parser.parse_args()
    if args.results.is_dir():
        args.results = args.results / "results.jsonl"
    excluded = excluded_for(args.results.parent)
    lines = args.results.read_text().splitlines()
    print(report(*load(lines, excluded)))
    if usage := load_usage(lines, excluded):
        print("\n" + token_report(usage))
    if pairs_of_turns := paired(load_turns(lines, excluded)):
        print("\n" + paired_report("model calls", pairs_of_turns))
