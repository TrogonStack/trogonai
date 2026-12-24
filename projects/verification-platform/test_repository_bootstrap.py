"""Read-only inspection bootstraps stay offline before trusted Python starts."""

import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import repository_cli as cli

ROOT = Path(__file__).resolve().parents[2]
WRAPPER = ROOT / "projects/verification-platform/bin/trogon"
FLAGS = {"MISE_AUTO_INSTALL": "1", "MISE_EXEC_AUTO_INSTALL": "1", "MISE_OFFLINE": "0"}
OFFLINE = {"MISE_AUTO_INSTALL": "0", "MISE_EXEC_AUTO_INSTALL": "0", "MISE_OFFLINE": "1"}


class BootstrapTests(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.bin = self.work / "bin"
        self.bin.mkdir()
        self.caller = self.work / "external caller"
        self.caller.mkdir()
        self.stub = self.bin / "mise"
        self.write_stub()

    def write_stub(self, exit_code=0):
        fields = {
            "argv": "sys.argv[1:]",
            "cwd": "os.getcwd()",
            **{name: f"os.environ.get({name!r})" for name in FLAGS},
        }
        record = "{" + ", ".join(f"{name!r}: {value}" for name, value in fields.items()) + "}"
        self.stub.write_text(
            f"#!{sys.executable}\n"
            "import json, os, sys\n"
            f"print(json.dumps({record}))\n"
            f"sys.exit({exit_code})\n"
        )
        self.stub.chmod(0o700)

    def invoke(self, *arguments, relative=False, flags=None, expected_exit=0):
        executable = os.path.relpath(WRAPPER, self.caller) if relative else str(WRAPPER)
        environment = {"PATH": str(self.bin) + os.pathsep + os.defpath}
        environment.update(FLAGS if flags is None else flags)
        result = subprocess.run(
            [executable, *arguments],
            cwd=self.caller,
            env=environment,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(result.returncode, expected_exit, result.stderr)
        self.assertEqual(result.stderr, "")
        observed = json.loads(result.stdout)
        self.assertEqual(set(observed), {"argv", "cwd", *FLAGS})
        self.assertEqual(observed["cwd"], str(ROOT))
        self.assertEqual(
            observed["argv"],
            [
                "exec", "--", "python3", "-IB",
                "projects/verification-platform/repository_cli.py",
                str(self.caller), *arguments,
            ],
        )
        return {name: observed[name] for name in FLAGS}

    def test_inspections_disable_auto_install_before_python(self):
        for action in ("preflight", "requirements", "plan", "atlas-origin", "atlas-native-origin", "github"):
            with self.subTest(action=action):
                self.assertEqual(self.invoke("verify", action, "--json"), OFFLINE)

    def test_repo_prefix_forms_and_repetition_preserve_the_actual_inspection_action(self):
        for arguments in (
            ("verify", "--repo", "orders", "requirements"),
            ("verify", "--repo", "orders", "github", "--check"),
            ("verify", "--repo=orders", "plan"),
            ("verify", "--repo", "plan", "preflight"),
            ("verify", "--repo=preflight", "atlas-origin"),
            ("verify", "--repo=preflight", "atlas-native-origin"),
            ("verify", "--repo", "first folder", "--repo=second", "--repo", "third", "atlas-origin", "--json"),
        ):
            with self.subTest(arguments=arguments):
                self.assertEqual(self.invoke(*arguments), OFFLINE)

    def test_wrapper_matches_actual_parser_for_every_accepted_repo_spelling(self):
        cases = []
        for spelling in ("--r", "--re", "--rep", "--repo"):
            cases.extend([
                (("verify", spelling, "orders", "requirements"), "requirements", "orders", OFFLINE),
                (("verify", spelling + "=orders", "requirements"), "requirements", "orders", OFFLINE),
                (("verify", spelling, "preflight", "check", "--only", "requirements"), "check", "preflight", FLAGS),
                (("verify", spelling + "=preflight", "check", "--only", "plan"), "check", "preflight", FLAGS),
            ])
        cases.extend([
            (
                ("verify", "--r", "preflight", "--re=plan", "--rep", "orders", "plan"),
                "plan", "orders", OFFLINE,
            ),
            (
                ("verify", "--rep=preflight", "--r", "requirements", "--re=plan", "check", "--only", "preflight"),
                "check", "plan", FLAGS,
            ),
        ])
        for arguments, action, repo, flags in cases:
            with self.subTest(arguments=arguments):
                with patch("sys.argv", ["trogon", str(self.caller), *arguments]):
                    parsed = cli.parse()
                self.assertEqual(parsed.action, action)
                self.assertEqual(parsed.repo, self.caller / repo)
                self.assertEqual(self.invoke(*arguments), flags)

    def test_relative_wrapper_keeps_original_caller_and_argument_boundaries(self):
        arguments = ("verify", "--repo", "repository with spaces", "requirements", "--only", "schedule-rule")
        self.assertEqual(self.invoke(*arguments, relative=True), OFFLINE)

    def test_action_names_inside_other_arguments_do_not_change_bootstrap_environment(self):
        for arguments in (
            ("verify", "check", "--only", "requirements"),
            ("verify", "check", "--only", "plan"),
            ("verify", "check", "--only", "atlas-origin"),
            ("verify", "check", "--only", "atlas-native-origin"),
            ("verify", "check", "--only", "preflight"),
            ("verify", "--repo", "plan", "check"),
            ("verify", "--repo=preflight", "check"),
            ("verify", "--repo", "preflight", "submit"),
            ("verify", "submit", "--reviewer", "preflight"),
            ("verify", "--repo", "preflight"),
            ("verify", "--help", "plan"),
        ):
            with self.subTest(arguments=arguments):
                self.assertEqual(self.invoke(*arguments), FLAGS)

    def test_normal_commands_keep_existing_mise_environment(self):
        for arguments in (
            ("verify", "check"),
            ("verify", "reproduce", "--example", "lean"),
            ("verify", "submit"),
            ("verify",),
            ("--help",),
        ):
            with self.subTest(arguments=arguments):
                self.assertEqual(self.invoke(*arguments), FLAGS)
        self.assertEqual(self.invoke("verify", "check", flags={}), dict.fromkeys(FLAGS))

    def test_inspections_override_missing_or_inherited_flags_without_falling_back(self):
        self.assertEqual(self.invoke("verify", "requirements", flags={}), OFFLINE)
        self.write_stub(exit_code=23)
        self.assertEqual(self.invoke("verify", "plan", expected_exit=23), OFFLINE)
