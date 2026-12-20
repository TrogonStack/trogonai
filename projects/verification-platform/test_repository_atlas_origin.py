"""Exercise actual adapter signatures with a public synthetic packet, not a native owner run."""

from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import shutil
import shlex
import subprocess
import sys
from unittest.mock import patch

import repository_atlas_origin as origin
import repository_checks
import repository_cli as cli
import repository_project as project
import repository_requirements
from test_repository_project import RepositoryCase

FIXTURE = Path(__file__).parent / "fixtures/atlas-origin"


class AtlasOriginTests(RepositoryCase):
    def setUp(self):
        super().setUp()
        project.initialize(self.root, "sample", "checks", [])
        self.rule = {
            "id": "removed-stays-removed",
            "given": "The schedule has been removed",
            "when": "A client requests resume",
            "then": "The schedule remains removed",
            "checks": [],
            "implementation": [],
            "assumptions": [],
            "unknowns": ["How should an administrator resolve an inconsistent history?"],
        }
        self.manifest = self.root / repository_requirements.MANIFEST
        self.manifest.write_text(json.dumps({"version": 1, "requirements": [self.rule]}))
        self.commit()
        self.design = self.home / "design"
        shutil.copytree(FIXTURE, self.design)
        public_der = subprocess.run(
            ["openssl", "pkey", "-pubin", "-in", self.design / "issuer.pem", "-outform", "DER"],
            capture_output=True,
            check=True,
        ).stdout
        self.issuer = project.digest(public_der)

    def command(self, *flags, issuer=None, scenario="removed", requirement=None, design=None):
        argv = [
            "trogon", str(self.root), "verify", "atlas-origin",
            "--design", str(design or self.design),
            "--issuer-digest", self.issuer if issuer is None else issuer,
            "--requirement", requirement or self.rule["id"],
            "--scenario", scenario,
            *flags,
        ]
        with patch("sys.argv", argv):
            return cli.dispatch(cli.parse())

    def test_real_signature_and_explicit_pin_bind_only_an_unproved_declared_origin(self):
        self.state.rmdir()
        with (
            patch.object(cli, "private", side_effect=AssertionError("created verification state")),
            patch.object(cli, "lock", side_effect=AssertionError("created command lock")),
            patch.object(cli.service, "start_service", side_effect=AssertionError("started service")),
            patch.object(repository_checks, "run", side_effect=AssertionError("executed checks")),
        ):
            report = self.command("--json")
        self.assertFalse(self.state.exists())
        self.assertEqual(report["schema"], 1)
        self.assertEqual(report["stage"], "atlas-origin")
        self.assertEqual(report["commit"], self.git("rev-parse", "HEAD").decode().strip())
        self.assertEqual(report["requirement"], {"id": self.rule["id"], "status": "unproved"})
        self.assertEqual(report["origin"]["issuer_digest"], self.issuer)
        self.assertEqual(report["origin"]["scenario"], "removed")
        self.assertEqual(report["origin"]["authenticity"], "authenticated")
        self.assertEqual(report["origin"]["trust"], "provided-issuer-pin")
        self.assertEqual(report["origin"]["owner_verification"], "retained-record")
        self.assertEqual(report["origin"]["native_checker_execution"], "not-executed")
        self.assertEqual(report["origin"]["event_model"], {
            "namespace": "scheduler", "slug": "resume-schedule-model", "version": "1",
        })
        self.assertEqual(report["origin"]["command_slice"], {
            "namespace": "scheduler", "slug": "resume", "version": "1",
        })
        self.assertEqual(report["approval"], "not-established")
        self.assertEqual(report["requirement_binding"], "declared-only")
        self.assertEqual(report["source_correspondence"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(report["inspector"]["correctness"], "trusted-not-proved")
        self.assertTrue(report["inspector"]["openssl_version"].startswith(("OpenSSL ", "LibreSSL ")))
        self.assertEqual(len(report["inspector"]["inputs"]), len(origin.INSPECTOR_FILES))
        for name in origin.INSPECTOR_FILES:
            key = "projects/verification-platform/" + name
            self.assertEqual(report["inspector"]["inputs"][key], project.digest((origin.HERE / name).read_bytes()))
        for name in origin.FILES:
            self.assertEqual(report["origin"]["artifacts"][name], project.digest((self.design / name).read_bytes()))
        self.assertEqual(report, self.command())
        paused = self.command(scenario="paused")
        self.assertEqual(paused["origin"]["scenario"], "paused")
        self.assertEqual(paused["origin"]["artifacts"], report["origin"]["artifacts"])

    def test_text_and_json_preserve_the_same_authority_and_source_boundaries(self):
        report = self.command()
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, False)
        text = output.getvalue()
        for expected in (
            report["commit"], report["tree"], report["config"], report["manifest"]["sha256"],
            report["scope"], report["requirement"]["id"], report["origin"]["design_ref"],
            self.issuer, "scheduler/resume-schedule-model@1", "scheduler/resume@1",
            "removed", "authenticated", "retained-record", "not-executed", "not-established",
            "declared-only", "unproved", "False", *report["origin"]["artifacts"].values(),
            report["inspector"]["openssl_version"], report["inspector"]["correctness"],
            *report["inspector"]["inputs"].values(),
        ):
            self.assertIn(expected, text)
        self.assertNotIn(str(self.design), text)
        self.assertNotIn(str(self.root), text)
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, True)
        self.assertEqual(json.loads(output.getvalue()), report)

    def test_wrong_pin_and_wrong_external_project_are_refused(self):
        with self.assertRaisesRegex(ValueError, "issuer does not match"):
            self.command(issuer="0" * 64)
        config = json.loads(self.config.read_bytes())
        config["project"] = "another"
        self.config.write_text(json.dumps(config))
        self.commit()
        with self.assertRaisesRegex(ValueError, "Unsupported or invalid"):
            self.command()
        for bad in ("", self.issuer.upper(), "0" * 63, "0" * 65, "issuer from packet"):
            with self.subTest(issuer=bad), self.assertRaisesRegex(ValueError, "independently obtained"):
                self.command(issuer=bad)

    def test_altered_bundle_signature_and_retained_owner_record_fail_real_adapter_checks(self):
        for name, change in (
            ("atlas.json", lambda data: {**data, "manifests": data["manifests"] + "changed"}),
            ("atlas.json", lambda data: {**data, "signature": {**data["signature"], "value": "AA=="}}),
            ("atlas.json", lambda data: {**data, "scope": {**data["scope"], "branch": "other"}}),
            ("verification.json", lambda data: {**data, "data": {**data["data"], "complete": False}}),
        ):
            with self.subTest(name=name):
                path = self.design / name
                original = path.read_bytes()
                try:
                    path.write_text(json.dumps(change(json.loads(original))))
                    with self.assertRaisesRegex(ValueError, "Unsupported or invalid"):
                        self.command()
                finally:
                    path.write_bytes(original)

    def test_unsupported_scenario_and_invalid_unselected_requirement_cannot_reach_inspection(self):
        with self.assertRaises(SystemExit):
            self.command(scenario="checkout")
        bad = {**self.rule, "id": "another", "checks": ["unknown"]}
        self.manifest.write_text(json.dumps({"version": 1, "requirements": [self.rule, bad]}))
        self.commit()
        with (
            patch.object(origin, "_inspect", side_effect=AssertionError("inspected before complete validation")),
            self.assertRaisesRegex(ValueError, "configured check IDs"),
        ):
            self.command()

    def test_duplicate_json_keys_missing_files_and_links_are_rejected(self):
        for name in ("atlas.json", "verification.json"):
            path = self.design / name
            original = path.read_bytes()
            try:
                path.write_text('{"format":"first","format":"second"}')
                with self.subTest(name=name), self.assertRaisesRegex(ValueError, "Duplicate"):
                    self.command()
            finally:
                path.write_bytes(original)
        for name, limit in origin.FILES.items():
            path = self.design / name
            original = path.read_bytes()
            try:
                path.unlink()
                with self.subTest(name=name, case="missing"), self.assertRaisesRegex(ValueError, "Missing or invalid"):
                    self.command()
                path.symlink_to(FIXTURE.resolve() / name)
                with self.subTest(name=name, case="linked"), self.assertRaisesRegex(ValueError, "unlinked"):
                    self.command()
                path.unlink()
                path.write_bytes(b"x" * (limit + 1))
                with self.subTest(name=name, case="oversized"), self.assertRaisesRegex(ValueError, "Missing or invalid"):
                    self.command()
            finally:
                if path.is_symlink():
                    path.unlink()
                path.write_bytes(original)
        public = self.design / "issuer.pem"
        original = public.read_bytes()
        try:
            public.write_bytes(b"not an SPKI public key")
            with (
                patch.object(origin, "_inspect", side_effect=AssertionError("inspected nonpublic input")),
                self.assertRaisesRegex(ValueError, "only the issuer's SPKI public key"),
            ):
                self.command()
        finally:
            public.write_bytes(original)
        linked = self.home / "linked"
        linked.symlink_to(self.design, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "unlinked Atlas design directory"):
            self.command(design=linked)

    def test_a_changed_source_packet_is_detected_after_a_successful_snapshot_check(self):
        original_inspect = origin._inspect
        path = self.design / "verification.json"
        original = path.read_bytes()

        def inspect_then_change(*args):
            checked = original_inspect(*args)
            path.write_bytes(original + b"\n")
            return checked

        try:
            with (
                patch.object(origin, "_inspect", side_effect=inspect_then_change),
                self.assertRaisesRegex(ValueError, "packet changed during inspection"),
            ):
                self.command()
        finally:
            path.write_bytes(original)
        self.assertEqual(self.command()["origin"]["authenticity"], "authenticated")

    def test_failed_openssl_version_probe_is_unavailable_before_packet_validation(self):
        tools = self.home / "broken-tools"
        tools.mkdir()
        log = self.home / "probe-arguments"
        program = tools / "openssl"
        program.write_text(
            "#!/bin/sh\n"
            "printf '%s\\n' \"$1\" >> " + shlex.quote(str(log)) + "\n"
            'if [ "$1" = version ]; then exit 17; fi\n'
            "exit 18\n"
        )
        program.chmod(0o755)
        with (
            patch.dict(os.environ, {"PATH": str(tools) + os.pathsep + os.environ.get("PATH", "")}),
            self.assertRaisesRegex(ValueError, "^Atlas inspection tool unavailable: openssl$"),
        ):
            self.command()
        self.assertEqual(log.read_text().splitlines(), ["version"])

    def test_worker_receives_no_signing_or_credential_environment_and_never_exposes_child_logs(self):
        names = ("SSH_AUTH_SOCK", "NATS_CREDS", "GITHUB_TOKEN", "OPENSSL_CONF", "PYTHONPATH", "ATLAS_SIGNING_KEY")
        response = subprocess.CompletedProcess([], 1, b"child output", b"private child diagnostic")
        with (
            patch.dict(os.environ, {
                **dict.fromkeys(names, "not-forwarded"),
                "MISE_AUTO_INSTALL": "1",
                "MISE_EXEC_AUTO_INSTALL": "1",
                "MISE_OFFLINE": "0",
            }),
            patch.object(origin.subprocess, "run", return_value=response) as invoked,
            self.assertRaisesRegex(ValueError, "^Unsupported or invalid retained Atlas design packet$"),
        ):
            origin._inspect(self.design, "sample", self.issuer)
        self.assertTrue(set(names).isdisjoint(invoked.call_args.kwargs["env"]))
        readonly = {"MISE_AUTO_INSTALL": "0", "MISE_EXEC_AUTO_INSTALL": "0", "MISE_OFFLINE": "1"}
        self.assertEqual(
            {name: invoked.call_args.kwargs["env"].get(name) for name in readonly},
            readonly,
        )
        self.assertEqual(set(invoked.call_args.kwargs["env"]) - {"PATH", "TMPDIR", *readonly}, set())
        self.assertEqual(invoked.call_args.args[0][:2], [sys.executable, "-IB"])
        with patch.dict(os.environ, {"PATH": str(self.home / "unavailable-tools")}):
            with self.assertRaisesRegex(ValueError, "^Atlas inspection tool unavailable: openssl$"):
                origin._inspect(self.design, "sample", self.issuer)
        with patch.object(origin.subprocess, "run", side_effect=subprocess.TimeoutExpired("worker", 120)):
            with self.assertRaisesRegex(ValueError, "^Atlas design inspection did not complete$"):
                origin._inspect(self.design, "sample", self.issuer)
