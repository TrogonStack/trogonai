"""Fast checks for Git inputs, private state and admission constraints."""

import json
import os
import socket
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import repository_cli as cli
import repository_project as project
import repository_service as service


class RepositoryCase(unittest.TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.root = self.home / "checkout"
        self.root.mkdir()
        self.git("init", "--quiet")
        self.state = project.private(project.locate(self.root)[1])
        self.config = self.root / project.CONFIG

    def git(self, *args):
        return subprocess.run(
            [
                "git",
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture",
                "-c",
                "core.hooksPath=/dev/null",
                *args,
            ],
            cwd=self.root,
            capture_output=True,
            check=True,
        ).stdout

    def load(self):
        return project.Project.load(self.root, self.state)

    def commit(self):
        self.git("add", ".")
        self.git("commit", "--quiet", "--no-gpg-sign", "-s", "-m", "test: verify repository inputs")

    def example(self):
        project.initialize(self.root, "sample", "checks", True)
        self.commit()
        return self.load()


class ProjectTests(RepositoryCase):
    def init_cli(self, *flags):
        with patch("sys.argv", ["trogon", str(self.root), "verify", "init", *flags]):
            return cli.dispatch(cli.parse())

    def test_combines_examples_as_distinct_checks_in_requested_order(self):
        result = self.init_cli("--example", "tlc", "--example", "--example", "hydro")
        self.commit()
        checks = self.load().checks
        self.assertEqual([spec["method"] for spec in checks], ["tlc", "lean", "hydro"])
        self.assertEqual([spec["id"] for spec in checks], ["journal", "removal", "scheduler-interleavings"])
        for spec in checks:
            self.assertIn(f"verify reproduce --example {spec['method']}", result["next"])
        self.assertCountEqual(result["files"], self.git("ls-files").decode().splitlines())

    def test_rejects_duplicate_examples_and_local_only_ci_before_writing(self):
        for flags, reason in (
            (["--example", "--example", "lean"], "Duplicate"),
            (["--example", "tlc", "--example", "tlc"], "Duplicate"),
            (["--example", "hydro", "--example", "lean", "--github"], "local only"),
            (["--example", "--example", "tlc", "--profile", "scheduler"], "checks profile"),
        ):
            with self.subTest(flags=flags), self.assertRaisesRegex(ValueError, reason):
                self.init_cli(*flags)
            self.assertEqual(list(self.root.iterdir()), [self.root / ".git"])
        self.init_cli("--example", "--example", "tlc", "--github")
        self.assertTrue((self.root / ".github/workflows/trogon-verify.yml").is_file())
        self.assertEqual(len(json.loads(self.config.read_bytes())["checks"]), 2)

    def test_late_conflict_protects_the_whole_batch(self):
        for name in ("tlc/RetryGuard.tla", "tlc"):
            conflict = self.root / "verification" / name
            conflict.parent.mkdir(parents=True, exist_ok=True)
            conflict.write_text("keep")
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "replace"):
                self.init_cli("--example", "lean", "--example", "tlc", "--github")
            self.assertFalse(self.config.exists())
            self.assertFalse((self.root / ".github").exists())
            self.assertFalse((self.root / "verification/Removal.lean").exists())
            self.assertEqual(conflict.read_text(), "keep")
            conflict.unlink()
            conflict.parent.rmdir()

    def test_finds_root_and_pins_tool_checkout_in_opt_in_action(self):
        project.initialize(self.root, "sample", "checks", True, github=True)
        self.assertEqual(project.locate(self.root / "verification"), (self.root, self.state))
        action = (self.root / ".github/workflows/trogon-verify.yml").read_bytes()
        self.assertIn(project.git(project.TOOL, "rev-parse", "HEAD").strip(), action)
        self.assertIn(b"contents: read", action)
        self.assertNotIn(b"pull_request_target", action)
        self.assertNotIn(b"submit", action)
        with self.assertRaisesRegex(ValueError, "already"):
            project.initialize(self.root, "sample", "checks", True)

    def test_hydro_is_local_only_and_preserves_the_locked_consumer(self):
        with self.assertRaisesRegex(ValueError, "local only"):
            project.initialize(self.root, "sample", "checks", "hydro", github=True)
        self.assertFalse(self.config.exists())
        self.assertFalse((self.root / ".github").exists())
        project.initialize(self.root, "sample", "checks", "hydro")
        self.commit()
        (spec,) = self.load().checks
        self.assertEqual(spec["id"], "scheduler-interleavings")
        self.assertEqual(spec["method"], "hydro")
        self.assertIn(b"hydro_lang", self.git("show", "HEAD:verification/hydro/Cargo.lock"))

    def test_init_tlc_protects_an_existing_model_before_writing_any_files(self):
        module = self.root / "verification/tlc/RetryGuard.tla"
        module.parent.mkdir(parents=True)
        module.write_text("existing")
        with self.assertRaisesRegex(ValueError, "replace"):
            project.initialize(self.root, "sample", "checks", "tlc", github=True)
        self.assertEqual(module.read_text(), "existing")
        self.assertFalse((self.root / ".github/workflows/trogon-verify.yml").exists())
        self.assertFalse(self.config.exists())
        self.assertEqual(list(module.parent.iterdir()), [module])

    def test_init_tlc_uses_the_committed_module_and_both_controls(self):
        project.initialize(self.root, "sample", "checks", "tlc")
        self.commit()
        (spec,) = self.load().checks
        self.assertEqual(spec["method"], "tlc")
        self.assertEqual(spec["violation"], "AtMostOnce")
        self.assertTrue((self.root / "verification/tlc/RetryGuard.tla").is_file())
        for key in ("file", "control"):
            self.assertTrue((self.root / spec[key]).is_file())

    def test_init_wont_overwrite_or_follow_links(self):
        (self.root / "verification").symlink_to(self.home)
        with self.assertRaisesRegex(ValueError, "replace"):
            project.initialize(self.root, "sample", "checks", True)
        self.assertFalse(self.config.exists())
        self.assertFalse((self.home / "Removal.lean").exists())
        for slug in ("rehearsal", "rehearsal-abc", "signed-test", "foo.bar", "bad/name", "A", "a" * 45):
            with self.subTest(slug=slug), self.assertRaises(ValueError):
                project.validate_project(slug)

    def test_snapshot_uses_committed_blobs_and_skips_links_and_untracked_inputs(self):
        (self.root / "link").symlink_to(self.home)
        repo = self.example()
        repo.clean()
        (self.root / "verification/Removal.lean").write_text("dirty")
        (self.root / "untracked").write_text("untracked")
        with self.assertRaisesRegex(ValueError, "Commit"):
            repo.clean()
        output = self.home / "snapshot"
        output.mkdir()
        repo.snapshot(output)
        self.assertFalse((output / "link").is_symlink())
        self.assertFalse((output / "untracked").exists())
        self.assertEqual(
            (output / "verification/Removal.lean").read_bytes(),
            self.git("show", "HEAD:verification/Removal.lean"),
        )

    def test_reject_dirty_manifest_duplicate_keys_and_foreign_scheduler(self):
        self.example()
        self.config.write_text('{"version":1,"version":2}')
        with self.assertRaisesRegex(ValueError, "Commit"):
            self.load()
        self.commit()
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            self.load()
        self.config.write_text('{"version":1,"project":"sample","profile":"scheduler"}')
        self.commit()
        with self.assertRaisesRegex(ValueError, "trusted TrogonAI"):
            self.load()

    def test_output_metadata_must_match_commit_and_evidence(self):
        repo = self.example()
        folder = project.private(project.private(repo.session) / "submission")
        spec = repo.checks[0]
        packet = project.encode(
            {
                "schema": 1,
                "check": spec,
                "inputs": {spec["file"]: "a" * 64, spec["control"]: "b" * 64},
                "tools": {
                    "adapter": "c" * 64,
                    "inventory": "d" * 64,
                    "runner": "e" * 64,
                    "toolchain": "github:leanprover/lean4@4.35.0-rc4",
                },
                "observation": {
                    "toolchain": "github:leanprover/lean4@4.35.0-rc4",
                    "refuted": spec["theorems"][0],
                },
            }
        )
        key = project.digest(packet)
        (project.private(folder / "evidence") / key).write_bytes(packet)
        row = {
            "id": spec["id"],
            "method": "lean",
            "objective": spec["objective"],
            "digest": key,
            "inventory": spec["theorems"],
            "controls": [spec["control"]],
        }
        report = {
            "schema": 1,
            "config": repo.config,
            "commit": repo.commit,
            "tree": repo.tree,
            "checks": [row],
        }
        report_file = folder / "report.json"
        report_file.write_bytes(project.encode(report))
        self.assertEqual(repo.report(), report)
        for field, replacement in (
            ("method", "tlc"),
            ("objective", "unrelated"),
            ("controls", []),
            ("inventory", ["other"]),
        ):
            with self.subTest(field=field):
                modified = dict(report, checks=[{**row, field: replacement}])
                report_file.write_bytes(project.encode(modified))
                with self.assertRaises(ValueError):
                    repo.report()

    def test_a_build_without_the_repository_feature_cannot_pin_a_submission(self):
        repo = self.example()
        args = SimpleNamespace(action="submit", port=None, repo=self.root, reviewer=None, trust=None)
        unsupported = self.home / "unavailable"
        unsupported.write_text("#!/bin/sh\nexit 2\n")
        unsupported.chmod(0o700)
        with (
            patch.object(service, "check_service"),
            patch.object(cli.dashboard, "CLI", unsupported),
            patch.object(project.Project, "collect") as collect,
            self.assertRaisesRegex(
                ValueError, "cargo build --locked -p trogon-verification --features scheduler-target"
            ),
        ):
            cli.dispatch(args)
        self.assertFalse(repo.session.exists())
        collect.assert_not_called()

    def test_manifest_requires_dashboard_work_support_before_pinning_a_submission(self):
        project.initialize(self.root, "sample", "checks", "lean", requirements=True)
        self.commit()
        repo = self.load()
        args = SimpleNamespace(action="submit", port=None, repo=self.root, reviewer=None, trust=None)
        older = self.home / "older"
        older.write_text("#!/bin/sh\nexit 0\n")
        older.chmod(0o700)
        with (
            patch.object(service, "check_service"),
            patch.object(cli.dashboard, "CLI", older),
            patch.object(project.Project, "collect") as collect,
            self.assertRaisesRegex(ValueError, "scheduler-target"),
        ):
            cli.dispatch(args)
        collect.assert_not_called()
        self.assertFalse(repo.session.exists())

    def test_busy_port_never_pins_first_submission(self):
        repo = self.example()
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            args = SimpleNamespace(action="submit", port=listener.getsockname()[1], repo=self.root)
            with self.assertRaisesRegex(ValueError, "in use"):
                cli.dispatch(args)
        self.assertFalse(repo.session.exists())

    def test_no_signers_or_nats_settings_reach_producers(self):
        with patch.dict(os.environ, {"NATS_URL": "unused", "SSH_AUTH_SOCK": "unused"}):
            env = service.environment()
        self.assertNotIn("NATS_URL", env)
        self.assertNotIn("SSH_AUTH_SOCK", env)

    def test_malformed_enrollment_cannot_pin_trust(self):
        repo = self.example()
        with self.assertRaisesRegex(ValueError, "outside"):
            cli.trust_inputs(repo, repo.root)
        (self.home / "reviewer.pub").write_bytes(b"ssh-ed25519 invalid")
        with self.assertRaisesRegex(ValueError, "Invalid Ed25519"):
            cli.trust_inputs(repo, self.home)

    def test_interrupted_implementation_does_not_advise_replaying_an_unknown_launch(self):
        repo = SimpleNamespace(profile="scheduler", session=self.home)
        self.assertIn("resume", service.stopped_message(repo))
        products = self.home / "products"
        products.mkdir()
        (products / "launch.json").touch()
        self.assertIn("no candidate", service.stopped_message(repo))
        (products / "candidate.rs").touch()
        (self.home / "candidate").mkdir()
        self.assertIn("no source proof", service.stopped_message(repo))
        (self.home / "source.receipt").touch()
        self.assertIn("resume", service.stopped_message(repo))

    def test_active_revision_and_reviewer_are_pinned(self):
        repo = self.example()
        project.private(repo.session)
        (repo.session / "settings.json").write_text(json.dumps({"reviewer": "alice"}))
        args = SimpleNamespace(reviewer="bob", trust=None)
        with (
            patch.object(cli.dashboard, "CLI", self.config),
            self.assertRaisesRegex(ValueError, "different reviewer"),
        ):
            cli.prepare(repo, args)
        with (
            patch.object(service, "active", return_value={"commit": "other"}),
            self.assertRaisesRegex(ValueError, "stop"),
        ):
            service.check_service(repo, 9152)


if __name__ == "__main__":
    unittest.main()
