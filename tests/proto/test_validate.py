"""Exercise the validator CLI through a recording wrapper around pinned Buf."""

import copy
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest


ROOT = (
    Path(os.environ["TEST_SRCDIR"]) / os.environ["TEST_WORKSPACE"]
    if "TEST_SRCDIR" in os.environ
    else Path(__file__).resolve().parents[2]
)
FIXTURES = ROOT / "tests/proto/connector_mcp/fixtures/discovery-pins.json"


class ValidatorTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory(prefix="validator-cli-")
        cls.addClassCleanup(cls.temporary.cleanup)
        cls.root = Path(cls.temporary.name)
        cls.env = os.environ.copy()
        cls.reporter = str(Path(cls.env.get(
            "PROTO_VALIDATION_REPORT", ROOT / ".config/mise/lib/proto-validation.mjs"
        )).resolve())
        pinned = tomllib.loads((ROOT / ".config/mise/config.toml").read_text())["tools"]["buf"]
        cls.buf = str(Path(os.environ["VALIDATOR_TEST_BUF"]).resolve()) if "VALIDATOR_TEST_BUF" in os.environ else subprocess.check_output(
            ["mise", "which", "buf", "--tool", f"buf@{pinned}"], text=True
        ).strip()
        if "VALIDATOR_TEST_BUF_CACHE" in os.environ:
            cache = cls.root / "buf-cache"
            cache.mkdir()
            subprocess.run(["tar", "-xf", str(Path(os.environ["VALIDATOR_TEST_BUF_CACHE"]).resolve()), "-C", str(cache)], check=True)
            cls.env.update(BUF_CACHE_DIR=str(cache), HTTPS_PROXY="http://127.0.0.1:9",
                           HTTP_PROXY="http://127.0.0.1:9", NO_PROXY="")
        for name in (".config/mise/config.toml", "tests/proto/validate.py", "tests/proto/validation_report.py"):
            target = cls.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, target)
        shutil.copytree(ROOT / "proto", cls.root / "proto")
        cls.fixtures = cls.root / "tests/proto/cli/fixtures/cases.json"
        cls.fixtures.parent.mkdir(parents=True)
        cls.cases = json.loads(FIXTURES.read_text())
        cls.wrapper = cls.root / "buf-wrapper"
        # Bazel's interpreter path can exceed the kernel's shebang limit.
        launcher = "#!/bin/sh\n'''exec' {} \"$0\" \"$@\"\n' '''\n".format(shlex.quote(sys.executable))
        cls.wrapper.write_text(launcher + '''
import json, os, pathlib, subprocess, sys
args = sys.argv[1:]
payload = sys.stdin.buffer.read() if args[0] == "convert" else None
result = subprocess.run([os.environ["REAL_BUF"], *args], input=payload, capture_output=True)
if args[0] == "convert" and "--validate" in args and result.returncode and os.environ.get("BUF_DISPLAY_DIAGNOSTIC"):
    result.stderr = os.environ["BUF_DISPLAY_DIAGNOSTIC"].encode()
entry = {"args": args, "payload": json.loads(payload) if payload else None,
         "returncode": result.returncode, "stderr": result.stderr.decode()}
pathlib.Path(os.environ["BUF_CALLS"], str(os.getpid()) + ".json").write_text(json.dumps(entry))
sys.stdout.buffer.write(result.stdout)
sys.stderr.buffer.write(result.stderr)
sys.exit(result.returncode)
''')
        cls.wrapper.chmod(0o755)
        cls.report_wrapper = cls.root / "validation-report-wrapper"
        cls.report_wrapper.write_text(launcher + '''
import json, os, subprocess, sys
payload = sys.stdin.buffer.read()
if os.environ.get("VALIDATOR_FATAL"):
    cases = json.loads(payload)["cases"]
    report = {"results": [{"kind": "runtime_error", "stage": "evaluation",
                           "code": "rule-evaluation-failed", "violations": []} for _ in cases]}
    sys.stdout.write(json.dumps(report))
else:
    result = subprocess.run([os.environ["REAL_VALIDATION_REPORT"]], input=payload, capture_output=True)
    if result.returncode == 0 and os.environ.get("BUF_DISPLAY_DIAGNOSTIC"):
        report = json.loads(result.stdout)
        for item in report["results"]:
            for violation in item["violations"]:
                violation["message"] = os.environ["BUF_DISPLAY_DIAGNOSTIC"]
        result.stdout = json.dumps(report).encode()
    sys.stdout.buffer.write(result.stdout)
    sys.stderr.buffer.write(result.stderr)
    sys.exit(result.returncode)
''')
        cls.report_wrapper.chmod(0o755)

    def invoke(self, cases, fatal=False, display_diagnostic=""):
        self.fixtures.write_text(json.dumps(cases))
        with tempfile.TemporaryDirectory(dir=self.root) as calls:
            result = subprocess.run(
                [sys.executable, str(self.root / "tests/proto/validate.py"), "--buf", str(self.wrapper)],
                cwd=self.root, text=True, capture_output=True,
                env={**self.env, "REAL_BUF": self.buf, "BUF_CALLS": calls,
                     "PROTO_VALIDATION_REPORT": str(self.report_wrapper),
                     "REAL_VALIDATION_REPORT": self.reporter,
                     "VALIDATOR_FATAL": "1" if fatal else "", "BUF_DISPLAY_DIAGNOSTIC": display_diagnostic},
            )
            recorded = [json.loads(path.read_text()) for path in Path(calls).glob("*.json")]
        return result, recorded

    def semantic_case(self):
        return {
            "name": "structured-condition-environment",
            "type": "trogonai.model_access.provider_management.v1alpha1.ProviderFederationSetup",
            "valid": False,
            "message": {
                "configuration": {"google": {}},
                "condition": {
                    "expression": "claims.allowed",
                    "environment": "PROVIDER_CONDITION_ENVIRONMENT_ANTHROPIC_CLAIMS",
                },
            },
            "expectedViolations": [
                {"ruleId": "provider_federation_setup.condition_target", "fieldPath": []}
            ],
        }

    def test_wrong_structured_rule_rejects_even_when_display_text_matches(self):
        case = self.semantic_case()
        case["expectedViolations"][0]["ruleId"] = "string.min_len"
        case["violations"] = ["condition environment must match the federation target"]
        result, _ = self.invoke([case])
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("expected violation", result.stderr)

    def test_wrong_structured_field_path_rejects_even_when_rule_matches(self):
        case = self.semantic_case()
        case["expectedViolations"][0]["fieldPath"] = [{"fieldNumber": 4}]
        result, _ = self.invoke([case])
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("expected violation", result.stderr)

    def test_semantic_validation_does_not_depend_on_display_wording(self):
        result, _ = self.invoke([self.semantic_case()], display_diagnostic="different human-readable wording")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "Protobuf contract fixtures: 0 valid, 1 invalid, 0 failures\n")

    def test_template_structured_expectations_identify_negative_cases(self):
        case = self.semantic_case()
        group = {
            "templates": {"condition": {"type": case["type"], "payload": case["message"]}},
            "cases": [{"name": case["name"], "template": "condition",
                       "expectedViolations": case["expectedViolations"]}],
        }
        result, _ = self.invoke(group)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "Protobuf contract fixtures: 0 valid, 1 invalid, 0 failures\n")

    def test_field_path_selectors_match_fields_and_not_just_path_length(self):
        case = {
            "name": "structured-enum-field",
            "type": "trogonai.model_access.provider_management.v1alpha1.ProviderEndpointSpecification",
            "valid": False,
            "message": {"network": {"pathConvention": 99}},
            "expectedViolations": [{"ruleId": "enum.defined_only",
                                    "fieldPath": [{"fieldNumber": 1}, {"fieldNumber": 2}]}],
        }
        matched, _ = self.invoke([case])
        self.assertEqual(matched.returncode, 0, matched.stdout + matched.stderr)
        case["expectedViolations"][0]["fieldPath"][-1]["fieldNumber"] = 1
        mismatched, _ = self.invoke([case])
        self.assertEqual(mismatched.returncode, 1)
        self.assertIn("expected violation", mismatched.stderr)

    def test_parse_control_and_semantic_validation_are_separate_from_display_checks(self):
        result, calls = self.invoke(self.cases)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "Protobuf contract fixtures: 3 valid, 3 invalid, 0 failures\n")
        builds = [call for call in calls if call["args"][0] == "build"]
        self.assertEqual(len(builds), 2)
        self.assertEqual(sum(call["args"][1] == str(self.root / "proto") for call in builds), 1)
        for case in self.cases:
            with self.subTest(case=case["name"]):
                conversions = [call for call in calls if call["args"][0] == "convert" and call["payload"] == case["message"]]
                validated = [call for call in conversions if "--validate" in call["args"]]
                display_checks = int(not case["valid"] and bool(case.get("violations")))
                self.assertEqual(len(validated), display_checks)
                if display_checks:
                    self.assertEqual(validated[0]["returncode"], 1)
                parsed = [call for call in conversions if "--validate" not in call["args"]]
                self.assertEqual(len(parsed), 1)
                self.assertEqual(parsed[0]["returncode"], 0)

    def test_parse_unknown_fields_and_diagnostic_failures_remain_distinct(self):
        valid = next(case for case in self.cases if case["valid"])
        invalid = next(case for case in self.cases if not case["valid"])
        cases = []

        def case(name, original):
            item = copy.deepcopy(original)
            item["name"] = name
            cases.append(item)
            return item

        case("valid-rejected", invalid)["valid"] = True
        case("invalid-accepted", valid)["valid"] = False
        wrong = case("wrong-diagnostic", invalid)
        wrong["violations"] = ["this diagnostic must be present verbatim"]
        for expected in (True, False):
            malformed = case(f"parse-{expected}", invalid)
            malformed["valid"] = expected
            malformed["message"]["responseIssuerRequired"] = {}
        unknown = case("unknown", valid)
        unknown["message"]["discovery"]["unexpected"] = True

        result, calls = self.invoke(cases)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "Protobuf contract fixtures: 1 valid, 2 invalid, 6 failures\n")
        conversions = [call for call in calls if call["args"][0] == "convert"]

        def diagnostic(item, validate):
            return next(call["stderr"] for call in conversions
                        if call["payload"] == item["message"] and ("--validate" in call["args"]) == validate)

        expected = [
            "cli/valid-rejected: valid payload rejected:",
            "cli/invalid-accepted: invalid payload accepted",
            f"cli/wrong-diagnostic: expected {wrong['violations'][0]!r}: {diagnostic(wrong, True)}",
            *[f"cli/{item['name']}: fixture cannot parse: {diagnostic(item, False)}" for item in cases[3:5]],
            "cli/unknown: unknown fixture fields: /discovery/unexpected",
        ]
        for expected_diagnostic in expected:
            self.assertIn(expected_diagnostic, result.stderr)
        self.assertIn('"ruleId":', result.stderr)
        self.assertIn('"fieldPath":', result.stderr)
        self.assertFalse(any(call["payload"] == unknown["message"] for call in conversions))

    def test_runtime_failure_is_not_a_validation_violation(self):
        invalid = next(case for case in self.cases if not case["valid"])
        result, calls = self.invoke([invalid], fatal=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "Protobuf contract fixtures: 0 valid, 0 invalid, 1 failures\n")
        conversions = [call for call in calls if call["args"][0] == "convert"]
        parsed = next(call for call in conversions if "--validate" not in call["args"])
        self.assertEqual(parsed["returncode"], 0)
        self.assertFalse(any("--validate" in call["args"] for call in conversions))
        self.assertIn(f"cli/{invalid['name']}: structured validation runtime_error:", result.stderr)
        self.assertIn('"stage": "evaluation"', result.stderr)
        self.assertIn('"code": "rule-evaluation-failed"', result.stderr)


if __name__ == "__main__":
    unittest.main()
