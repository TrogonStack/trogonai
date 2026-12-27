"""Say what each native arm did with its tools, and how its scripts ended.

Usage, on a run made with ``--keep-sessions``::

    python realrepo/script_use.py runs/<name>

A pass rate and a token count say whether offering scripts helped. This says
why: how many scripts a trial ran, how many calls each made, how many threw,
and how many were stopped by the call limit, which is what decides whether the
limit is too low. It reads ``agent/sessions/*/events.jsonl`` under each trial,
and a trial that kept none is counted as unread rather than as using nothing.
"""

from __future__ import annotations

import argparse
import json
import re
import statistics
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

SCRIPT_TOOL = "run_script"
# How the harness starts the result of a script stopped at the limit, and the
# line it ends every script's result with (``Ledger`` in ``script_run.rs``).
CAPPED = re.compile(r"\Athe script made more than \d+ tool calls and was stopped")
MADE = re.compile(r"\[run_script made (?:(\d+) calls?: )?[^\]]*\]\s*\Z")


@dataclass
class Use:
    trials: int = 0
    unread: int = 0
    tools: Counter[str] = field(default_factory=Counter)
    scripts: int = 0
    failed: int = 0
    capped: int = 0
    # Calls each script made, for the scripts whose record still shows the count.
    calls: list[int] = field(default_factory=list)


def read_events(use: Use, lines: list[str]) -> None:
    for line in lines:
        try:
            event = json.loads(line).get("event") or {}
        except ValueError:
            continue  # a killed trial can end mid-line
        if call := event.get("tool_call"):
            use.tools[call["tool_name"]] += 1
        result = event.get("tool_result")
        if not result or result["tool_name"] != SCRIPT_TOOL:
            continue
        shown = result.get("preview") or ""
        use.scripts += 1
        use.failed += result["status"] != "success"
        use.capped += CAPPED.match(shown) is not None
        if made := MADE.search(shown):
            use.calls.append(int(made[1] or 0))


def load(out: Path) -> dict[str, Use]:
    arms: dict[str, Use] = {}
    for line in (out / "results.jsonl").read_text().splitlines():
        row = json.loads(line)
        use = arms.setdefault(row["harness"], Use())
        use.trials += 1
        sessions = out / row["harness"] / row["trial"] / "agent" / "sessions"
        logs = sorted(sessions.glob("*/events.jsonl"))
        if not logs:
            use.unread += 1
        for log in logs:
            read_events(use, log.read_text(errors="replace").splitlines())
    return arms


def report(arms: dict[str, Use]) -> str:
    lines = []
    for arm, use in sorted(arms.items()):
        read = use.trials - use.unread
        lines.append(f"{arm}: {read}/{use.trials} trials kept their session")
        if not read:
            continue
        tools = ", ".join(
            f"{name} {n / read:.1f}" for name, n in use.tools.most_common()
        )
        lines.append(f"  model's calls per trial: {tools or 'none'}")
        if use.scripts:
            lines.append(
                f"  scripts: {use.scripts}, {use.failed} failed, "
                f"{use.capped} stopped at the call limit ({use.capped / use.scripts:.1%})"
            )
        if use.calls:
            lines.append(
                f"  calls per script: median {statistics.median(use.calls):g}, "
                f"most {max(use.calls)}, known for {len(use.calls)} of {use.scripts}"
            )
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path, help="a bench.py --out directory")
    print(report(load(parser.parse_args().out)))
