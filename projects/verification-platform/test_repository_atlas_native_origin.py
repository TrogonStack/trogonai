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


def snapshot_entries(sources):
    return [
        {
            "source_role": source["role"], "entity_index": index,
            "entry": {
                "key": source["role"] + "/" + str(index), "entity": origin._entity_reference(entity),
                "contentHash": project.digest(json.dumps(entity, sort_keys=True).encode()),
            },
            "entity_content_hash": project.digest(json.dumps(entity, sort_keys=True).encode()),
        }
        for source in sources for index, entity in enumerate(source["entities"])
    ]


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
    checked = {
        "schema": 2, "owner_revision": origin.OWNER_REVISION, "input_kind": "trusted-native-bundle",
        "authenticity": "authenticated", "approval": "none", "source_correspondence": "unproved",
        "mathematical_verification": False, "snapshot_entry_correspondence": "checked",
        "snapshot_identity_correspondence": "not-checked", "storage_key_correspondence": "not-checked",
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

    checked["snapshot_entries"] = snapshot_entries(checked["sources"])
    return checked


def analysis_response(*, findings=True):
    checked = response()
    model = {"eventModel": {
        "id": native_id("checkout-model"),
        "members": [{"kind": "ENTITY_KIND_COMMAND_SLICE", "id": native_id("pay", "3")}],
    }}
    checked["sources"][0]["entities"].append(model)
    checked["snapshot_entries"] = snapshot_entries(checked["sources"])
    checked["schema"] = 3
    checked["native_analysis"] = {
        "execution": "executed", "model": native_id("checkout-model"),
        "input_scope": "exported-closure-only", "type_bindings": "builtin-only",
        "full_rpc_parity": False, "mathematical_verification": False,
        "verdict": "findings" if findings else "no-findings",
        "suites": [
            {
                "id": "model-and-strategic", "subjects_examined": 1,
                "subjects": [{"kind": "ENTITY_KIND_EVENT_MODEL", "id": native_id("checkout-model"), "scenario_ids": []}],
                "findings": [{
                    "severity": "SEVERITY_WARNING", "code": "SYNTHETIC_MODEL_FINDING",
                    "message": "Retain this diagnostic", "subjectField": "members[0]",
                    "ruleTitle": "Synthetic model observation", "ruleCategory": "model",
                    "ruleDefaultSeverity": "SEVERITY_WARNING", "acknowledged": True,
                    "subject": {"kind": "ENTITY_KIND_EVENT_MODEL", "id": native_id("checkout-model")},
                    "evidence": [{"role": "ROLE_STALE_PIN", "field": "members[0]", "detail": "Retain this cause"}],
                }] if findings else [],
            },
            {
                "id": "model-local-scenarios", "subjects_examined": 1,
                "subjects": [{"kind": "ENTITY_KIND_COMMAND_SLICE", "id": native_id("pay", "3"),
                              "scenario_ids": ["paid", "refused"]}],
                "findings": [],
            },
        ],
    }
    return checked


def storage_response(*, analyze=False):
    checked = analysis_response() if analyze else response()
    checked["schema"] = 4
    checked["storage_key_correspondence"] = "checked"
    checked["storage_keys"] = {
        "execution": "executed", "input_scope": "exported-entries-only",
        "entries_examined": len(checked["snapshot_entries"]),
        "subjects": [
            {
                "source_role": row["source_role"], "entity_index": row["entity_index"],
                "key": row["entry"]["key"], "canonical_key": row["entry"]["key"],
                "entity": row["entry"]["entity"],
            }
            for row in checked["snapshot_entries"]
        ],
    }
    return checked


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
        self.native_arguments = []

    def arguments(self, **changes):
        values = {
            "inspector": str(self.inspector), "bundle": str(self.bundle), "issuer": str(self.issuer),
            "issuer-digest": self.pin, "requirement": self.rule["id"],
            "model": "checkout/checkout-model@1", "decision": "checkout/cancelled-payment@2",
            "slice": "checkout/pay@3", "scenario": "refused",
        }
        values.update(changes)
        arguments = []
        for key, value in values.items():
            if type(value) is bool:
                if value:
                    arguments.append("--" + key)
            else:
                arguments.extend(("--" + key, value))
        return arguments

    def command(self, **changes):
        real_run = origin._run

        def worker(argv, timeout=120):
            if argv[0] == str(self.inspector):
                self.native_arguments.append(argv)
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
        self.assertEqual(report["schema"], 2)
        self.assertEqual(report["origin"]["snapshot_entry_correspondence"], "checked")
        self.assertEqual(report["origin"]["snapshot_identity_correspondence"], "not-checked")
        self.assertEqual(report["origin"]["storage_key_correspondence"], "not-checked")
        self.assertEqual(report["origin"]["decision_snapshot_entry"], self.checked["snapshot_entries"][1])
        self.assertEqual(report["origin"]["command_slice_snapshot_entry"], self.checked["snapshot_entries"][0])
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
                     "checked", "not-executed", "declared-only", "unproved", "trusted-not-proved"):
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
                self.checked["snapshot_entries"] = snapshot_entries(self.checked["sources"])
                with self.subTest(kind=kind, change=change), self.assertRaisesRegex(ValueError, "exactly one"):
                    self.command()

    def test_scenario_is_local_to_selected_slice_and_preserves_emit(self):
        other = {"commandSlice": {"id": native_id("other", "3"), "scenarios": [{"id": "refused"}]}}
        self.checked["sources"][0]["entities"].append(other)
        self.checked["snapshot_entries"] = snapshot_entries(self.checked["sources"])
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
            ("snapshot_entry_correspondence", "not-checked"), ("sources", []),
            ("schema", 1), ("snapshot_entries", []),
            ("snapshot_identity_correspondence", "checked"), ("storage_key_correspondence", "checked"),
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

    def test_unselected_owner_identity_does_not_inherit_selector_grammar(self):
        self.checked["sources"][0]["entities"].append({
            "uiSlice": {"id": {
                "namespace": "owner namespace/external", "slug": "a" * 200,
                "version": "18446744073709551615",
            }},
        })
        self.checked["snapshot_entries"] = snapshot_entries(self.checked["sources"])
        self.assertEqual(self.command()["origin"]["command_slice"], native_id("pay", "3"))
        self.assertEqual(origin._entity_reference({"ui": {"id": native_id("screen")}})["kind"], "ENTITY_KIND_UI")
        with self.assertRaisesRegex(ValueError, "Unsupported native snapshot entity kind"):
            origin._entity_reference({"ui_slice": {"id": native_id("screen")}})

    def test_owner_snapshot_keys_are_opaque_and_proto_default_omission_is_preserved(self):
        for key in ("", "line\nbreak", "long" * 1025):
            self.checked = response()
            self.checked["snapshot_entries"][0]["entry"]["key"] = key
            with self.subTest(key_bytes=len(key.encode())):
                retained = self.command()["origin"]["command_slice_snapshot_entry"]["entry"]
                self.assertEqual(retained["key"], key)
        self.checked = response()
        del self.checked["snapshot_entries"][0]["entry"]["key"]
        retained = self.command()["origin"]["command_slice_snapshot_entry"]["entry"]
        self.assertNotIn("key", retained)
        self.checked["snapshot_entries"][1]["entry"]["key"] = ""
        with self.assertRaisesRegex(ValueError, "unique native entity"):
            self.command()

    def test_snapshot_mapping_requires_complete_unique_ordered_positions(self):
        edits = [
            lambda rows: rows.pop(),
            lambda rows: rows.append(copy.deepcopy(rows[0])),
            lambda rows: rows.reverse(),
            lambda rows: rows[0].update(entity_index=True),
            lambda rows: rows[0].update(entity_index=-1),
            lambda rows: rows[0].update(entity_index=1),
            lambda rows: rows[0].update(source_role="external"),
            lambda rows: rows[0].update(approval="approved"),
            lambda rows: rows[1]["entry"].update(key=rows[0]["entry"]["key"]),
        ]
        for index, edit in enumerate(edits):
            self.checked = response()
            edit(self.checked["snapshot_entries"])
            with self.subTest(edit=index), self.assertRaises(ValueError):
                self.command()
        self.checked = response()
        duplicate = copy.deepcopy(self.checked["sources"][0]["entities"][0])
        self.checked["sources"][1]["entities"].append(duplicate)
        self.checked["snapshot_entries"] = snapshot_entries(self.checked["sources"])
        with self.assertRaisesRegex(ValueError, "unique native entity"):
            self.command()

    def test_snapshot_mapping_rejects_malformed_or_mismatched_owner_entries(self):
        edits = [
            lambda row: row.update(entry=None),
            lambda row: row["entry"].pop("contentHash"),
            lambda row: row["entry"].update(extra="unrecognized"),
            lambda row: row["entry"].update(key=None),
            lambda row: row["entry"].update(key=17),
            lambda row: row["entry"].update(entity={}),
            lambda row: row["entry"]["entity"].update(kind="ENTITY_KIND_EVENT"),
            lambda row: row["entry"]["entity"]["id"].update(version="2"),
            lambda row: row["entry"]["entity"]["id"].update(version=3),
            lambda row: row["entry"].update(contentHash="0" * 64),
            lambda row: row.update(entity_content_hash="A" * 64),
            lambda row: row.update(entity_content_hash=None),
        ]
        for index, edit in enumerate(edits):
            self.checked = response()
            edit(self.checked["snapshot_entries"][0])
            with self.subTest(edit=index), self.assertRaises(ValueError):
                self.command()
        for invalid_id in ({}, {"namespace": "checkout", "slug": "pay", "version": True},
                           native_id("pay", "0"), dict(native_id("pay", "3"), extra="field")):
            self.checked = response()
            self.checked["sources"][0]["entities"][0]["commandSlice"]["id"] = invalid_id
            with self.subTest(native_id=invalid_id), self.assertRaises(ValueError):
                self.command()
        self.checked = response()
        self.checked["sources"][0]["entities"][0] = {"unknownEntity": {"id": native_id("pay", "3")}}
        with self.assertRaisesRegex(ValueError, "Unsupported native snapshot entity kind"):
            self.command()

    def test_native_analysis_is_explicit_and_findings_cannot_grant_authority(self):
        default = self.command()
        self.assertNotIn("--analyze", self.native_arguments[-1])
        self.assertNotIn("native_analysis", default["origin"])
        self.checked = analysis_response()
        self.state.rmdir()
        with (
            patch.object(cli, "private", side_effect=AssertionError("created state")),
            patch.object(cli, "lock", side_effect=AssertionError("created lock")),
            patch.object(cli.service, "start_service", side_effect=AssertionError("started service")),
        ):
            report = self.command(analyze=True)
        self.assertFalse(self.state.exists())
        self.assertEqual(report["schema"], 3)
        self.assertEqual(self.native_arguments[-1][-1], "--analyze")
        self.assertEqual(report["origin"]["native_model_analysis"], "executed")
        self.assertEqual(report["origin"]["native_analysis"], self.checked["native_analysis"])
        self.assertEqual(report["origin"]["native_analysis"]["verdict"], "findings")
        self.assertEqual(report["approval"], "not-established")
        self.assertEqual(report["requirement_binding"], "declared-only")
        self.assertEqual(report["requirement"]["status"], "unproved")
        self.assertEqual(report["source_correspondence"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        self.assertIn("exported closure", report["scope"])
        self.assertNotIn("No native model analysis", report["scope"])
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, False)
        self.assertIn("Retain this diagnostic", output.getvalue())
        self.assertIn("Retain this cause", output.getvalue())

    def test_analysis_schema_must_match_explicit_selection(self):
        for analyze, checked in (
            (False, analysis_response()),
            (False, dict(response(), native_analysis=analysis_response()["native_analysis"])),
            (True, response()),
            (True, {key: value for key, value in analysis_response().items() if key != "native_analysis"}),
        ):
            self.checked = checked
            with self.subTest(analyze=analyze, schema=checked["schema"]), self.assertRaises(ValueError):
                self.command(analyze=analyze)

    def test_analysis_scope_subjects_findings_and_verdict_are_consistent(self):
        edits = [
            lambda report: report["native_analysis"].update(execution="retained"),
            lambda report: report["native_analysis"].update(model=native_id("checkout-model", "2")),
            lambda report: report["native_analysis"].update(input_scope="whole-snapshot"),
            lambda report: report["native_analysis"].update(type_bindings="runtime"),
            lambda report: report["native_analysis"].update(full_rpc_parity=True),
            lambda report: report["native_analysis"].update(mathematical_verification=True),
            lambda report: report["native_analysis"].update(verdict="no-findings"),
            lambda report: report["native_analysis"].update(verdict="pass"),
            lambda report: report["native_analysis"]["suites"].pop(),
            lambda report: report["native_analysis"]["suites"].reverse(),
            lambda report: report["native_analysis"]["suites"][1].update(id="unknown"),
            lambda report: report["native_analysis"]["suites"][1].update(subjects_examined=True),
            lambda report: report["native_analysis"]["suites"][1].update(subjects_examined=0),
            lambda report: report["native_analysis"]["suites"][1]["subjects"][0]["id"].update(version="2"),
            lambda report: report["native_analysis"]["suites"][1]["subjects"][0]["scenario_ids"].pop(),
            lambda report: report["native_analysis"]["suites"][0]["findings"][0].update(approval="approved"),
            lambda report: report["native_analysis"]["suites"][0]["findings"][0].update(severity=3),
            lambda report: report["native_analysis"]["suites"][0]["findings"][0].update(evidence=["lost-typed-cause"]),
            lambda report: report["scope"].update(lens={"namespaces": ["checkout"]}),
        ]
        for index, edit in enumerate(edits):
            checked = analysis_response()
            edit(checked)
            with self.subTest(edit=index), self.assertRaises(ValueError):
                origin._analysis(checked)

    def test_analysis_requires_the_selected_slice_and_scenario_to_be_examined(self):
        self.checked = analysis_response()
        self.checked["sources"][0]["entities"][1]["eventModel"]["members"] = []
        suite = self.checked["native_analysis"]["suites"][1]
        suite["subjects_examined"], suite["subjects"] = 0, []
        self.checked["snapshot_entries"] = snapshot_entries(self.checked["sources"])
        with self.assertRaisesRegex(ValueError, "did not examine the selected"):
            self.command(analyze=True)

    def test_analysis_retains_unrelated_duplicate_scenario_ids_as_diagnostic_input(self):
        self.checked = analysis_response()
        reference = {"kind": "ENTITY_KIND_READ_MODEL_SLICE", "id": native_id("projection")}
        self.checked["sources"][0]["entities"][1]["eventModel"]["members"].append(reference)
        self.checked["sources"][0]["entities"].append({"readModelSlice": {
            "id": reference["id"], "scenarios": [{"id": "repeated"}, {"id": "repeated"}],
        }})
        suite = self.checked["native_analysis"]["suites"][1]
        suite["subjects"].append({**reference, "scenario_ids": ["repeated", "repeated"]})
        suite["subjects_examined"] = 2
        self.checked["snapshot_entries"] = snapshot_entries(self.checked["sources"])
        report = self.command(analyze=True)
        self.assertEqual(report["origin"]["native_analysis"], self.checked["native_analysis"])

    def test_analysis_with_no_findings_leaves_requirement_implementation_unproved(self):
        self.checked = analysis_response(findings=False)
        report = self.command(analyze=True)
        self.assertEqual(report["origin"]["native_analysis"]["verdict"], "no-findings")
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(report["requirement"], {"id": self.rule["id"], "status": "unproved"})
        self.assertEqual(report["approval"], "not-established")

    def test_native_opt_in_options_reject_truthy_nonbooleans_before_execution(self):
        with patch.object(origin, "_run", side_effect=AssertionError("native execution")):
            for options in ({"analyze": "false"}, {"check_storage_keys": 1}, {"check_storage_keys": "yes"}):
                with self.subTest(options=options), self.assertRaisesRegex(ValueError, "explicit boolean"):
                    origin._inspect(self.inspector, self.bundle, self.issuer, **options)

    def test_storage_key_checks_are_explicit_and_retain_selected_owner_evidence(self):
        default = self.command()
        self.assertNotIn("--check-storage-keys", self.native_arguments[-1])
        self.assertNotIn("storage_keys", default["origin"])
        self.checked = storage_response()
        self.state.rmdir()
        with (
            patch.object(cli, "private", side_effect=AssertionError("created state")),
            patch.object(cli, "lock", side_effect=AssertionError("created lock")),
            patch.object(cli.service, "start_service", side_effect=AssertionError("started service")),
        ):
            report = self.command(**{"check-storage-keys": True})
        self.assertFalse(self.state.exists())
        self.assertEqual(self.native_arguments[-1][-1], "--check-storage-keys")
        self.assertEqual(report["schema"], 4)
        self.assertEqual(report["origin"]["storage_keys"], self.checked["storage_keys"])
        self.assertEqual(report["origin"]["decision_storage_key"], self.checked["storage_keys"]["subjects"][1])
        self.assertEqual(report["origin"]["command_slice_storage_key"], self.checked["storage_keys"]["subjects"][0])
        self.assertEqual(report["origin"]["storage_key_correspondence"], "checked")
        self.assertEqual(report["origin"]["snapshot_identity_correspondence"], "not-checked")
        self.assertEqual(report["origin"]["native_model_analysis"], "not-executed")
        self.assertEqual(report["approval"], "not-established")
        self.assertEqual(report["requirement_binding"], "declared-only")
        self.assertEqual(report["source_correspondence"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        self.assertIn("canonical storage codec", report["scope"])
        self.assertIn("whole stored snapshot ID was not recomputed", report["scope"])
        self.assertNotIn("Entry keys remain opaque", report["scope"])

    def test_storage_keys_combine_with_analysis_without_implicit_execution_or_scope_widening(self):
        self.checked = storage_response(analyze=True)
        report = self.command(analyze=True, **{"check-storage-keys": True})
        self.assertEqual(report["schema"], 4)
        self.assertEqual(self.native_arguments[-1][-2:], ["--analyze", "--check-storage-keys"])
        self.assertEqual(report["origin"]["native_analysis"], self.checked["native_analysis"])
        self.assertEqual(report["origin"]["native_model_analysis"], "executed")
        self.assertEqual(report["origin"]["storage_keys"], self.checked["storage_keys"])
        self.assertFalse(report["mathematical_verification"])
        self.checked = storage_response()
        self.checked["scope"]["lens"] = {"namespaces": ["checkout"]}
        report = self.command(**{"check-storage-keys": True})
        self.assertEqual(report["origin"]["scope"], self.checked["scope"])
        self.assertNotIn("native_analysis", report["origin"])
        self.assertEqual(report["origin"]["storage_key_correspondence"], "checked")
        self.checked = storage_response(analyze=True)
        self.checked["scope"]["lens"] = {"namespaces": ["checkout"]}
        with self.assertRaisesRegex(ValueError, "unrestricted"):
            self.command(analyze=True, **{"check-storage-keys": True})

    def test_storage_schema_and_evidence_must_match_requested_flags(self):
        cases = [
            ({}, storage_response()),
            ({}, dict(response(), storage_keys=storage_response()["storage_keys"])),
            ({"check-storage-keys": True}, response()),
            ({"analyze": True, "check-storage-keys": True}, analysis_response()),
            ({"analyze": True}, storage_response(analyze=True)),
            ({"analyze": True, "check-storage-keys": True}, storage_response()),
            ({"check-storage-keys": True}, storage_response(analyze=True)),
        ]
        missing = storage_response()
        del missing["storage_keys"]
        cases.append(({"check-storage-keys": True}, missing))
        for flags, checked in cases:
            self.checked = checked
            with self.subTest(flags=flags, schema=checked["schema"]), self.assertRaises(ValueError):
                self.command(**flags)
        for key, value in (("storage_key_correspondence", "not-checked"),
                           ("snapshot_identity_correspondence", "checked")):
            self.checked = storage_response()
            self.checked[key] = value
            with self.subTest(field=key), self.assertRaises(ValueError):
                self.command(**{"check-storage-keys": True})

    def test_storage_key_evidence_requires_complete_ordered_exact_owner_correspondence(self):
        edits = [
            lambda record: record.update(execution="retained"),
            lambda record: record.update(input_scope="whole-snapshot"),
            lambda record: record.update(entries_examined=True),
            lambda record: record.update(entries_examined=0),
            lambda record: record["subjects"].pop(),
            lambda record: record["subjects"].append(copy.deepcopy(record["subjects"][0])),
            lambda record: record["subjects"].reverse(),
            lambda record: record["subjects"][0].update(source_role="external"),
            lambda record: record["subjects"][0].update(entity_index=True),
            lambda record: record["subjects"][0].update(entity_index=1),
            lambda record: record["subjects"][0].update(key="another-entry"),
            lambda record: record["subjects"][0].update(canonical_key="another-canonical-entry"),
            lambda record: record["subjects"][0].update(canonical_key=17),
            lambda record: record["subjects"][0].update(entity={}),
            lambda record: record["subjects"][0].update(entity={"kind": "ENTITY_KIND_EVENT", "id": native_id("pay", "3")}),
            lambda record: record["subjects"][0].update(extra="unrecognized"),
        ]
        for index, edit in enumerate(edits):
            checked = storage_response()
            edit(checked["storage_keys"])
            with self.subTest(edit=index), self.assertRaises(ValueError):
                origin._storage_keys(checked)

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
        self.assertEqual(result["origin"]["snapshot_entry_correspondence"], "checked")
        self.assertEqual(result["origin"]["snapshot_identity_correspondence"], "not-checked")
        self.assertEqual(result["origin"]["storage_key_correspondence"], "not-checked")
        for field, kind, native_id_value in (
            ("decision_snapshot_entry", "ENTITY_KIND_DECISION", native_id("cancelled-payment", "2")),
            ("command_slice_snapshot_entry", "ENTITY_KIND_COMMAND_SLICE", native_id("pay", "3")),
        ):
            expected_entry = next(
                row for row in owner["snapshot_entries"]
                if row["entry"]["entity"] == {"kind": kind, "id": native_id_value}
            )
            self.assertEqual(result["origin"][field], expected_entry)
            self.assertEqual(expected_entry["entity_content_hash"], expected_entry["entry"]["contentHash"])
        self.assertEqual(result["origin"]["native_verification_execution"], "executed")
        self.assertEqual(result["origin"]["native_model_analysis"], "not-executed")
        self.assertFalse(result["mathematical_verification"])


@unittest.skipUnless(
    os.environ.get("VERIFY_NATIVE_ATLAS_ANALYSIS_INSPECTOR") and os.environ.get("VERIFY_NATIVE_ATLAS_ANALYSIS_FIXTURE_DIR"),
    "Real native analysis exercise requires the feature-enabled inspector and exported public fixtures",
)
class NativeAnalysisPublicFixtureTests(NativeOriginCase):
    def test_real_native_findings_and_exact_selected_scenario_through_cli(self):
        folder = Path(os.environ["VERIFY_NATIVE_ATLAS_ANALYSIS_FIXTURE_DIR"])
        self.inspector = Path(os.environ["VERIFY_NATIVE_ATLAS_ANALYSIS_INSPECTOR"])
        self.bundle, self.issuer = folder / "bundle.json", folder / "issuer.pem"
        der = origin._run(["openssl", "pkey", "-pubin", "-in", str(self.issuer), "-outform", "DER"], 10)
        self.pin = project.digest(der)
        arguments = self.arguments(analyze=True, decision="checkout/cancelled-payment@1", **{"slice": "checkout/pay@1"})
        with patch("sys.argv", ["trogon", str(self.root), "verify", "atlas-native-origin", *arguments, "--json"]):
            report = cli.dispatch(cli.parse())
        native = json.loads((folder / "analysis-inspection.json").read_bytes())
        self.assertEqual(report["schema"], 3)
        self.assertEqual(report["origin"]["native_analysis"], native["native_analysis"])
        self.assertEqual(report["origin"]["native_analysis"]["verdict"], "findings")
        self.assertEqual(report["origin"]["native_model_analysis"], "executed")
        self.assertEqual(report["origin"]["command_slice"], native_id("pay"))
        self.assertEqual(report["origin"]["scenario"]["id"], "refused")
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(report["requirement_binding"], "declared-only")
        self.assertEqual(report["approval"], "not-established")

    def test_real_no_findings_analysis_and_default_opt_out_response(self):
        folder = Path(os.environ["VERIFY_NATIVE_ATLAS_ANALYSIS_FIXTURE_DIR"])
        self.inspector = Path(os.environ["VERIFY_NATIVE_ATLAS_ANALYSIS_INSPECTOR"])
        self.bundle, self.issuer = folder / "valid/bundle.json", folder / "valid/issuer.pem"
        der = origin._run(["openssl", "pkey", "-pubin", "-in", str(self.issuer), "-outform", "DER"], 10)
        self.pin = project.digest(der)
        arguments = self.arguments(analyze=True, decision="checkout/cancelled-payment@1", **{"slice": "checkout/pay@1"})
        with patch("sys.argv", ["trogon", str(self.root), "verify", "atlas-native-origin", *arguments, "--json"]):
            result = cli.dispatch(cli.parse())
        expected = json.loads((folder / "valid/analysis-inspection.json").read_bytes())
        self.assertEqual(result["origin"]["native_analysis"], expected["native_analysis"])
        self.assertEqual(result["origin"]["native_analysis"]["verdict"], "no-findings")
        self.assertEqual(result["origin"]["command_slice"], native_id("pay"))
        self.assertEqual(result["origin"]["scenario"]["id"], "refused")
        self.assertFalse(result["mathematical_verification"])
        self.assertEqual(result["requirement"]["status"], "unproved")
        self.assertEqual(result["approval"], "not-established")
        default = origin._inspect(self.inspector, folder / "bundle.json", folder / "issuer.pem")
        self.assertEqual(default["schema"], 2)
        self.assertNotIn("native_analysis", default)


@unittest.skipUnless(
    os.environ.get("VERIFY_NATIVE_ATLAS_STORAGE_INSPECTOR") and os.environ.get("VERIFY_NATIVE_ATLAS_STORAGE_FIXTURE_DIR"),
    "Real canonical key exercise requires the native-storage inspector and exported public fixture",
)
class NativeStoragePublicFixtureTests(NativeOriginCase):
    def test_real_canonical_keys_through_public_cli_and_unchanged_default(self):
        folder = Path(os.environ["VERIFY_NATIVE_ATLAS_STORAGE_FIXTURE_DIR"])
        self.inspector = Path(os.environ["VERIFY_NATIVE_ATLAS_STORAGE_INSPECTOR"])
        self.bundle, self.issuer = folder / "bundle.json", folder / "issuer.pem"
        der = origin._run(["openssl", "pkey", "-pubin", "-in", str(self.issuer), "-outform", "DER"], 10)
        self.pin = project.digest(der)
        arguments = self.arguments(**{"check-storage-keys": True})
        with patch("sys.argv", ["trogon", str(self.root), "verify", "atlas-native-origin", *arguments, "--json"]):
            report = cli.dispatch(cli.parse())
        native = json.loads((folder / "storage-inspection.json").read_bytes())
        self.assertEqual(report["schema"], 4)
        self.assertEqual(report["origin"]["storage_keys"], native["storage_keys"])
        for field, kind, expected_id in (
            ("decision_storage_key", "ENTITY_KIND_DECISION", native_id("cancelled-payment", "2")),
            ("command_slice_storage_key", "ENTITY_KIND_COMMAND_SLICE", native_id("pay", "3")),
        ):
            subject = report["origin"][field]
            self.assertEqual(subject["entity"], {"kind": kind, "id": expected_id})
            self.assertEqual(subject["key"], subject["canonical_key"])
            self.assertIn(subject, native["storage_keys"]["subjects"])
        self.assertEqual(report["origin"]["storage_key_correspondence"], "checked")
        self.assertEqual(report["origin"]["snapshot_identity_correspondence"], "not-checked")
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(report["approval"], "not-established")
        default = origin._inspect(self.inspector, self.bundle, self.issuer)
        self.assertEqual(default["schema"], 2)
        self.assertNotIn("storage_keys", default)
        self.assertEqual(default["storage_key_correspondence"], "not-checked")


@unittest.skipUnless(
    os.environ.get("VERIFY_NATIVE_ATLAS_STORAGE_ANALYSIS_INSPECTOR")
    and os.environ.get("VERIFY_NATIVE_ATLAS_STORAGE_ANALYSIS_FIXTURE_DIR"),
    "Combined real analysis and key exercise requires both native features and the combined fixture",
)
class NativeStorageAnalysisPublicFixtureTests(NativeOriginCase):
    def test_real_canonical_keys_and_native_analysis_share_exact_origin(self):
        folder = Path(os.environ["VERIFY_NATIVE_ATLAS_STORAGE_ANALYSIS_FIXTURE_DIR"])
        self.inspector = Path(os.environ["VERIFY_NATIVE_ATLAS_STORAGE_ANALYSIS_INSPECTOR"])
        self.bundle, self.issuer = folder / "bundle.json", folder / "issuer.pem"
        der = origin._run(["openssl", "pkey", "-pubin", "-in", str(self.issuer), "-outform", "DER"], 10)
        self.pin = project.digest(der)
        arguments = self.arguments(
            analyze=True, decision="checkout/cancelled-payment@1", **{"slice": "checkout/pay@1", "check-storage-keys": True},
        )
        with patch("sys.argv", ["trogon", str(self.root), "verify", "atlas-native-origin", *arguments, "--json"]):
            report = cli.dispatch(cli.parse())
        native = json.loads((folder / "storage-inspection.json").read_bytes())
        self.assertEqual(report["schema"], 4)
        self.assertEqual(report["origin"]["storage_keys"], native["storage_keys"])
        self.assertEqual(report["origin"]["native_analysis"], native["native_analysis"])
        self.assertEqual(report["origin"]["native_analysis"]["verdict"], "no-findings")
        self.assertEqual(report["origin"]["command_slice"], native_id("pay"))
        self.assertEqual(report["origin"]["scenario"]["id"], "refused")
        self.assertEqual(report["origin"]["snapshot_identity_correspondence"], "not-checked")
        self.assertEqual(report["requirement_binding"], "declared-only")
        self.assertFalse(report["mathematical_verification"])
