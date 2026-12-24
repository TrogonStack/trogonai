"""Exercise receipt inputs and final publication through the verifier entry point."""
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

import verify
from extract import compiler_env


class IdentityTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.repo = self.root / "repo"
        self.workspace = self.repo / "rsworkspace"
        self.here = self.repo / "projects/scheduler-journal-proof"
        self.output = self.here / ".evidence"
        self.home = self.root / "home"
        self.tools = self.root / "tools"
        for directory in (self.workspace, self.output, self.home, self.tools):
            directory.mkdir(parents=True, exist_ok=True)
        (self.workspace / "source.rs").write_text("pub fn source() {}\n")
        for tool in ("charon", "charon-driver", "rustc", "cargo"):
            (self.tools / tool).write_text("tool " + tool)
        self.environment = {}
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        for name, value in {"REPO": self.repo, "HERE": self.here, "SHARED": self.repo / "shared",
                            "WORKSPACE": self.workspace, "OUTPUT": self.output}.items():
            self.stack.enter_context(patch.object(verify, name, value))
        self.stack.enter_context(patch("verify.compiler_env", side_effect=lambda: dict(self.environment)))
        self.stack.enter_context(patch("verify.shutil.which", return_value=None))
        self.stack.enter_context(patch("verify.subprocess.check_output", side_effect=self.query))
        self.stack.enter_context(patch("verify.Path.home", return_value=self.home))

    def query(self, arguments, **_):
        if arguments[:3] == ["git", "ls-files", "-z"]:
            return b"rsworkspace/source.rs\0"
        if arguments[:2] == ["rustup", "which"]:
            return str(self.tools / arguments[-1])
        if arguments[-1] == "-Vv":
            return "pinned rustc"
        if arguments == ["lean", "--version"]:
            return "pinned lean"
        self.fail("Unexpected verifier identity query")

    def identity(self, workspace=None):
        return verify.inputs(self.tools, workspace or self.workspace)

    def write_config(self, directory, name="config.toml", text='[build]\nrustflags = ["--cfg", "proof_fixture"]\n'):
        path = directory / ".cargo" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def test_every_fixed_snapshot_and_external_ancestor_config_changes_identity(self):
        for directory in (self.output, self.here, self.here.parent, self.repo, self.root):
            for name in ("config", "config.toml"):
                with self.subTest(directory=directory.name, name=name):
                    before = self.identity()
                    config = self.write_config(directory, name)
                    after = self.identity()
                    self.assertNotEqual(before, after)
                    config.write_text("[build]\njobs = 3\n")
                    self.assertNotEqual(after, self.identity())
                    config.unlink()
                    self.assertEqual(before, self.identity())

    def test_source_and_snapshot_configs_have_the_same_logical_identity(self):
        self.write_config(self.workspace)
        self.write_config(self.repo)
        snapshot = self.output / "snapshot" / "rsworkspace"
        shutil.copytree(self.workspace, snapshot)
        self.assertEqual(self.identity(), self.identity(snapshot))
        self.write_config(snapshot, text='[build]\nrustflags = ["--cfg", "changed"]\n')
        self.assertNotEqual(self.identity(), self.identity(snapshot))

    def test_unplanned_snapshot_parent_configuration_is_rejected(self):
        snapshot = self.output / "snapshot" / "rsworkspace"
        shutil.copytree(self.workspace, snapshot)
        self.write_config(snapshot.parent)
        with self.assertRaisesRegex(ValueError, "snapshot.*Cargo configuration"):
            self.identity(snapshot)

    def test_default_and_explicit_cargo_home_configuration_are_fingerprinted(self):
        for explicit in (False, True):
            with self.subTest(explicit=explicit):
                home = self.root / ("explicit-cargo-home" if explicit else "home/.cargo")
                if explicit:
                    self.environment["CARGO_HOME"] = str(home)
                before = self.identity()
                home.mkdir(parents=True, exist_ok=True)
                for name in ("config", "config.toml"):
                    config = home / name
                    config.write_text('[build]\nrustflags = ["--cfg", "home_fixture"]\n')
                    self.assertNotEqual(before, self.identity())
                    config.unlink()
                self.assertEqual(before, self.identity())
                self.environment.clear()

    def test_config_symlink_retargeting_changes_identity_even_for_equal_contents(self):
        first = self.root / "first.toml"
        second = self.root / "second.toml"
        first.write_text("[build]\njobs = 4\n")
        second.write_text(first.read_text())
        config = self.repo / ".cargo/config.toml"
        config.parent.mkdir()
        config.symlink_to(first)
        before = self.identity()
        config.unlink()
        config.symlink_to(second)
        self.assertNotEqual(before, self.identity())
        self.assertNotIn(str(self.root), json.dumps(self.identity()))

    def test_ancestor_configuration_directory_symlink_retarget_is_fingerprinted(self):
        first = self.root / "first-configuration"
        second = self.root / "second-configuration"
        for directory in (first, second):
            directory.mkdir()
            (directory / "config.toml").write_text("[build]\njobs = 4\n")
        link = self.repo / ".cargo"
        link.symlink_to(first, target_is_directory=True)
        before = self.identity()
        link.unlink()
        link.symlink_to(second, target_is_directory=True)
        self.assertNotEqual(before, self.identity())

    def test_chained_configuration_symlink_retarget_is_fingerprinted(self):
        first = self.root / "first-configuration.toml"
        second = self.root / "second-configuration.toml"
        first.write_text("[build]\njobs = 4\n")
        second.write_text(first.read_text())
        intermediate = self.root / "current-configuration.toml"
        intermediate.symlink_to(first)
        config = self.repo / ".cargo/config.toml"
        config.parent.mkdir()
        config.symlink_to(intermediate)
        before = self.identity()
        intermediate.unlink()
        intermediate.symlink_to(second)
        self.assertNotEqual(before, self.identity())

    def test_legacy_config_wins_and_active_includes_fail_closed(self):
        active = self.write_config(self.repo, "config", "[build]\njobs = 4\n")
        self.write_config(self.repo, "config.toml", 'include = ["extra.toml"]\n')
        self.identity()
        active.unlink()
        with self.assertRaisesRegex(ValueError, "Cargo configuration.*include"):
            self.identity()

    def test_relative_cargo_home_is_rejected(self):
        self.environment["CARGO_HOME"] = "relative-cargo-home"
        with self.assertRaisesRegex(ValueError, "relative Cargo home"):
            self.identity()

    def test_cargo_home_directory_symlink_retarget_is_fingerprinted(self):
        first = self.root / "first-home"
        second = self.root / "second-home"
        for directory in (first, second):
            directory.mkdir()
            (directory / "config.toml").write_text("[build]\njobs = 4\n")
        home = self.root / "cargo-home-link"
        home.symlink_to(first, target_is_directory=True)
        self.environment["CARGO_HOME"] = str(home)
        before = self.identity()
        home.unlink()
        home.symlink_to(second, target_is_directory=True)
        self.assertNotEqual(before, self.identity())

    def test_active_external_home_include_is_rejected(self):
        home = self.home / ".cargo"
        home.mkdir()
        (home / "config.toml").write_text('include = ["outside.toml"]\n')
        with self.assertRaisesRegex(ValueError, "Cargo configuration.*include"):
            self.identity()

    def test_build_rustflags_change_identity(self):
        before = self.identity()
        self.environment["CARGO_BUILD_RUSTFLAGS"] = "-C overflow-checks=off"
        self.assertNotEqual(before, self.identity())

    def test_cargo_profile_overrides_change_identity_and_removal_restores_it(self):
        for name, value, changed in (("CARGO_PROFILE_DEV_OVERFLOW_CHECKS", "false", "true"),
                                     ("CARGO_PROFILE_RELEASE_PANIC", "abort", "unwind"),
                                     ("CARGO_PROFILE_PROOF_OPT_LEVEL", "3", "2")):
            with self.subTest(name=name):
                before = self.identity()
                self.environment[name] = value
                after = self.identity()
                self.assertNotEqual(before, after)
                self.environment[name] = changed
                self.assertNotEqual(after, self.identity())
                del self.environment[name]
                self.assertEqual(before, self.identity())

    def test_forced_debug_profile_uses_its_effective_value(self):
        with patch.dict(os.environ, {"CARGO_PROFILE_DEV_DEBUG": "1"}, clear=True), \
             patch("extract.sys.platform", "linux"):
            self.environment = compiler_env()
            before = self.identity()
            os.environ["CARGO_PROFILE_DEV_DEBUG"] = "2"
            self.environment = compiler_env()
            self.assertEqual(before, self.identity())
        self.assertIn("CARGO_PROFILE_DEV_DEBUG", before["compiler_environment_sha256"])


class PublicationTests(unittest.TestCase):
    def run_publication(self, failure):
        with tempfile.TemporaryDirectory() as temporary, ExitStack() as stack:
            root = Path(temporary)
            output = root / "output"
            scratch = root / "scratch"
            scratch.mkdir()
            source = root / "source"
            source.mkdir()
            (source / "Properties.lean").write_text("theorem fixture : True := by trivial\n")
            (source / "RecoveryProperties.lean").write_text("theorem recoveryFixture : True := by trivial\n")
            receipt = output / "result.json"
            initial = {"source": "original"}
            current = dict(initial)
            copied = False

            @contextmanager
            def directory():
                yield scratch

            def identity(*_):
                if copied and failure == "identity-error":
                    raise ValueError("input collection failed")
                return dict(current)

            original_copy = shutil.copyfile
            def copy(src, dst, **kwargs):
                nonlocal copied
                result = original_copy(src, dst, **kwargs)
                if Path(dst).parent == output:
                    copied = True
                    if failure == "changed":
                        current["source"] = "changed during publication"
                return result

            def generate(*_):
                (scratch / "Source.lean").write_text("generated fixture\n")

            def validate(identity):
                if failure == "validate-error":
                    raise ValueError("invalid generated evidence")
                if identity != json.loads(receipt.read_text())["inputs"]:
                    raise ValueError("Stale journal proof inputs")

            replacements = {"HERE": source, "OUTPUT": output, "RECEIPT": receipt, "GENERATED": ["Source.lean"],
                            "verification_directory": directory, "inputs": identity, "prepare": lambda *_: None,
                            "extract": lambda *_: None, "extract_mir": lambda *_: None, "generate": generate,
                            "check_properties": lambda *_: None, "prove": lambda *_: {}, "checker_controls": lambda *_: None,
                            "controls": lambda *_: {}, "contract_inventory": lambda *_: {},
                            "result": lambda identity, *_: {"inputs": identity}, "validate": validate}
            for name, value in replacements.items():
                stack.enter_context(patch.object(verify, name, value))
            stack.enter_context(patch("verify.extract_recovery_mir"))
            stack.enter_context(patch("verify.setup.check", return_value=root / "tools"))
            stack.enter_context(patch("verify.subprocess.check_output", return_value="revision"))
            stack.enter_context(patch("verify.subprocess.run"))
            stack.enter_context(patch("verify.shutil.copyfile", side_effect=copy))
            stack.enter_context(patch("verify.sys.argv", ["verify.py"]))
            if failure is None:
                verify.main()
                self.assertTrue(receipt.is_file())
            else:
                with self.assertRaises(ValueError):
                    verify.main()
                self.assertFalse(receipt.exists(), "failed publication left a completed proof receipt")

    def test_unchanged_publication_retains_completed_receipt(self):
        self.run_publication(None)

    def test_readonly_check_failure_keeps_previous_receipt(self):
        with tempfile.TemporaryDirectory() as temporary:
            receipt = Path(temporary) / "result.json"
            receipt.write_text("previous receipt\n")
            with patch("verify.RECEIPT", receipt), patch("verify.sys.argv", ["verify.py", "--check"]), \
                 patch("verify.setup.check"), patch("verify.inputs", return_value={}), \
                 patch("verify.validate", side_effect=ValueError("stale evidence")):
                with self.assertRaisesRegex(ValueError, "stale evidence"):
                    verify.main()
            self.assertEqual(receipt.read_text(), "previous receipt\n")

    def test_source_edit_during_publication_is_rejected_and_clears_receipt(self):
        self.run_publication("changed")

    def test_identity_collection_failure_clears_receipt(self):
        self.run_publication("identity-error")

    def test_final_validation_failure_clears_receipt(self):
        self.run_publication("validate-error")


class MapperRejectionTests(unittest.TestCase):
    def test_changed_mapper_is_accepted_only_as_the_expected_projection_rejection(self):
        with patch("verify.generate", side_effect=ValueError("Encoded event mapper field flow differs from encodeEvent")):
            outcome = verify.rejection(Path("compiled-mapper-control"), "serializedMapperDropsPayload")
        self.assertEqual(outcome["stage"], "projection")

    def test_unrelated_mapper_projection_errors_are_not_a_successful_control(self):
        with patch("verify.generate", side_effect=ValueError("unrelated source error")):
            with self.assertRaisesRegex(ValueError, "unrelated source error"):
                verify.rejection(Path("compiled-mapper-control"), "serializedMapperDropsPayload")


if __name__ == "__main__":
    unittest.main()
