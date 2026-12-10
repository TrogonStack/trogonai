from __future__ import annotations

import importlib.util
import json
from pathlib import Path

import pytest

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
RESULTS = sorted((REALREPO / "results").glob("*/results.jsonl"))


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


export = load("realrepo_export", REALREPO / "export.py")
summarize = load("realrepo_summarize", REALREPO / "summarize.py")

BENCH = {
    "harness": "pi",
    "task": "click-3769",
    "attempt": 1,
    "trial": "click-3769-a1-click-3769-555f6914",
    "reward": 1.0,
    "ok": True,
    "exception": None,
    "turns": 12,
    "seconds": 130,
}


def test_export_keeps_outcome_and_tokens_and_drops_the_trial_config(
    tmp_path: Path,
) -> None:
    trial = tmp_path / "pi" / BENCH["trial"]
    trial.mkdir(parents=True)
    (tmp_path / "results.jsonl").write_text(json.dumps(BENCH) + "\n")
    (trial / "result.json").write_text(
        json.dumps(
            {
                "config": {"agent": {"kwargs": {"base_url": "http://10.1.2.3:1"}}},
                "agent_info": {"version": "1.8.0"},
                "agent_result": {"n_input_tokens": 10, "n_output_tokens": 2},
                "started_at": "2026-12-09T10:50:06Z",
                "finished_at": "2026-12-09T10:52:42Z",
            }
        )
    )
    [row] = export.export(tmp_path)
    assert row == {
        **BENCH,
        "agent_version": "1.8.0",
        "input_tokens": 10,
        "cache_tokens": None,
        "output_tokens": 2,
        "started_at": "2026-12-09T10:50:06Z",
        "finished_at": "2026-12-09T10:52:42Z",
    }
    export.encode([row])


def test_export_reports_unknown_usage_as_null(tmp_path: Path) -> None:
    (tmp_path / "results.jsonl").write_text(json.dumps(BENCH) + "\n")
    [row] = export.export(tmp_path)
    assert row["input_tokens"] is None and row["output_tokens"] is None


@pytest.mark.parametrize(
    "value",
    [
        "10.0.0.7",
        "http://example.test:8000/v1",
        "op://vault/item/field",
        "/Users/someone/run",
        "sk-abcdef0123456789",
        "123e4567-e89b-12d3-a456-426614174000",
    ],
)
def test_encode_refuses_rows_that_look_like_they_leak(value: str) -> None:
    with pytest.raises(ValueError, match="refusing"):
        export.encode([{**BENCH, "exception": value}])


@pytest.mark.parametrize("path", RESULTS, ids=lambda p: p.parent.name)
def test_committed_results_are_clean_and_have_their_settings(path: Path) -> None:
    rows = [json.loads(line) for line in path.read_text().splitlines()]
    assert rows
    assert export.encode(rows) == path.read_text()
    settings = json.loads((path.parent / "run.json").read_text())
    assert {"question", "status", "commit", "model", "harnesses", "bench"} <= set(
        settings
    )
    assert {r["harness"] for r in rows} <= set(settings["harnesses"])


def test_sign_test_is_exact_and_two_sided() -> None:
    assert summarize.sign_test(0, 0) == 1.0
    assert summarize.sign_test(7, 7) == 1.0
    assert summarize.sign_test(0, 5) == pytest.approx(2 / 32)
    assert summarize.sign_test(10, 5) == pytest.approx(0.30175781)


def test_paired_input_skips_pairs_without_counts_and_counts_ties() -> None:
    usage = {
        "a": {("t1", 1): (50, 1, True), ("t2", 1): (None, None, True), ("t3", 1): (7, 1, False)},
        "b": {("t1", 1): (100, 1, True), ("t2", 1): (80, 1, True), ("t3", 1): (7, 1, False)},
    }  # fmt: skip
    assert summarize.paired_input(usage) == {
        ("a", "b"): summarize.Paired(2, 0.75, 1, 0, 1, 1.0)
    }
