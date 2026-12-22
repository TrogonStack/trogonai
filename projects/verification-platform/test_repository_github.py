"""Existing projects can adopt the same pinned workflow without replacing inputs."""

from dataclasses import replace
from unittest.mock import patch

import repository_project as project
from test_repository_project import RepositoryCase


class GitHubWorkflowTests(RepositoryCase):
    def setUp(self):
        super().setUp()
        self.name = ".github/workflows/trogon-verify.yml"
        self.workflow = self.root / self.name

    def test_existing_project_matches_initializer_and_committed_rechecks_are_read_only(self):
        repo = self.example()
        self.state.rmdir()
        with self.assertRaisesRegex(ValueError, "Missing committed"):
            project.github_workflow(repo, check=True)
        self.assertFalse((self.root / ".github").exists())
        initial = self.config.read_bytes()
        other = self.home / "other"
        other.mkdir()
        project.initialize(other, "sample", "checks", "lean", github=True)
        created = project.github_workflow(repo)
        self.assertEqual(created["stage"], "github")
        self.assertEqual(created["files"], [self.name])
        self.assertEqual(created["commit"], repo.commit)
        self.assertEqual(created["revision"], project.git(project.TOOL, "rev-parse", "HEAD").decode().strip())
        self.assertEqual(self.workflow.read_bytes(), (other / self.name).read_bytes())
        self.assertIn(created["revision"].encode(), self.workflow.read_bytes())
        self.assertEqual(initial, self.config.read_bytes())
        with self.assertRaises(ValueError):
            project.github_workflow(repo, check=True)
        self.commit()
        current = self.load()
        before = self.workflow.stat()
        checked = project.github_workflow(current, check=True)
        self.assertEqual(checked["files"], [])
        self.assertEqual(checked["commit"], current.commit)
        self.assertEqual(checked, project.github_workflow(current))
        self.assertEqual(self.workflow.stat().st_mtime_ns, before.st_mtime_ns)
        self.assertFalse(self.git("status", "--porcelain"))
        self.assertFalse(self.state.exists())

    def test_reject_different_pin_and_other_workflow_changes_without_overwriting(self):
        repo = self.example()
        created = project.github_workflow(repo)
        workflow = self.workflow.read_bytes()
        for data in (workflow.replace(created["revision"].encode(), b"0" * 40), workflow + b"\n"):
            self.workflow.write_bytes(data)
            self.commit()
            current = self.load()
            for check in (True, False):
                with self.subTest(check=check), self.assertRaisesRegex(ValueError, "differs"):
                    project.github_workflow(current, check=check)
                self.assertEqual(data, self.workflow.read_bytes())

    def test_dirty_or_hidden_changes_are_not_accepted(self):
        repo = self.example()
        (self.root / "untracked").write_text("keep")
        with self.assertRaisesRegex(ValueError, "Commit or set aside"):
            project.github_workflow(repo)
        self.assertFalse(self.workflow.exists())
        (self.root / "untracked").unlink()
        project.github_workflow(repo)
        self.commit()
        current = self.load()
        self.git("update-index", "--assume-unchanged", self.name)
        self.workflow.write_bytes(b"local edits")
        for check in (True, False):
            with self.assertRaisesRegex(ValueError, "differs"):
                project.github_workflow(current, check=check)
        self.assertEqual(self.workflow.read_bytes(), b"local edits")

    def test_reject_linked_destinations_and_ancestors(self):
        self.example()
        outside = self.home / "outside"
        outside.mkdir()
        for path in (self.root / ".github", self.workflow.parent, self.workflow):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.symlink_to(outside)
            self.commit()
            for check in (True, False):
                with self.subTest(path=path, check=check), self.assertRaises(ValueError):
                    project.github_workflow(self.load(), check=check)
            self.assertTrue(path.is_symlink())
            self.assertFalse(list(outside.iterdir()))
            path.unlink()

    def test_reject_ignored_uncommitted_destinations(self):
        self.example()
        (self.root / ".gitignore").write_text(".github/\n")
        self.commit()
        self.workflow.parent.mkdir(parents=True)
        self.workflow.write_bytes(b"untracked edits")
        for check in (True, False):
            with self.assertRaises(ValueError):
                project.github_workflow(self.load(), check=check)
        self.assertEqual(self.workflow.read_bytes(), b"untracked edits")

    def test_reject_gitlink_parent_even_when_present_as_an_empty_folder(self):
        commit = self.example().commit
        (self.root / ".github").mkdir()
        self.git("update-index", "--add", "--cacheinfo", f"160000,{commit},.github")
        self.git("commit", "--quiet", "--no-gpg-sign", "-s", "-m", "test: nested Git checkout")
        repo = self.load()
        repo.clean()
        for check in (True, False):
            with self.assertRaisesRegex(ValueError, "submodules"):
                project.github_workflow(repo, check=check)
        self.assertFalse(self.workflow.parent.exists())

    def test_reject_committed_workflow_directory(self):
        self.example()
        self.workflow.mkdir(parents=True)
        (self.workflow / "keep").write_bytes(b"keep")
        self.commit()
        for check in (True, False):
            with self.assertRaises(ValueError):
                project.github_workflow(self.load(), check=check)
        self.assertEqual((self.workflow / "keep").read_bytes(), b"keep")

    def test_reject_empty_hydro_and_scheduler_before_workflow_generation(self):
        project.initialize(self.root, "sample", "checks", ["lean", "hydro"])
        self.commit()
        repo = self.load()
        with patch.object(project, "_github_template", side_effect=AssertionError("read template")):
            for unsupported, reason in (
                (repo, "local only"),
                (replace(repo, checks=[]), "at least one"),
                (replace(repo, profile="scheduler"), "checks profile"),
            ):
                for check in (True, False):
                    with self.subTest(reason=reason, check=check), self.assertRaisesRegex(ValueError, reason):
                        project.github_workflow(unsupported, check=check)
        self.assertFalse((self.root / ".github").exists())
