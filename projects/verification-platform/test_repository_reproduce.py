"""Starter recipes work before initialization and keep mutations in a throwaway checkout."""

import json
import os
import subprocess
import sys
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import repository_cli as cli
import repository_project as project
import repository_reproduce as recipes


class ReproductionTests(unittest.TestCase):
    def test_printing_instructions_needs_no_project_or_proof_tools(self):
        for method in ("lean", "tlc", "hydro"):
            argv = ["trogon", ".", "verify", "reproduce", "--example", method, "--json"]
            with (
                self.subTest(method=method),
                patch.object(sys, "argv", argv),
                patch.object(subprocess, "Popen", side_effect=AssertionError("launched a process")),
                redirect_stdout(StringIO()) as machine,
            ):
                options = cli.parse()
                cli.show(cli.dispatch(options), options.json)
            result = json.loads(machine.getvalue())
            self.assertEqual(result["stage"], "instructions")
            self.assertTrue((project.TOOL / result["guide"].split("#")[0]).is_file())
            with redirect_stdout(StringIO()) as human:
                cli.show(result, False)
            for key in ("setup", "scope", "guide", "failure", "reproducer"):
                self.assertIn(result[key], human.getvalue())
            self.assertIn(" ".join(result["command"]), human.getvalue())

    def test_each_recipe_targets_the_generated_check_and_changes_its_positive_input(self):
        for method, starter in recipes.STARTERS.items():
            with self.subTest(method=method), TemporaryDirectory() as temp:
                root = Path(temp).resolve()
                argv = ["trogon", str(root), "verify", "init", "--project", "sample", "--example", method]
                subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
                with patch.object(sys, "argv", argv):
                    result = cli.dispatch(cli.parse())
                self.assertIn(f"verify reproduce --example {method}", result["next"])
                (spec,) = json.loads((root / project.CONFIG).read_bytes())["checks"]
                recipe = recipes.instructions(method)
                self.assertEqual(recipe["command"], ["trogon", "verify", "check", "--only", spec["id"]])
                subprocess.run(["sh", "-n"], input=recipe["reproducer"], text=True, check=True)
                original = (root / starter.file).read_bytes().splitlines()
                edited = subprocess.check_output(
                    ["sed", starter.mutation, starter.file], cwd=root
                ).splitlines()
                self.assertEqual(sum(a != b for a, b in zip(original, edited, strict=True)), 1)

    def run_recipe(self, method, producer_exit):
        with TemporaryDirectory() as temp:
            env = os.environ.copy()
            env.update(TMPDIR=temp, GIT_CONFIG_COUNT="4")
            for index, (name, value) in enumerate(
                (
                    ("user.name", "fixture"),
                    ("user.email", "fixture"),
                    ("core.hooksPath", "/dev/null"),
                    ("commit.gpgsign", "false"),
                )
            ):
                env[f"GIT_CONFIG_KEY_{index}"] = name
                env[f"GIT_CONFIG_VALUE_{index}"] = value
            result = subprocess.run(
                ["sh"],
                cwd=project.TOOL,
                check=False,
                input=recipes.instructions(method)["reproducer"],
                env=env,
                capture_output=True,
                text=True,
                timeout=7500 if method == "hydro" else 180,
            )
            self.assertEqual(result.returncode, 1, result.stderr)
            name = recipes.STARTERS[method].check
            self.assertIn(f"Passed {name} {method}", result.stdout)
            self.assertIn(
                f"{name}: {method}: producer exited with status {producer_exit}, expected 0", result.stderr
            )
            (scratch,) = [path for path in Path(temp).iterdir() if (path / ".git").is_dir()]
            self.assertEqual(
                project.git(scratch, "diff", "--name-only", "HEAD^", "HEAD").decode().strip(),
                recipes.STARTERS[method].file,
            )

    @unittest.skipUnless(os.environ.get("VERIFY_REPOSITORY_LEAN") == "1", "requires pinned Lean")
    def test_printed_lean_recipe(self):
        self.run_recipe("lean", 1)

    @unittest.skipUnless(os.environ.get("VERIFY_TLC_STARTER") == "1", "requires local TLC and Docker")
    def test_printed_tlc_recipe(self):
        self.run_recipe("tlc", 1)

    @unittest.skipUnless(
        os.environ.get("VERIFY_HYDRO_STARTER") == "1"
        and not any(os.environ.get(key) for key in ("CI", "GITHUB_ACTIONS")),
        "requires local Rust and Hydro",
    )
    def test_printed_hydro_recipe(self):
        self.run_recipe("hydro", 101)
