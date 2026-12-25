import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import diagnostics as diag
import evidence as ev


class Diagnostics(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.store = Path(folder.name)

    def receipt(self):
        raw = "\n".join(
            f"'VerificationJournal.{name}' does not depend on any axioms"
            for name in ev.LAWS
        ).encode()
        with patch("evidence.execute", return_value=raw):
            key = ev.collect(self.store, "journal-lean", 1)
        return key, json.loads(ev.get(self.store, key))

    def row(self, name="journal-lean", changed=()):
        return next(
            r
            for r in diag.report(self.store, changed)["producers"]
            if r["producer"] == name
        )

    def test_empty_store_and_hot_path_launch_nothing(self):
        absent = self.store / "absent"
        with patch("subprocess.Popen") as launch, patch("evidence.execute") as execute:
            report = diag.report(absent)
        launch.assert_not_called()
        execute.assert_not_called()
        self.assertFalse(absent.exists())
        self.assertEqual(report["tools"], [])
        self.assertEqual(
            {row["producer"] for row in report["producers"]}, set(ev.programs())
        )
        for row in report["producers"]:
            self.assertEqual(row["status"], "missing")
            self.assertIsNone(row["receipt"])
            self.assertIn(row["producer"], row["reproducer"])
            self.assertIn(ev.RUNNER, row["inputs"])
            self.assertTrue(row["scopes"] and row["limits"] and row["pins"])

    def test_predicted_change_does_not_invalidate_or_expand_scope(self):
        key, _ = self.receipt()
        with patch("subprocess.Popen") as launch:
            result = self.row(changed=[ev.LEAN, ev.LEAN, "untracked.rs"])
        launch.assert_not_called()
        self.assertEqual(result["status"], "current")
        self.assertEqual(result["receipt"], key)
        self.assertEqual(result["changed"], [])
        self.assertEqual(result["affected"], [ev.LEAN])
        self.assertEqual(result["inventory"], sorted(ev.LAWS))
        self.assertEqual(result["controls"], ["fresh-append"])
        self.assertEqual(self.row("hydro", [ev.LEAN])["affected"], [])
        self.assertIsInstance(result["duration_ms"], int)

    def test_latest_drift_and_corruption_never_fall_back(self):
        first, packet = self.receipt()
        os.utime(self.store / first, ns=(1, 1))
        packet["inputs"][ev.LEAN] = ev.put(self.store / "inputs", b"an older model")
        latest = ev.put(self.store, ev.encode(packet))
        row = self.row()
        self.assertEqual(
            (row["receipt"], row["status"], row["changed"]),
            (latest, "stale", [ev.LEAN]),
        )
        packet["output"] = "b" * 64
        invalid = ev.put(self.store, ev.encode(packet))
        os.utime(self.store / latest, ns=(2, 2))
        row = self.row()
        self.assertEqual((row["receipt"], row["status"]), (invalid, "invalid"))
        self.assertEqual(row["changed"], [ev.LEAN])
        self.assertEqual(row["inventory"], [])

    def test_interrupted_receipt_cannot_expose_an_older_pass(self):
        first, packet = self.receipt()
        os.utime(self.store / first, ns=(1, 1))
        packet["duration_ns"] += 1
        raw = ev.encode(packet)
        latest = self.store / ev.digest(raw)
        for size in (0, 1, 12, 13):
            with self.subTest(size=size):
                latest.write_bytes(raw[:size])
                report = diag.report(self.store)
                self.assertTrue(report["truncated"])
                statuses = {row["status"] for row in report["producers"]}
                self.assertEqual(statuses, {"unknown"})

    def test_overwritten_receipt_cannot_expose_an_older_pass_or_start_a_run(self):
        first, packet = self.receipt()
        os.utime(self.store / first, ns=(1, 1))
        packet["duration_ns"] += 1
        latest = ev.put(self.store, ev.encode(packet))
        self.assertEqual(self.row()["receipt"], latest)
        for replacement in (b"unrelated output", b"{}", b"\xff" * diag.MAX_PACKET):
            with self.subTest(size=len(replacement)):
                (self.store / latest).write_bytes(replacement)
                row = self.row()
                self.assertEqual((row["status"], row["receipt"]), ("unknown", None))
                with patch.object(ev, "capture") as capture:
                    with self.assertRaisesRegex(ValueError, "incomplete evidence index"):
                        ev.collect(self.store, "journal-lean", 1)
                    capture.assert_not_called()
        self.assertEqual(ev.inspect(self.store, first)["changed"], [])

    def test_complete_outputs_do_not_hide_receipts(self):
        key, _ = self.receipt()
        for data in (b"", b'{"art', b"unrelated output", b"{}", b"\xff" * diag.MAX_PACKET):
            ev.put(self.store, data)
        row = self.row()
        self.assertEqual((row["receipt"], row["status"]), (key, "current"))

    def test_store_cannot_supply_paths_or_diagnostics(self):
        first, packet = self.receipt()
        os.utime(self.store / first, ns=(1, 1))
        marker = "private-receipt-field"
        packet["inputs"][marker] = "c" * 64
        packet["observation"]["assumptions"] = marker
        ev.put(self.store, ev.encode(packet))
        row = self.row()
        self.assertEqual(row["status"], "invalid")
        self.assertNotIn(marker, json.dumps(row))
        with self.assertRaises(ValueError):
            diag.report(self.store, ["../outside.rs"])
        with self.assertRaises(ValueError):
            diag.report(self.store, ["/private/input"])
        with self.assertRaises(ValueError):
            diag.report(self.store, ["a.rs"] * 65)

    def test_source_drift_can_be_reported_when_owner_validation_stops(self):
        _, packet = self.receipt()
        with patch("evidence.inspect", side_effect=ValueError("owner refused")):
            self.assertEqual(self.row()["status"], "invalid")
            self.assertEqual(self.row()["changed"], [])
        (self.store / packet["output"]).write_text("replacement")
        self.assertEqual(self.row()["status"], "unknown")

    def test_incomplete_scan_does_not_report_freshness(self):
        self.receipt()
        with patch("diagnostics.MAX_OBJECTS", 1):
            report = diag.report(self.store)
        self.assertTrue(report["truncated"])
        self.assertEqual({row["status"] for row in report["producers"]}, {"unknown"})
        with patch("diagnostics.MAX_LABELS", 1):
            report = diag.report(self.store)
        self.assertTrue(report["truncated"])
        self.assertTrue(all(len(row["inventory"]) <= 1 for row in report["producers"]))

    def test_cli_reports_ci_restriction_without_probing(self):
        result = subprocess.run(
            [
                sys.executable,
                "-B",
                diag.__file__,
                "--json",
                "--store",
                self.store,
                "--changed",
                "projects/hydro-verification/tests/decisions.rs",
            ],
            check=True,
            capture_output=True,
            env=dict(os.environ, CI="1"),
        )
        report = json.loads(result.stdout)
        row = next(r for r in report["producers"] if r["producer"] == "hydro")
        self.assertEqual(row["blocked"], "Hydro is local only")
        self.assertEqual(
            row["affected"], ["projects/hydro-verification/tests/decisions.rs"]
        )
        self.assertNotIn(str(self.store), result.stdout.decode())

    def test_proof_order_changes_are_advisory_and_leave_scheduler_evidence_alone(self):
        paths = [
            ".config/mise/tasks/verification/proof-orders",
            "projects/hydro-verification/tests/proof_orders.rs",
            "rsworkspace/crates/verification/trogon-verification/tests/proof_orders.rs",
        ]
        with patch("subprocess.Popen") as launch:
            report = diag.report(self.store, [*paths, paths[0], "unrelated.rs"])
        launch.assert_not_called()
        self.assertEqual(
            report["catalog_matches"],
            [{
                "id": "proof-orders",
                "command": "mise run verification:proof-orders",
                "local_only": True,
                "affected": paths,
            }],
        )
        self.assertNotIn("proof-orders", {r["producer"] for r in report["producers"]})
        scheduler = next(r for r in report["producers"] if r["producer"] == "hydro")
        self.assertEqual(scheduler["affected"], [])
        other = diag.report(self.store, ["projects/hydro-verification/tests/decisions.rs"])
        self.assertEqual(other["catalog_matches"], [])

    def test_preflight_does_not_contact_remote_docker_or_install_tools(self):
        with (
            patch.dict(
                os.environ, {"DOCKER_HOST": "tcp://invalid", "DOCKER_CONTEXT": ""}
            ),
            patch("diagnostics.socket.socket") as connect,
            patch("evidence.run_bounded") as query,
        ):
            self.assertEqual(
                diag.probe("docker-engine", None)["status"], "remote-skipped"
            )
            connect.assert_not_called()
            query.assert_not_called()
            query.return_value = b"rustc 1.90.1 (local build details)\n"
            with patch("diagnostics.shutil.which", return_value=sys.executable):
                actual = diag.probe("rustc", "1.99.0")
            self.assertEqual(actual["status"], "mismatch")
            self.assertEqual(actual["version"], "1.90.1")
            self.assertNotIn("details", json.dumps(actual))
            self.assertEqual(query.call_args.args[2]["RUSTUP_AUTO_INSTALL"], "0")
            self.assertEqual(query.call_args.args[2]["MISE_OFFLINE"], "1")

    def test_charon_preflight_expands_aeneas_dir(self):
        charon = self.store / "tools" / "aeneas" / "charon"
        charon.parent.mkdir(parents=True)
        charon.touch(mode=0o700)
        with (
            patch.dict(os.environ, HOME=str(self.store), AENEAS_DIR="~/tools/aeneas"),
            patch("diagnostics.query", return_value="Charon 1.2.3 (pin)") as query,
        ):
            self.assertEqual(diag.probe("charon", "pin")["status"], "matched")
            query.assert_called_once_with(str(charon), "version")

    def test_charon_preflight_handles_unknown_home(self):
        with patch.object(Path, "expanduser", side_effect=RuntimeError):
            self.assertEqual(diag.probe("charon", "pin")["status"], "unverified")

    def test_unavailable_tool_and_local_engine_are_distinct(self):
        with patch("diagnostics.shutil.which", return_value=None):
            self.assertEqual(diag.probe("rustc", "1.99.0")["status"], "missing")
        with patch("diagnostics.engine", side_effect=OSError):
            self.assertEqual(diag.probe("docker-engine", None)["status"], "unavailable")

    def test_version_filter_excludes_extra_output(self):
        self.assertEqual(
            diag.version("lean", "Lean (version 4.35.0-rc4, local)"), "4.35.0-rc4"
        )
        self.assertIsNone(diag.version("lean", "a path to a tool"))
        self.assertEqual(
            diag.version("rustc", "rustc 1.100.0-nightly (build)"), "1.100.0-nightly"
        )
