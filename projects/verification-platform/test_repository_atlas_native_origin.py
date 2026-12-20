"""Native identity selection retains owner data and cannot promote it into approval."""

import copy
from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest
from unittest.mock import patch

import repository_atlas_native_origin as origin
import repository_cli as cli
import repository_project as project
import repository_requirements
from test_repository_project import RepositoryCase


def native_id(slug, version="1"):
    return {"namespace": "checkout", "slug": slug, "version": version}


def response():
    scenario = {
        "id": "refused", "title": "A cancelled order stays cancelled",
        "given": [
            {"event": {"id": native_id("cart.opened", "2")}},
            {"event": {"id": native_id("item.added")}, "payload": {
                "@type": "type.googleapis.com/google.protobuf.Struct", "value": {"sku": "sample"},
            }},
        ],
        "when": {"command": {"id": native_id("pay-order")}},
        "reject": {"reasonCode": "ORDER_CANCELLED", "doc": "The order is cancelled"},
        "metadata": [{"@type": "type.googleapis.com/trogonatlas.annotation.v1alpha1.NoteAnnotation", "text": "Retain"}],
    }
    decision = {
        "id": native_id("cancelled-payment", "2"), "status": "DECISION_STATUS_ACCEPTED",
        "subjects": [{"connectionId": {"value": "payment-rule"}, "subject": {
            "entity": {"kind": "ENTITY_KIND_COMMAND_SLICE", "id": native_id("pay", "3")},
        }}],
        "options": [{"optionId": {"value": "refuse"}}, {"optionId": {"value": "compensate"}}],
        "selectedOption": {"value": "refuse"}, "rationale": {"value": "Keep cancellation terminal"},
        "amends": [{"decision": {"id": native_id("cancellation", "4")}}],
        "metadata": [{"@type": "type.googleapis.com/trogonatlas.annotation.v1alpha1.OpenQuestionAnnotation",
                      "question": "Which implementation enforces the policy?"}],
    }
    return {
        "schema": 1, "owner_revision": origin.OWNER_REVISION, "input_kind": "trusted-native-bundle",
        "authenticity": "authenticated", "approval": "none", "source_correspondence": "unproved",
        "mathematical_verification": False, "snapshot_entry_correspondence": "not-checked",
        "owner_verification": {
            "bundle_digest": "a" * 64, "complete": True, "incomplete_reasons": [], "unresolved": [],
            "authenticity": "authenticated", "signing_key_id": "b" * 64,
        },
        "scope": {"eventModelId": native_id("checkout-model"), "lens": {"unrestricted": True}},
        "state": {"mode": "MODE_CURRENT", "snapshotId": "c" * 64, "closureId": "d" * 64},
        "sources": [
            {"role": "primary", "sha256": "e" * 64, "entities": [
                {"commandSlice": {"id": native_id("pay", "3"), "scenarios": [
                    {"id": "paid", "emit": {"events": []}}, scenario,
                ]}},
            ]},
            {"role": "external", "sha256": "f" * 64, "entities": [{"decision": decision}]},
        ],
    }


class NativeOriginCase(RepositoryCase):
    def setUp(self):
        super().setUp()
        project.initialize(self.root, "sample", "checks", [])
        self.rule = {
            "id": "cancelled-stays-cancelled", "given": "An order is cancelled",
            "when": "Payment is requested", "then": "Reject payment", "checks": [],
            "implementation": [], "assumptions": [], "unknowns": ["Which implementation enforces this policy?"],
        }
        (self.root / repository_requirements.MANIFEST).write_text(
            json.dumps({"version": 1, "requirements": [self.rule]})
        )
        self.commit()
        self.bundle = self.home / "bundle.json"
        self.bundle.write_text('{"synthetic":true}')
        self.issuer = self.home / "issuer.pem"
        shutil.copyfile(Path(__file__).parent / "fixtures/atlas-origin/issuer.pem", self.issuer)
        self.inspector = self.home / "native-inspector"
        self.inspector.write_text("#!/bin/sh\nexit 1\n")
        self.inspector.chmod(0o700)
        der = subprocess.run(
            ["openssl", "pkey", "-pubin", "-in", self.issuer, "-outform", "DER"],
            capture_output=True, check=True,
        ).stdout
        self.pin = project.digest(der)
        self.checked = response()
        self.after_inspection = None

    def arguments(self, **changes):
        values = {
            "inspector": str(self.inspector), "bundle": str(self.bundle), "issuer": str(self.issuer),
            "issuer-digest": self.pin, "requirement": self.rule["id"],
            "model": "checkout/checkout-model@1", "decision": "checkout/cancelled-payment@2",
            "slice": "checkout/pay@3", "scenario": "refused",
        }
        values.update(changes)
        return [part for key, value in values.items() for part in ("--" + key, value)]

    def command(self, **changes):
        real_run = origin._run

        def worker(argv, timeout=120):
            if argv[0] == str(self.inspector):
                if self.after_inspection:
                    self.after_inspection(argv)
                return json.dumps(self.checked).encode()
            return real_run(argv, timeout)

        with (
            patch.object(origin, "_run", side_effect=worker),
            patch("sys.argv", ["trogon", str(self.root), "verify", "atlas-native-origin", *self.arguments(**changes)]),
        ):
            return cli.dispatch(cli.parse())


class NativeOriginTests(NativeOriginCase):
    def test_whole_native_decision_and_scenario_remain_unproved_with_exact_roles(self):
        self.state.rmdir()
        with (
            patch.object(cli, "private", side_effect=AssertionError("created state")),
            patch.object(cli, "lock", side_effect=AssertionError("created lock")),
            patch.object(cli.service, "start_service", side_effect=AssertionError("started service")),
        ):
            report = self.command()
        self.assertFalse(self.state.exists())
        self.assertEqual(report["stage"], "atlas-native-origin")
        self.assertEqual(report["requirement"], {"id": self.rule["id"], "status": "unproved"})
        self.assertEqual(report["origin"]["decision"], self.checked["sources"][1]["entities"][0]["decision"])
        self.assertEqual(report["origin"]["scenario"], self.checked["sources"][0]["entities"][0]["commandSlice"]["scenarios"][1])
        self.assertEqual(report["origin"]["decision_source"], {"role": "external", "sha256": "f" * 64})
        self.assertEqual(report["origin"]["scenario_source"], {"role": "primary", "sha256": "e" * 64})
        self.assertEqual(report["origin"]["owner_verification"], self.checked["owner_verification"])
        self.assertEqual(report["origin"]["scope"], self.checked["scope"])
        self.assertEqual(report["origin"]["state"], self.checked["state"])
        self.assertNotEqual(report["origin"]["issuer_digest"], report["origin"]["owner_verification"]["signing_key_id"])
        self.assertEqual(report["origin"]["text_membership"], "issuer-attested")
        self.assertEqual(report["origin"]["snapshot_entry_correspondence"], "not-checked")
        self.assertEqual(report["origin"]["native_verification_execution"], "executed")
        self.assertEqual(report["origin"]["native_model_analysis"], "not-executed")
        self.assertEqual(report["inspector"]["sha256"], project.digest(self.inspector.read_bytes()))
        self.assertEqual(report["approval"], "not-established")
        self.assertEqual(report["requirement_binding"], "declared-only")
        self.assertEqual(report["source_correspondence"], "unproved")
        self.assertFalse(report["mathematical_verification"])

    def test_text_and_json_preserve_native_fields_and_authority_boundaries(self):
        report = self.command()
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, False)
        for text in ("DECISION_STATUS_ACCEPTED", "ORDER_CANCELLED", "issuer-attested",
                     "not-checked", "not-executed", "declared-only", "unproved", "trusted-not-proved"):
            self.assertIn(text, output.getvalue())
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, True)
        self.assertEqual(json.loads(output.getvalue()), report)

    def test_full_versions_and_exact_authenticated_model_are_required(self):
        with patch.object(origin, "_inspect", side_effect=AssertionError("inspected invalid identity")):
            for value in ("checkout/pay", "checkout/pay@latest", "checkout/pay@0", "checkout/pay@01",
                          "checkout/pay@-1", "checkout/pay@18446744073709551616", "checkout/pay@1/extra"):
                with self.subTest(value=value), self.assertRaises(ValueError):
                    self.command(**{"slice": value})
        self.assertEqual(origin.identity("checkout/pay@18446744073709551615")["version"], "18446744073709551615")
        with self.assertRaisesRegex(ValueError, "model does not match"):
            self.command(model="checkout/checkout-model@2")

    def test_no_absent_or_duplicate_entity_or_scenario_can_be_selected(self):
        for kind in ("decision", "commandSlice", "scenario"):
            for change in ("absent", "duplicate"):
                self.checked = response()
                entities = self.checked["sources"][1 if kind == "decision" else 0]["entities"]
                if kind == "scenario":
                    values = entities[0]["commandSlice"]["scenarios"]
                    if change == "duplicate":
                        values.append(copy.deepcopy(values[1]))
                    else:
                        values[1]["id"] = "another"
                elif change == "duplicate":
                    self.checked["sources"][1 if kind == "decision" else 0]["entities"].append(copy.deepcopy(entities[0]))
                else:
                    entities[0][kind]["id"]["version"] = "7"
                with self.subTest(kind=kind, change=change), self.assertRaisesRegex(ValueError, "exactly one"):
                    self.command()

    def test_scenario_is_local_to_selected_slice_and_preserves_emit(self):
        other = {"commandSlice": {"id": native_id("other", "3"), "scenarios": [{"id": "refused"}]}}
        self.checked["sources"][0]["entities"].append(other)
        self.assertEqual(self.command()["origin"]["scenario"]["reject"]["reasonCode"], "ORDER_CANCELLED")
        emitted = self.command(scenario="paid")["origin"]["scenario"]
        self.assertEqual(emitted, {"id": "paid", "emit": {"events": []}})
        self.assertNotIn("reject", emitted)

    def test_exact_native_commandslice_subject_is_required(self):
        for replacement in ([], [{"subject": {"entity": {"kind": "ENTITY_KIND_EVENT", "id": native_id("pay", "3")}}}],
                            [{"subject": {"entity": {"kind": "ENTITY_KIND_COMMAND_SLICE", "id": native_id("pay", "2")}}}],
                            [{"subject": None}]):
            self.checked = response()
            self.checked["sources"][1]["entities"][0]["decision"]["subjects"] = replacement
            with self.subTest(subjects=replacement), self.assertRaisesRegex(ValueError, "does not name"):
                self.command()

    def test_response_authenticity_completion_and_source_roles_are_validated(self):
        edits = [
            ("authenticity", "unattested"), ("approval", "approved"),
            ("mathematical_verification", True), ("schema", True), ("owner_revision", "0" * 40),
            ("snapshot_entry_correspondence", "verified"), ("sources", []),
            ("owner_verification", {}),
        ]
        for key, value in edits:
            self.checked = response()
            self.checked[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.command()
        for key, value in (("complete", False), ("unresolved", [{}]), ("incomplete_reasons", ["missing"]),
                           ("signing_key_id", "not-a-digest")):
            self.checked = response()
            self.checked["owner_verification"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.command()
        self.checked = response()
        self.checked["sources"][1]["role"] = "primary"
        with self.assertRaisesRegex(ValueError, "source role"):
            self.command()

    def test_wrong_pin_and_unselected_invalid_requirement_fail_before_native_execution(self):
        with patch.object(origin, "_inspect", side_effect=AssertionError("native execution")):
            with self.assertRaisesRegex(ValueError, "does not match"):
                self.command(**{"issuer-digest": "0" * 64})
            manifest = self.root / repository_requirements.MANIFEST
            invalid = copy.deepcopy(self.rule)
            invalid["id"] = "bad"
            invalid["checks"] = ["absent"]
            manifest.write_text(json.dumps({"version": 1, "requirements": [self.rule, invalid]}))
            self.commit()
            with self.assertRaises(ValueError):
                self.command()

    def test_inputs_and_executable_changes_during_inspection_are_rejected(self):
        for target in ("bundle", "issuer", "inspector", "snapshot"):
            original = {name: getattr(self, name).read_bytes() for name in ("bundle", "issuer", "inspector")}
            def change(argv, target=target):
                path = Path(argv[2]) if target == "snapshot" else getattr(self, target)
                path.write_bytes(path.read_bytes() + b"\n")
            self.after_inspection = change
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, "changed"):
                self.command()
            for name, data in original.items():
                getattr(self, name).write_bytes(data)
        self.after_inspection = None
        self.command()

    def test_bounded_regular_inputs_reject_links_directories_fifos_and_oversize(self):
        linked = self.home / "linked"
        linked.symlink_to(self.bundle)
        fifo = self.home / "fifo"
        os.mkfifo(fifo)
        for invalid in (linked, self.home, fifo):
            with self.subTest(path=invalid.name), self.assertRaises(ValueError):
                self.command(bundle=str(invalid))
        with self.bundle.open("wb") as file:
            file.truncate(origin.MAX_BUNDLE + 1)
        with self.assertRaisesRegex(ValueError, "oversized"):
            self.command()
        with self.assertRaises(ValueError):
            self.command(inspector=str(linked))

    def test_private_pem_is_never_passed_to_openssl_or_native_worker(self):
        self.issuer.write_text("-----BEGIN PRIVATE KEY-----\nsynthetic\n-----END PRIVATE KEY-----\n")
        with patch.object(origin, "_run", side_effect=AssertionError("read private input")):
            with self.assertRaisesRegex(ValueError, "only the issuer"):
                self.command()

    def test_execution_strips_inherited_credentials_and_does_not_surface_child_messages(self):
        with patch.dict(os.environ, {"SYNTHETIC_CREDENTIAL": "do-not-forward", "MISE_OFFLINE": "0"}):
            env = origin._environment()
        self.assertNotIn("SYNTHETIC_CREDENTIAL", env)
        self.assertEqual(env["MISE_OFFLINE"], "1")
        self.assertEqual(env["MISE_AUTO_INSTALL"], "0")
        self.assertEqual(env["MISE_TASK_RUN_AUTO_INSTALL"], "0")
        with patch.object(origin.evidence, "run_bounded", side_effect=ValueError("child-private-path-and-prose")):
            with self.assertRaisesRegex(ValueError, "^Native Atlas inspection failed or exceeded its execution bounds$"):
                origin._run(["explicit-native-inspector"])


@unittest.skipUnless(
    os.environ.get("VERIFY_NATIVE_ATLAS_INSPECTOR") and os.environ.get("VERIFY_NATIVE_ATLAS_FIXTURE_DIR"),
    "Real native CLI exercise requires the parent-exported public fixture and compiled inspector",
)
class NativePublicFixtureTests(NativeOriginCase):
    def test_real_signed_public_fixture_through_cli(self):
        folder = Path(os.environ["VERIFY_NATIVE_ATLAS_FIXTURE_DIR"])
        self.inspector = Path(os.environ["VERIFY_NATIVE_ATLAS_INSPECTOR"])
        self.bundle = folder / "bundle.json"
        self.issuer = folder / "issuer.pem"
        der = origin._run(["openssl", "pkey", "-pubin", "-in", str(self.issuer), "-outform", "DER"], 10)
        self.pin = project.digest(der)
        with patch("sys.argv", ["trogon", str(self.root), "verify", "atlas-native-origin", *self.arguments(), "--json"]):
            result = cli.dispatch(cli.parse())
        owner = json.loads((folder / "report.json").read_bytes())
        self.assertEqual(result["origin"]["decision"], owner["sources"][1]["entities"][0]["decision"])
        expected = next(
            scenario
            for entity in owner["sources"][0]["entities"] if "commandSlice" in entity
            for scenario in entity["commandSlice"]["scenarios"] if scenario["id"] == "refused"
        )
        self.assertEqual(result["origin"]["scenario"], expected)
        for key in ("scope", "state", "owner_verification"):
            self.assertEqual(result["origin"][key], owner[key])
        self.assertEqual(result["origin"]["native_verification_execution"], "executed")
        self.assertEqual(result["origin"]["native_model_analysis"], "not-executed")
        self.assertFalse(result["mathematical_verification"])
