"""Validate the harness-fidelity case inventory, finding coverage, and fixtures."""

from __future__ import annotations

import json
import subprocess
import sys
import unittest
import zlib
from pathlib import Path

CASES_ROOT = Path(__file__).resolve().parents[1]
VALIDATOR = CASES_ROOT / "validate.py"
INVENTORY = CASES_ROOT / "inventory.json"
FINDINGS = CASES_ROOT / "findings.json"
SCOPE = CASES_ROOT / "scope.json"
FIXTURES = CASES_ROOT / "fixtures"

REQUIRED_CASE_IDS = (
    "fh.bash.description.required",
    "pi.edit.edits-array",
    "pi.prompt.cwd",
    "fh.opening.cwd-named",
    "fh.history.status-line",
    "pi.history.compaction-before-call",
    "fh.recovery.transcript-restore",
    "pi.recovery.overflow-once",
)

REQUIRED_RUN_FIELDS = (
    "case_id",
    "style",
    "reference_sha",
    "invocation",
    "model",
    "effective_settings",
    "host_limits",
    "time",
    "trust",
    "cwd",
    "home",
    "reply_script",
    "initial_filesystem",
    "restore",
    "driver",
)


def load_json(path: Path) -> object:
    return json.loads(path.read_text(encoding="utf-8"))


class CaseInventoryTests(unittest.TestCase):
    def test_validator_entrypoint_exists(self) -> None:
        self.assertTrue(VALIDATOR.is_file(), f"missing validator {VALIDATOR}")

    def test_published_inventory_files_exist(self) -> None:
        for path in (INVENTORY, FINDINGS, SCOPE, FIXTURES / "index.json"):
            self.assertTrue(path.is_file(), f"missing {path}")

    def test_validator_passes_on_published_cases(self) -> None:
        completed = subprocess.run(
            [sys.executable, str(VALIDATOR)],
            cwd=str(CASES_ROOT),
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(
            completed.returncode,
            0,
            completed.stdout + completed.stderr,
        )

    def test_unique_case_and_finding_ids(self) -> None:
        inventory = load_json(INVENTORY)
        findings = load_json(FINDINGS)
        case_ids = [case["id"] for case in inventory["cases"]]
        finding_ids = [finding["id"] for finding in findings["findings"]]
        self.assertEqual(len(case_ids), len(set(case_ids)))
        self.assertEqual(len(finding_ids), len(set(finding_ids)))

    def test_required_families_are_present(self) -> None:
        inventory = load_json(INVENTORY)
        case_ids = {case["id"] for case in inventory["cases"]}
        missing = [case_id for case_id in REQUIRED_CASE_IDS if case_id not in case_ids]
        self.assertEqual(missing, [])

    def test_every_finding_maps_to_a_case_or_scope_decision(self) -> None:
        inventory = load_json(INVENTORY)
        findings = load_json(FINDINGS)
        scope = load_json(SCOPE)
        case_ids = {case["id"] for case in inventory["cases"]}
        mapped = {row["finding_id"]: row for row in inventory["finding_map"]}
        scope_ids = {row["id"] for row in scope["decisions"]}
        uncovered: list[str] = []
        for finding in findings["findings"]:
            row = mapped.get(finding["id"])
            if row is None:
                uncovered.append(finding["id"])
                continue
            case_refs = row.get("case_ids") or []
            scope_ref = row.get("scope_decision")
            if not case_refs and not scope_ref:
                uncovered.append(finding["id"])
                continue
            for case_id in case_refs:
                self.assertIn(case_id, case_ids)
            if scope_ref:
                self.assertIn(scope_ref, scope_ids)
        self.assertEqual(uncovered, [])

    def test_cases_distinguish_source_from_runtime_evidence(self) -> None:
        inventory = load_json(INVENTORY)
        for case in inventory["cases"]:
            self.assertEqual(case["expectation_kind"], "source_derived")
            self.assertEqual(case["runtime_evidence"], "unmeasured")
            self.assertIn(case["criticality"], ("critical", "high", "medium", "low"))
            self.assertTrue(case["preconditions"])
            self.assertTrue(case["expected"])
            self.assertTrue(case["sources"])
            self.assertTrue(case["example"])
            self.assertTrue(case["finding_ids"])

    def test_run_records_restore_the_same_initial_state(self) -> None:
        index = load_json(FIXTURES / "index.json")
        for fixture_id, meta in index["fixtures"].items():
            fixture_dir = FIXTURES / fixture_id
            run_path = fixture_dir / "run.json"
            digest_path = fixture_dir / "digest.json"
            self.assertTrue(run_path.is_file(), fixture_id)
            self.assertTrue(digest_path.is_file(), fixture_id)
            run = load_json(run_path)
            digest = load_json(digest_path)
            for field in REQUIRED_RUN_FIELDS:
                self.assertIn(field, run, f"{fixture_id} missing {field}")
            self.assertEqual(run["initial_filesystem"]["digest"], digest["tree_sha256"])
            self.assertEqual(run["restore"], "replace workspace and home from tree/")
            self.assertEqual(meta["case_id"], run["case_id"])

    def test_examples_have_their_required_file_contents(self):
        tree = FIXTURES / "pi.read.errors-images-empty/tree/workspace"
        png = (tree / "pixel.png").read_bytes()
        self.assertEqual(png[:8], bytes.fromhex("89504e470d0a1a0a"))
        self.assertEqual(png[12:16], b"IHDR")
        self.assertEqual(png[-8:-4], b"IEND")
        self.assertEqual(zlib.decompress(png[41:-16]), bytes([0, 127]))
        self.assertGreater((tree / "wide-line.txt").stat().st_size, 51200)
        self.assertGreater(len((tree / "long.txt").read_text().splitlines()), 2000)
        guidance = (
            FIXTURES / "fh.opening.instruction-truncation/tree/workspace/AGENTS.md"
        )
        self.assertEqual(len(guidance.read_text()), 40010)
        for name in ["SYSTEM.md", "APPEND_SYSTEM.md"]:
            self.assertTrue(
                (
                    FIXTURES / "pi.prompt.system-overrides/tree/workspace/.pi" / name
                ).is_file()
            )
        for name in ["a.txt", "b.txt"]:
            self.assertTrue(
                (FIXTURES / "pi.tools.parallel/tree/workspace" / name).is_file()
            )

    def test_crlf_fixture_bytes_survive_git_storage(self) -> None:
        rel = (
            "experiments/harness-fidelity/cases/fixtures/"
            "pi.edit.atomic-and-fuzzy/tree/workspace/crlf-bom.txt"
        )
        disk = (
            CASES_ROOT / "fixtures/pi.edit.atomic-and-fuzzy/tree/workspace/crlf-bom.txt"
        ).read_bytes()
        stored = subprocess.check_output(["git", "show", f":{rel}"])
        self.assertIn(b"\r\n", disk)
        self.assertEqual(stored, disk)

    def test_fixture_files_contain_no_secrets(self) -> None:
        banned = ("sk-", "api_key", "BEGIN PRIVATE KEY", "OPENAI_API_KEY=")
        for path in FIXTURES.rglob("*"):
            if not path.is_file():
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            for token in banned:
                self.assertNotIn(token, text, f"{path} contains {token}")


if __name__ == "__main__":
    unittest.main()
