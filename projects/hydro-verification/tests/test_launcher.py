import os
from pathlib import Path
import subprocess
import tempfile
import unittest


# Not resolved: under Bazel the launcher sits next to this file in the
# runfiles tree, where symlinks point elsewhere.
LAUNCHER = Path(os.path.abspath(__file__)).parents[1] / ".config/mise/lib/verify"


class HydroLauncherTests(unittest.TestCase):
    def setUp(self):
        self.fixture = tempfile.TemporaryDirectory()
        self.addCleanup(self.fixture.cleanup)
        self.root = Path(self.fixture.name)
        self.log = self.root / "mise-arguments"
        mise = self.root / "mise"
        mise.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$HYDRO_LAUNCH_LOG"\n')
        mise.chmod(0o755)
        self.environment = os.environ.copy()
        for name in ("CI", "GITHUB_ACTIONS", "BUILD_WORKSPACE_DIRECTORY", "MISE_PROJECT_ROOT"):
            self.environment.pop(name, None)
        self.environment.update(
            PATH=str(self.root) + os.pathsep + self.environment["PATH"],
            HYDRO_LAUNCH_LOG=str(self.log),
        )

    def launch(self, variables, arguments=(), launcher=LAUNCHER):
        return subprocess.run(
            [str(launcher), *arguments],
            env={**self.environment, **variables},
            capture_output=True,
            text=True,
            check=False,
        )

    def test_ci_refuses_before_launching_mise(self):
        for launcher in (LAUNCHER, LAUNCHER.with_name("verify-proofs")):
            for name in ("CI", "GITHUB_ACTIONS"):
                for value in ("true", "false"):
                    with self.subTest(launcher=launcher.name, name=name, value=value):
                        result = self.launch({name: value}, launcher=launcher)
                        self.assertEqual(result.returncode, 2)
                        self.assertIn("disabled in CI", result.stderr)
                        self.assertFalse(self.log.exists())

    def test_empty_proof_selection_cannot_pass(self):
        result = self.launch({}, launcher=LAUNCHER.with_name("verify-proofs"))
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(self.log.exists())
        self.assertNotIn("Verified", result.stdout)

    def test_serial_proof_run_forwards_all_orders(self):
        (self.root / "mise").write_text(r"""#!/bin/sh
case "$*" in
    *" --exact enumerate_proof_orders")
        printf 'test enumerate_proof_orders ... '
        case "$*" in
            *" --show-output "*) [ -z "$RUST_TEST_NOCAPTURE" ] && echo ok ;;
        esac
        printf 'proof-order %s\n' ABCD ACBD ACDB CABD CADB CDAB
        ;;
    *" --exact proof_orders")
        [ "$(cat)" = "$(printf '%s\n' ABCD ACBD ACDB CABD CADB CDAB)" ] || exit 1
        echo 'test proof_orders ... ok'
        ;;
    *) exit 1 ;;
esac
echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
""")
        result = self.launch(
            {"RUST_TEST_THREADS": "1", "RUST_TEST_NOCAPTURE": "1"},
            launcher=LAUNCHER.with_name("verify-proofs"),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Verified 36", result.stdout)

    def test_mise_root_selects_locked_command_and_forwards_filter(self):
        result = self.launch({"MISE_PROJECT_ROOT": str(self.root)}, ["removal_stays_terminal"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.log.read_text().splitlines(),
            [
                "-C", str(self.root / "projects/hydro-verification"), "exec", "--",
                "cargo", "test", "--locked", "--test", "decisions", "--", "--nocapture",
                "removal_stays_terminal",
            ],
        )

    def test_bazel_workspace_takes_precedence(self):
        result = self.launch({
            "BUILD_WORKSPACE_DIRECTORY": str(self.root),
            "MISE_PROJECT_ROOT": str(self.root / "nested"),
        })
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_text().splitlines()[1], str(self.root / "projects/hydro-verification"))

    def test_missing_workspace_refuses_before_launching_mise(self):
        result = self.launch({})
        self.assertEqual(result.returncode, 2)
        self.assertIn("through mise or bazel run", result.stderr)
        self.assertFalse(self.log.exists())


if __name__ == "__main__":
    unittest.main()
