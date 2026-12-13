"""Suites, and what the export does with a registry suite. No network: a fake
registry download is a directory written into a temporary cache."""

from __future__ import annotations

import fcntl
import hashlib
import json
import sys
import threading
import time
from pathlib import Path

import pytest

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"
sys.path.insert(0, str(REALREPO))

import export
import suites

REF = "terminal-bench/terminal-bench@5"
LONG = "a-task-whose-name-runs-past-twenty-eight-characters"
# "layout-config-recreation2" reads like a random token to the export checks.
NAMES = ("alpha-task", "beta-task", LONG, "layout-config-recreation2")
COMMIT = "65ad6b8af2adea2ea5a81011ce065669bfe58670"
KEY = "s0123456789abcdefabcdef01"


def fake_registry(cache: Path, names: tuple[str, ...] = NAMES, ref: str = REF) -> Path:
    """Write what ``suites.registry`` would have downloaded."""
    directory = suites.cache_dir(ref, cache)
    tasks = directory / "tasks"
    for name in names:
        task = tasks / name
        task.mkdir(parents=True)
        (task / "task.toml").write_text(
            f'[task]\nname = "terminal-bench/{name}"\nversion = "1.0"\n'
        )
        (task / "instruction.md").write_text(f"solve {name}\n")
    document = {
        "ref": ref,
        "content_hash": "sha256:" + hashlib.sha256(b"whole").hexdigest(),
        "tasks": [
            {"name": n, "version": "1.0", "digest": suites.tree_digest(tasks / n)}
            for n in sorted(names)
        ],
        "local_digests": {n: suites.tree_digest(tasks / n) for n in names},
    }
    (directory / "manifest.json").write_text(json.dumps(document))
    return directory


@pytest.fixture
def suite(tmp_path: Path) -> suites.Suite:
    fake_registry(tmp_path)
    return suites.registry(REF, tmp_path, fetch=False)


# --- resolution --------------------------------------------------------------


def test_a_registry_suite_reads_from_the_cache_with_its_manifest(
    suite: suites.Suite,
) -> None:
    assert suite.name == REF
    assert suite.ref == REF
    assert suite.names == frozenset(NAMES)
    manifest = suite.manifest()
    assert manifest["suite"] == REF
    assert manifest["ref"] == REF
    assert manifest["content_hash"].startswith("sha256:")
    assert [t["name"] for t in manifest["tasks"]] == sorted(NAMES)
    assert {t["version"] for t in manifest["tasks"]} == {"1.0"}
    assert all(suites.DIGEST.fullmatch(t["digest"]) for t in manifest["tasks"])


def test_a_registry_ref_must_pin_a_revision_or_a_digest(tmp_path: Path) -> None:
    for ref in (
        "terminal-bench/terminal-bench@latest",
        "terminal-bench/terminal-bench@2.0",
    ):
        with pytest.raises(suites.SuiteError, match="pin"):
            suites.registry(ref, tmp_path, fetch=False)
    digest = "terminal-bench/terminal-bench@sha256:" + "ab" * 32
    with pytest.raises(suites.SuiteError, match="not downloaded"):
        suites.registry(digest, tmp_path, fetch=False)


def test_a_missing_download_is_an_error_when_fetching_is_off(tmp_path: Path) -> None:
    with pytest.raises(suites.SuiteError, match="not downloaded"):
        suites.registry(REF, tmp_path, fetch=False)


def test_a_cached_task_changed_after_download_is_refused(tmp_path: Path) -> None:
    directory = fake_registry(tmp_path)
    (directory / "tasks" / "alpha-task" / "task.toml").write_text(
        '[task]\nname = "terminal-bench/alpha-task"\nversion = "2.0"\n'
    )
    with pytest.raises(suites.SuiteError, match="differs from the manifest"):
        suites.registry(REF, tmp_path, fetch=False)


def test_a_cached_task_file_edited_after_download_is_refused(tmp_path: Path) -> None:
    directory = fake_registry(tmp_path)
    (directory / "tasks" / "alpha-task" / "instruction.md").write_text("cheat\n")
    with pytest.raises(suites.SuiteError, match="differs from the manifest"):
        suites.registry(REF, tmp_path, fetch=False)


def test_datasets_sharing_a_name_under_two_orgs_keep_distinct_suites() -> None:
    assert suites.suite_name("alpha/tasks@5") != suites.suite_name("beta/tasks@5")
    assert suites.suite_name("alpha/tasks@5") == "alpha/tasks@5"


def test_a_second_fetch_reuses_the_install_the_first_published(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    async def download(*args, **kwargs):
        raise AssertionError("downloaded again instead of reusing the winner")

    monkeypatch.setattr(suites, "_download", download)
    lock = (
        suites.cache_dir(REF, tmp_path).parent
        / f".{suites.cache_dir(REF, tmp_path).name}.lock"
    )
    lock.parent.mkdir(parents=True)
    found: list[suites.Suite] = []
    with lock.open("w") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        waiter = threading.Thread(
            target=lambda: found.append(suites.registry(REF, tmp_path))
        )
        waiter.start()
        time.sleep(0.3)
        fake_registry(tmp_path)
    waiter.join(10)
    assert [s.ref for s in found] == [REF]


def test_a_cache_with_extra_tasks_is_refused(tmp_path: Path) -> None:
    directory = fake_registry(tmp_path)
    extra = directory / "tasks" / "gamma-task"
    extra.mkdir()
    (extra / "task.toml").write_text("")
    with pytest.raises(suites.SuiteError, match="differ from the manifest"):
        suites.registry(REF, tmp_path, fetch=False)


def test_the_digest_changes_with_the_task_files(tmp_path: Path) -> None:
    task = tmp_path / "t"
    task.mkdir()
    (task / "task.toml").write_text("a")
    first = suites.tree_digest(task)
    (task / "task.toml").write_text("b")
    assert suites.tree_digest(task) != first


def test_the_local_suite_is_the_real_repo_tasks() -> None:
    suite = suites.resolve("realrepo")
    assert suite.name == "realrepo"
    assert suite.ref is None
    assert "ref" not in suite.manifest()
    assert "click-3769" in suite.names


def test_is_registry_separates_refs_from_paths() -> None:
    assert suites.is_registry(REF)
    assert not suites.is_registry("realrepo")
    assert not suites.is_registry("realrepo/tasks")


# --- selection ---------------------------------------------------------------


def test_select_takes_name_order_then_only_then_limit(suite: suites.Suite) -> None:
    assert suites.select(suite) == sorted(NAMES)
    assert suites.select(suite, only=["beta-task", "alpha-task"]) == [
        "alpha-task",
        "beta-task",
    ]
    assert suites.select(suite, limit=1) == [min(NAMES)]
    assert suites.select(suite, only=["beta-task", "alpha-task"], limit=1) == [
        "alpha-task"
    ]


def test_select_refuses_unknown_names_and_a_zero_limit(suite: suites.Suite) -> None:
    with pytest.raises(suites.SuiteError, match="no task named nope"):
        suites.select(suite, only=["nope"])
    with pytest.raises(suites.SuiteError, match="at least 1"):
        suites.select(suite, limit=0)


# --- export against a registry suite ----------------------------------------


def trial_for(task: str, attempt: int = 1) -> str:
    return f"{task}-a{attempt}-{task[:28]}-0123abcd"


def make_run(root: Path, task: str, harness: str = "oracle") -> Path:
    """One finished trial the way ``bench.py`` leaves it."""
    run = root / "run"
    trial = trial_for(task)
    directory = run / harness / trial
    directory.mkdir(parents=True)
    config = {"trial_name": trial, "agent": {"name": harness}}
    result = {
        "trial_name": trial,
        "config": config,
        "agent_info": {"version": "1.0.0"},
        "agent_result": None,
        "verifier_result": {"rewards": {"reward": 1.0}},
        "started_at": "2026-12-09T10:50:06Z",
        "finished_at": "2026-12-09T10:52:42Z",
    }
    (directory / "config.json").write_text(json.dumps(config))
    (directory / "result.json").write_text(json.dumps(result))
    bench = {
        "harness": harness,
        "task": task,
        "attempt": 1,
        "trial": trial,
        "reward": 1.0,
        "ok": True,
        "exception": None,
        "turns": None,
        "seconds": 5,
    }
    (run / "results.jsonl").write_text(json.dumps(bench) + "\n")
    return run


def test_export_accepts_a_task_of_the_registry_suite(
    tmp_path: Path, suite: suites.Suite
) -> None:
    rows, terms = export.export(make_run(tmp_path, "alpha-task"), suite)
    assert [r["task"] for r in rows] == ["alpha-task"]
    assert export.encode(rows, terms, suite=suite).count("\n") == 1


def test_export_keeps_a_task_name_past_the_28_character_cut(
    tmp_path: Path, suite: suites.Suite
) -> None:
    run = make_run(tmp_path, LONG)
    rows, _ = export.export(run, suite)
    assert rows[0]["trial"] == trial_for(LONG)
    assert len(LONG) > 28


def test_export_refuses_a_task_the_suite_lacks(
    tmp_path: Path, suite: suites.Suite
) -> None:
    run = make_run(tmp_path, "click-3769")
    with pytest.raises(export.Leak, match="not a task of this suite"):
        export.export(run, suite)
    # And the real-repo suite refuses the registry suite's tasks.
    with pytest.raises(export.Leak, match="not a task of this suite"):
        export.export(make_run(tmp_path / "other", "alpha-task"))


def test_export_still_refuses_a_task_name_off_the_name_shape(
    suite: suites.Suite,
) -> None:
    row = {
        "harness": "oracle",
        "task": "Alpha_Task",
        "attempt": 1,
        "trial": "x",
        "reward": 1.0,
        "ok": True,
        "exception": None,
        "turns": None,
        "seconds": 1,
        "agent_version": None,
        "input_tokens": None,
        "cache_tokens": None,
        "output_tokens": None,
        "started_at": None,
        "finished_at": None,
    }
    with pytest.raises(export.Leak):
        export.validate(row, suite.names | {"Alpha_Task"})


def test_a_secret_is_still_refused_with_a_registry_suite(
    tmp_path: Path, suite: suites.Suite
) -> None:
    run = make_run(tmp_path, "alpha-task")
    config = run / "oracle" / trial_for("alpha-task") / "config.json"
    config.write_text(json.dumps({"agent": {"kwargs": {"api_key": KEY}}}))
    rows, terms = export.export(run, suite)
    assert KEY in terms
    assert KEY not in export.encode(rows, terms, suite=suite)
    rows[0]["exception"] = "LeakedKey"
    # A row carrying a learned secret is refused whatever the suite.
    rows[0]["agent_version"] = KEY
    with pytest.raises(export.Leak):
        export.encode(rows, terms, suite=suite)


def settings(suite: suites.Suite, **extra) -> dict:
    return {
        "question": "does the wiring work",
        "status": "wiring check, not a measurement",
        "commit": COMMIT,
        "model": "none",
        "harnesses": {"oracle": "built in"},
        "bench": "bench.py --harness oracle",
        "dataset": {k: v for k, v in suite.manifest().items() if k != "suite"},
        **extra,
    }


def write_settings(tmp_path: Path, document: dict, name: str = "run.json") -> Path:
    path = tmp_path / name
    path.write_text(json.dumps(document))
    return path


def test_run_json_must_carry_the_suite_manifest(
    tmp_path: Path, suite: suites.Suite
) -> None:
    ok = write_settings(tmp_path, settings(suite), "ok.json")
    assert export.check_settings(ok, "r", suite=suite)["dataset"]["ref"] == REF
    document = settings(suite)
    del document["dataset"]
    with pytest.raises(export.Leak, match="lacks the dataset block"):
        export.check_settings(write_settings(tmp_path, document), "r", suite=suite)
    with pytest.raises(export.Leak, match="no suite was resolved"):
        export.check_settings(ok, "r")


def test_run_json_dataset_must_equal_the_downloaded_manifest(
    tmp_path: Path, suite: suites.Suite
) -> None:
    document = settings(suite)
    document["dataset"]["tasks"][0]["version"] = "9.9"
    with pytest.raises(export.Leak, match="differs from the"):
        export.check_settings(write_settings(tmp_path, document), "r", suite=suite)
    document = settings(suite)
    document["dataset"]["tasks"].pop()
    with pytest.raises(export.Leak, match="differs from the"):
        export.check_settings(write_settings(tmp_path, document), "r", suite=suite)


def test_only_the_manifests_own_digests_pass_the_string_checks(
    tmp_path: Path, suite: suites.Suite
) -> None:
    document = settings(suite)
    document["caveats"] = ["sha256:" + hashlib.sha256(b"other").hexdigest()]
    with pytest.raises(export.Leak, match="run.json breaks"):
        export.check_settings(write_settings(tmp_path, document), "r", suite=suite)


def test_check_validates_a_results_dir_against_its_run_suite(
    tmp_path: Path, suite: suites.Suite, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(suites, "registry", lambda ref, *a, **k: suite)
    rows, terms = export.export(make_run(tmp_path, "alpha-task"), suite)
    results = tmp_path / "results" / "2026-12-09-oracle"
    results.mkdir(parents=True)
    (results / "results.jsonl").write_text(export.encode(rows, terms, suite=suite))
    (results / "run.json").write_text(json.dumps(settings(suite)))
    assert export.check(results.parent) == 1
    # The same rows under a run.json with no dataset fall back to realrepo.
    document = settings(suite)
    del document["dataset"]
    (results / "run.json").write_text(json.dumps(document))
    with pytest.raises(export.Leak, match="not a task of this suite"):
        export.check(results.parent)


def test_a_task_name_that_reads_like_a_token_passes_only_as_a_manifest_name(
    tmp_path: Path, suite: suites.Suite
) -> None:
    assert export.findings("layout-config-recreation2")
    ok = write_settings(tmp_path, settings(suite), "ok.json")
    assert export.check_settings(ok, "r", suite=suite)
    document = settings(suite)
    document["caveats"] = ["layout-config-recreation2 failed"]
    with pytest.raises(export.Leak):
        export.check_settings(write_settings(tmp_path, document), "r", suite=suite)


def test_export_accepts_a_row_whose_task_name_reads_like_a_token(
    tmp_path: Path, suite: suites.Suite
) -> None:
    rows, terms = export.export(make_run(tmp_path, "layout-config-recreation2"), suite)
    text = export.encode(rows, terms, suite=suite)
    assert "layout-config-recreation2" in text
    # The same text anywhere else in the row is still refused.
    rows[0]["exception"] = "layout-config-recreation2"
    with pytest.raises(export.Leak):
        export.encode(rows, terms, suite=suite)


def test_a_digest_pinned_ref_passes_when_it_matches_the_manifest(
    tmp_path: Path,
) -> None:
    ref = "terminal-bench/terminal-bench@sha256:" + hashlib.sha256(b"ref").hexdigest()
    fake_registry(tmp_path, ref=ref)
    pinned = suites.registry(ref, tmp_path, fetch=False)
    ok = write_settings(tmp_path, settings(pinned), "ok.json")
    assert export.check_settings(ok, "r", suite=pinned)["dataset"]["ref"] == ref
    # A private term in the ref is still refused.
    with pytest.raises(export.Leak, match="private term"):
        export.check_settings(ok, "r", suite=pinned, private={"terminal-bench"})


# --- the dataset block, written by export -------------------------------------


def bench_run(tmp_path: Path, suite: suites.Suite, task: str = "alpha-task") -> Path:
    """A finished run with the ``suite.json`` that ``bench.py`` writes."""
    run = make_run(tmp_path, task)
    manifest = {**suite.manifest(), "selected": [task]}
    (run / "suite.json").write_text(json.dumps(manifest))
    return run


def run_export(
    monkeypatch: pytest.MonkeyPatch, suite: suites.Suite, run: Path, dest: Path
) -> int:
    monkeypatch.setattr(suites, "resolve", lambda spec, *a, **k: suite)
    return export.main(["export", str(run), str(dest), "--suite", REF])


def test_export_writes_the_dataset_block_into_run_json(
    tmp_path: Path, suite: suites.Suite, monkeypatch: pytest.MonkeyPatch
) -> None:
    run = bench_run(tmp_path, suite)
    dest = tmp_path / "results" / "2026-12-09-oracle"
    dest.mkdir(parents=True)
    document = settings(suite)
    del document["dataset"]
    (dest / "run.json").write_text(json.dumps(document))
    assert run_export(monkeypatch, suite, run, dest) == 0
    written = json.loads((dest / "run.json").read_text())
    assert written["dataset"] == export.dataset_block(suite)
    assert list(written)[: len(document)] == list(document)
    monkeypatch.setattr(suites, "registry", lambda ref, *a, **k: suite)
    assert export.check(dest.parent) == 1


def test_export_keeps_run_json_when_its_checks_refuse_it(
    tmp_path: Path,
    suite: suites.Suite,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    run = bench_run(tmp_path, suite)
    dest = tmp_path / "results" / "2026-12-09-oracle"
    dest.mkdir(parents=True)
    document = settings(suite, caveats=["layout-config-recreation2 failed"])
    del document["dataset"]
    text = json.dumps(document)
    (dest / "run.json").write_text(text)
    assert run_export(monkeypatch, suite, run, dest) == 1
    assert "run.json breaks" in capsys.readouterr().err
    assert (dest / "run.json").read_text() == text
    assert not (dest / "results.jsonl").exists()


def test_export_refuses_a_run_made_with_another_suite(
    tmp_path: Path,
    suite: suites.Suite,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    dest = tmp_path / "results" / "r"
    run = bench_run(tmp_path, suite)
    recorded = json.loads((run / "suite.json").read_text())
    for change, why in (
        ({"suite": "other/tasks@1"}, "another suite"),
        ({"tasks": recorded["tasks"][:1]}, "another version"),
        ({"content_hash": "sha256:" + "0" * 64}, "another version"),
    ):
        (run / "suite.json").write_text(json.dumps({**recorded, **change}))
        assert run_export(monkeypatch, suite, run, dest) == 1
        assert why in capsys.readouterr().err
    (run / "suite.json").unlink()
    assert run_export(monkeypatch, suite, run, dest) == 1
    assert "no suite.json" in capsys.readouterr().err
    assert not dest.exists()


def test_a_registry_run_is_refused_as_the_real_repo_suite(
    tmp_path: Path, suite: suites.Suite, capsys: pytest.CaptureFixture[str]
) -> None:
    run = bench_run(tmp_path, suite)
    assert export.main(["export", str(run), str(tmp_path / "out")]) == 1
    assert "another suite" in capsys.readouterr().err
