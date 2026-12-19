"""Repository CLI boundaries for the signed Scheduler operator."""

import json
import os
import shutil
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import call, patch

import repository_scheduler as scheduler
from integrations.local import run
from integrations.test_build import builder, request
from repository_project import digest, encode
from repository_scheduler import Scheduler


class SchedulerTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.session = Path(tmp.name).resolve()
        self.binding = request()
        self.cli = Scheduler(scheduler.release.ROOT, self.session, self.binding["project"], "judge", 9152)
        self.pin = {"project": self.cli.project, "incarnation": self.binding["incarnation"]}
        (self.session / "journal.json").write_bytes(encode(self.pin))
        (self.session / "reviews").mkdir()
        self.view = dict(
            self.pin,
            mode="operator",
            position=7,
            head=12,
            busy=False,
            progress=None,
            policy=self.binding["policy"],
            receipts=[],
            events=[],
            lifecycle=[],
            withdrawn=[],
            route_expired=False,
            target_unavailable=False,
            target=None,
        )

    def pending(self, role="design-reviewer"):
        actor = "workflow-verifier" if role == "verifier" else self.cli.reviewer
        review = {
            "role": role,
            "actor": actor,
            "head": self.view["head"],
            "policy": self.view["policy"],
            "incarnation": self.view["incarnation"],
            "command": {"project": self.cli.project, "id": "wf-accept"},
        }
        document = json.dumps(review, indent=2)
        self.view["progress"] = {
            "position": 7,
            "role": role,
            "reviewer": actor,
            "review": document,
            "stage": "design",
        }
        return document.encode()

    def test_submit_resumes_pinned_journal_and_keeps_current_review(self):
        for position in (0, 7):
            before = dict(self.view, progress=None, position=position)
            self.pending()
            with patch.object(Scheduler, "_http", side_effect=[before, None, self.view, self.view]) as http:
                self.assertEqual(self.cli.submit(), self.cli.submit())
                self.assertEqual(
                    http.call_args_list,
                    [
                        call("/api/project"),
                        call("/api/action", dict(self.pin, position=position, stage="", intent="resume")),
                        call("/api/project"),
                        call("/api/project"),
                    ],
                )

    def test_refuse_wrong_operator_and_stale_review(self):
        self.pending()
        for change in (
            {"mode": "observe"},
            {"project": "wrong"},
            {"incarnation": "other"},
            {"head": 13},
            {"policy": "stale"},
            {"progress": dict(self.view["progress"], reviewer="other")},
        ):
            with (
                self.subTest(change=change),
                patch.object(Scheduler, "_http", return_value={**self.view, **change}),
                self.assertRaises(ValueError),
            ):
                self.cli.status()

    def test_wait_for_inflight_install_before_treating_missing_target_as_a_failure(self):
        installing = dict(self.view, busy=True, progress=None, target_unavailable=True)
        status = self.cli._status(installing)
        self.assertEqual(status["stage"], "processing")
        self.assertTrue(status["busy"])
        self.assertIsNone(status["review"])
        self.assertEqual(self.cli._status(dict(installing, busy=False))["stage"], "blocked")
        self.assertEqual(self.cli._status(dict(installing, withdrawn=["proof"]))["stage"], "blocked")

    def test_never_offer_review_or_resume_during_restriction_or_transition(self):
        document = self.pending()
        for change in (
            {"busy": True},
            {"position": 8},
            {"lifecycle": [{"held": True}]},
            {"withdrawn": ["proof"]},
            {"target_unavailable": True},
            {"route_expired": True},
            {"receipts": [{"refusal": "denied"}]},
        ):
            with (
                self.subTest(change=change),
                patch.object(Scheduler, "_http", return_value={**self.view, **change}),
            ):
                self.assertIsNone(self.cli.status()["review"])
                with self.assertRaises(ValueError):
                    self.cli.submit()
                with self.assertRaises(ValueError):
                    self.cli.approve(document, b"invalid")

    @unittest.skipUnless(
        all(shutil.which(t) for t in ("ssh-add", "ssh-agent", "ssh-keygen", "openssl")),
        "OpenSSH and OpenSSL required",
    )
    def test_approval_matches_exact_request_identity_and_live_head(self):
        document = self.pending()
        review = self.session / "reviews/wf-accept-12.json"
        signature = review.with_suffix(".json.sig")
        review.write_bytes(document)
        with builder() as key:
            shutil.copyfile(key, self.session / "reviewer.pub")
            signed = run(
                ["ssh-keygen", "-Y", "sign", "-n", "trogon-verification-review-v1", "-f", key], data=document
            )
        with builder() as other:
            shutil.copyfile(other, self.session / "verifier.pub")
            wrong = run(
                ["ssh-keygen", "-Y", "sign", "-n", "trogon-verification-review-v1", "-f", other], data=document
            )
        with patch.object(Scheduler, "_http", return_value=self.view):
            for data, proof in ((document + b"\n", signed), (document, wrong)):
                with self.assertRaises(ValueError):
                    self.cli.approve(data, proof)
            signature.symlink_to(review)
            with self.assertRaises(ValueError):
                self.cli.approve(document, signed)
            signature.unlink()
        advanced = dict(self.view, position=8, head=13, busy=True)
        with patch.object(Scheduler, "_http", side_effect=[self.view, advanced]), self.assertRaises(ValueError):
            self.cli.approve(document, signed)
        self.assertFalse(signature.exists())
        with patch.object(Scheduler, "_http", side_effect=[self.view, self.view, advanced]):
            self.assertEqual(self.cli.approve(document, signed)["stage"], "processing")
        self.assertEqual(signature.read_bytes(), signed)

    def test_build_waits_for_matching_request_before_calling_builder(self):
        self.view["progress"] = {"position": 7, "stage": "build", "build": self.binding}
        with (
            patch.object(Scheduler, "_http", return_value=self.view),
            patch.object(Scheduler, "_artifact") as artifact,
        ):
            self.assertEqual(self.cli.status()["stage"], "processing")
            (self.session / "request.json").write_bytes(encode(dict(self.binding, commit="e" * 40)))
            with self.assertRaisesRegex(ValueError, "request changed"):
                self.cli.build()
            artifact.assert_not_called()

    def test_compile_stages_output_and_rechecks_journal_before_delivery(self):
        self.view["progress"] = {"position": 7, "stage": "build", "build": self.binding}
        (self.session / "request.json").write_bytes(encode(self.binding))
        changed = dict(self.view, position=8, head=13, progress=None)
        destination = self.session / "build"

        def compile_component(args, *, cwd, env, data, timeout):
            self.assertIn("compile", args)
            self.assertIn("SSH_AUTH_SOCK", env)
            self.assertEqual(data, encode(self.binding))
            output = args[args.index("--output") + 1]
            self.assertFalse(destination.exists())
            output.mkdir()
            (output / "provenance.json").write_bytes(b"proof")
            return encode({"statement": {"request": self.binding}})

        with (
            patch.dict(os.environ, {"SSH_AUTH_SOCK": "unused"}),
            patch.object(scheduler, "run", compile_component),
        ):
            with (
                patch.object(Scheduler, "_http", side_effect=[self.view, changed]),
                self.assertRaises(ValueError),
            ):
                self.cli.build()
            self.assertFalse(destination.exists())
            with patch.object(Scheduler, "_http", side_effect=[self.view, self.view, changed]):
                self.assertEqual(self.cli.build()["head"], 13)
            self.assertEqual((destination / "provenance.json").read_bytes(), b"proof")
            with patch.object(Scheduler, "_http", return_value=self.view), self.assertRaises(ValueError):
                self.cli.build()

    def completed(self):
        (self.session / "request.json").write_bytes(encode(self.binding))
        output = self.session / "build"
        output.mkdir()
        (output / "provenance.json").write_bytes(b"proof")
        artifact = digest(b"component")
        self.view.update(
            progress={"position": 7, "stage": "complete"},
            receipts=[
                {"event": "BuildRecorded", "refusal": ""},
                {"event": "DeploymentCompleted", "refusal": ""},
            ],
            events=[{"pins": [{"digest": artifact}, {"digest": digest(b"proof")}]}, {"pins": []}],
            target={
                "phase": "routed",
                "passed": True,
                "expires_at": int(time.time()) + 90,
                "generation": 2,
                "deployment_ref": digest(b"deployment"),
                "artifact_ref": artifact,
            },
        )
        return {"artifact": artifact, "tree": "a" * 40, "request": self.binding}

    def test_release_requires_live_route_and_journaled_build(self):
        statement = self.completed()
        target = self.view["target"]
        with patch.object(Scheduler, "_artifact", return_value=statement):
            for change in (
                {"target": dict(target, expires_at=0)},
                {"target": dict(target, phase="installed")},
                {"withdrawn": ["design-proof"]},
                {"events": [{"pins": []}, {"pins": []}]},
            ):
                with patch.object(Scheduler, "_http", return_value={**self.view, **change}) as http:
                    with self.assertRaises(ValueError):
                        self.cli.release()
                    http.assert_called_once_with("/api/project")
            with (
                patch.object(Scheduler, "_http", side_effect=[self.view, self.view, ValueError("stale route")]),
                self.assertRaisesRegex(ValueError, "stale route"),
            ):
                self.cli.release()
            with patch.object(Scheduler, "_http", side_effect=[self.view, self.view, None]) as http:
                output = self.cli.release()
                self.assertEqual(output["scope"], "local-qualification")
                self.assertEqual(output["tree"], statement["tree"])
                self.assertNotIn("merged", output)
                http.assert_called_with(
                    "/api/scheduler/route",
                    dict(
                        self.pin,
                        generation=2,
                        position=7,
                        artifact=statement["artifact"],
                        deployment=target["deployment_ref"],
                        expires_at=target["expires_at"],
                    ),
                )

    def test_merged_qualification_binds_checkout_tree_and_retained_receipt(self):
        statement = self.completed()
        merged = self.session / "checkout"
        script = Path("projects/verification-platform/merged.py")
        (merged / script.parent).mkdir(parents=True)
        shutil.copyfile(self.cli.root / script, merged / script)
        store = self.session / "merged"
        store.mkdir()
        report = {
            "base": self.binding["revision"],
            "merged": "c" * 40,
            "tree": statement["tree"],
            "candidate": self.binding["candidate_digest"],
        }
        receipt = digest(encode(report))
        results = [
            os.fsencode(merged),
            statement["tree"].encode(),
            b"",
            b"H file",
            report["merged"].encode(),
            encode(dict(report, receipt=receipt)),
        ]
        with (
            patch.object(Scheduler, "_artifact", return_value=statement),
            patch.object(Scheduler, "_http", return_value=self.view),
        ):
            with self.assertRaises(ValueError):
                self.cli.release(self.cli.root)
            with (
                patch.object(scheduler, "run", side_effect=[os.fsencode(merged), b"wrong"]),
                self.assertRaises(ValueError),
            ):
                self.cli.release(merged)
            (store / receipt).write_bytes(b"wrong")
            with patch.object(scheduler, "run", side_effect=results), self.assertRaises(ValueError):
                self.cli.release(merged)
            (store / receipt).write_bytes(encode(report))
            with patch.object(scheduler, "run", side_effect=results) as commands:
                output = self.cli.release(merged)
                self.assertEqual(output["receipt"], receipt)
                self.assertEqual(output["merged"], report["merged"])
                self.assertIn("run", commands.call_args.args[0])
                self.assertEqual(commands.call_args.kwargs["cwd"], merged)
                self.assertNotIn("SSH_AUTH_SOCK", commands.call_args.kwargs["env"])
