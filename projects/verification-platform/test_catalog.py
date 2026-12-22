import json
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

import catalog


class CatalogTests(unittest.TestCase):
    def setUp(self):
        self.rows = json.loads(catalog.CATALOG.read_text())
        self.by_id = {row["id"]: row for row in self.rows}

    def cli(self, *args, success=True):
        result = subprocess.run(
            [sys.executable, "-B", catalog.__file__, *args],
            cwd=catalog.CATALOG.parent,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result.stdout if success else result.stderr

    def reject(self, reason):
        with TemporaryDirectory() as directory:
            manifest = Path(directory) / "catalog.json"
            manifest.write_text(json.dumps(self.rows))
            with self.assertRaisesRegex(ValueError, reason):
                catalog.load_catalog(manifest)

    def test_catalog_paths_resolve_from_project_directory(self):
        self.assertIn("No verification commands ran", self.cli("check"))
        self.assertIn("invalid choice", self.cli("show", "unknown", success=False))

    def test_filters_keep_mixed_suites_and_distinct_lean_scopes(self):
        def matching(tool):
            rows = json.loads(self.cli("list", "--json", "--tool", tool))
            return {row["id"] for row in rows}

        shared = {"scheduler-journal", "decider-store"}
        self.assertEqual(matching("tla"), shared | {"tla-check", "durable-nats-tlc"})
        self.assertEqual(
            matching("lean"),
            shared | {"scheduler-proof", "journal-source-proof", "durable-nats-lean"},
        )
        self.assertEqual(matching("hydro"), {"hydro", "proof-orders"})
        entries = catalog.load_catalog()
        self.assertEqual(entries["durable-nats-lean"]["scopes"], ["lean-model"])
        self.assertEqual(entries["scheduler-proof"]["scopes"], ["lean-source"])

    def test_journal_counterexample_is_expected(self):
        view = json.loads(self.cli("show", "tla-check", "--json"))
        self.assertIn("violate AtMostOnce", view["controls"])
        self.assertEqual(
            view["command"],
            "mise run --skip-tools tla:check tlaworkspace/decider-journal/Guarded.cfg "
            "tlaworkspace/decider-journal/RefreshGuard.cfg",
        )
        self.by_id["tla-check"]["sources"].remove(
            "tlaworkspace/decider-journal/RefreshGuard.cfg"
        )
        self.reject("unexpected model or expectation")

    def test_hydro_is_local_only_even_in_json(self):
        self.assertIn("[local only]", self.cli("list", "--tool", "hydro"))
        self.assertTrue(json.loads(self.cli("show", "hydro", "--json"))["local_only"])
        self.by_id["hydro"]["local_only"] = False
        self.reject("expected fields")

    def test_proof_orders_is_a_separate_local_hydro_check(self):
        orders = json.loads(self.cli("show", "proof-orders", "--json"))
        self.assertTrue(orders["local_only"])
        self.assertEqual(orders["command"], "mise run verification:proof-orders")
        inputs = {
            "projects/hydro-verification/.config/mise/lib/verify-proofs",
            "projects/hydro-verification/tests/proof_orders.rs",
            "rsworkspace/crates/verification/trogon-verification/tests/proof_orders.rs",
        }
        self.assertFalse(inputs.difference(orders["sources"]))
        scheduler = json.loads(self.cli("show", "hydro", "--json"))
        self.assertTrue(inputs.isdisjoint(scheduler["sources"]))

    def test_duplicate_and_missing_ids_are_rejected(self):
        self.rows.append(self.rows[0])
        self.reject("duplicate check")
        self.rows.pop()
        self.rows.pop()
        self.reject("missing checks")

    def test_cannot_upgrade_handwritten_model_or_drop_mixed_evidence(self):
        self.by_id["durable-nats-lean"]["scopes"] = ["lean-source"]
        self.reject("durable-nats-lean: expected scopes")
        self.by_id["durable-nats-lean"]["scopes"] = ["lean-model"]
        self.by_id["decider-store"]["scopes"].remove("tlc-model")
        self.reject("decider-store: expected scopes")

    def test_missing_or_external_sources_are_rejected(self):
        for source in ["missing.lean", str(catalog.CATALOG), "../AGENTS.md"]:
            self.by_id["scheduler-proof"]["sources"] = [source]
            self.reject("missing or external file")
        self.by_id["scheduler-proof"]["sources"] = ["AGENTS.md"]
        self.reject("missing .lean source")

    def test_missing_entrypoint_is_rejected(self):
        with (
            TemporaryDirectory() as directory,
            self.assertRaisesRegex(ValueError, ".config/mise/tasks/tla/check"),
        ):
            catalog.load_catalog(root=Path(directory))


if __name__ == "__main__":
    unittest.main()
