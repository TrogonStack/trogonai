"""A local database of every committed benchmark run, and a CLI to read it.

The committed ``results/<name>/`` directories (``results.jsonl`` and
``run.json``, written by ``export.py``) stay the source of truth. This builds
a SQLite file from them, the same way every time, and prints leaderboards,
per-task pass grids and run lists from it. It uses only the standard library
and starts no server. The database is a derived artifact: delete it and
``build`` makes it again. It lives in ``.cache/``, which git ignores.

Usage, from ``experiments/harbor-openenv``::

    python realrepo/benchdb.py build
    python realrepo/benchdb.py leaderboard
    python realrepo/benchdb.py tasks --suite terminal-bench/terminal-bench@5
    python realrepo/benchdb.py runs --format md
    python realrepo/benchdb.py report --out report.html

``build`` reads ``realrepo/results`` and ``terminal-bench/results``; pass
``--results DIR`` (repeatable) to read others. A run belongs to the suite its
``run.json`` ``dataset`` block names, or to ``realrepo`` when it has none.

Numbers from different runs, models or harness versions compare only when the
run settings match: the same task versions, agent timeout, resource limits,
network, attempts and capture level. Every command shows the settings of the
runs behind each number, and the leaderboard warns when one suite's rows were
run with different settings. Nothing here imports another leaderboard.

By default the leaderboard leaves out wiring checks (a run whose ``run.json``
says ``"kind": "wiring"``, or whose status says it is not a measurement) and
runs another run replaced (``"superseded_by": "<run name>"``). They stay in
the database and in ``runs``; ``--include-wiring`` and ``--include-superseded``
put them back.

Pass rates follow ``summarize.py``: a harness's score is the mean over tasks
of its per-task pass rate, with a 95% interval from a standard error
clustered by task. Tasks in ``generate.EXCLUDED`` are left out of the
real-repo suite, as there. Tokens per solved task count only trials that
reported tokens, and say how many.
"""

from __future__ import annotations

import argparse
import html
import json
import os
import sqlite3
import sys
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import suites
import summarize
from generate import EXCLUDED

ROOT = HERE.parent
DEFAULT_DB = suites.CACHE / "benchmarks.sqlite"
DEFAULT_RESULTS = (HERE / "results", ROOT / "terminal-bench" / "results")

# The fields of a results.jsonl row, in export.py's SCHEMA order.
ROW_FIELDS = (
    "harness",
    "task",
    "attempt",
    "trial",
    "reward",
    "ok",
    "exception",
    "turns",
    "seconds",
    "agent_version",
    "input_tokens",
    "cache_tokens",
    "output_tokens",
    "started_at",
    "finished_at",
)
KINDS = ("measurement", "wiring")
# Tasks a suite leaves out of its scores, with the reason.
EXCLUDED_BY_SUITE = {suites.LOCAL: EXCLUDED}

NOTE = (
    "Numbers from different runs, models or harness versions compare only when "
    "the run settings match: task versions, agent timeout, resource limits, "
    "network, attempts and capture level. See the settings of each run below."
)

SQL = """
CREATE TABLE suites (
    name TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('local', 'registry')),
    source TEXT NOT NULL,
    ref TEXT,
    content_hash TEXT
);
CREATE TABLE suite_tasks (
    suite TEXT NOT NULL REFERENCES suites (name),
    task TEXT NOT NULL,
    version TEXT,
    digest TEXT,
    excluded INTEGER NOT NULL DEFAULT 0,
    exclusion_reason TEXT,
    PRIMARY KEY (suite, task)
);
CREATE TABLE runs (
    id INTEGER PRIMARY KEY,
    suite TEXT NOT NULL REFERENCES suites (name),
    name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('measurement', 'wiring')),
    status TEXT,
    question TEXT,
    superseded_by TEXT,
    superseded_trials TEXT NOT NULL,
    commit_sha TEXT,
    model TEXT,
    model_id TEXT,
    harnesses TEXT NOT NULL,
    harbor TEXT,
    openenv TEXT,
    bench TEXT,
    agent_timeout_seconds REAL,
    sandbox TEXT,
    capture_level TEXT,
    started_at TEXT,
    finished_at TEXT,
    caveats TEXT NOT NULL,
    settings TEXT NOT NULL,
    UNIQUE (suite, name)
);
CREATE TABLE trials (
    run_id INTEGER NOT NULL REFERENCES runs (id),
    line INTEGER NOT NULL,
    harness TEXT NOT NULL,
    task TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    trial TEXT NOT NULL,
    reward REAL,
    ok INTEGER NOT NULL,
    exception TEXT,
    turns INTEGER,
    seconds INTEGER NOT NULL,
    agent_version TEXT,
    input_tokens INTEGER,
    cache_tokens INTEGER,
    output_tokens INTEGER,
    started_at TEXT,
    finished_at TEXT,
    PRIMARY KEY (run_id, line),
    UNIQUE (run_id, harness, task, attempt)
);
CREATE VIEW trial_results AS
    SELECT runs.suite, runs.name AS run, runs.kind, runs.superseded_by,
           runs.model_id, trials.*,
           COALESCE(trials.reward, 0) >= 1 AS passed
    FROM trials JOIN runs ON runs.id = trials.run_id;
"""


class BuildError(ValueError):
    """A results directory the database cannot be built from."""


def model_id(model: Any) -> str | None:
    """``run.json`` describes the model in prose ("name, served by ..."); its
    first clause is the name that groups runs."""
    if not isinstance(model, str) or not model.strip():
        return None
    return model.split(",", 1)[0].strip()


def run_kind(settings: dict[str, Any]) -> str:
    """``measurement`` or ``wiring``. ``run.json`` may say so in ``kind``;
    older files say it in ``status``, as "not a measurement"."""
    kind = settings.get("kind")
    if kind is not None:
        if kind not in KINDS:
            raise BuildError(f"kind must be one of {KINDS}, not {kind!r}")
        return kind
    status = str(settings.get("status") or "").lower()
    return "wiring" if "not a measurement" in status else "measurement"


@dataclass
class Run:
    suite: str
    name: str
    path: Path
    settings: dict[str, Any]
    rows: list[dict[str, Any]]


def _read_run(path: Path) -> Run:
    try:
        settings = json.loads((path / "run.json").read_text())
        lines = (path / "results.jsonl").read_text().splitlines()
    except (OSError, ValueError) as error:
        raise BuildError(
            f"{path.name}: cannot read run.json and results.jsonl"
        ) from error
    if not isinstance(settings, dict):
        raise BuildError(f"{path.name}: run.json is not an object")
    dataset = settings.get("dataset")
    if dataset is None:
        suite = suites.LOCAL
    else:
        try:
            suite = suites.suite_name(dataset["ref"])
        except (suites.SuiteError, KeyError, TypeError) as error:
            raise BuildError(
                f"{path.name}: run.json dataset has no usable ref"
            ) from error
    rows = []
    for number, line in enumerate(lines, 1):
        row = json.loads(line)
        if not isinstance(row, dict) or list(row) != list(ROW_FIELDS):
            raise BuildError(f"{path.name}: line {number} is not a results row")
        rows.append(row)
    if not rows:
        raise BuildError(f"{path.name}: results.jsonl has no rows")
    return Run(suite, path.name, path, settings, rows)


def read_runs(results: list[Path]) -> list[Run]:
    runs = []
    for directory in results:
        if not directory.is_dir():
            continue
        runs += [_read_run(p) for p in sorted(directory.iterdir()) if p.is_dir()]
    runs.sort(key=lambda r: (r.suite, r.name))
    keys = [(r.suite, r.name) for r in runs]
    if len(set(keys)) != len(keys):
        raise BuildError("two results directories hold the same run name")
    return runs


def _suite_rows(runs: list[Run]) -> tuple[list[tuple], list[tuple]]:
    """The ``suites`` and ``suite_tasks`` rows. A registry suite's tasks come
    from its runs' ``dataset`` blocks, which must agree."""
    suite_rows: dict[str, tuple] = {}
    task_rows: dict[str, list[tuple]] = {}
    seen: dict[str, tuple[str, dict[str, Any]]] = {}
    for run in runs:
        if run.suite == suites.LOCAL:
            continue
        block = run.settings["dataset"]
        if run.suite in seen and seen[run.suite][1] != block:
            raise BuildError(
                f"{run.name} and {seen[run.suite][0]} record different task "
                f"manifests for {run.suite}, so their numbers do not compare"
            )
        seen[run.suite] = (run.name, block)
        suite_rows[run.suite] = (
            run.suite,
            "registry",
            block["ref"],
            block["ref"],
            block.get("content_hash"),
        )
        task_rows[run.suite] = [
            (run.suite, t["name"], t.get("version"), t.get("digest"), 0, None)
            for t in block["tasks"]
        ]
    suite_rows[suites.LOCAL] = (suites.LOCAL, "local", "realrepo/tasks", None, None)
    names = {p.name for p in suites.task_dirs(suites.LOCAL_TASKS)}
    task_rows[suites.LOCAL] = [
        (suites.LOCAL, n, None, None, int(n in EXCLUDED), EXCLUDED.get(n))
        for n in sorted(names | set(EXCLUDED))
    ]
    return (
        [suite_rows[k] for k in sorted(suite_rows)],
        [t for k in sorted(task_rows) for t in sorted(task_rows[k])],
    )


def build(db: Path, results: list[Path] | None = None) -> dict[str, int]:
    """Write ``db`` from the results directories, replacing any file there.
    The same inputs always give the same rows in the same order."""
    runs = read_runs(list(results if results is not None else DEFAULT_RESULTS))
    names = {(r.suite, r.name) for r in runs}
    for run in runs:
        newer = run.settings.get("superseded_by")
        if newer is not None and (run.suite, newer) not in names:
            raise BuildError(f"{run.name}: superseded_by names no run of {run.suite}")
    db.parent.mkdir(parents=True, exist_ok=True)
    tmp = db.with_name(db.name + ".tmp")
    tmp.unlink(missing_ok=True)
    conn = sqlite3.connect(tmp)
    try:
        conn.executescript(SQL)
        suite_rows, task_rows = _suite_rows(runs)
        conn.executemany("INSERT INTO suites VALUES (?, ?, ?, ?, ?)", suite_rows)
        conn.executemany("INSERT INTO suite_tasks VALUES (?, ?, ?, ?, ?, ?)", task_rows)
        trials = 0
        for run_id, run in enumerate(runs, 1):
            s = run.settings
            try:
                kind = run_kind(s)
            except BuildError as error:
                raise BuildError(f"{run.name}: {error}") from None
            conn.execute(
                "INSERT INTO runs VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                (
                    run_id,
                    run.suite,
                    run.name,
                    kind,
                    s.get("status"),
                    s.get("question"),
                    s.get("superseded_by"),
                    json.dumps(s.get("superseded") or [], sort_keys=True),
                    s.get("commit"),
                    s.get("model"),
                    model_id(s.get("model")),
                    json.dumps(s.get("harnesses") or {}, sort_keys=True),
                    s.get("harbor"),
                    s.get("openenv"),
                    s.get("bench"),
                    s.get("agent_timeout_seconds"),
                    s.get("sandbox"),
                    s.get("capture_level"),
                    s.get("started_at"),
                    s.get("finished_at"),
                    json.dumps(s.get("caveats") or [], sort_keys=True),
                    json.dumps(s, sort_keys=True),
                ),
            )
            for line, row in enumerate(run.rows, 1):
                conn.execute(
                    f"INSERT INTO trials VALUES (?, ?{', ?' * len(ROW_FIELDS)})",
                    (run_id, line, *(row[f] for f in ROW_FIELDS)),
                )
                trials += 1
        conn.commit()
    except sqlite3.IntegrityError as error:
        raise BuildError(f"inconsistent results: {error}") from error
    finally:
        conn.close()
    os.replace(tmp, db)
    return {"suites": len(suite_rows), "runs": len(runs), "trials": trials}


# --- queries ----------------------------------------------------------------


def connect(db: Path) -> sqlite3.Connection:
    if not db.is_file():
        raise BuildError(f"no database at {db.name}; run `benchdb.py build` first")
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    return conn


def _shown(include_wiring: bool, include_superseded: bool) -> str:
    """The SQL condition on ``runs`` that keeps what the flags allow."""
    conditions = []
    if not include_wiring:
        conditions.append("runs.kind = 'measurement'")
    if not include_superseded:
        conditions.append("runs.superseded_by IS NULL")
    return " AND ".join(conditions) or "1"


def _runs(conn: sqlite3.Connection, suite: str | None, shown: str) -> list[sqlite3.Row]:
    return conn.execute(
        f"SELECT * FROM runs WHERE ({shown.replace('runs.', '')}) "
        "AND (? IS NULL OR suite = ?) ORDER BY suite, name",
        (suite, suite),
    ).fetchall()


def settings_of(run: sqlite3.Row) -> dict[str, Any]:
    """What a reader needs to judge whether two runs compare."""
    recorded = json.loads(run["settings"])
    return {
        "suite": run["suite"],
        "run": run["name"],
        "kind": run["kind"],
        "superseded_by": run["superseded_by"],
        "model": run["model_id"],
        "commit": (run["commit_sha"] or "")[:12] or None,
        "harnesses": json.loads(run["harnesses"]),
        "harbor": run["harbor"],
        "openenv": run["openenv"],
        "bench": run["bench"],
        "agent_timeout_seconds": run["agent_timeout_seconds"],
        "sandbox": run["sandbox"],
        "capture_level": run["capture_level"],
        "native_limits": recorded.get("native_limits"),
        "cpu_limit_enforced": recorded.get("cpu_limit_enforced"),
    }


def _comparable(runs: list[dict[str, Any]]) -> tuple:
    """The settings two runs must share before their numbers compare."""
    first = runs[0]
    return tuple(
        # Versions and limits are maps; sorted keys make equal ones equal.
        json.dumps(first[k], sort_keys=True)
        for k in (
            "commit",
            "bench",
            "agent_timeout_seconds",
            "sandbox",
            "capture_level",
            "harnesses",
            "harbor",
            "openenv",
            "native_limits",
            "cpu_limit_enforced",
        )
    )


def leaderboard(
    conn: sqlite3.Connection,
    suite: str | None = None,
    include_wiring: bool = False,
    include_superseded: bool = False,
) -> dict[str, Any]:
    """One row per suite, model and harness, pooled over the runs shown."""
    shown = _shown(include_wiring, include_superseded)
    runs = {r["id"]: r for r in _runs(conn, suite, shown)}
    groups: dict[tuple[str, str, str], list[sqlite3.Row]] = defaultdict(list)
    dropped: dict[str, int] = defaultdict(int)
    for t in conn.execute("SELECT * FROM trial_results ORDER BY run_id, line"):
        if t["run_id"] not in runs:
            continue
        if t["task"] in EXCLUDED_BY_SUITE.get(t["suite"], {}):
            dropped[t["suite"]] += 1
            continue
        groups[(t["suite"], t["model_id"] or "unknown", t["harness"])].append(t)
    rows = []
    for (name, model, harness), trials in groups.items():
        per_task: dict[str, list[float]] = defaultdict(list)
        for t in trials:
            per_task[t["task"]].append(float(t["passed"]))
        rates = summarize.rates(per_task, sorted(per_task))
        interval = summarize.estimate(rates, floor=0.0) if len(rates) > 1 else None
        usage = [
            (t["input_tokens"], t["output_tokens"], bool(t["passed"])) for t in trials
        ]
        in_per, in_counted, solved = summarize.per_solve(usage, 0)
        out_per, out_counted, _ = summarize.per_solve(usage, 1)
        rows.append(
            {
                "suite": name,
                "model": model,
                "harness": harness,
                "tasks": len(per_task),
                "attempts": len(trials),
                "solved_trials": sum(bool(t["passed"]) for t in trials),
                "pass_rate": sum(rates) / len(rates),
                "ci_low": interval.low if interval else None,
                "ci_high": interval.high if interval else None,
                "se": interval.se if interval else None,
                "input_per_solve": in_per,
                "input_counted": in_counted,
                "output_per_solve": out_per,
                "output_counted": out_counted,
                "solves_counted": solved,
                "runs": sorted({t["run"] for t in trials}),
                "agent_versions": sorted(
                    {t["agent_version"] for t in trials if t["agent_version"]}
                ),
            }
        )
    rows.sort(key=lambda r: (r["suite"], -r["pass_rate"], r["model"], r["harness"]))
    settings = [
        settings_of(r)
        for r in runs.values()
        if any(r["name"] in x["runs"] and r["suite"] == x["suite"] for x in rows)
    ]
    notes = [NOTE]
    for name in sorted({r["suite"] for r in rows}):
        in_suite = [s for s in settings if s["suite"] == name]
        if len({_comparable([s]) for s in in_suite}) > 1:
            notes.append(
                f"{name}: these runs differ in commit, bench flags, timeout, "
                "sandbox or capture level, so their rows do not compare directly."
            )
    for name, count in sorted(dropped.items()):
        notes.append(
            f"{name}: {count} trials of tasks the suite excludes are left out, as in summarize.py."
        )
    return {"rows": rows, "settings": settings, "notes": notes}


def task_grid(
    conn: sqlite3.Connection,
    suite: str,
    include_wiring: bool = False,
    include_superseded: bool = False,
) -> dict[str, Any]:
    """Passed over attempted trials for each task and each model and harness."""
    shown = _shown(include_wiring, include_superseded)
    runs = {r["id"]: r for r in _runs(conn, suite, shown)}
    cells: dict[tuple[str, str], list[int]] = defaultdict(lambda: [0, 0])
    columns: set[str] = set()
    tasks: set[str] = set()
    for t in conn.execute(
        "SELECT * FROM trial_results WHERE suite = ? ORDER BY run_id, line", (suite,)
    ):
        if t["run_id"] not in runs:
            continue
        column = f"{t['model_id'] or 'unknown'} / {t['harness']}"
        columns.add(column)
        tasks.add(t["task"])
        cell = cells[(t["task"], column)]
        cell[0] += int(t["passed"])
        cell[1] += 1
    excluded = EXCLUDED_BY_SUITE.get(suite, {})
    ordered = sorted(columns)
    rows = [
        {
            "task": task,
            "excluded": task in excluded,
            "cells": {
                c: {"passed": cells[(task, c)][0], "attempts": cells[(task, c)][1]}
                for c in ordered
                if (task, c) in cells
            },
        }
        for task in sorted(tasks)
    ]
    known = conn.execute(
        "SELECT COUNT(*) FROM suite_tasks WHERE suite = ? AND excluded = 0", (suite,)
    ).fetchone()[0]
    settings = [settings_of(r) for r in runs.values()]
    notes = [NOTE]
    if excluded:
        notes.append(
            "* a task the suite excludes; summarize.py and the leaderboard leave it out."
        )
    return {
        "suite": suite,
        "columns": ordered,
        "rows": rows,
        "suite_tasks": known,
        "settings": settings,
        "notes": notes,
    }


def run_list(conn: sqlite3.Connection, suite: str | None = None) -> dict[str, Any]:
    out = []
    for r in conn.execute(
        "SELECT runs.*, (SELECT COUNT(*) FROM trials WHERE run_id = runs.id) AS n "
        "FROM runs WHERE (? IS NULL OR suite = ?) ORDER BY suite, name",
        (suite, suite),
    ):
        out.append(
            {
                **settings_of(r),
                "status": r["status"],
                "question": r["question"],
                "trials": r["n"],
                "started_at": r["started_at"],
                "finished_at": r["finished_at"],
                "caveats": json.loads(r["caveats"]),
                "superseded_trials": json.loads(r["superseded_trials"]),
            }
        )
    return {"rows": out, "notes": [NOTE]}


# --- output -----------------------------------------------------------------


def pct(x: float | None) -> str:
    return "-" if x is None else f"{x:.1%}"


def tokens(value: float | None, counted: int) -> str:
    return "-" if value is None else f"{value:,.0f} ({counted})"


def leaderboard_table(report: dict[str, Any]) -> tuple[list[str], list[list[str]]]:
    columns = [
        "suite",
        "model",
        "harness",
        "tasks",
        "attempts",
        "pass rate [95% CI]",
        "input/solve (n)",
        "output/solve (n)",
        "runs",
    ]
    rows = []
    for r in report["rows"]:
        interval = (
            "n/a (one task)"
            if r["ci_low"] is None
            else f"[{pct(r['ci_low'])}, {pct(r['ci_high'])}]"
        )
        rows.append(
            [
                r["suite"],
                r["model"],
                r["harness"],
                str(r["tasks"]),
                str(r["attempts"]),
                f"{pct(r['pass_rate'])} {interval}",
                tokens(r["input_per_solve"], r["input_counted"]),
                tokens(r["output_per_solve"], r["output_counted"]),
                ", ".join(r["runs"]),
            ]
        )
    return columns, rows


def grid_table(report: dict[str, Any]) -> tuple[list[str], list[list[str]]]:
    columns = ["task", *report["columns"]]
    rows = []
    for r in report["rows"]:
        cells = [
            f"{c['passed']}/{c['attempts']}" if (c := r["cells"].get(name)) else "-"
            for name in report["columns"]
        ]
        rows.append([r["task"] + ("*" if r["excluded"] else ""), *cells])
    return columns, rows


def runs_table(report: dict[str, Any]) -> tuple[list[str], list[list[str]]]:
    columns = [
        "suite",
        "run",
        "kind",
        "superseded by",
        "model",
        "harnesses",
        "commit",
        "trials",
        "started",
    ]
    rows = [
        [
            r["suite"],
            r["run"],
            r["kind"],
            r["superseded_by"] or "-",
            r["model"] or "-",
            ", ".join(f"{h} {v}" for h, v in r["harnesses"].items()),
            r["commit"] or "-",
            str(r["trials"]),
            r["started_at"] or "-",
        ]
        for r in report["rows"]
    ]
    return columns, rows


def settings_lines(s: dict[str, Any]) -> list[str]:
    lines = [
        f"{s['suite']} / {s['run']} ({s['kind']}"
        + (f", superseded by {s['superseded_by']}" if s["superseded_by"] else "")
        + ")"
    ]
    for key in (
        "model",
        "commit",
        "bench",
        "agent_timeout_seconds",
        "sandbox",
        "capture_level",
        "native_limits",
        "cpu_limit_enforced",
        "harbor",
        "openenv",
    ):
        if s.get(key) is not None:
            value = s[key]
            if isinstance(value, dict):
                value = json.dumps(value, sort_keys=True)
            lines.append(f"  {key}: {value}")
    return lines


def run_detail(r: dict[str, Any]) -> list[str]:
    lines = settings_lines(r)
    lines.append(f"  status: {r['status']}")
    for caveat in r["caveats"]:
        lines.append(f"  caveat: {caveat}")
    for item in r["superseded_trials"]:
        lines.append(f"  superseded trials: {', '.join(item['trials'])}: {item['why']}")
    return lines


def text_table(columns: list[str], rows: list[list[str]]) -> str:
    widths = [
        max(len(c), *(len(r[i]) for r in rows)) if rows else len(c)
        for i, c in enumerate(columns)
    ]

    def line(cells: list[str]) -> str:
        return "  ".join(c.ljust(w) for c, w in zip(cells, widths)).rstrip()

    return "\n".join([line(columns), line(["-" * w for w in widths]), *map(line, rows)])


def md_table(columns: list[str], rows: list[list[str]]) -> str:
    def esc(cell: str) -> str:
        return cell.replace("|", "\\|")

    def line(cells: list[str]) -> str:
        return "| " + " | ".join(esc(c) for c in cells) + " |"

    return "\n".join([line(columns), line(["---"] * len(columns)), *map(line, rows)])


@dataclass
class View:
    """One report ready to print in any format."""

    title: str
    columns: list[str]
    rows: list[list[str]]
    notes: list[str]
    details: list[str] = field(default_factory=list)
    data: dict[str, Any] = field(default_factory=dict)

    def text(self) -> str:
        parts = [
            self.title,
            "",
            text_table(self.columns, self.rows) if self.rows else "(no rows)",
        ]
        if self.notes:
            parts += ["", *self.notes]
        if self.details:
            parts += ["", "settings:", *self.details]
        return "\n".join(parts)

    def md(self) -> str:
        parts = [
            f"## {self.title}",
            "",
            md_table(self.columns, self.rows) if self.rows else "(no rows)",
        ]
        if self.notes:
            parts += ["", *(f"- {n}" for n in self.notes)]
        if self.details:
            parts += ["", "Settings:", "", "```", *self.details, "```"]
        return "\n".join(parts)

    def json(self) -> str:
        return json.dumps(self.data, indent=2, sort_keys=True, default=str)

    def html(self) -> str:
        e = html.escape
        head = "".join(f"<th>{e(c)}</th>" for c in self.columns)
        body = "".join(
            "<tr>" + "".join(f"<td>{e(c)}</td>" for c in r) + "</tr>" for r in self.rows
        )
        notes = "".join(f"<p class=note>{e(n)}</p>" for n in self.notes)
        details = f"<pre>{e(chr(10).join(self.details))}</pre>" if self.details else ""
        return (
            f"<h2>{e(self.title)}</h2><table><thead><tr>{head}</tr></thead>"
            f"<tbody>{body}</tbody></table>{notes}{details}"
        )

    def render(self, fmt: str) -> str:
        return {"table": self.text, "md": self.md, "json": self.json}[fmt]()


def leaderboard_view(report: dict[str, Any]) -> View:
    columns, rows = leaderboard_table(report)
    details = [line for s in report["settings"] for line in settings_lines(s)]
    return View("Leaderboard", columns, rows, report["notes"], details, report)


def grid_view(report: dict[str, Any]) -> View:
    columns, rows = grid_table(report)
    details = [line for s in report["settings"] for line in settings_lines(s)]
    return View(
        f"Task grid: {report['suite']}", columns, rows, report["notes"], details, report
    )


def runs_view(report: dict[str, Any]) -> View:
    columns, rows = runs_table(report)
    details = [line for r in report["rows"] for line in run_detail(r)]
    return View("Runs", columns, rows, report["notes"], details, report)


CSS = (
    "body{font:14px/1.4 system-ui,sans-serif;margin:2rem;max-width:90rem}"
    "table{border-collapse:collapse;margin:.5rem 0}"
    "td,th{border:1px solid #bbb;padding:.25rem .5rem;text-align:left}"
    "th{background:#eee}pre{background:#f6f6f6;padding:.5rem;overflow:auto}"
    ".note{color:#444;max-width:60rem}"
)


def html_report(
    conn: sqlite3.Connection, include_wiring: bool, include_superseded: bool
) -> str:
    """One static page: the leaderboard, a task grid per suite and every run."""
    flags = (include_wiring, include_superseded)
    parts = [
        leaderboard_view(leaderboard(conn, None, *flags)),
        *(
            grid_view(task_grid(conn, s["name"], *flags))
            for s in conn.execute("SELECT name FROM suites ORDER BY name")
            if conn.execute(
                "SELECT 1 FROM runs WHERE suite = ?", (s["name"],)
            ).fetchone()
        ),
        runs_view(run_list(conn)),
    ]
    body = "".join(p.html() for p in parts)
    return (
        "<!doctype html><html lang=en><meta charset=utf-8>"
        f"<title>Benchmark runs</title><style>{CSS}</style>"
        f"<h1>Benchmark runs</h1>{body}</html>\n"
    )


# --- command line -----------------------------------------------------------


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--db", type=Path, default=DEFAULT_DB, help="the database file")
    sub = parser.add_subparsers(dest="command", required=True)

    b = sub.add_parser(
        "build", help="rebuild the database from the results directories"
    )
    b.add_argument(
        "--results", type=Path, action="append", help="a results/ directory; repeatable"
    )

    def common(p: argparse.ArgumentParser, suite_required: bool = False) -> None:
        p.add_argument(
            "--suite", required=suite_required, help="a suite name, e.g. realrepo"
        )
        p.add_argument("--format", choices=("table", "md", "json"), default="table")

    def flags(p: argparse.ArgumentParser) -> None:
        p.add_argument(
            "--include-wiring", action="store_true", help="include wiring checks"
        )
        p.add_argument(
            "--include-superseded", action="store_true", help="include superseded runs"
        )

    lb = sub.add_parser(
        "leaderboard", help="pass rate and tokens per solve by suite, model and harness"
    )
    common(lb)
    flags(lb)
    tk = sub.add_parser("tasks", help="a per-task pass grid for one suite")
    common(tk, suite_required=True)
    flags(tk)
    rn = sub.add_parser("runs", help="list runs with their settings")
    common(rn)
    rp = sub.add_parser("report", help="write a static HTML report")
    rp.add_argument("--out", type=Path, required=True)
    flags(rp)

    args = parser.parse_args(argv)
    try:
        if args.command == "build":
            counts = build(args.db, args.results)
            print(
                "built {suites} suites, {runs} runs, {trials} trials".format(**counts)
            )
            return 0
        conn = connect(args.db)
        try:
            if args.command == "report":
                args.out.write_text(
                    html_report(conn, args.include_wiring, args.include_superseded)
                )
                print(f"wrote {args.out.name}")
                return 0
            if args.command == "leaderboard":
                view = leaderboard_view(
                    leaderboard(
                        conn, args.suite, args.include_wiring, args.include_superseded
                    )
                )
            elif args.command == "tasks":
                view = grid_view(
                    task_grid(
                        conn, args.suite, args.include_wiring, args.include_superseded
                    )
                )
            else:
                view = runs_view(run_list(conn, args.suite))
        finally:
            conn.close()
        print(view.render(args.format))
    except (BuildError, suites.SuiteError, OSError, sqlite3.Error) as error:
        print(f"benchdb: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
