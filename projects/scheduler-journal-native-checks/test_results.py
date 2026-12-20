"""Adversarial libtest transcripts for native mutation verdicts."""
import unittest

from results import Outcome, validate

P = "processor::execution::wakeup::journal::tests::codec_properties_tests::"
BASELINE = """running 9 tests
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_external_revision ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_confirmations ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_guards_and_events ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_headers ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_identity ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_malformed_schema ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_version ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_semantic_round_trip ... ok
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_v1_wire_mapping ... ok

test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 422 filtered out; finished in 0.10s
"""
FAILED = """running 1 test
test processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_version ... FAILED

failures:

---- processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_version stdout ----

thread 'processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_version' panicked at src/journal/tests.rs:42:9:
assertion failed: codec.reject.version
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    processor::execution::wakeup::journal::tests::codec_properties_tests::generated_rejects_version

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 430 filtered out; finished in 0.01s

error: test failed, to rerun pass `-p trogon-scheduler --lib`
"""


class NativeResultsTests(unittest.TestCase):
    def reject(self, output=FAILED, code=101, control="version-binding"):
        with self.assertRaises(ValueError):
            validate(Outcome(code, output), control)

    def test_accepts_complete_successful_baseline(self):
        result = validate(Outcome(0, BASELINE), "baseline")
        self.assertEqual(result["status"], "passed")
        self.assertEqual(len(result["passed"]), 9)

    def test_accepts_named_semantic_failure_after_successful_compile(self):
        result = validate(Outcome(101, FAILED), "version-binding")
        self.assertEqual(result["status"], "caught")
        self.assertEqual(result["failed"], [P + "generated_rejects_version"])

    def test_accepts_exact_named_custom_assertion_message(self):
        custom = FAILED.replace("assertion failed: codec.reject.version", "codec.reject.version")
        self.assertEqual(validate(Outcome(101, custom), "version-binding")["status"], "caught")

    def test_rejects_compiler_failure_even_with_stale_test_output(self):
        self.reject("error[E0308]: mismatched types\n" + FAILED)
        self.reject("error: could not compile `trogon-scheduler`\n" + FAILED)

    def test_rejects_zero_tests_and_forged_summary(self):
        self.reject("running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 431 filtered out;\n", 0)
        self.reject(FAILED.replace("0 passed; 1 failed", "0 passed; 0 failed"))

    def test_rejects_missing_extra_and_duplicate_tests(self):
        line = "test " + P + "generated_rejects_version ... FAILED\n"
        self.reject(FAILED.replace(line, ""))
        self.reject(line + FAILED)
        self.reject("test " + P + "unrelated ... ok\n" + FAILED)
        self.reject(BASELINE.replace("test " + P + "generated_external_revision ... ok\n", ""), 0, "baseline")

    def test_rejects_unrelated_assertion_failure(self):
        self.reject(FAILED.replace("codec.reject.version", "codec.reject.headers"))
        self.reject(FAILED.replace("generated_rejects_version", "generated_rejects_identity"))

    def test_rejects_missing_or_wrong_failure_detail(self):
        self.reject(FAILED.replace(" stdout ----", " stderr ----"))
        self.reject(FAILED.replace("assertion failed:", "unexpected response:"))
        self.reject(FAILED.replace("---- " + P + "generated_rejects_version stdout", "---- other_test stdout"))

    def test_rejects_setup_panics_even_if_marker_was_printed(self):
        for panic in ("called `Result::unwrap()` on an `Err` value", "called `Option::expect()` on a `None` value",
                      "index out of bounds: the len is 0 but the index is 1", "attempt to add with overflow"):
            with self.subTest(panic=panic):
                self.reject(FAILED.replace("assertion failed:", panic + "\nassertion failed:"))

    def test_rejects_timeout_signal_and_tool_exit(self):
        for code in (None, -9, 1, 2, 124, 137):
            with self.subTest(code=code):
                self.reject(code=code)

    def test_rejects_passing_mutant_and_ignored_test(self):
        self.reject(FAILED.replace(" ... FAILED", " ... ok").replace("0 passed; 1 failed", "1 passed; 0 failed"), 0)
        self.reject(FAILED.replace(" ... FAILED", " ... ignored"))

    def test_rejects_partial_success_and_multiple_summaries(self):
        self.reject(BASELINE.replace(" ... ok", " ... FAILED", 1), 101, "baseline")
        self.reject(BASELINE + BASELINE.splitlines()[-1] + "\n", 0, "baseline")


if __name__ == "__main__":
    unittest.main()
