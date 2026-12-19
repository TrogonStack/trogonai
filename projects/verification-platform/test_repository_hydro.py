"""Check generation, CI refusal, and local execution of the Hydro starter."""

import json
import os
import tomllib
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import evidence
import repository_checks as checks
import repository_hydro as hydro
import repository_inputs as sources


class HydroStarter(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.spec, self.files = hydro.starter()
        self.folder = Path(self.spec["manifest"]).parent

    def install(self, root):
        for path, content in self.files.items():
            self.assertFalse(path.is_absolute())
            self.assertNotIn("..", path.parts)
            destination = root / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(content)

    def test_isolated_project_with_pinned_production_crates(self):
        checks.validate([self.spec])
        self.assertEqual(hydro.starter(), (self.spec, self.files))
        root = self.work / "consumer"
        self.install(root)
        sources.collect(root, self.spec)
        self.assertEqual(
            set(self.files),
            {
                self.folder / name
                for name in (
                    "Cargo.toml",
                    "Cargo.lock",
                    "build.rs",
                    "src/lib.rs",
                    "tests/removal.rs",
                )
            },
        )
        manifest = tomllib.loads(self.files[self.folder / "Cargo.toml"].decode())
        self.assertEqual(manifest["workspace"], {})
        lock = tomllib.loads(self.files[self.folder / "Cargo.lock"].decode())
        local = [p["name"] for p in lock["package"] if "source" not in p]
        self.assertEqual(local, [manifest["package"]["name"]])
        for name, dependency in (
            ("hydro_lang", manifest["dependencies"]["hydro_lang"]),
            *(
                (name, manifest["dev-dependencies"][name])
                for name in (
                    "trogon-decider",
                    "trogon-scheduler-domain",
                    "trogonai-proto",
                )
            ),
        ):
            with self.subTest(name=name):
                revision = dependency["rev"]
                self.assertRegex(revision, r"^[0-9a-f]{40}$")
                (package,) = [p for p in lock["package"] if p["name"] == name]
                self.assertEqual(
                    package["source"],
                    f"git+{dependency['git']}?rev={revision}#{revision}",
                )
        target = self.files[self.folder / "tests" / (self.spec["target"] + ".rs")]
        for test in self.spec["tests"] + self.spec["controls"]:
            self.assertIn(f"#[test]\nfn {test}()".encode(), target)

    def test_ci_never_invokes_cargo(self):
        root = self.work / "consumer"
        self.install(root)
        for key in ("CI", "GITHUB_ACTIONS"):
            with (
                self.subTest(key=key),
                patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": "", key: "true"}),
                patch.object(checks, "_execute") as execute,
                self.assertRaisesRegex(ValueError, "Hydro is local only"),
            ):
                checks.run(root, [self.spec], self.work / "evidence")
            execute.assert_not_called()

    def test_execution_counts_cover_each_scenario_and_control(self):
        expected = {"removal_stays_terminal": 6, "resurrection_is_detected": 6}
        self.assertEqual(self.spec.get("expected_executions"), expected)
        for counts in (
            None,
            [],
            {},
            {"removal_stays_terminal": 6},
            {"resurrection_is_detected": 6},
            dict(expected, unknown=6),
            *(dict(expected, removal_stays_terminal=n) for n in (True, 0, 1, "6", 6.0)),
        ):
            with (
                self.subTest(counts=counts),
                self.assertRaisesRegex(ValueError, "execution"),
            ):
                checks.validate([dict(self.spec, expected_executions=counts)])

    @patch.dict(os.environ, {"GITHUB_ACTIONS": "", "CI": ""})
    def test_incomplete_and_excess_runs_fail_before_storage_and_on_inspection(self):
        root = self.work / "consumer"
        self.install(root)
        store = self.work / "evidence"
        output = """test removal_stays_terminal ... ok
test resurrection_is_detected ... ok
---- removal_stays_terminal stdout ----
removal: 6 Hydro executions of production deciders
---- resurrection_is_detected stdout ----
resurrection control: 6 Hydro executions
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;
"""
        for label, name, count in (
            ("removal", "removal_stays_terminal", 5),
            ("resurrection control", "resurrection_is_detected", 7),
        ):
            changed = output.replace(f"{label}: 6", f"{label}: {count}")
            with (
                patch.object(checks, "_execute", return_value=changed),
                self.assertRaisesRegex(ValueError, name),
            ):
                checks.run(root, [self.spec], store)
            self.assertFalse(store.exists())
        with patch.object(checks, "_execute", return_value=output):
            (row,) = checks.run(root, [self.spec], store)
        raw = evidence.get(store, row["digest"])
        for name in self.spec["tests"] + self.spec["controls"]:
            packet = json.loads(raw)
            packet["observation"]["executions"][name] = 5
            with self.assertRaisesRegex(ValueError, name):
                checks.validate_packet(self.spec, packet)
        packet = json.loads(raw)
        packet["check"]["expected_executions"]["removal_stays_terminal"] = 6.0
        with self.assertRaises(ValueError):
            checks.validate_packet(self.spec, packet)
        legacy = dict(self.spec)
        del legacy["expected_executions"]
        with patch.object(
            checks, "_execute", return_value=output.replace("6 Hydro", "5 Hydro")
        ):
            (row,) = checks.run(root, [legacy], store)
        packet = json.loads(evidence.get(store, row["digest"]))
        checks.validate_packet(legacy, packet, row)
        with self.assertRaises(ValueError):
            checks.validate_packet(self.spec, packet)

    @unittest.skipUnless(
        os.environ.get("VERIFY_HYDRO_STARTER") == "1"
        and not any(os.environ.get(k) for k in ("CI", "GITHUB_ACTIONS")),
        "requires a local Rust and Hydro toolchain",
    )
    def test_real_orderings_and_mutation_with_the_consumer_adapter(self):
        local = evidence.ROOT / ".trogonai"
        local.mkdir(exist_ok=True)
        root = Path(self.enterContext(TemporaryDirectory(dir=local))) / "consumer"
        self.install(root)
        store = self.work / "evidence"
        (row,) = checks.run(root, [self.spec], store)
        packet = json.loads(evidence.get(store, row["digest"]))
        checks.validate_packet(self.spec, packet, row)
        self.assertEqual(
            packet["observation"]["executions"],
            {"removal_stays_terminal": 6, "resurrection_is_detected": 6},
        )
        source = root / self.folder / "tests/removal.rs"
        source.write_bytes(
            source.read_bytes().replace(
                b"explore(Transition::Production)",
                b"explore(Transition::RestoreOnRejectedResume)",
            )
        )
        output = checks._execute(
            (
                "mise",
                "-C",
                str(sources.HYDRO),
                "exec",
                "--",
                "cargo",
                "test",
                "--locked",
                "--manifest-path",
                str(root / self.spec["manifest"]),
                "--test",
                self.spec["target"],
                "--",
                "--exact",
                "removal_stays_terminal",
            ),
            timeout=3600,
            expected=101,
        )
        self.assertIn("test removal_stays_terminal ... FAILED", output)
        self.assertRegex(output, r"left: 5\s+right: 0")
