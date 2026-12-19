"""Failed native-check invocations must not leave an earlier successful report."""
from contextlib import redirect_stderr
from io import StringIO
import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import run
from results import Outcome
from test_results import BASELINE, FAILED


class RunProvenanceTests(unittest.TestCase):
    def test_records_actual_exit_codes_and_exact_raw_log_hashes(self):
        for control, code, output in (("baseline", 0, BASELINE), ("version-binding", 101, FAILED)):
            with self.subTest(control=control), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                build_log, test_log = root / "build.log", root / "test.log"
                build_raw = b"Finished test profile\n"
                test_raw = output.encode()
                build_log.write_bytes(build_raw)
                test_log.write_bytes(test_raw)
                result = run.record_run(control, Outcome(0, build_raw.decode()), Outcome(code, output), build_log, test_log)
                self.assertEqual(result["build_exit_code"], 0)
                self.assertEqual(result["test_exit_code"], code)
                self.assertEqual(result["build_log_sha256"], hashlib.sha256(build_raw).hexdigest())
                self.assertEqual(result["test_log_sha256"], hashlib.sha256(test_raw).hexdigest())

    def test_rejects_changed_raw_logs_and_failed_build(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            build_log, test_log = root / "build.log", root / "test.log"
            build_log.write_text("Finished test profile\n")
            test_log.write_text(FAILED)
            build, test = Outcome(0, build_log.read_text()), Outcome(101, FAILED)
            with self.assertRaises(ValueError):
                run.record_run("version-binding", Outcome(101, build.output), test, build_log, test_log)
            for path in (build_log, test_log):
                original = path.read_bytes()
                path.write_bytes(original + b"changed after process exit\n")
                with self.assertRaises(ValueError):
                    run.record_run("version-binding", build, test, build_log, test_log)
                path.write_bytes(original)


class ReportLifecycleTests(unittest.TestCase):
    def test_invalid_arguments_remove_prior_report_and_partial_write(self):
        for arguments in (["--timeout", "0"], ["--unknown-flag"]):
            with self.subTest(arguments=arguments), tempfile.TemporaryDirectory() as temporary:
                report = Path(temporary) / "native-tests.json"
                partial = report.with_suffix(".tmp")
                report.write_text('{"status":"native-tests-passed"}')
                partial.write_text("partial result")
                with patch.object(run, "OUTPUT", report), patch("sys.argv", ["run.py", *arguments]), redirect_stderr(StringIO()):
                    with self.assertRaises(SystemExit) as error:
                        run.main()
                self.assertEqual(error.exception.code, 2)
                self.assertFalse(report.exists())
                self.assertFalse(partial.exists())

    def test_failed_check_removes_prior_success(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            report = root / "native-tests.json"
            report.write_text('{"status":"native-tests-passed"}')
            with patch.object(run, "OUTPUT", report), patch.object(run, "PRIVATE", root / "private"), \
                    patch.object(run, "check", side_effect=ValueError("intentional native check failure")), \
                    patch("sys.argv", ["run.py"]), patch.object(run.signal, "signal"):
                with self.assertRaises(SystemExit):
                    run.main()
            self.assertFalse(report.exists())
            self.assertIn("intentional native check failure", (root / "private/failure.internal.trogonai.md").read_text())


if __name__ == "__main__":
    unittest.main()
