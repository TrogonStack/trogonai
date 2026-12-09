"""Scorecard for invoke-recursion results, and ADR#0105 Decision 0's verdict.

The bar compares the arms on the tasks both arms ran, where both questions
needed days that had left the context: the invoke arm's pass rate must be no
lower than the baseline's, and its billed tokens at least 30% fewer in total.
When any of those runs has estimated token counts, the verdict is withheld,
because the bar is about billed tokens.
"""

import argparse
import json
import statistics
from pathlib import Path

TOKEN_SAVING = 0.30


def load(paths):
    rows = []
    for path in paths:
        rows.extend(json.loads(line) for line in Path(path).read_text().splitlines() if line.strip())
    return rows


class DuplicateRun(ValueError):
    pass


def paired(rows):
    """Rows grouped by (mode, model, budget, days), keeping only tasks both arms ran.

    A task's run in one arm is one observation. A second one would silently
    replace the first and change the totals, so it is an error: run repeats
    with another --seed, which gives them their own task ids.
    """
    groups = {}
    for row in rows:
        key = (row.get("mode"), row.get("model"), row.get("budget"), row.get("days"))
        arms = groups.setdefault(key, {}).setdefault(row["task"], {})
        if row["arm"] in arms:
            raise DuplicateRun(f"task {row['task']} ran twice in the {row['arm']} arm "
                               f"(mode={key[0]}, model={key[1]}, budget={key[2]}, days={key[3]})")
        arms[row["arm"]] = row
    return {key: {task: arms for task, arms in tasks.items() if {"baseline", "invoke"} <= set(arms)}
            for key, tasks in groups.items()}


def verdict(tasks):
    """The bar over the pairs that tested recall. meets_bar is None when it cannot be settled.

    A pair is left out only when a run shows its source days were still in
    context. A run that failed before its question (beyond_window is None)
    stays in, as a failure: leaving it out would hide the failure.
    """
    eligible = {task: arms for task, arms in tasks.items()
                if all(arms[arm].get("beyond_window") is not False for arm in ("baseline", "invoke"))}
    if not eligible:
        return None
    base = [arms["baseline"] for arms in eligible.values()]
    inv = [arms["invoke"] for arms in eligible.values()]
    base_pass = sum(r["correct"] for r in base) / len(base)
    inv_pass = sum(r["correct"] for r in inv) / len(inv)
    base_tokens = sum(r["tokens"]["total"] for r in base)
    inv_tokens = sum(r["tokens"]["total"] for r in inv)
    saving = 1 - inv_tokens / base_tokens if base_tokens else 0.0
    estimated = any(r["tokens"]["estimated"] for r in base + inv)
    return {"tasks": len(eligible), "excluded": len(tasks) - len(eligible),
            "baseline_pass": base_pass, "invoke_pass": inv_pass,
            "baseline_tokens": base_tokens, "invoke_tokens": inv_tokens, "saving": saving,
            "estimated": estimated,
            "meets_bar": None if estimated else inv_pass >= base_pass and saving >= TOKEN_SAVING}


def arm_row(rows):
    totals = [r["tokens"]["total"] for r in rows]
    return (f"{len(rows)} | {sum(r['correct'] for r in rows)}/{len(rows)} | {round(statistics.median(totals))} | "
            f"{round(statistics.median(r['model_calls'] for r in rows))} | "
            f"{sum(r['compactions'] for r in rows)} | {sum(r['scripts'] for r in rows)} | "
            f"{sum(r['invokes'] for r in rows)} | {sum(r['delegates'] for r in rows)} | "
            f"{sum(1 for r in rows if r['error'])}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", nargs="+")
    args = parser.parse_args()
    try:
        groups = paired(load(args.results))
    except DuplicateRun as error:
        raise SystemExit(f"score.py: {error}")
    for (mode, model, budget, days), tasks in groups.items():
        print(f"\n{mode} {model or ''} budget={budget} days={days}\n")
        print("| Arm | Runs | Correct | Median tokens | Median model calls | Compactions | Scripts | Invokes | Delegates | Errors |")
        print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
        for arm in ("baseline", "invoke"):
            print(f"| {arm} | {arm_row([arms[arm] for arms in tasks.values()]) if tasks else '0 | - | - | - | - | - | - | - | -'} |")
        result = verdict(tasks)
        if result is None:
            print("\nNo task ran in both arms with its question beyond the context window.")
            continue
        direction = "fewer" if result["saving"] >= 0 else "more"
        print(f"\nPass rate: baseline {result['baseline_pass']:.0%}, invoke {result['invoke_pass']:.0%}. "
              f"Tokens: invoke used {abs(result['saving']):.0%} {direction} ({result['invoke_tokens']} vs "
              f"{result['baseline_tokens']}).")
        if result["excluded"]:
            print(f"{result['excluded']} task(s) left out: a question's source days were still in context.")
        if result["meets_bar"] is None:
            print("Inconclusive: some token counts are estimated, not billed (the provider returned no usage).")
        else:
            print("Meets the ADR#0105 bar." if result["meets_bar"] else "Does not meet the ADR#0105 bar.")


if __name__ == "__main__":
    main()
