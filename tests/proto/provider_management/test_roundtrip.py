"""Verify known provider-management values survive protobuf binary conversion."""

from concurrent.futures import ThreadPoolExecutor
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest


ROOT = (
    Path(os.environ["TEST_SRCDIR"]) / os.environ["TEST_WORKSPACE"]
    if "TEST_SRCDIR" in os.environ
    else Path(__file__).resolve().parents[3]
)


class ProviderManagementRoundtripTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory(prefix="provider-contract-roundtrip-")
        cls.addClassCleanup(cls.temporary.cleanup)
        cls.directory = Path(cls.temporary.name)
        cls.env = os.environ.copy()
        pinned = tomllib.loads((ROOT / ".config/mise/config.toml").read_text())["tools"]["buf"]
        cls.buf = (
            str(Path(os.environ["PROVIDER_TEST_BUF"]).resolve())
            if "PROVIDER_TEST_BUF" in os.environ
            else subprocess.check_output(
                ["mise", "which", "buf", "--tool", f"buf@{pinned}"], text=True
            ).strip()
        )
        version = subprocess.check_output([cls.buf, "--version"], text=True).strip()
        if version != pinned:
            raise AssertionError(f"Provider contracts require the repository's pinned Buf {pinned}.")
        if "PROVIDER_TEST_BUF_CACHE" in os.environ:
            cache = cls.directory / "buf-cache"
            cache.mkdir()
            subprocess.run(
                [
                    "tar",
                    "-xf",
                    str(Path(os.environ["PROVIDER_TEST_BUF_CACHE"]).resolve()),
                    "-C",
                    str(cache),
                ],
                check=True,
            )
            cls.env.update(
                BUF_CACHE_DIR=str(cache),
                HTTPS_PROXY="http://127.0.0.1:9",
                HTTP_PROXY="http://127.0.0.1:9",
                NO_PROXY="",
            )
        shutil.copytree(ROOT / "proto", cls.directory / "proto")
        cls.descriptor = cls.directory / "contracts.json"
        subprocess.run(
            [
                cls.buf,
                "build",
                "proto",
                "--as-file-descriptor-set",
                "--exclude-source-info",
                "-o",
                str(cls.descriptor),
            ],
            cwd=cls.directory,
            env=cls.env,
            check=True,
            capture_output=True,
        )
        module = importlib.util.spec_from_file_location(
            "contract_fixture_validator", ROOT / "tests/proto/validate.py"
        )
        cls.validator = importlib.util.module_from_spec(module)
        module.loader.exec_module(cls.validator)
        report_spec = importlib.util.spec_from_file_location(
            "proto_validation_report", ROOT / "tests/proto/validation_report.py"
        )
        cls.validation_report = importlib.util.module_from_spec(report_spec)
        report_spec.loader.exec_module(cls.validation_report)
        cls.binary_descriptor = cls.validation_report.binary_descriptor(
            cls.buf, cls.descriptor, cls.directory / "contracts.binpb", cls.env
        )
        descriptor = json.loads(cls.descriptor.read_text())
        cls.messages = cls.validator.descriptor_messages(descriptor)
        cls.implicit_fields = set()

        def collect_implicit(message, prefix, syntax):
            name = f"{prefix}.{message['name']}" if prefix else message["name"]
            for field in message.get("field", []):
                presence = field.get("options", {}).get("features", {}).get("fieldPresence")
                if presence == "IMPLICIT" or (
                    syntax == "proto3"
                    and not field.get("proto3Optional")
                    and "oneofIndex" not in field
                ):
                    cls.implicit_fields.add((name, field["name"]))
            for nested in message.get("nestedType", []):
                collect_implicit(nested, name, syntax)

        for file in descriptor["file"]:
            for message in file.get("messageType", []):
                collect_implicit(message, file.get("package", ""), file.get("syntax"))
        cls.fixtures = [
            fixture
            for fixture in cls.validator.load_fixtures(ROOT / "tests/proto/provider_management")
            if not fixture["invalid"]
        ]
        if not cls.fixtures:
            raise AssertionError("No valid provider-management fixtures were selected.")

    def validation_results(self, cases):
        return self.validation_report.validate_cases(
            self.binary_descriptor, cases, self.env, root=ROOT
        )

    def convert(self, message_type, payload, source, target, validate=False):
        command = [
            self.buf,
            "convert",
            str(self.descriptor),
            "--type",
            message_type,
            f"--from=-#format={source}",
            f"--to=-#format={target}",
        ]
        if validate:
            command.append("--validate")
        result = subprocess.run(
            command,
            input=payload,
            capture_output=True,
            env=self.env,
        )
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        return result.stdout

    def assert_input_preserved(self, expected, actual, message_type, path=""):
        fields = {}
        for field in self.messages[message_type].get("field", []):
            fields[field["name"]] = field
            fields[field.get("jsonName", field["name"])] = field
        authored = {fields[key].get("jsonName", fields[key]["name"]) for key in expected}
        self.assertFalse(set(actual) - authored, f"{path}: unauthored fields appeared")
        for key, value in expected.items():
            field = fields[key]
            canonical = field.get("jsonName", field["name"])
            location = f"{path}/{canonical}"
            if field.get("label") == "LABEL_REPEATED" and not value:
                self.assertFalse(actual.get(canonical), location)
                continue
            if canonical not in actual and (message_type, field["name"]) in self.implicit_fields:
                self.assertIn(value, (0, False, "", "0"), location)
                continue
            self.assertIn(canonical, actual, location)
            observed = actual[canonical]
            if field.get("type") == "TYPE_MESSAGE":
                child_type = field["typeName"].lstrip(".")
                if child_type in ("google.protobuf.Timestamp", "google.protobuf.Duration"):
                    self.assertEqual(value, observed, location)
                elif self.messages[child_type].get("options", {}).get("mapEntry"):
                    self.assertEqual(value, observed, location)
                elif field.get("label") == "LABEL_REPEATED":
                    self.assertEqual(len(value), len(observed), location)
                    for index, (before, after) in enumerate(zip(value, observed)):
                        self.assert_input_preserved(before, after, child_type, f"{location}/{index}")
                else:
                    self.assert_input_preserved(value, observed, child_type, location)
            elif field.get("type") in (
                "TYPE_INT64",
                "TYPE_SINT64",
                "TYPE_SFIXED64",
                "TYPE_UINT64",
                "TYPE_FIXED64",
            ):
                if field.get("label") == "LABEL_REPEATED":
                    self.assertEqual([str(item) for item in value], observed, location)
                else:
                    self.assertEqual(str(value), observed, location)
            else:
                self.assertEqual(value, observed, location)

    def test_valid_fixture_values_and_presence_survive_binary_roundtrip(self):
        def check(fixture):
            message_type = fixture["type"]
            source = json.dumps(fixture["payload"]).encode()
            encoded = self.convert(message_type, source, "json", "bin", validate=True)
            restored = self.convert(message_type, encoded, "bin", "json", validate=True)
            normalized = json.loads(restored)
            self.assert_input_preserved(fixture["payload"], normalized, message_type)
            encoded_again = self.convert(message_type, restored, "json", "bin", validate=True)
            restored_again = self.convert(message_type, encoded_again, "bin", "json", validate=True)
            self.assertEqual(normalized, json.loads(restored_again), fixture["name"])

        with ThreadPoolExecutor(max_workers=min(os.cpu_count() or 1, 4)) as pool:
            futures = [(fixture, pool.submit(check, fixture)) for fixture in self.fixtures]
            for fixture, future in futures:
                with self.subTest(case=fixture["name"]):
                    future.result()

    def test_overlapping_oneof_arms_and_negative_unsigned_counters_do_not_parse(self):
        cases = [
            (
                "ProviderEndpointSpecification",
                {"network": {"baseUrl": "https://api.example.invalid"}, "deployment": {}},
                "oneof",
            ),
            (
                "ProviderAuthenticationSpecification",
                {"subscription": {}, "noAuthentication": {}},
                "oneof",
            ),
            (
                "ProviderDiscoveryMatch",
                {"wholeProvider": {}, "modelIds": {}},
                "oneof",
            ),
            ("ProviderDiscoveryPreviewCounts", {"matched": "-1"}, "uint64"),
        ]
        cases.extend(
            (
                case["type"].rsplit(".", 1)[-1],
                case["message"],
                case["diagnostic"],
            )
            for case in json.loads(
                (ROOT / "tests/proto/provider_management/rejected-json.json").read_text()
            )
            if "diagnostic" in case
        )
        for message, payload, expected in cases:
            with self.subTest(message=message, payload=payload):
                result = subprocess.run(
                    [
                        self.buf,
                        "convert",
                        str(self.descriptor),
                        "--type",
                        "trogonai.model_access.provider_management.v1alpha1." + message,
                        "--from=-#format=json",
                        "--to=-#format=bin",
                    ],
                    input=json.dumps(payload).encode(),
                    capture_output=True,
                    env=self.env,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(expected, result.stderr.decode().lower())


if __name__ == "__main__":
    unittest.main()
