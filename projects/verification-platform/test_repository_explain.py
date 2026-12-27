"""Retained submissions and authoring checks have distinct offline views."""

from contextlib import redirect_stdout
from io import StringIO
from unittest.mock import patch

import repository_checks as checks
import repository_cli
import repository_explain
import repository_impact
from repository_project import private
from test_repository_project import RepositoryCase


class EvidenceTests(RepositoryCase):
    def setUp(self):
        super().setUp()
        self.repo = self.example()
        spec = self.repo.checks[0]
        self.observed = {
            "toolchain": checks.ev.TOOLCHAIN,
            "refuted": spec["theorems"][0],
        }
        self.runner = self.enterContext(
            patch.object(checks, "_lean", return_value=(spec["theorems"], [spec["control"]], self.observed))
        )

    def test_check_has_scope_and_reproduction_even_after_workspace_edits(self):
        with self.assertRaisesRegex(ValueError, "No retained check"):
            repository_explain.explain(self.repo, None, False)
        self.assertFalse(self.repo.session.exists())
        report = repository_impact.check(self.repo, None)
        (self.root / "verification/Removal.lean").write_text("dirty")
        output = repository_explain.explain(self.repo, "removal", False)
        self.assertEqual(output["stage"], "evidence")
        self.assertEqual(output["source"], "check")
        self.assertEqual(output["commit"], self.repo.commit)
        (fact,) = output["observations"]
        self.assertIn("Only the named theorems in the checked Lean model.", fact["scope"])
        self.assertEqual(fact["observation"], self.observed)
        self.assertEqual(fact["digest"], report["checks"][0]["digest"])
        self.assertTrue((self.state.parent / fact["artifact"]).is_file())
        text = StringIO()
        with redirect_stdout(text):
            repository_cli.show(output, False)
        for item in [
            fact["scope"],
            fact["result"],
            fact["control_result"],
            fact["digest"],
            "trogon verify check --only removal",
            self.repo.commit,
        ]:
            self.assertIn(item, text.getvalue())
        self.assertNotIn(str(self.root), text.getvalue())
        self.assertNotIn("published", text.getvalue())
        with self.assertRaisesRegex(ValueError, "No retained submit"):
            repository_explain.explain(self.repo, "removal", True)
        self.runner.assert_called_once()

    def test_submission_is_revalidated_and_never_falls_back_to_a_check(self):
        repository_impact.check(self.repo, None)
        folder = private(private(self.repo.session) / "submission")
        report = self.repo.collect(folder)
        self.runner.reset_mock()
        output = repository_explain.explain(self.repo, None, True)
        self.assertEqual(output["source"], "submit")
        self.assertIn("Only the named theorems in the checked Lean model.", output["observations"][0]["scope"])
        self.assertIn("/submission/", output["observations"][0]["artifact"])
        (folder / "evidence" / report["checks"][0]["digest"]).write_bytes(b"{}")
        with self.assertRaisesRegex(ValueError, "changed"):
            repository_explain.explain(self.repo, "removal", True)
        with self.assertRaisesRegex(ValueError, "existing"):
            repository_explain.explain(self.repo, "unknown", False)
        self.runner.assert_not_called()
