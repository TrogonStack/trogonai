"""Exercise the public controls without invoking local-only producers in CI."""

import json
import os
import runpy
import signal
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import catalog
import control_fixtures as fixtures
from test_repository_project import RepositoryCase


class ProducerRevisionTests(RepositoryCase):
    def test_catalog_cannot_hide_a_changed_hydro_source(self):
        manifest = self.root / catalog.CATALOG.relative_to(catalog.ROOT)
        manifest.parent.mkdir(parents=True)
        manifest.write_bytes(catalog.CATALOG.read_bytes())
        helper = "projects/hydro-verification/src/lib.rs"
        source = self.root / helper
        source.parent.mkdir(parents=True)
        source.write_text("recorded")
        self.commit()
        revision = self.git("rev-parse", "HEAD").decode().strip()

        source.write_text("changed")
        rows = json.loads(manifest.read_bytes())
        hydro = next(row for row in rows if row["id"] == "hydro")
        hydro["sources"].remove(helper)
        manifest.write_text(json.dumps(rows))
        self.commit()

        with (
            patch.object(fixtures, "ROOT", self.root),
            patch.object(fixtures, "REVISION", revision),
            patch.object(
                fixtures.ev, "load_catalog", return_value=catalog.load_catalog(manifest)
            ),
            patch.object(fixtures.ev, "blocked", return_value=None),
            patch.object(
                fixtures, "controls", side_effect=AssertionError("reached controls")
            ),
            self.assertRaisesRegex(ValueError, "revision"),
        ):
            fixtures.replay_all()

    def test_committed_and_local_inputs_must_both_match_the_recording(self):
        source = self.root / "producer"
        source.write_text("recorded")
        self.commit()
        revision = self.git("rev-parse", "HEAD").decode().strip()
        with (
            patch.object(fixtures, "ROOT", self.root),
            patch.object(fixtures, "REVISION", revision),
        ):
            (self.root / "unrelated").write_text("change")
            self.commit()
            fixtures.check_revision([source.name])

            source.write_text("changed")
            with self.assertRaisesRegex(ValueError, "revision"):
                fixtures.check_revision([source.name])

            self.commit()
            source.write_text("recorded")
            with self.assertRaisesRegex(ValueError, "revision"):
                fixtures.check_revision([source.name])


class ControlFixtureTests(unittest.TestCase):
    def setUp(self):
        self.cases = {case["kind"]: case for case in fixtures.controls()}

    def test_cli_rejects_missing_lean_fixture_without_exposing_checkout(self):
        with (
            TemporaryDirectory() as checkout,
            patch.object(catalog, "ROOT", Path(checkout)),
            patch("sys.argv", ["control_fixtures.py"]),
            self.assertRaises(SystemExit) as error,
        ):
            runpy.run_module("control_fixtures", run_name="__main__")
        self.assertEqual(
            error.exception.code, "Control fixtures rejected. Filesystem error."
        )

    def test_manifest_has_the_complete_reviewed_inventory(self):
        fixtures.validate()
        self.assertEqual(
            set(self.cases),
            {
                "success",
                "named-violation",
                "wrong-violation",
                "missing-theorem",
                "failed-compile",
                "zero-scenarios",
                "interrupted",
            },
        )

    def test_manifest_rejects_drift_or_unreviewed_output(self):
        with TemporaryDirectory() as stage:
            path = Path(stage) / "controls.json"
            for key, value in (
                ("output", "/private/host/result"),
                ("command", ["echo", "pass"]),
                ("provenance", {"model": "/home/model.tla"}),
                ("exit", False),
                ("interpretation", "accepted"),
            ):
                with self.subTest(key=key):
                    doc = fixtures.document()
                    doc["fixtures"][0][key] = value
                    path.write_text(json.dumps(doc))
                    with self.assertRaises(ValueError):
                        fixtures.validate(path)
            path.write_text('{"schema":1,"schema":1}')
            with self.assertRaisesRegex(ValueError, "duplicate"):
                fixtures.validate(path)

    def test_counterexample_accepts_different_nonzero_counts_and_rejects_truncation(
        self,
    ):
        case = self.cases["named-violation"]
        line = f"ok    {case['command'][1]}: violation AtMostOnce (53 distinct states found)"
        fixtures.check_output(case, line)
        fixtures.check_output(case, line.replace("53", "1,400"))
        for wrong in (
            line.replace("AtMostOnce", "Other"),
            line.replace("53", "0"),
            line.replace("53", "53,"),
            line[:-1],
            line + "\n" + line,
        ):
            with self.assertRaises(ValueError):
                fixtures.check_output(case, wrong)

    def test_mismatch_mutates_only_the_staged_expectation(self):
        case = self.cases["wrong-violation"]
        path = case["command"][1]
        original = (fixtures.ROOT / path).read_bytes()

        def launcher(command, timeout, env, expected):
            self.assertEqual(command, [fixtures.TLC, path])
            self.assertEqual(expected, 1)
            staged = (Path(env["MISE_PROJECT_ROOT"]) / path).read_bytes()
            self.assertEqual(
                staged, original.replace(b"AtMostOnce", b"JournalBeforeSend", 1)
            )
            return f"FAIL  {path}: {case['output']}\n".encode()

        with patch.object(fixtures.ev, "run_bounded", side_effect=launcher):
            fixtures.replay(case)
        self.assertEqual((fixtures.ROOT / path).read_bytes(), original)
        with self.assertRaises(ValueError):
            fixtures.check_output(case, f"FAIL  {path}: TLC found 'error'")

    def test_unrelated_compile_errors_cannot_impersonate_a_missing_theorem(self):
        case = self.cases["missing-theorem"]
        missing = json.dumps({"severity": "error", "data": case["output"]})
        compile_error = json.dumps({"severity": "error", "data": "Type mismatch\n  0"})
        fixtures.check_output(case, missing)
        fixtures.check_output(self.cases["failed-compile"], compile_error)
        for text in ("", compile_error, missing + "\n" + compile_error):
            with self.assertRaises(ValueError):
                fixtures.check_output(case, text)

    def test_empty_selection_needs_a_complete_filtered_run(self):
        case = self.cases["zero-scenarios"]
        text = (
            "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; "
            "0 measured; 3 filtered out; finished in 0.00s"
        )
        fixtures.check_output(case, text)
        start, result = text.splitlines()
        fixtures.check_output(case, f"launcher\n{start}\n\n{result}\nfinished")
        self.assertEqual(case["exit"], 0)
        self.assertIn("inconclusive", case["interpretation"])
        for bad in (
            f"launcher\n{result}\n\n{start}\nfinished",
            "running 0 tests",
            text.replace("3 filtered", "0 filtered"),
            text + "\nexhaustive inputs: 3",
            text + "\nrunning 1 test",
            text + "\n" + text,
        ):
            with self.assertRaises(ValueError):
                fixtures.check_output(case, bad)

    def test_normal_exit_cannot_pass_as_interruption(self):
        case = self.cases["interrupted"]
        with (
            patch.object(fixtures.subprocess, "Popen") as start,
            patch.object(fixtures.selectors, "DefaultSelector") as selector,
            patch.object(fixtures.os, "read", return_value=b"control started\n"),
            patch.object(fixtures.os, "killpg") as send,
            patch.object(fixtures.ev, "stop_group"),
        ):
            selector.return_value.__enter__.return_value.select.return_value = [True]
            child = start.return_value.__enter__.return_value
            child.wait.return_value = 0
            with self.assertRaisesRegex(ValueError, "SIGINT"):
                fixtures.interrupt(case)
            send.assert_called_once_with(child.pid, signal.SIGINT)

    def test_revision_drift_or_missing_history_blocks_replay(self):
        with (
            patch.object(fixtures.ev, "blocked", return_value=None),
            patch.object(fixtures.subprocess, "run") as diff,
            patch.object(fixtures, "replay") as run,
        ):
            for status in (1, 128):
                diff.return_value.returncode = status
                with self.assertRaisesRegex(ValueError, "revision"):
                    fixtures.replay_all()
                run.assert_not_called()

    def test_ci_refuses_replay_before_launch(self):
        with patch.dict(os.environ, CI="true"), patch.object(fixtures, "replay") as run:
            with self.assertRaisesRegex(ValueError, "local only"):
                fixtures.replay_all()
            run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
