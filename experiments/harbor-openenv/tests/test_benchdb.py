"""The benchmark database, built from fixture results with known answers."""

from __future__ import annotations

import json
import sqlite3
import sys
from pathlib import Path

import pytest

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
sys.path.insert(0, str(REALREPO))

import benchdb

REF = "terminal-bench/terminal-bench@5"
HASH = "sha256:" + "1f" * 32
DATASET = {
    "ref": REF,
    "content_hash": HASH,
    "tasks": [
        {"name": n, "version": "1.0", "digest": "sha256:" + f"{i}e" * 32}
        for i, n in enumerate(("task-a", "task-b", "task-c"), 1)
    ],
}


def row(
    harness: str,
    task: str,
    attempt: int,
    reward: float | None,
    tokens: tuple[int, int] | None = (0, 0),
) -> dict:
    return {
        "harness": harness,
        "task": task,
        "attempt": attempt,
        "trial": f"{task}-a{attempt}-{task}-0123abcd",
        "reward": reward,
        "ok": reward is not None,
        "exception": None,
        "turns": 3,
        "seconds": 10,
        "agent_version": "1.0.0",
        "input_tokens": None if tokens is None else tokens[0],
        "cache_tokens": None if tokens is None else 0,
        "output_tokens": None if tokens is None else tokens[1],
        "started_at": "2026-12-09T10:00:00Z",
        "finished_at": "2026-12-09T10:01:00Z",
    }


def write_run(
    results: Path,
    name: str,
    rows: list[dict],
    dataset: dict | None = DATASET,
    **settings,
) -> None:
    run = results / name
    run.mkdir(parents=True)
    document = {
        "question": "q",
        "status": "complete",
        "commit": "0" * 40,
        "model": "model-one, served by a local box",
        "harnesses": {"pi": "1.0.0"},
        "bench": "bench.py --attempts 2",
        "agent_timeout_seconds": 2400,
        "sandbox": "Docker",
        "capture_level": "text",
        "caveats": ["a caveat"],
        **settings,
    }
    if dataset is not None:
        document["dataset"] = dataset
    (run / "run.json").write_text(json.dumps(document))
    (run / "results.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))


# pi on three tasks, two attempts each. Per-task pass rates are 0.5, 1 and 0,
# so the pass rate is 0.5 with a task-clustered standard error of
# 0.5 / sqrt(3). Three trials are solved. Tokens are counted on the five
# trials that report them: input 100 + 50 + 200 + 300 + 10, output 7 + 5 +
# 20 + 30 + 1.
MAIN = [
    row("pi", "task-a", 1, 1.0, (100, 7)),
    row("pi", "task-a", 2, 0.0, (50, 5)),
    row("pi", "task-b", 1, 1.0, (200, 20)),
    row("pi", "task-b", 2, 1.0, (300, 30)),
    row("pi", "task-c", 1, 0.0, (10, 1)),
    row("pi", "task-c", 2, 0.0, None),
]


@pytest.fixture
def results(tmp_path: Path) -> Path:
    root = tmp_path / "results"
    write_run(root, "2026-12-01-main", MAIN)
    # A wiring check that solves everything, named by its status text.
    write_run(
        root,
        "2026-12-02-wiring",
        [row("pi", t, 1, 1.0) for t in ("task-a", "task-b", "task-c")],
        status="wiring check, not a measurement",
    )
    # A run another run replaced, which also solves everything.
    write_run(
        root,
        "2026-12-03-old",
        [row("pi", t, 1, 1.0) for t in ("task-a", "task-b", "task-c")],
        superseded_by="2026-12-01-main",
    )
    return root


@pytest.fixture
def db(tmp_path: Path, results: Path) -> Path:
    path = tmp_path / "cache" / "bench.sqlite"
    benchdb.build(path, [results])
    return path


def board(db: Path, **flags):
    conn = benchdb.connect(db)
    try:
        return benchdb.leaderboard(conn, **flags)
    finally:
        conn.close()


def test_build_counts_and_keeps_every_trial_field(db: Path) -> None:
    conn = sqlite3.connect(db)
    assert conn.execute("select count(*) from runs").fetchone() == (3,)
    assert conn.execute("select count(*) from trials").fetchone() == (12,)
    got = conn.execute(
        "select harness, task, attempt, trial, reward, ok, exception, turns, "
        "seconds, agent_version, input_tokens, cache_tokens, output_tokens, "
        "started_at, finished_at from trials "
        "where run_id = (select id from runs where name = '2026-12-01-main') "
        "order by line"
    ).fetchall()
    assert [dict(zip(benchdb.ROW_FIELDS, r)) for r in got] == [
        {**r, "ok": int(r["ok"])} for r in MAIN
    ]
    suite = conn.execute(
        "select * from suites where name = 'terminal-bench/terminal-bench@5'"
    )
    assert suite.fetchone() == (REF, "registry", REF, REF, HASH)
    assert conn.execute(
        "select count(*) from suite_tasks where suite = 'terminal-bench/terminal-bench@5'"
    ).fetchone() == (3,)


def test_runs_record_settings_kind_and_supersession(db: Path) -> None:
    conn = benchdb.connect(db)
    runs = {r["name"]: r for r in conn.execute("select * from runs")}
    assert runs["2026-12-01-main"]["kind"] == "measurement"
    assert runs["2026-12-01-main"]["model_id"] == "model-one"
    assert runs["2026-12-01-main"]["agent_timeout_seconds"] == 2400
    assert runs["2026-12-02-wiring"]["kind"] == "wiring"
    assert runs["2026-12-03-old"]["superseded_by"] == "2026-12-01-main"
    assert runs["2026-12-03-old"]["kind"] == "measurement"


def test_build_is_deterministic_and_replaces_the_file(
    tmp_path: Path, results: Path
) -> None:
    def dump(path: Path) -> list[str]:
        conn = sqlite3.connect(path)
        try:
            return list(conn.iterdump())
        finally:
            conn.close()

    a, b = tmp_path / "a.sqlite", tmp_path / "b.sqlite"
    benchdb.build(a, [results])
    benchdb.build(b, [results])
    benchdb.build(b, [results])
    assert dump(a) == dump(b)


def test_the_leaderboard_numbers_match_the_fixture(db: Path) -> None:
    [entry] = board(db)["rows"]
    assert (entry["suite"], entry["model"], entry["harness"]) == (
        REF,
        "model-one",
        "pi",
    )
    assert entry["tasks"] == 3
    assert entry["attempts"] == 6
    assert entry["runs"] == ["2026-12-01-main"]
    assert entry["pass_rate"] == pytest.approx(0.5)
    assert entry["se"] == pytest.approx(0.5 / 3**0.5)
    margin = 4.303 * 0.5 / 3**0.5
    assert entry["ci_low"] == pytest.approx(max(0.5 - margin, 0.0))
    assert entry["ci_high"] == pytest.approx(min(0.5 + margin, 1.0))
    assert entry["solves_counted"] == 3
    assert entry["input_counted"] == 5
    assert entry["input_per_solve"] == pytest.approx(660 / 3)
    assert entry["output_per_solve"] == pytest.approx(63 / 3)


def test_wiring_and_superseded_runs_stay_out_unless_asked(db: Path) -> None:
    [only] = board(db)["rows"]
    assert only["attempts"] == 6
    [wired] = board(db, include_wiring=True)["rows"]
    assert wired["attempts"] == 9
    assert wired["runs"] == ["2026-12-01-main", "2026-12-02-wiring"]
    [old] = board(db, include_superseded=True)["rows"]
    assert old["runs"] == ["2026-12-01-main", "2026-12-03-old"]
    [both] = board(db, include_wiring=True, include_superseded=True)["rows"]
    assert both["attempts"] == 12
    assert both["pass_rate"] == pytest.approx((0.75 + 1 + 0.5) / 3)


def test_the_leaderboard_warns_and_shows_each_runs_settings(db: Path) -> None:
    report = board(db)
    assert benchdb.NOTE in report["notes"]
    assert [s["run"] for s in report["settings"]] == ["2026-12-01-main"]
    assert report["settings"][0]["agent_timeout_seconds"] == 2400


def test_runs_with_different_settings_are_flagged(tmp_path: Path) -> None:
    root = tmp_path / "results"
    write_run(root, "2026-12-01-a", MAIN)
    write_run(root, "2026-12-02-b", MAIN, agent_timeout_seconds=600)
    path = tmp_path / "db.sqlite"
    benchdb.build(path, [root])
    report = board(path)
    assert any("differ in" in n for n in report["notes"])


def test_runs_differing_only_in_versions_or_limits_are_flagged(tmp_path: Path) -> None:
    for name, change in (
        ("harness", {"harnesses": {"pi": "2.0.0"}}),
        ("harbor", {"harbor": "0.26.0"}),
        ("openenv", {"openenv": "0.16.0"}),
        ("limits", {"native_limits": {"context_window": 1}}),
        ("cpu", {"cpu_limit_enforced": False}),
    ):
        root = tmp_path / name / "results"
        write_run(root, "2026-12-01-a", MAIN)
        write_run(root, "2026-12-02-b", MAIN, **change)
        path = tmp_path / name / "db.sqlite"
        benchdb.build(path, [root])
        assert any("differ in" in n for n in board(path)["notes"]), name


def test_equal_settings_in_another_key_order_still_pool(tmp_path: Path) -> None:
    root = tmp_path / "results"
    write_run(root, "2026-12-01-a", MAIN, harnesses={"pi": "1", "oc": "2"})
    write_run(root, "2026-12-02-b", MAIN, harnesses={"oc": "2", "pi": "1"})
    path = tmp_path / "db.sqlite"
    benchdb.build(path, [root])
    assert not any("differ in" in n for n in board(path)["notes"])


def test_native_limits_reach_the_projection_and_the_rendered_settings(
    tmp_path: Path,
) -> None:
    root = tmp_path / "results"
    limits = {"context_window": 262144, "max_output_tokens": 65536}
    write_run(root, "2026-12-01-a", MAIN, native_limits=limits, cpu_limit_enforced=True)
    path = tmp_path / "db.sqlite"
    benchdb.build(path, [root])
    settings = board(path)["settings"][0]
    assert settings["native_limits"] == limits
    assert settings["cpu_limit_enforced"] is True
    lines = benchdb.settings_lines(settings)
    assert any("native_limits" in line for line in lines)
    assert any("cpu_limit_enforced" in line for line in lines)


def test_the_task_grid_counts_passes_over_attempts(db: Path) -> None:
    conn = benchdb.connect(db)
    grid = benchdb.task_grid(conn, REF)
    assert grid["columns"] == ["model-one / pi"]
    cells = {r["task"]: r["cells"]["model-one / pi"] for r in grid["rows"]}
    assert cells == {
        "task-a": {"passed": 1, "attempts": 2},
        "task-b": {"passed": 2, "attempts": 2},
        "task-c": {"passed": 0, "attempts": 2},
    }
    columns, rows = benchdb.grid_table(grid)
    assert columns == ["task", "model-one / pi"]
    assert rows[0] == ["task-a", "1/2"]


def test_a_null_reward_counts_as_a_failed_attempt(tmp_path: Path) -> None:
    root = tmp_path / "results"
    write_run(root, "2026-12-01-a", [row("pi", "task-a", 1, None)])
    path = tmp_path / "db.sqlite"
    benchdb.build(path, [root])
    [entry] = board(path)["rows"]
    assert entry["pass_rate"] == 0
    assert entry["ci_low"] is None
    assert entry["input_per_solve"] is None


def test_the_real_repo_suite_leaves_out_excluded_tasks(tmp_path: Path) -> None:
    root = tmp_path / "results"
    excluded = min(benchdb.EXCLUDED)
    rows = [
        row("pi", "click-3769", 1, 1.0),
        row("pi", "click-3769", 2, 0.0),
        row("pi", excluded, 1, 0.0),
    ]
    write_run(root, "2026-12-01-local", rows, dataset=None)
    path = tmp_path / "db.sqlite"
    benchdb.build(path, [root])
    [entry] = board(path)["rows"]
    assert entry["suite"] == "realrepo"
    assert (entry["tasks"], entry["attempts"]) == (1, 2)
    assert entry["pass_rate"] == 0.5
    assert any("excludes" in n for n in board(path)["notes"])


def test_two_manifests_for_one_suite_are_refused(tmp_path: Path) -> None:
    root = tmp_path / "results"
    write_run(root, "2026-12-01-a", MAIN)
    other = json.loads(json.dumps(DATASET))
    other["tasks"][0]["version"] = "2.0"
    write_run(root, "2026-12-02-b", MAIN, dataset=other)
    with pytest.raises(benchdb.BuildError, match="different task manifests"):
        benchdb.build(tmp_path / "db.sqlite", [root])


def test_a_superseded_by_naming_no_run_is_refused(tmp_path: Path) -> None:
    root = tmp_path / "results"
    write_run(root, "2026-12-01-a", MAIN, superseded_by="missing")
    with pytest.raises(benchdb.BuildError, match="superseded_by"):
        benchdb.build(tmp_path / "db.sqlite", [root])


def test_a_bad_row_or_kind_is_refused(tmp_path: Path) -> None:
    root = tmp_path / "results"
    write_run(root, "2026-12-01-a", MAIN, kind="bogus")
    with pytest.raises(benchdb.BuildError, match="kind"):
        benchdb.build(tmp_path / "db.sqlite", [root])
    root = tmp_path / "results2"
    write_run(root, "2026-12-01-a", [{"harness": "pi"}])
    with pytest.raises(benchdb.BuildError, match="not a results row"):
        benchdb.build(tmp_path / "db2.sqlite", [root])


def test_the_committed_results_build_and_keep_the_wiring_run_marked(
    tmp_path: Path,
) -> None:
    path = tmp_path / "db.sqlite"
    benchdb.build(path)
    conn = benchdb.connect(path)
    kinds = dict(conn.execute("select name, kind from runs"))
    assert kinds["2026-12-09-wiring"] == "wiring"
    assert kinds["2026-12-09-qwen36"] == "measurement"
    shown = {r["run"] for r in benchdb.leaderboard(conn)["settings"]}
    assert "2026-12-09-wiring" not in shown


def test_the_cli_prints_each_format(
    db: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    base = ["--db", str(db)]
    assert benchdb.main([*base, "leaderboard"]) == 0
    text = capsys.readouterr().out
    assert "model-one" in text and "50.0%" in text and "compare only when" in text
    assert benchdb.main([*base, "leaderboard", "--format", "md"]) == 0
    assert f"| {REF} |" in capsys.readouterr().out
    assert benchdb.main([*base, "leaderboard", "--format", "json"]) == 0
    assert json.loads(capsys.readouterr().out)["rows"][0]["tasks"] == 3
    assert benchdb.main([*base, "tasks", "--suite", REF]) == 0
    assert "task-b" in capsys.readouterr().out
    assert benchdb.main([*base, "runs", "--format", "json"]) == 0
    listed = json.loads(capsys.readouterr().out)["rows"]
    assert [r["run"] for r in listed] == [
        "2026-12-01-main",
        "2026-12-02-wiring",
        "2026-12-03-old",
    ]


def test_the_cli_reports_a_missing_database_and_writes_html(
    tmp_path: Path, db: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert benchdb.main(["--db", str(tmp_path / "none.sqlite"), "runs"]) == 1
    assert "build" in capsys.readouterr().err
    out = tmp_path / "report.html"
    assert benchdb.main(["--db", str(db), "report", "--out", str(out)]) == 0
    page = out.read_text()
    assert "<table>" in page and "compare only when" in page
    assert "<script" not in page
