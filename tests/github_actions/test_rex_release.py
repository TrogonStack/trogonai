"""Exercise the pinned Rex installer and ignored recovery test task."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
LIB = ROOT / ".config/mise/lib/rex-release.sh"
TASK = ROOT / ".config/mise/tasks/rex/recovery-test"
VERSION = "1.0.1"
COMMIT = "fd6318a2a8b1aeb29f554dc25d55aaaa8febbdb0"
API_REVISION = 31
VALID_REX_JSON = {
    "rex_version": VERSION,
    "commit": COMMIT,
    "api_revision": API_REVISION,
    "platform": "linux_amd64",
    "dirty": False,
}


def write_executable(path: Path, content: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class RexReleaseTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="rex release ")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.home = self.root / "home"
        self.cache = self.root / "cache"
        self.calls = self.root / "curl.log"
        self.env = {
            **os.environ,
            "HOME": str(self.home),
            "XDG_CACHE_HOME": str(self.cache),
            "REX_TEST_CURL_LOG": str(self.calls),
            "PATH": f"{self.bin}:{os.environ['PATH']}",
        }
        self.env.pop("FAKE_REX_JSON", None)
        self.write_tools()
        self.rex_script = write_executable(
            self.root / "fixture" / "rex",
            "#!/usr/bin/env python3\n"
            "import json, os\n"
            "marker = os.environ.get('FAKE_REX_FAIL_ONCE')\n"
            "if marker and os.path.exists(marker):\n"
            "    os.remove(marker)\n"
            "    print(json.dumps({**" + repr(VALID_REX_JSON) + ", 'api_revision': 30}))\n"
            "else:\n"
            "    print(os.environ.get('FAKE_REX_JSON', " + repr(json.dumps(VALID_REX_JSON)) + "))\n",
        )
        self.archive = self.root / "fixture" / "rex.tar.gz"
        with tarfile.open(self.archive, "w:gz") as tar:
            tar.add(self.rex_script, arcname="rex")
        self.archive_sha = sha256(self.archive)
        self.binary_sha = sha256(self.rex_script)
        self.env["REX_TEST_ARCHIVE"] = str(self.archive)
        self.env["REX_TEST_ARCHIVE_SHA"] = self.archive_sha
        self.env["REX_TEST_BINARY_SHA"] = self.binary_sha
        self.cache_binary = self.cache / "trogonai" / "rex" / f"{VERSION}-{COMMIT}" / "amd64" / "rex"

    def write_tools(self):
        write_executable(
            self.bin / "uname",
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "print('x86_64' if sys.argv[1:] == ['-m'] else 'Linux')\n",
        )
        write_executable(
            self.bin / "sha256sum",
            "#!/usr/bin/env python3\n"
            "import hashlib, sys\n"
            "for path in sys.argv[1:]:\n"
            "    print(f'{hashlib.sha256(open(path, \"rb\").read()).hexdigest()}  {path}')\n",
        )
        write_executable(
            self.bin / "curl",
            "#!/usr/bin/env python3\n"
            "import os, shutil, sys\n"
            "args = sys.argv[1:]\n"
            "out = args[args.index('-o') + 1]\n"
            "log = os.environ.get('REX_TEST_CURL_LOG')\n"
            "if log:\n"
            "    with open(log, 'a') as f: f.write(' '.join(args) + '\\n')\n"
            "if os.environ.get('REX_TEST_CURL_CORRUPT') == '1':\n"
            "    open(out, 'wb').write(b'not a rex archive')\n"
            "else:\n"
            "    shutil.copyfile(os.environ['REX_TEST_ARCHIVE'], out)\n",
        )

    def provision(self, *, archive_sha=None, binary_sha=None, extra_env=None):
        script = (
            "set -euo pipefail\n"
            f'source "{LIB}"\n'
            "rex_release_artifact() {\n"
            f'  REX_RELEASE_ARCHIVE_SHA256="{archive_sha or self.archive_sha}"\n'
            f'  REX_RELEASE_BINARY_SHA256="{binary_sha or self.binary_sha}"\n'
            "}\n"
            "rex_binary_path\n"
        )
        env = {**self.env, **(extra_env or {})}
        return subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True)

    def test_provisions_verified_binary_and_reuses_cache(self):
        first = self.provision()
        self.assertEqual(first.returncode, 0, first.stderr)
        binary = Path(first.stdout.strip())
        self.assertEqual(binary, self.cache_binary)
        self.assertEqual(binary.read_bytes(), self.rex_script.read_bytes())
        self.assertEqual(len(self.calls.read_text().splitlines()), 1)

        second = self.provision()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(Path(second.stdout.strip()), binary)
        self.assertEqual(len(self.calls.read_text().splitlines()), 1)

    def test_corrupt_cached_binary_is_replaced(self):
        first = self.provision()
        self.assertEqual(first.returncode, 0, first.stderr)
        binary = Path(first.stdout.strip())
        binary.write_bytes(b"corrupt cache")

        second = self.provision()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(Path(second.stdout.strip()), binary)
        self.assertEqual(binary.read_bytes(), self.rex_script.read_bytes())
        self.assertEqual(len(self.calls.read_text().splitlines()), 2)

    def test_cached_binary_that_fails_metadata_check_is_redownloaded(self):
        first = self.provision()
        self.assertEqual(first.returncode, 0, first.stderr)
        binary = Path(first.stdout.strip())
        marker = self.root / "fail-once"
        marker.write_text("1")

        second = self.provision(extra_env={"FAKE_REX_FAIL_ONCE": str(marker)})
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(Path(second.stdout.strip()), binary)
        self.assertEqual(binary.read_bytes(), self.rex_script.read_bytes())
        self.assertEqual(len(self.calls.read_text().splitlines()), 2)
        self.assertIn("Cached Rex binary failed verification", second.stderr)

    def test_corrupt_download_is_rejected_before_use(self):
        result = self.provision(extra_env={"REX_TEST_CURL_CORRUPT": "1"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("archive checksum mismatch", result.stderr)
        self.assertFalse(self.cache_binary.exists())

    def test_corrupt_binary_in_archive_is_rejected_before_use(self):
        result = self.provision(binary_sha="0" * 64)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("binary checksum mismatch", result.stderr)
        self.assertFalse(self.cache_binary.exists())

    def test_incompatible_binary_metadata_is_rejected_before_use(self):
        cases = {
            "version": {"rex_version": "1.0.0"},
            "commit": {"commit": "0" * 40},
            "api_revision": {"api_revision": 30},
            "platform": {"platform": "linux_arm64"},
            "dirty": {"dirty": True},
        }
        for name, change in cases.items():
            with self.subTest(field=name):
                bad = {**VALID_REX_JSON, **change}
                result = self.provision(extra_env={"FAKE_REX_JSON": json.dumps(bad)})
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("does not match pinned release", result.stderr)
                self.assertFalse(self.cache_binary.exists())

    def test_recovery_task_runs_exact_test_with_paths(self):
        task_root = self.root / "repo with spaces"
        task = task_root / ".config/mise/tasks/rex/recovery-test"
        task.parent.mkdir(parents=True)
        shutil.copyfile(TASK, task)
        task.chmod(0o755)
        lib = task_root / ".config/mise/lib/rex-release.sh"
        lib.parent.mkdir(parents=True)
        rex_bin = self.root / "bin with spaces" / "rex"
        lib.write_text(f'rex_binary_path() {{ printf \'%s\\n\' "{rex_bin}"; }}\n', encoding="utf-8")
        log = self.root / "cargo.log"
        write_executable(
            self.bin / "cargo",
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "with open(os.environ['FAKE_CARGO_LOG'], 'a') as f:\n"
            "    f.write(json.dumps({'cwd': os.getcwd(), 'argv': sys.argv[1:], 'rex_test_bin': os.environ.get('REX_TEST_BIN')}) + '\\n')\n"
            "mode = os.environ.get('FAKE_CARGO_MODE', 'pass')\n"
            "if mode == 'pass':\n"
            "    print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s')\n"
            "elif mode == 'zero':\n"
            "    print('test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.00s')\n"
            "else:\n"
            "    print('test result: FAILED. 0 passed; 1 failed;')\n"
            "    sys.exit(101)\n",
        )
        env = {
            **self.env,
            "MISE_PROJECT_ROOT": str(task_root),
            "FAKE_CARGO_LOG": str(log),
            "FAKE_CARGO_MODE": "pass",
        }
        result = subprocess.run(["bash", str(task)], env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        call = json.loads(log.read_text().splitlines()[0])
        self.assertEqual(Path(call["cwd"]), task_root)
        self.assertEqual(call["rex_test_bin"], str(rex_bin))
        self.assertEqual(
            call["argv"],
            [
                "test",
                "--locked",
                "--manifest-path",
                "rsworkspace/Cargo.toml",
                "-p",
                "rex-nats",
                "--test",
                "wired_adapter",
                "real_rex_tests::isolated_rex_replays_keyed_creates_and_recovers_after_restart",
                "--",
                "--ignored",
                "--exact",
            ],
        )

    def test_recovery_task_fails_when_no_test_matches(self):
        task_root = self.root / "zero-match repo"
        task = task_root / ".config/mise/tasks/rex/recovery-test"
        task.parent.mkdir(parents=True)
        shutil.copyfile(TASK, task)
        task.chmod(0o755)
        lib = task_root / ".config/mise/lib/rex-release.sh"
        lib.parent.mkdir(parents=True)
        lib.write_text('rex_binary_path() { printf \'%s\\n\' "/tmp/rex"; }\n', encoding="utf-8")
        write_executable(
            self.bin / "cargo",
            "#!/usr/bin/env python3\n"
            "print('test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 0.00s')\n",
        )
        env = {**self.env, "MISE_PROJECT_ROOT": str(task_root)}
        result = subprocess.run(["bash", str(task)], env=env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("did not run", result.stderr)

    def test_recovery_task_propagates_test_failure(self):
        task_root = self.root / "failing repo"
        task = task_root / ".config/mise/tasks/rex/recovery-test"
        task.parent.mkdir(parents=True)
        shutil.copyfile(TASK, task)
        task.chmod(0o755)
        lib = task_root / ".config/mise/lib/rex-release.sh"
        lib.parent.mkdir(parents=True)
        lib.write_text('rex_binary_path() { printf \'%s\\n\' "/tmp/rex"; }\n', encoding="utf-8")
        write_executable(
            self.bin / "cargo",
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "print('test result: FAILED. 0 passed; 1 failed;')\n"
            "sys.exit(101)\n",
        )
        env = {**self.env, "MISE_PROJECT_ROOT": str(task_root)}
        result = subprocess.run(["bash", str(task)], env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 101)


if __name__ == "__main__":
    unittest.main()
