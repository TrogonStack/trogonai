"""Dylint runs that share a target directory take turns and keep their own rules."""

import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]
LOCK = ROOT / ".config/mise/lib/dylint-target-lock.py"
TASKS = ROOT / ".config/mise/tasks"

# Holds the lock from a child that outlives the command, until stdin closes.
HOLD = "import subprocess, sys; subprocess.Popen([sys.executable, '-c', 'import sys; print(\"held\", flush=True); sys.stdin.read()'], close_fds=False)"


def load_lock_module():
    spec = importlib.util.spec_from_file_location("dylint_target_lock", LOCK)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class DylintTargetLockTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="dylint-target-lock-")
        self.addCleanup(temporary.cleanup)
        self.temp = Path(temporary.name)
        cargo = self.temp / "bin/cargo"
        cargo.parent.mkdir()
        cargo.write_text(
            f"#!{sys.executable}\nimport json, os, sys\n"
            "if sys.argv[1] == 'clean':\n"
            "    target = sys.argv[sys.argv.index('--target-dir') + 1]\n"
            "    library = os.path.join(target, 'library')\n"
            "    if os.path.exists(library): os.unlink(library)\n"
            "    log = os.environ.get('CLEAN_LOG')\n"
            "    if log:\n"
            "        with open(log, 'a') as output: output.write(' '.join(sys.argv[1:]) + '\\n')\n"
            "    started = os.environ.get('CLEAN_STARTED')\n"
            "    release = os.environ.get('CLEAN_RELEASE')\n"
            "    if started and release:\n"
            "        import time\n"
            "        with open(started, 'a') as output: output.write('started\\n')\n"
            "        deadline = time.time() + 10\n"
            "        while not os.path.exists(release) and time.time() < deadline:\n"
            "            time.sleep(0.02)\n"
            "    sys.exit(0)\n"
            "assert sys.argv[1] == 'metadata', sys.argv\n"
            "if os.environ.get('METADATA_FAILS'): sys.exit(101)\n"
            "metadata = {'target_directory': os.environ['CARGO_TARGET_DIR']}\n"
            "if os.environ.get('WORKSPACE_ROOT'): metadata['workspace_root'] = os.environ['WORKSPACE_ROOT']\n"
            "print(json.dumps(metadata))\n"
        )
        cargo.chmod(0o755)

    def start(self, target, script, **env):
        process = subprocess.Popen(
            [sys.executable, LOCK, sys.executable, "-c", script],
            env={
                **os.environ,
                "PATH": f"{self.temp / 'bin'}:{os.environ['PATH']}",
                "CARGO_TARGET_DIR": str(self.temp / target),
                **env,
            },
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(process.__exit__, None, None, None)
        self.addCleanup(process.kill)
        return process

    def workspace(self, name, rules):
        root = self.temp / name / "rsworkspace"
        crate = root / "dylints/trogonai_dylint"
        (crate / "src").mkdir(parents=True)
        (crate / "Cargo.toml").write_text('[package]\nname = "trogonai_dylint"\nversion = "0.1.0"\n')
        (crate / "src/lib.rs").write_text(rules)
        return root

    def write_rules(self, workspace, rules):
        (workspace / "dylints/trogonai_dylint/src/lib.rs").write_text(rules)

    def test_a_second_run_waits_until_every_process_of_the_first_has_exited(self):
        first = self.start("shared", HOLD)
        self.assertEqual(first.stdout.readline(), "held\n")
        self.assertEqual(first.wait(), 0)
        second = self.start("shared", "print('ran')")
        self.assertIn("Waiting for another Dylint run", second.stderr.readline())
        self.assertIsNone(second.poll())
        first.stdin.close()
        self.assertEqual(second.stdout.read(), "ran\n")
        self.assertEqual(second.wait(), 0)

    def test_runs_in_different_target_directories_do_not_wait(self):
        first = self.start("one", HOLD)
        self.assertEqual(first.stdout.readline(), "held\n")
        stdout, stderr = self.start("two", "print('ran')").communicate()
        self.assertEqual((stdout, stderr), ("ran\n", ""))

    def test_the_command_exit_status_is_kept(self):
        self.assertEqual(self.start("shared", "raise SystemExit(7)").wait(), 7)

    def test_a_sigkill_command_keeps_its_signal_status(self):
        process = self.start("shared", "import os, signal; os.kill(os.getpid(), signal.SIGKILL)")
        self.assertEqual(process.wait(), -signal.SIGKILL)

    def test_a_sigterm_command_keeps_its_signal_status(self):
        process = self.start("shared", "import os, signal; os.kill(os.getpid(), signal.SIGTERM)")
        self.assertEqual(process.wait(), -signal.SIGTERM)

    def test_a_killed_wrapper_leaves_the_lock_held_by_cleanup(self):
        workspace = self.workspace("checkout", "rule-a\n")
        target = self.temp / "shared"
        toolchain = target / "dylint/libraries/nightly-2026-04-16"
        toolchain.mkdir(parents=True)
        started = self.temp / "clean-started"
        release = self.temp / "clean-release"
        self.addCleanup(release.write_text, "")
        env = {
            "WORKSPACE_ROOT": str(workspace),
            "CLEAN_STARTED": str(started),
            "CLEAN_RELEASE": str(release),
        }
        first = self.start("shared", "print('first ran')", **env)
        deadline = time.time() + 5
        while not started.exists() and time.time() < deadline:
            time.sleep(0.02)
        self.assertTrue(started.exists())
        first.kill()
        self.assertEqual(first.wait(), -signal.SIGKILL)
        second = self.start("shared", "print('second ran')", **env)
        self.assertIn("Waiting for another Dylint run", second.stderr.readline())
        self.assertIsNone(second.poll())
        release.write_text("")
        stdout, stderr = second.communicate(timeout=10)
        self.assertEqual(stdout, "second ran\n")
        self.assertEqual(second.returncode, 0, stderr)

    def test_a_metadata_failure_stops_before_the_command(self):
        process = self.start("shared", "print('ran')", METADATA_FAILS="1")
        self.assertEqual(process.communicate()[0], "")
        self.assertEqual(process.returncode, 101)

    def test_two_checkouts_with_different_rules_keep_their_rules_in_a_shared_target(self):
        checkout_a = self.workspace("checkout-a", "rule-a\n")
        checkout_b = self.workspace("checkout-b", "rule-b\n")
        clean_log = self.temp / "clean.log"
        target = self.temp / "shared"
        toolchain = target / "dylint/libraries/nightly-2026-04-16"
        toolchain.mkdir(parents=True)
        library = toolchain / "library"
        library.write_text("other-checkout\n")
        command = (
            "import os, pathlib\n"
            "target = pathlib.Path(os.environ['CARGO_TARGET_DIR']) / 'dylint/libraries/nightly-2026-04-16/library'\n"
            "rules = (pathlib.Path(os.environ['WORKSPACE_ROOT']) / 'dylints/trogonai_dylint/src/lib.rs').read_text().strip()\n"
            "if target.exists():\n"
            "    print(f'loaded={target.read_text().strip()}', flush=True)\n"
            "else:\n"
            "    print(f'built={rules}', flush=True)\n"
            "    target.write_text(rules + '\\n')\n"
        )
        env = {"CLEAN_LOG": str(clean_log)}
        marker = target / "dylint/.dylints-hash"

        def run(workspace):
            process = self.start("shared", command, WORKSPACE_ROOT=str(workspace), **env)
            stdout, stderr = process.communicate()
            self.assertEqual(process.returncode, 0, stderr)
            return stdout.strip()

        self.assertEqual(run(checkout_a), "built=rule-a")
        self.assertEqual(len(clean_log.read_text().splitlines()), 1)
        self.assertTrue(marker.exists())

        self.assertEqual(run(checkout_a), "loaded=rule-a")
        self.assertEqual(len(clean_log.read_text().splitlines()), 1)

        self.assertEqual(run(checkout_b), "built=rule-b")
        self.assertEqual(len(clean_log.read_text().splitlines()), 2)

        self.assertEqual(run(checkout_b), "loaded=rule-b")
        self.assertEqual(len(clean_log.read_text().splitlines()), 2)

        self.assertEqual(run(checkout_a), "built=rule-a")
        self.assertEqual(len(clean_log.read_text().splitlines()), 3)

    def test_a_failed_build_leaves_no_hash_and_the_next_run_rebuilds(self):
        workspace = self.workspace("checkout", "rule-a\n")
        clean_log = self.temp / "clean.log"
        target = self.temp / "shared"
        toolchain = target / "dylint/libraries/nightly-2026-04-16"
        toolchain.mkdir(parents=True)
        library = toolchain / "library"
        library.write_text("other-checkout\n")
        failing = (
            "import os, pathlib, sys\n"
            "target = pathlib.Path(os.environ['CARGO_TARGET_DIR']) / 'dylint/libraries/nightly-2026-04-16/library'\n"
            "existing = target.read_text().strip() if target.exists() else ''\n"
            "print(f'existing={existing}', flush=True)\n"
            "target.write_text('partial\\n')\n"
            "raise SystemExit(101)\n"
        )
        succeeding = (
            "import os, pathlib\n"
            "target = pathlib.Path(os.environ['CARGO_TARGET_DIR']) / 'dylint/libraries/nightly-2026-04-16/library'\n"
            "existing = target.read_text().strip() if target.exists() else ''\n"
            "print(f'existing={existing}', flush=True)\n"
            "target.write_text('rule-a\\n')\n"
        )
        env = {
            "WORKSPACE_ROOT": str(workspace),
            "CLEAN_LOG": str(clean_log),
        }
        marker = target / "dylint/.dylints-hash"

        first = self.start("shared", succeeding, **env)
        stdout, stderr = first.communicate()
        self.assertEqual(first.returncode, 0, stderr)
        self.assertEqual(stdout.strip(), "existing=")
        self.assertEqual(len(clean_log.read_text().splitlines()), 1)
        self.assertTrue(marker.exists())

        failed = self.start("shared", failing, **env)
        stdout, stderr = failed.communicate()
        self.assertEqual(failed.returncode, 101, stderr)
        self.assertEqual(stdout.strip(), "existing=rule-a")
        self.assertEqual(len(clean_log.read_text().splitlines()), 1)
        self.assertFalse(marker.exists())

        rebuilt = self.start("shared", succeeding, **env)
        stdout, stderr = rebuilt.communicate()
        self.assertEqual(rebuilt.returncode, 0, stderr)
        self.assertEqual(stdout.strip(), "existing=")
        self.assertEqual(len(clean_log.read_text().splitlines()), 2)
        self.assertTrue(marker.exists())

    def test_an_artifact_rebuilt_after_the_marker_invalidates_the_marker(self):
        workspace = self.workspace("checkout", "rule-a\n")
        clean_log = self.temp / "clean.log"
        target = self.temp / "shared"
        release = target / "dylint/libraries/nightly-2026-04-16/release"
        release.mkdir(parents=True)
        artifact = release / "libtrogonai_dylint@nightly-2026-04-16.so"
        command = (
            "import os, pathlib\n"
            "artifact = pathlib.Path(os.environ['CARGO_TARGET_DIR']) / 'dylint/libraries/nightly-2026-04-16/release/libtrogonai_dylint@nightly-2026-04-16.so'\n"
            "print('ran', flush=True)\n"
            "artifact.write_text('rule-a\\n')\n"
        )
        env = {"WORKSPACE_ROOT": str(workspace), "CLEAN_LOG": str(clean_log)}
        marker = target / "dylint/.dylints-hash"

        first = self.start("shared", command, **env)
        stdout, stderr = first.communicate()
        self.assertEqual(first.returncode, 0, stderr)
        self.assertEqual(stdout.strip(), "ran")
        self.assertEqual(len(clean_log.read_text().splitlines()), 1)
        self.assertTrue(marker.exists())

        # Simulate an older wrapper rebuilding the shared library without updating the
        # marker, with the same size and timestamp so only content identifies it.
        original = artifact.stat()
        artifact.write_text("rule-b\n")
        os.utime(artifact, ns=(original.st_atime_ns, original.st_mtime_ns))

        second = self.start("shared", command, **env)
        stdout, stderr = second.communicate()
        self.assertEqual(second.returncode, 0, stderr)
        self.assertEqual(stdout.strip(), "ran")
        self.assertEqual(len(clean_log.read_text().splitlines()), 2)

    def test_sigterm_to_wrapper_forwards_to_command_and_releases_the_lock(self):
        ready = self.temp / "ready"
        process = self.start(
            "shared",
            "import os, pathlib, time; pathlib.Path(os.environ['READY_PATH']).write_text('ready'); time.sleep(60)",
            READY_PATH=str(ready),
        )
        deadline = time.time() + 5
        while not ready.exists() and time.time() < deadline:
            time.sleep(0.02)
        self.assertTrue(ready.exists())
        process.terminate()
        self.assertEqual(process.wait(timeout=5), -signal.SIGTERM)
        second = self.start("shared", "print('ran')")
        stdout, stderr = second.communicate(timeout=10)
        self.assertEqual(stdout, "ran\n")
        self.assertEqual(second.returncode, 0, stderr)

    def test_sigterm_to_wrapper_during_cleanup_stops_cleanup_and_releases_the_lock(self):
        workspace = self.workspace("checkout", "rule-a\n")
        target = self.temp / "shared"
        (target / "dylint/libraries/nightly-2026-04-16").mkdir(parents=True)
        started = self.temp / "clean-started"
        release = self.temp / "clean-release"
        self.addCleanup(release.write_text, "")
        env = {
            "WORKSPACE_ROOT": str(workspace),
            "CLEAN_STARTED": str(started),
            "CLEAN_RELEASE": str(release),
        }
        process = self.start("shared", "print('first ran')", **env)
        deadline = time.time() + 5
        while not started.exists() and time.time() < deadline:
            time.sleep(0.02)
        self.assertTrue(started.exists())
        process.terminate()
        self.assertEqual(process.wait(timeout=5), -signal.SIGTERM)
        second = self.start("shared", "print('second ran')", WORKSPACE_ROOT=str(workspace))
        stdout, stderr = second.communicate(timeout=10)
        self.assertEqual(stdout, "second ran\n")
        self.assertEqual(second.returncode, 0, stderr)

    def test_sigterm_with_no_active_child_terminates_the_wrapper(self):
        script = (
            "import importlib.util, os, signal\n"
            f"spec = importlib.util.spec_from_file_location('dylint_target_lock', {str(LOCK)!r})\n"
            "module = importlib.util.module_from_spec(spec)\n"
            "spec.loader.exec_module(module)\n"
            "signal.signal(signal.SIGTERM, module.forward_signal)\n"
            "os.kill(os.getpid(), signal.SIGTERM)\n"
            "print('still alive', flush=True)\n"
        )
        process = subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(process.__exit__, None, None, None)
        self.addCleanup(process.kill)
        stdout, _ = process.communicate(timeout=5)
        self.assertEqual(process.returncode, -signal.SIGTERM)
        self.assertEqual(stdout, "")

    def test_the_digest_covers_rule_sources_and_ignores_build_output(self):
        module = load_lock_module()
        workspace = self.workspace("checkout", "rule-a\n")
        first = module.dylints_digest(workspace)
        self.assertIsNotNone(first)
        (workspace / "dylints/trogonai_dylint/target").mkdir()
        (workspace / "dylints/trogonai_dylint/target/output").write_text("ignored")
        self.assertEqual(module.dylints_digest(workspace), first)
        self.write_rules(workspace, "rule-b\n")
        self.assertNotEqual(module.dylints_digest(workspace), first)

    def test_dylint_uses_mise_binaries_under_a_memory_reservation_and_preserves_caller_flags(self):
        workspace = self.workspace("checkout", "rule")
        driver = workspace / "dylints/driver"
        driver.mkdir()
        (driver / "rollout.rustflags").write_text("--force-warn=first\n-Asecond\n")
        tools = self.temp / "pinned"
        tools.mkdir()
        mise = self.temp / "bin/mise"
        mise.write_text(f'#!/bin/sh\ntest "$1" = which || exit 1\necho "{tools}/$2"\n')
        mise.chmod(0o755)
        cli = tools / "cargo-dylint"
        cli.write_text(
            '#!/bin/sh\necho "$@"\ncommand -v dylint-link\necho "$DYLINT_RUSTFLAGS"\n'
            f'cat "{self.temp}/reservation"\necho "jobs $CARGO_BUILD_JOBS"\n'
        )
        cli.chmod(0o755)
        mbx = self.temp / "bin/mbx"
        mbx.write_text(
            f'#!/bin/sh\nrecord="{self.temp}/reservation"\necho "held $1 $3 $5" > "$record"\n'
            'while [ "$1" != -- ]; do shift; done\nshift\n"$@"\necho released > "$record"\n'
        )
        mbx.chmod(0o755)
        for directory in [tools, self.temp / "bin"]:
            linker = directory / "dylint-link"
            linker.touch(mode=0o755)
        result = subprocess.run(
            [sys.executable, LOCK, "cargo", "dylint", "--all"],
            env={
                **os.environ,
                "PATH": f"{self.temp / 'bin'}:{os.environ['PATH']}",
                "CARGO_TARGET_DIR": str(self.temp / "out"),
                "WORKSPACE_ROOT": str(workspace),
                "DYLINT_RUSTFLAGS": "-Dthird",
                "CARGO_BUILD_JOBS": "3",
            },
            text=True, capture_output=True, check=True,
        )
        self.assertEqual(result.stdout.splitlines(), [
            "dylint --all", str(tools / "dylint-link"), "--force-warn=first -Asecond -Dthird",
            "held reserve 5GiB 2", "jobs 3",
        ])
        self.assertEqual((self.temp / "reservation").read_text(), "released\n")

    def test_every_task_runs_cargo_dylint_under_the_lock(self):
        runs = []
        for task in TASKS.rglob("*"):
            if not task.is_file():
                continue
            for line in task.read_text(errors="ignore").splitlines():
                if "cargo dylint --" in line and not line.lstrip().startswith("#"):
                    runs.append((task.name, "dylint-target-lock.py" in line))
        self.assertEqual(
            sorted(runs), [("rust-dylint", True), ("rust-lint", True), ("rust-pr-check", True)]
        )


if __name__ == "__main__":
    unittest.main()
