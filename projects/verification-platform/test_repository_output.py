"""Release receipts must be exported to a new file."""

import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

import repository_cli as cli
from test_repository_project import RepositoryCase


class ReleaseCheckoutTests(RepositoryCase):
    def test_dirty_checkout_refuses_release_before_calling_service_or_writing_receipts(self):
        repo = self.example()
        repo.session.mkdir()
        (self.root / "verification/Removal.lean").write_text("dirty")
        output = self.root / "receipt.json"
        with (
            patch.object(sys, "argv", ["trogon", str(self.root), "verify", "release", "--output", output.name]),
            patch.object(cli, "inspect_inputs", return_value={"trusted": True}),
            patch.object(cli.service, "active", return_value={"trusted": True, "port": 9152}),
            patch.object(cli.service, "client") as client,
        ):
            client.return_value.release.return_value = {"stage": "complete"}
            with self.assertRaisesRegex(ValueError, "Commit or set aside changes"):
                cli.dispatch(cli.parse())
            client.return_value.release.assert_not_called()
        self.assertFalse((repo.session / "release.json").exists())
        self.assertFalse(output.exists())


class ReleaseOutputTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.session = self.root / "session"
        self.session.mkdir()

    def release(self, name):
        repo = Mock(session=self.session, project="sample", commit="a" * 40)
        with (
            patch.object(sys, "argv", ["trogon", str(self.root), "verify", "release", "--output", name]),
            patch.object(cli, "locate", return_value=(self.root, self.root / "state")),
            patch.object(cli.Project, "load", return_value=repo),
            patch.object(cli, "inspect_inputs", return_value={"trusted": True}),
            patch.object(cli.service, "active", return_value={"trusted": True, "port": 9152}),
            patch.object(cli.service, "client") as client,
        ):
            client.return_value.release.return_value = {"stage": "complete"}
            cli.dispatch(cli.parse())

    def test_new_output_matches_the_retained_receipt(self):
        self.release("receipt.json")
        output = self.root / "receipt.json"
        self.assertEqual(output.read_bytes(), b'{"stage":"complete"}\n')
        self.assertEqual(output.read_bytes(), (self.session / "release.json").read_bytes())

    def test_refuses_existing_files_directories_and_links_even_when_dangling(self):
        existing = self.root / "existing"
        existing.write_bytes(b"original")
        (self.root / "directory").mkdir()
        (self.root / "link").symlink_to(existing)
        (self.root / "dangling").symlink_to(self.root / "missing")
        for name in ("existing", "directory", "link", "dangling"):
            with self.subTest(name=name):
                with self.assertRaises(FileExistsError) as error:
                    self.release(name)
                self.assertEqual(error.exception.filename, str(self.root / name))
        self.assertEqual(existing.read_bytes(), b"original")
        self.assertTrue((self.root / "directory").is_dir())
        self.assertEqual((self.root / "link").readlink(), existing)
        self.assertEqual((self.root / "dangling").readlink(), self.root / "missing")
        self.assertFalse((self.root / "missing").exists())
