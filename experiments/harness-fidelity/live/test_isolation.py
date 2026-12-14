"""Exercise the reference boundary without running an upstream agent."""

import io
import shutil
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import collect
import observe


class ReferenceIsolation(unittest.TestCase):
    def test_no_mount_and_only_verified_inputs_cross_stdin(self):
        case = "fh.bash.schema"
        fixture = Path("cases/fixtures") / case
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            for directory in ("live", "recorder"):
                (base / directory).mkdir()
                for module in (observe.BASE / directory).glob("*.py"):
                    shutil.copyfile(module, base / directory / module.name)
            shutil.copytree(observe.BASE / fixture, base / fixture)
            marker = b"synthetic-cache-marker"
            for name in (
                "live/__pycache__/module.pyc",
                ".ruff_cache/index",
                "cases/inventory.json",
                "cases/fixtures/pi.bash.schema/run.json",
                "live/unrelated.py",
            ):
                path = base / name
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_bytes(marker)
            with (
                patch.object(collect, "BASE", base),
                patch("collect.subprocess.run") as launch,
            ):
                launch.return_value.stdout = b"{}"
                collect.docker_reference(case, "fixture")
                command = launch.call_args.args[0]
                self.assertNotIn("--mount", command)
                self.assertNotIn(str(base), " ".join(command))
                self.assertIn("--network=none", command)
                self.assertIn("--read-only", command)
                bundle = launch.call_args.kwargs["input"]
                with zipfile.ZipFile(io.BytesIO(bundle)) as archive:
                    self.assertIn(str(fixture / "run.json"), archive.namelist())
                    for name in archive.namelist():
                        self.assertNotIn(marker, archive.read(name))
                (base / fixture / "tree/workspace/untracked").write_bytes(marker)
                with self.assertRaises(ValueError):
                    collect.docker_reference(case, "fixture")
                launch.assert_called_once()

    def test_runner_and_script_disappear_before_executing_the_agent(self):
        case = "fh.bash.schema"
        stage = tempfile.TemporaryDirectory()
        with stage as directory:
            root = Path(directory).resolve()
            with zipfile.ZipFile(io.BytesIO(collect.reference_bundle(case))) as bundle:
                bundle.extractall(root)

            def inspect(cmd, cwd, env, limit):
                self.assertFalse(root.exists())
                self.assertTrue(cwd.is_dir())
                self.assertTrue(Path(env["HOME"]).is_dir())
                return 0, b"", b"", False

            with (
                patch.object(observe, "BASE", root),
                patch("observe.require_reference_container"),
                patch("observe.execute", side_effect=inspect) as execute,
            ):
                observe.run(case, staging=stage)
                execute.assert_called_once()
