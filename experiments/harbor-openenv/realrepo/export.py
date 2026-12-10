"""Turn a ``bench.py`` run directory into results that can be committed.

A run directory holds Harbor's full trial output: trajectories, logs and each
trial's config, which carries the capture proxy's address and session key.
This keeps one row per trial with the outcome ``bench.py`` recorded and the
token counts Harbor recorded, and refuses to write a row that looks like it
carries an address, a local path or a key.

Usage::

    python realrepo/export.py runs/<name> realrepo/results/<name>

Token counts are ``null`` when Harbor recorded none, as for a trial the
agent timeout killed: unknown, not zero.
"""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path
from typing import Any

BENCH_FIELDS = (
    "harness",
    "task",
    "attempt",
    "trial",
    "reward",
    "ok",
    "exception",
    "turns",
    "seconds",
)

LEAK = re.compile(
    r"\b\d{1,3}(?:\.\d{1,3}){3}\b"  # an IPv4 address
    r"|[a-z][a-z0-9+.-]*://"  # a URL or a secret reference
    r"|(?<![\w.-])/(?:Users|Volumes|home|private|tmp|var|root)/"  # a local path
    r"|\b(?:sk|pk|api|key|token)[-_][A-Za-z0-9]{8,}"  # a key
    r"|\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",  # a UUID
    re.IGNORECASE,
)


def usage(result: dict[str, Any]) -> dict[str, Any]:
    """Token counts from a Harbor ``result.json``, ``None`` where it has none."""
    agent = result.get("agent_result") or {}
    return {
        "input_tokens": agent.get("n_input_tokens"),
        "cache_tokens": agent.get("n_cache_tokens"),
        "output_tokens": agent.get("n_output_tokens"),
    }


def row(bench: dict[str, Any], result: dict[str, Any]) -> dict[str, Any]:
    info = result.get("agent_info") or {}
    return {
        **{field: bench[field] for field in BENCH_FIELDS},
        "agent_version": info.get("version"),
        **usage(result),
        "started_at": result.get("started_at"),
        "finished_at": result.get("finished_at"),
    }


def export(run: Path) -> list[dict[str, Any]]:
    rows = []
    for line in (run / "results.jsonl").read_text().splitlines():
        bench = json.loads(line)
        path = run / bench["harness"] / bench["trial"] / "result.json"
        result = json.loads(path.read_text()) if path.is_file() else {}
        rows.append(row(bench, result))
    return rows


def encode(rows: list[dict[str, Any]]) -> str:
    """One JSON line per row; raises if any row looks like it leaks."""
    lines = []
    for r in rows:
        line = json.dumps(r)
        if leak := LEAK.search(line):
            raise ValueError(f"{r['trial']}: refusing to write {leak.group(0)!r}")
        lines.append(line + "\n")
    return "".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path, help="a bench.py --out directory")
    parser.add_argument("dest", type=Path, help="where to write results.jsonl")
    args = parser.parse_args()
    args.dest.mkdir(parents=True, exist_ok=True)
    (args.dest / "results.jsonl").write_text(encode(export(args.run)))
