from __future__ import annotations

import importlib.util
import json
import shutil
import subprocess
from pathlib import Path

import pytest

REALREPO = Path(__file__).resolve().parents[1] / "realrepo"


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


export = load("realrepo_export", REALREPO / "export.py")
summarize = load("realrepo_summarize", REALREPO / "summarize.py")
Leak = export.Leak

TRIAL = "click-3769-a1-click-3769-555f6914"
BENCH = {
    "harness": "pi",
    "task": "click-3769",
    "attempt": 1,
    "trial": TRIAL,
    "reward": 1.0,
    "ok": True,
    "exception": None,
    "turns": 12,
    "seconds": 130,
}
# Stand-ins for what a real trial config carries; none may reach an export.
KEY = "s0123456789abcdefabcdef01"
PROXY = "http://gpubox:18710"
ADDRESS = "10.20.30.40"
CONFIG = {
    "trial_name": TRIAL,
    "trials_dir": "/srv/runs/realrepo/pi",
    "agent": {
        "name": "pi",
        "extra_allowed_hosts": [ADDRESS],
        "kwargs": {"intercept_config": {"base_url": PROXY, "api_key": KEY}},
    },
}
RESULT = {
    "trial_name": TRIAL,
    "config": CONFIG,
    "agent_info": {"version": "1.8.0"},
    "agent_result": {"n_input_tokens": 10, "n_cache_tokens": 0, "n_output_tokens": 2},
    "verifier_result": {"rewards": {"reward": 1.0}},
    "started_at": "2026-12-09T10:50:06.683660Z",
    "finished_at": "2026-12-09T10:52:42Z",
}
ROW = {
    **BENCH,
    "agent_version": "1.8.0",
    "input_tokens": 10,
    "cache_tokens": 0,
    "output_tokens": 2,
    "started_at": "2026-12-09T10:50:06.683660Z",
    "finished_at": "2026-12-09T10:52:42Z",
}


def make_run(
    root: Path, bench: list[dict] | None = None, result: dict = RESULT
) -> Path:
    run = root / "run"
    for b in bench or [BENCH]:
        trial = run / b["harness"] / b["trial"]
        trial.mkdir(parents=True, exist_ok=True)
        (trial / "config.json").write_text(json.dumps(CONFIG))
        (trial / "result.json").write_text(json.dumps(result))
    (run / "results.jsonl").write_text(
        "".join(json.dumps(b) + "\n" for b in bench or [BENCH])
    )
    return run


def refused(call, *args, secret: str | None = None) -> str:
    with pytest.raises(Leak) as error:
        call(*args)
    message = str(error.value)
    if secret is not None:
        assert secret not in message
    return message


# --- export ------------------------------------------------------------------


def test_export_keeps_outcome_and_tokens_and_learns_the_runs_secrets(
    tmp_path: Path,
) -> None:
    rows, terms = export.export(make_run(tmp_path))
    assert rows == [ROW]
    assert {KEY, PROXY, "gpubox", "gpubox:18710", ADDRESS} <= terms
    text = export.encode(rows, terms)
    for secret in (KEY, PROXY, "gpubox", ADDRESS, "/srv/runs"):
        assert secret not in text


def test_export_reports_unknown_usage_as_null(tmp_path: Path) -> None:
    result = {k: v for k, v in RESULT.items() if k != "agent_result"}
    [row], _ = export.export(make_run(tmp_path, result=result))
    assert row["input_tokens"] is None and row["output_tokens"] is None


@pytest.mark.parametrize("missing", ["result.json", "config.json", ""])
def test_export_refuses_a_trial_whose_secrets_it_cannot_read(
    tmp_path: Path, missing: str
) -> None:
    run = make_run(tmp_path)
    target = run / "pi" / TRIAL / missing
    if missing:
        target.unlink()
    else:
        shutil.rmtree(target)
    refused(export.export, run)


def test_export_learns_addresses_and_urls_from_any_text_file(tmp_path: Path) -> None:
    run = make_run(tmp_path)
    (run / "pi" / TRIAL / "trial.log").write_text(
        "connecting to http://other-box:9000/v1 via 10.9.8.7\n"
    )
    _rows, terms = export.export(run)
    assert {"other-box", "10.9.8.7", "9000"} <= terms


@pytest.mark.parametrize(
    "change",
    [
        {"trial": "../../../etc"},
        {"trial": "click-3769-a1/../../x"},
        {"harness": "../pi"},
        {"harness": "Pi"},
    ],
)
def test_export_refuses_rows_that_point_outside_the_run(
    tmp_path: Path, change: dict
) -> None:
    run = make_run(tmp_path)
    (run / "results.jsonl").write_text(json.dumps({**BENCH, **change}) + "\n")
    refused(export.export, run)


def test_export_refuses_a_symlinked_trial_that_escapes_the_run(tmp_path: Path) -> None:
    run = make_run(tmp_path)
    outside = tmp_path / "elsewhere"
    shutil.move(run / "pi" / TRIAL, outside)
    (run / "pi" / TRIAL).symlink_to(outside)
    assert "symlink" in refused(export.export, run)


@pytest.mark.parametrize("name", ["result.json", "config.json"])
def test_export_refuses_a_symlinked_trial_document(tmp_path: Path, name: str) -> None:
    run = make_run(tmp_path)
    document = run / "pi" / TRIAL / name
    document.rename(document.with_name("real.data"))
    document.symlink_to("real.data")
    assert "symlink" in refused(export.export, run)


def test_refusals_name_the_line_not_an_unchecked_trial(tmp_path: Path) -> None:
    run = make_run(tmp_path)
    (run / "pi" / TRIAL / "config.json").unlink()
    message = refused(export.export, run)
    assert "line 1" in message and TRIAL not in message


@pytest.mark.parametrize(
    "result",
    [
        {**RESULT, "trial_name": "click-3769-a1-click-3769-00000000"},
        {**RESULT, "verifier_result": {"rewards": {"reward": 0.0}}},
    ],
)
def test_export_refuses_a_result_that_disagrees_with_its_row(
    tmp_path: Path, result: dict
) -> None:
    refused(export.export, make_run(tmp_path, result=result))


def test_export_refuses_a_null_reward_that_hides_a_solve(tmp_path: Path) -> None:
    bench = {**BENCH, "reward": None}
    refused(export.export, make_run(tmp_path, bench=[bench]))
    unsolved = {**RESULT, "verifier_result": None}
    [row], _ = export.export(make_run(tmp_path / "b", [bench], unsolved))
    assert row["reward"] is None


def test_export_refuses_duplicate_and_empty_runs(tmp_path: Path) -> None:
    again = {**BENCH, "trial": "click-3769-a1-click-3769-aaaaaaaa"}
    run = make_run(tmp_path, bench=[BENCH, again])
    (run / "pi" / again["trial"] / "result.json").write_text(
        json.dumps({**RESULT, "trial_name": again["trial"]})
    )
    assert "two rows" in refused(export.export, run)
    (run / "results.jsonl").write_text("\n")
    assert "no rows" in refused(export.export, run)


def test_export_refuses_non_finite_numbers(tmp_path: Path) -> None:
    run = make_run(tmp_path)
    (run / "results.jsonl").write_text(json.dumps(BENCH).replace("1.0", "NaN") + "\n")
    refused(export.export, run)


# --- check 1: the schema ------------------------------------------------------


@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("harness", "pi; rm -rf"),
        ("harness", "x" * 41),
        ("harness", "gpubox"),
        ("task", "click"),
        ("task", "click-9999"),
        ("attempt", 0),
        ("attempt", True),
        ("attempt", "1"),
        ("trial", "click-3769-a2-click-3769-555f6914"),
        ("trial", "click-3769-a1-click-3769-555f6914-extra"),
        ("reward", 1.5),
        ("reward", float("nan")),
        ("reward", True),
        ("ok", 1),
        ("exception", "Error: see http://gpubox"),
        ("exception", "error"),
        ("turns", -1),
        ("turns", 1.5),
        ("seconds", None),
        ("agent_version", "1.8.0-dev+gpubox"),
        ("agent_version", "10.20.30.40"),
        ("input_tokens", 10**13),
        ("input_tokens", False),
        ("started_at", "2026-12-09 10:50:06"),
        ("started_at", "2026-12-09T10:50:06+04:00"),
    ],
)
def test_schema_refuses_a_field_holding_the_wrong_thing(field: str, value) -> None:
    assert field in refused(export.validate, {**ROW, field: value})


def test_schema_refuses_extra_missing_or_reordered_fields() -> None:
    refused(export.validate, {**ROW, "base_url": PROXY})
    refused(export.validate, {k: v for k, v in ROW.items() if k != "turns"})
    refused(export.validate, dict(reversed(ROW.items())))


# --- check 2: the shapes of a leak -------------------------------------------


@pytest.mark.parametrize(
    "text",
    [
        "10.0.0.7",
        "fd00:1:2:3::1",
        "http://example.test:8000/v1",
        "op://vault/item/field",
        "someone@example.test",
        "/Users/someone/run",
        "/Volumes/disk/run",
        "~/runs",
        "C:\\runs",
        "gpubox.lan",
        "build.office.internal",
        "api.internal.example.org",
        "sk-abcdef0123456789",
        "ghp_abcdefghij0123456789",
        "AKIAABCDEFGHIJKLMNOP",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0",
        "-----BEGIN PRIVATE KEY-----",
        "123e4567-e89b-12d3-a456-426614174000",
        "123e4567e89b12d3a456426614174000",
        "s0123456789abcdefabcdef01",
        "gpubox:18710",
        "served at 10.0.0.7.",
        "fd00::5",
        "0x0a141e28",
        "10%2E0%2E0%2E7",
        "10.0\u200b.0.7",
        "/srv/data/",
        "D:/runs",
        "bearer abcdef123456",
        "abcde12345fghij",
        "Zx81Qp0LmN-tY7vB3kR9-wE5sD2fG6hJ",
        "someone@gpubox",
        "build.example.io",
        "\\\\\\\\fileserver\\\\share",
        "/srv",
        "/home",
    ],
)
def test_findings_catch_each_shape(text: str) -> None:
    assert export.findings(f'{{"exception": "{text}"}}')


@pytest.mark.parametrize(
    "text",
    [
        "key-value-store",
        "model.config.json",
        "pyproject.toml",
        "qwen3.6-35b-a3b",
        "AgentTimeoutError",
        "NonZeroAgentExitCodeError",
        "ratio 3:1",
        "user@ example",
    ],
)
def test_findings_pass_ordinary_text(text: str) -> None:
    assert export.findings(json.dumps({"exception": text})) == []


def test_findings_refuse_text_too_long_to_scan() -> None:
    assert export.findings("a" * (export.MAX_TEXT + 1))


def test_findings_pass_real_rows() -> None:
    assert export.findings(json.dumps(ROW)) == []


# --- check 3: this run's own secrets -----------------------------------------


def test_a_secret_that_passes_checks_one_and_two_is_still_refused(
    tmp_path: Path,
) -> None:
    _rows, terms = export.export(make_run(tmp_path))
    hidden = {**ROW, "exception": "GpuboxError"}
    export.validate(hidden)
    assert export.findings(json.dumps(hidden)) == []
    refused(export.encode, [hidden], terms, secret="gpubox")


def test_private_terms_come_from_the_environment_and_a_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("EXPORT_FORBIDDEN", "alpha-corp, beta\n")
    terms_file = tmp_path / "forbid"
    terms_file.write_text("\ufeffgamma-team\n\n", encoding="utf-8")
    assert export.private_terms(terms_file) == {"alpha-corp", "beta", "gamma-team"}
    private = export.private_terms(None)
    for exception in ("AlphaCorpError", "BetaError"):
        row = {**ROW, "exception": exception}
        refused(export.encode, [row], (), (), private, secret="alpha-corp")


@pytest.mark.parametrize(
    ("terms", "text", "found"),
    [
        (["box"], "the box broke", True),
        (["box"], "toolbox", False),
        (["gpubox"], "gpu%62ox", True),
        (["gpubox"], "gpu\u200bbox", True),
        (["alpha-corp"], "AlphaCorp", True),
        (["18710"], "port 18710", True),
        (["18710"], "218710", False),
        (["alpha-corp"], "alpha_corp", True),
        (["alpha-corp"], "Alpha.Corp", True),
        (["gpubox"], "GPU-BOX", True),
        (["10.20.30.40"], "10-20-30-40", True),
        (["10.20.30.40"], "0a141e28", True),
        (["10.20.30.40"], str(int.from_bytes(bytes([10, 20, 30, 40]), "big")), True),
    ],
)
def test_taint_matching(terms: list[str], text: str, found: bool) -> None:
    assert export.Taint(strict=terms).found(text) is found


def test_a_short_term_inside_an_exception_name_is_refused() -> None:
    row = {**ROW, "exception": "BoxError"}
    export.validate(row)
    refused(export.encode, [row], (), (), {"box"}, secret="box")


@pytest.mark.parametrize("exception", ["Down", "Error!", "Gpu-Error", "Gpu9Error"])
def test_schema_takes_only_lettered_exception_names(exception: str) -> None:
    refused(export.validate, {**ROW, "exception": exception})


def test_export_learns_hosts_under_ordinary_config_keys(tmp_path: Path) -> None:
    run = make_run(tmp_path)
    config = {**CONFIG, "notes": {"box": "quiet-box"}}
    (run / "pi" / TRIAL / "config.json").write_text(json.dumps(config))
    _rows, terms = export.export(run)
    assert "quiet-box" in terms


def test_numbers_include_listen_ports_and_whole_floats() -> None:
    config = {"listen": 18711, "pin": 18712.0, "timeout": 30.0}
    assert {"18711", "18712"} <= set(export._sensitive(config))
    assert "30" not in set(export._sensitive(config))


@pytest.mark.parametrize(
    ("term", "text"),
    [
        ("ab", "on ab today"),
        ("local", "a local run"),
        ("pi", "pi"),
        ("realrepo", "realrepo"),
        ("a-b", "the a-b box"),
        ("a-b", "the a b box"),
        ("a-b", "the a_b box"),
        ("ab", "YWI="),
        ("ab", "YWI"),
        ("ab", "model 6162"),
        ("ab", "QUI="),
        ("a-b", "YS1i"),
        ("gpubox", "Z3B1Ym94"),
        ("gpubox", "seen as 677075626f78"),
        ("alpha-corp", "YWxwaGEtY29ycA"),
    ],
)
def test_private_terms_are_never_dropped(term: str, text: str) -> None:
    assert export.Taint(private=[term]).found(text)


@pytest.mark.parametrize("text", ["xa-by", "a-bc", "cab", "YWIx", "616263"])
def test_short_private_terms_still_match_only_whole(text: str) -> None:
    assert not export.Taint(private=["a-b"]).found(text)


def test_a_private_term_with_nothing_to_screen_is_refused() -> None:
    refused(export.Taint, (), (), (), ["--"])


def test_decoding_does_not_flag_ordinary_rows() -> None:
    taint = export.Taint(private=["gpubox", "alpha-corp"])
    assert not taint.found(json.dumps(ROW))


def test_run_terms_already_published_are_no_taint_but_private_ones_are() -> None:
    _text, words = export.published()
    assert "realrepo" in words and "gpubox" not in words  # tests are left out
    assert not export.Taint(["realrepo"]).found("realrepo")
    assert export.Taint(strict=["realrepo"]).found("realrepo")


def test_numbers_count_only_under_address_keys() -> None:
    config = {"proxy": {"port": 18710, "timeout": 30}, "n_input_tokens": 12345}
    assert set(export._sensitive(config)) == {"18710"}
    env = {"env": {"PRIVATE_TOKEN_NAME": "x"}}
    assert "PRIVATE_TOKEN_NAME" in set(export._sensitive(env))


@pytest.mark.parametrize(
    ("key", "sensitive"),
    [
        ("api_key", True),
        ("base_url", True),
        ("extra_allowed_hosts", True),
        ("trials_dir", True),
        ("authToken", True),
        ("kwargs", True),
        ("environment", True),
        ("proxy_port", True),
        ("apiKey", True),
        ("webhookUrl", True),
        ("user", True),
        ("report", False),
        ("description", False),
        ("passed", False),
        ("trial_name", False),
        ("started_at", False),
    ],
)
def test_sensitive_keys(key: str, sensitive: bool) -> None:
    assert export.sensitive_key(key) is sensitive


def test_machine_identity_is_forbidden(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(export.socket, "gethostname", lambda: "Some-Mac-Studio.local")
    monkeypatch.setattr(export.socket, "getfqdn", lambda: "Some-Mac-Studio.local")
    terms = export.machine_terms()
    assert str(Path.home()) in terms
    assert {"some-mac-studio", "somemacstudio", "studio", "some-mac"} <= terms


# --- writing ------------------------------------------------------------------


def test_write_is_atomic_and_will_not_silently_replace(tmp_path: Path) -> None:
    text = export.encode([ROW])
    target = export.write(tmp_path, text, replace=False)
    assert target.read_text() == text
    export.write(tmp_path, text, replace=False)
    refused(export.write, tmp_path, text + text, False)
    export.write(tmp_path, text + text, replace=True)
    assert [p.name for p in tmp_path.iterdir()] == ["results.jsonl"]


def test_main_writes_nothing_when_a_row_is_refused(tmp_path: Path) -> None:
    run = make_run(tmp_path)
    (run / "results.jsonl").write_text(json.dumps({**BENCH, "task": "x"}) + "\n")
    dest = tmp_path / "out"
    assert export.main(["export", str(run), str(dest)]) == 1
    assert not (dest / "results.jsonl").exists()


def test_main_checks_run_json_against_the_runs_secrets(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.delenv("EXPORT_FORBIDDEN", raising=False)
    run = make_run(tmp_path)
    dest = tmp_path / "out"
    dest.mkdir()
    committed = min((REALREPO / "results").iterdir()) / "run.json"
    settings = json.loads(committed.read_text())
    (dest / "run.json").write_text(json.dumps({**settings, "model": "on gpubox"}))
    assert export.main(["export", str(run), str(dest)]) == 1
    assert "run.json holds a private term" in capsys.readouterr().err
    assert not (dest / "results.jsonl").exists()
    (dest / "run.json").write_text(json.dumps(settings))
    assert export.main(["export", str(run), str(dest)]) == 0


def test_main_checks_harness_coverage_before_writing(tmp_path: Path) -> None:
    run = make_run(tmp_path)
    dest = tmp_path / "out"
    dest.mkdir()
    committed = min((REALREPO / "results").iterdir()) / "run.json"
    settings = json.loads(committed.read_text())
    settings["harnesses"] = {"opencode": "1.19.6"}
    (dest / "run.json").write_text(json.dumps(settings))
    assert export.main(["export", str(run), str(dest)]) == 1
    assert not (dest / "results.jsonl").exists()


def test_write_never_clobbers_another_writers_rows(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    target = tmp_path / "results.jsonl"
    real_link = export.os.link

    def racing_link(src: str, dst: str) -> None:
        target.write_text("theirs\n")  # another export lands first
        real_link(src, dst)

    monkeypatch.setattr(export.os, "link", racing_link)
    refused(export.write, tmp_path, "ours\n", False)
    assert target.read_text() == "theirs\n"


def test_main_turns_any_error_into_a_refusal(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert export.main(["export", str(tmp_path / "missing"), str(tmp_path)]) == 1
    assert "refused: internal error (FileNotFoundError)" in capsys.readouterr().err


# --- committed results -------------------------------------------------------


def test_committed_results_pass_every_check() -> None:
    assert export.check(REALREPO / "results") > 0


@pytest.fixture
def results(tmp_path: Path) -> Path:
    shutil.copytree(REALREPO / "results", tmp_path / "results")
    return tmp_path / "results"


def first_run(results: Path) -> Path:
    return min(p for p in results.iterdir() if p.is_dir())


def test_check_refuses_stray_files(results: Path) -> None:
    (first_run(results) / "trajectory.json").write_text("{}")
    assert "unexpected" in refused(export.check, results)


def test_check_refuses_a_file_beside_the_runs(results: Path) -> None:
    (results / "notes.txt").write_text("gpubox")
    assert "not a run directory" in refused(export.check, results)


def test_check_reads_run_json_through_its_escapes(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["model"] = "MARK"
    escaped = "served at \\u0031\\u0030.0.0.7"
    settings.write_text(json.dumps(data).replace("MARK", escaped))
    assert "IPv4" in refused(export.check, results)


def test_check_refuses_private_terms_in_run_json(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["caveats"] = ["ran on the AlphaCorp cluster"]
    settings.write_text(json.dumps(data))
    refused(export.check, results, (), {"alpha-corp"}, secret="alpha-corp")


def shallow() -> bool:
    out = subprocess.run(
        ["git", "-C", str(REALREPO), "rev-parse", "--is-shallow-repository"],
        capture_output=True,
        text=True,
        check=False,
    )
    return out.stdout.strip() != "false"


@pytest.mark.skipif(shallow(), reason="a shallow clone cannot tell a commit apart")
def test_check_refuses_a_commit_this_repository_lacks(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["commit"] = "0123456789abcdef" * 2 + "01234567"
    settings.write_text(json.dumps(data))
    assert "not in this repository" in refused(export.check, results)


def test_check_refuses_an_address_in_run_json(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["model"] = f"served at {ADDRESS}"
    settings.write_text(json.dumps(data))
    assert "IPv4" in refused(export.check, results, secret=ADDRESS)


def test_check_refuses_non_ascii_in_run_json(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["model"] = "gpu\u0431ox"
    settings.write_text(json.dumps(data))
    assert "ASCII" in refused(export.check, results)


def test_check_refuses_a_commit_that_spells_text(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["commit"] = b"gpubox-prod 10.20.30".hex()
    settings.write_text(json.dumps(data))
    assert "spells text" in refused(export.check, results)


def test_check_refuses_a_private_term_split_across_fields(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["caveats"] = ["alpha", "corp"]
    settings.write_text(json.dumps(data))
    refused(export.check, results, (), {"alpha-corp"}, secret="alpha-corp")


def test_check_refuses_a_short_commit(results: Path) -> None:
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["commit"] = data["commit"][:10]
    settings.write_text(json.dumps(data))
    assert "commit" in refused(export.check, results)


def test_check_refuses_a_duplicated_row(results: Path) -> None:
    rows = first_run(results) / "results.jsonl"
    text = rows.read_text()
    rows.write_text(text + text.splitlines(keepends=True)[0])
    refused(export.check, results)


def test_an_unverified_commit_stays_screened(
    results: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(export, "_known_commit", lambda commit: None)
    settings = first_run(results) / "run.json"
    data = json.loads(settings.read_text())
    data["commit"] = b"gpubox".hex() + "00" * 14
    settings.write_text(json.dumps(data))
    refused(export.check, results, (), {"gpubox"}, secret="gpubox")


def test_check_refuses_a_hand_edited_row(results: Path) -> None:
    rows = first_run(results) / "results.jsonl"
    rows.write_text(rows.read_text().replace('"ok": true', '"ok": true ', 1))
    refused(export.check, results)


# --- summarize ----------------------------------------------------------------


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
        ("a", "b"): summarize.Paired(2, 0.75, 1, 0, 1, 1.0, 2)
    }


def test_paired_input_keeps_a_zero_count_without_its_ratio() -> None:
    usage = {
        "a": {("t1", 1): (5, 1, True), ("t2", 1): (3, 1, True)},
        "b": {("t1", 1): (0, 1, True), ("t2", 1): (6, 1, True)},
    }
    paired = summarize.paired_input(usage)[("a", "b")]
    assert (paired.pairs, paired.ratios, paired.median_ratio) == (2, 1, 0.5)
    assert (paired.fewer, paired.more) == (1, 1)


def test_token_report_keeps_unknown_counts_out_of_each_figure() -> None:
    usage = {"a": {("t1", 1): (10, None, True), ("t2", 1): (None, None, True)}}
    report = summarize.token_report(usage)
    assert "a  2/2  10  (1 counted, 1 solved)  -  (0 counted, 0 solved)" in report


def test_regressions_list_tasks_passed_before_and_failed_now() -> None:
    outcomes = {
        "before": {
            "lost": [1.0],
            "kept": [1.0],
            "gained": [0.0],
            "only-before": [1.0],
        },
        "after": {
            "lost": [0.0],
            "kept": [1.0],
            "gained": [1.0],
            "only-after": [0.0],
        },
    }
    assert summarize.regressions(outcomes) == {
        ("after", "before"): ["gained"],
        ("before", "after"): ["lost"],
    }


def test_regressions_use_any_pass_before_and_no_pass_after() -> None:
    outcomes = {
        "before": {
            "partly-lost": [1.0, 0.0],
            "still-passing": [1.0, 0.0],
            "both-failed": [0.0, 0.0],
        },
        "after": {
            "partly-lost": [0.0, 0.0],
            "still-passing": [0.0, 1.0],
            "both-failed": [0.0, 0.0],
        },
    }
    assert summarize.regressions(outcomes)[("before", "after")] == ["partly-lost"]
    assert summarize.regressions(outcomes)[("after", "before")] == []


def test_report_lists_regressions_even_with_a_net_gain() -> None:
    lines = [
        json.dumps({"harness": arm, "task": task, "reward": reward})
        for arm, rows in {
            "before": {"lost": 1.0, "kept": 1.0, "gained": 0.0, "other": 0.0},
            "after": {"lost": 0.0, "kept": 1.0, "gained": 1.0, "other": 1.0},
        }.items()
        for task, reward in rows.items()
    ]
    outcomes, dropped = summarize.load(lines, set())
    report = summarize.report(outcomes, dropped)
    assert "paired difference" in report
    assert "regressions (passed in first, failed in second)" in report
    assert "before -> after: lost" in report
    assert "after -> before: gained" in report
    assert "before -> after: none" not in report


def test_report_says_none_when_an_arm_pair_has_no_regression() -> None:
    lines = [
        json.dumps({"harness": arm, "task": task, "reward": reward})
        for arm, reward in (("before", 1.0), ("after", 1.0))
        for task in ("t1", "t2")
    ]
    outcomes, dropped = summarize.load(lines, set())
    report = summarize.report(outcomes, dropped)
    assert "before -> after: none" in report
    assert "after -> before: none" in report


def test_model_calls_are_compared_on_the_same_trials() -> None:
    def row(harness: str, attempt: int, turns: int | None) -> str:
        return json.dumps(
            {"harness": harness, "task": "t", "attempt": attempt, "turns": turns}
        )

    lines = [row("a", 1, 10), row("b", 1, 5), row("a", 2, 4), row("b", 2, None)]
    result = summarize.paired(summarize.load_turns(lines, set()))[("a", "b")]
    assert (result.pairs, result.median_ratio, result.more) == (1, 2.0, 1), (
        "a trial that reported no count pairs with nothing"
    )


def test_a_run_term_of_symbols_alone_matches_itself_and_nothing_else() -> None:
    # A kept session quotes code, so a run's terms can hold bare punctuation.
    taint = export.Taint(["...", ")%$#!"])
    assert not taint.found('{"harness": "trogonai-agent", "turns": 98}')
    assert taint.found("the key is )%$#! here")
