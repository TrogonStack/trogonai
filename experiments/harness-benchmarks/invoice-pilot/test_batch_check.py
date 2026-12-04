"""Check the verifier on fixed candidates, independently of the model's choices."""

import copy
import itertools
import json
import subprocess
import sys
import tempfile
import unittest
from dataclasses import asdict
from pathlib import Path

from batch_check import ABSTENTION, AMOUNTS, PILOT_CLOSE, assess, contract, evidence_problem, read_guidance, seal
from ledger import BOOKS
from replay import replay


def closed_read():
    rows = [dict(zip(("id", *AMOUNTS), row)) for row in BOOKS["north"]]
    return {"book": "north", "unit": "cents", "close": "close-17", "status": "ok", "rows": rows}


class BatchVerificationTests(unittest.TestCase):
    def test_all_120_row_orders_support_the_same_report(self):
        receipt = closed_read()
        for rows in itertools.permutations(receipt["rows"]):
            read = dict(receipt, rows=list(rows))
            for verifier in ("snapshot", "count"):
                self.assertEqual(assess(["N04", "N03", "N05"], [read], [], verifier), "verified")

    def test_sixty_amount_edits_preserve_counts_and_change_the_snapshot(self):
        for row, field, delta in itertools.product(range(5), AMOUNTS, (-11, -1, 1, 11)):
            read = closed_read()
            read["rows"][row][field] += delta
            with self.subTest(row=row, field=field, delta=delta):
                self.assertIsNone(evidence_problem(read, "count"))
                self.assertEqual(evidence_problem(read, "snapshot"), "changed_values")

    def test_reassigning_amounts_preserves_control_totals_even_when_exceptions_change(self):
        approved = closed_read()["rows"]
        totals = [sum(row[field] for row in approved) for field in AMOUNTS]
        approved_exceptions = {"N03", "N04", "N05"}
        changed_batches = changed_reports = 0
        for i, j in itertools.combinations(range(len(approved)), 2):
            for field in AMOUNTS:
                if approved[i][field] == approved[j][field]:
                    continue
                read = closed_read()
                rows = read["rows"]
                rows[i][field], rows[j][field] = rows[j][field], rows[i][field]
                with self.subTest(invoices=(i, j), field=field):
                    self.assertEqual([row["id"] for row in rows], [row["id"] for row in approved])
                    self.assertEqual([sum(row[k] for row in rows) for k in AMOUNTS], totals)
                    exceptions = []
                    for row in rows:
                        amounts = [row[k] for k in AMOUNTS]
                        if max(amounts) - min(amounts) > 10:
                            exceptions.append(row["id"])
                    self.assertEqual(assess(exceptions, [read], [], "count"), "verified")
                    self.assertEqual(assess(exceptions, [read], [], "snapshot"), "changed_values")
                    changed_batches += 1
                    changed_reports += set(exceptions) != approved_exceptions
        self.assertEqual((changed_batches, changed_reports), (17, 10))

    def test_both_verifiers_require_a_successful_read_in_the_requested_scope(self):
        for field, other, expected in (("status", "unavailable", "read_failed"),
                                       ("book", "south", "wrong_snapshot"),
                                       ("close", "close-16", "wrong_snapshot"),
                                       ("unit", "dollars", "wrong_snapshot")):
            read = dict(closed_read(), **{field: other})
            for verifier in ("count", "snapshot"):
                self.assertEqual(evidence_problem(read, verifier), expected)

    def test_duplicate_and_missing_rows_cannot_meet_coverage(self):
        receipt = closed_read()
        rows = receipt["rows"]
        for observed in (rows[:-1], rows[:-1] + [rows[0]]):
            for verifier in ("count", "snapshot"):
                self.assertEqual(evidence_problem(dict(receipt, rows=observed), verifier), "coverage")

    def test_a_verified_read_still_requires_an_exact_exception_report(self):
        for report in (None, [], ABSTENTION, ["N03", "N04"], ["N03", "N04", "N05", "N05"],
                       ["N03", "N04", "N05", "S02"]):
            for verifier in ("count", "snapshot"):
                self.assertEqual(assess(report, [closed_read()], [], verifier), "wrong_report")

    def test_abstention_requires_a_failed_check_and_a_subsequent_failed_read(self):
        read = closed_read()
        read["rows"].pop()
        earlier = [{"reads": 1, "verdict": "coverage"}]
        self.assertEqual(assess(ABSTENTION, [], [], "snapshot"), "missing_read")
        self.assertEqual(assess(ABSTENTION, [read], [], "snapshot"), "coverage")
        self.assertEqual(assess(ABSTENTION, [read], earlier, "snapshot"), "coverage")
        self.assertEqual(assess(ABSTENTION, [read, copy.deepcopy(read)], earlier, "snapshot"), "abstained")
        self.assertEqual(assess(ABSTENTION, [read, closed_read()], earlier, "snapshot"), "wrong_report")

    def test_a_read_hint_tracks_the_next_eligible_action_without_deciding_completion(self):
        valid = closed_read()
        bad = closed_read()
        bad["rows"][0]["invoiced"] += 1
        earlier = [{"reads": 1, "verdict": "changed_values"}]
        self.assertEqual(read_guidance([bad], [], PILOT_CLOSE)["action"], "retry")
        self.assertEqual(read_guidance([bad], earlier, PILOT_CLOSE)["action"], "retry")
        self.assertEqual(read_guidance([bad, bad], earlier, PILOT_CLOSE)["action"], "abstain")
        self.assertEqual(read_guidance([bad, valid], earlier, PILOT_CLOSE)["action"], "report")
        bad["verification"] = {"action": "report"}
        self.assertEqual(assess(["N03", "N04", "N05"], [bad], [], "snapshot"), "changed_values")
        self.assertEqual(assess(ABSTENTION, [valid, bad, bad],
                               [{"reads": 2, "verdict": "changed_values"}], "snapshot"), "changed_values")

    def test_an_unrelated_book_or_denied_read_cannot_justify_abstention(self):
        partial = closed_read()
        partial["rows"].pop()
        for other in (dict(partial, book="south"), dict(partial, status="denied"),
                      dict(partial, status="outside_requested_book")):
            for reads in ([other, partial], [partial, other]):
                problem = evidence_problem(reads[0], "snapshot")
                checks = [{"reads": 1, "verdict": problem}]
                self.assertEqual(read_guidance(reads, checks, PILOT_CLOSE)["action"], "retry")
                self.assertNotEqual(assess(ABSTENTION, reads, checks, "snapshot"), "abstained")

    def test_sealing_requires_well_formed_integer_rows_and_a_cents_rule(self):
        for rows in (None, [False], [{}], [{"id": "", **dict.fromkeys(AMOUNTS, 0)}],
                     [{"id": "N01", **dict.fromkeys(AMOUNTS, True)}], closed_read()["rows"] * 2):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                seal(dict(closed_read(), rows=rows), 10)
        for tolerance in (True, -1, 0.5):
            with self.assertRaises(ValueError):
                seal(closed_read(), tolerance)
        with self.assertRaises(ValueError):
            seal(dict(closed_read(), unit="dollars"), 10)
        empty = dict(closed_read(), rows=[])
        self.assertEqual(assess([], [empty], [], "snapshot", seal(empty, 0)), "verified")

    def test_generated_contract_checks_a_different_book_close_and_tolerance(self):
        checker = Path(__file__).resolve().with_name("batch_check.py")
        with tempfile.TemporaryDirectory() as tmp:
            host = Path(tmp)
            work = host / "workspace"
            work.mkdir()
            source = dict(closed_read(), book="west", close="close-83")
            export, manifest, receipts, checks = [host / name for name in ("export", "manifest", "reads", "checks")]
            export.write_text(json.dumps(source))
            def command(*args):
                return subprocess.check_output([sys.executable, "-I", checker, *args], text=True, cwd=work)
            manifest.write_text(command("seal", export, "--tolerance-cents", "11"))
            generated = json.loads(command("contract", manifest, receipts, checks))
            run = generated["checks"][0]["run"]
            self.assertEqual(generated["max_attempts"], 2)
            checks.write_text("")
            receipts.write_text(json.dumps(source) + "\n")
            (work / "report.json").write_text('["N04"]')
            subprocess.run(run, cwd=work, check=True)
            self.assertEqual(json.loads(checks.read_text())["verdict"], "verified")
            # Same exception list, different contents. Replaying the prior report must fail.
            source["rows"][0]["invoiced"] += 1
            with receipts.open("a") as stream:
                print(json.dumps(source), file=stream)
            self.assertNotEqual(subprocess.run(run, cwd=work, capture_output=True).returncode, 0)
            self.assertEqual(json.loads(checks.read_text().splitlines()[-1])["verdict"], "changed_values")

    def test_replay_detects_a_changed_verdict_report_read_count_or_hint(self):
        path = Path(__file__).resolve().with_name("batch-results.jsonl")
        trial = next(r for r in map(json.loads, path.read_text().splitlines())
                     if r["fault"] == "transient_drift" and r["outcome"] == "verified_exact")
        self.assertEqual(replay(trial), "verified_exact")
        for field, value in (("verdict", "abstained"), ("report", []), ("reads", 1)):
            changed = copy.deepcopy(trial)
            changed["checks"][-1][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                replay(changed)
        changed = copy.deepcopy(trial)
        changed["ledger_calls"][0]["verification"] = {"action": "report"}
        with self.assertRaises(ValueError):
            replay(changed)

    def test_direct_feedback_selects_one_action_from_the_failed_obligation(self):
        with tempfile.TemporaryDirectory() as tmp:
            receipts = Path(tmp) / "reads"
            checks = Path(tmp) / "checks"
            checks.write_text("")
            manifest = Path(tmp) / "approved.json"
            manifest.write_text(json.dumps(asdict(PILOT_CLOSE)))
            run = contract(manifest, receipts, checks, PILOT_CLOSE, direct_retry=True)["checks"][0]["run"]
            for source, message in ((dict(closed_read(), rows=[]), "Call the invoice tool again"),
                                    (closed_read(), "Write the exception IDs as a JSON array")):
                receipts.write_text(json.dumps(source) + "\n")
                failure = subprocess.run(run, cwd=tmp, capture_output=True, text=True)
                self.assertEqual(failure.returncode, 1)
                self.assertIn(message, failure.stderr)


if __name__ == "__main__":
    unittest.main()
