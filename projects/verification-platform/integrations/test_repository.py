"""Opt-in integration across Git, Lean, detached reviews, JetStream and the live dashboard."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from urllib.request import urlopen

if __package__:
    from .local import ROOT, digest, port
    from .test_build import builder
else:
    from local import ROOT, digest, port
    from test_build import builder

CLI = ROOT / "projects/verification-platform/bin/trogon"


class Checkout(unittest.TestCase):
    def cmd(self, args, role=None, fail=False):
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(("SSH_", "NATS_", "VERIFY_SHARED_", "VERIFY_DASHBOARD_"))
        }
        if role:
            env["SSH_AUTH_SOCK"] = self.agents[role]
        p = subprocess.run(
            args,
            cwd=self.repo,
            env=env,
            capture_output=True,
            check=False,
            timeout=3300 if "build" in args else 240,
        )
        if fail:
            self.assertNotEqual(p.returncode, 0)
            return p.stderr
        self.assertEqual(p.returncode, 0, p.stderr.decode()[:800])
        return p.stdout

    def invoke(self, *args, **options):
        raw = self.cmd([CLI, "verify", *args, "--json"], **options)
        return raw if options.get("fail") else json.loads(raw)

    def view(self):
        with urlopen(self.url, timeout=10) as response:
            return json.load(response)

    def enroll(self, *roles):
        self.trust = self.home / "trust"
        self.trust.mkdir(mode=0o700)
        self.agents = {}
        for role in roles:
            public = self.enterContext(builder())
            self.agents[role] = os.environ["SSH_AUTH_SOCK"]
            shutil.copyfile(public, self.trust / (role + ".pub"))
        self.number = str(port())
        self.url = f"http://127.0.0.1:{self.number}/api/project"
        self.addCleanup(self.invoke, "stop")


@unittest.skipUnless(os.environ.get("VERIFY_REPOSITORY") == "1", "requires the native service, Lean and NATS")
class RepositoryTest(Checkout):
    def setUp(self):
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        original = self.home / "source"
        original.mkdir()
        self.repo = original
        self.cmd(["git", "init", "--quiet"])
        self.invoke("init", "--project", "repo-test", "--example")
        self.cmd(["git", "add", "."])
        self.cmd(
            [
                "git",
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-s",
                "--no-gpg-sign",
                "-qm",
                "test: verify removal",
            ]
        )
        self.cmd(["git", "clone", "-q", "--no-local", original, self.home / "checkout"])
        self.repo = self.home / "checkout"
        self.enroll("reviewer", "verifier")

    def test_publish(self):
        options = ("--trust", self.trust, "--port", self.number)
        state = self.invoke("submit", *options)
        self.assertEqual(state["stage"], "admission")
        self.assertEqual(state["position"], 2)
        self.assertEqual(self.view()["mode"], "observe")
        self.assertIn("removal", self.view()["claims"])
        evidence = self.invoke("explain", "--submission", "--only", "removal")
        self.assertEqual(evidence["commit"], state["commit"])
        self.assertEqual(evidence["observations"][0]["observation"]["refuted"], "removalPreventsResume")
        self.assertEqual(self.view()["position"], state["position"])
        self.invoke("explain", fail=True)
        self.assertEqual(self.invoke("submit", *options), state)
        self.invoke("release", fail=True)
        self.invoke("approve", state["request_digest"], role="verifier", fail=True)
        self.assertEqual(self.invoke("status"), state)
        first = state["request_digest"]
        for stage, role in (
            ("admission", "reviewer"),
            ("support", "verifier"),
            ("acceptance", "reviewer"),
            ("publication", "reviewer"),
        ):
            print(stage, state["position"], flush=True)
            self.assertEqual(state["stage"], stage)
            self.assertEqual(state["role"], role)
            request = self.cmd([CLI, "verify", "review"])
            self.assertEqual(digest(request), state["request_digest"])
            if stage == "support":
                self.invoke("approve", first, role="reviewer", fail=True)
                self.invoke("stop")
                self.assertEqual(self.invoke("submit", *options), state)
            if stage == "acceptance":
                path = self.home / "decision.json"
                path.write_bytes(request)
                self.cmd(
                    [
                        "ssh-keygen",
                        "-Y",
                        "sign",
                        "-n",
                        "trogon-verification-review-v1",
                        "-f",
                        self.trust / "reviewer.pub",
                        path,
                    ],
                    role=role,
                )
                state = self.invoke("approve", state["request_digest"], "--signature", str(path) + ".sig")
            else:
                state = self.invoke("approve", state["request_digest"], role=role)
            self.assertEqual(self.view()["position"], state["position"])
        self.assertEqual(state["stage"], "complete")
        self.assertTrue(self.view()["proof"]["claims"]["removal"]["reusable"])
        self.cmd(
            [
                "node",
                ROOT / "tsworkspace/apps/console/test/verification-repository-dashboard.mjs",
                self.number,
                state["commit"],
            ]
        )
        output = self.home / "receipt.json"
        released = self.invoke("release", "--output", output)
        self.assertEqual(released["guarantees"].keys(), {"removal"})
        self.assertEqual(
            json.loads(output.read_bytes())["commit"], self.cmd(["git", "rev-parse", "HEAD"]).decode().strip()
        )
        self.assertEqual(self.invoke("submit", *options), state)
        self.assertFalse(self.cmd(["git", "status", "--porcelain"]))
        (self.repo / "verification/Removal.lean").write_text("changed")
        self.invoke("submit", *options, fail=True)
        self.invoke("release", fail=True)
        self.cmd(["git", "restore", "verification/Removal.lean"])
        evidence = self.repo / ".git/trogon-verification" / state["commit"] / "submission/evidence"
        next(evidence.iterdir()).write_bytes(b"changed")
        self.invoke("release", fail=True)

    def test_proposal_only(self):
        result = self.invoke("submit", "--port", self.number)
        self.assertEqual(result["stage"], "submitted")
        self.assertFalse(result["trusted"])
        self.invoke("submit", "--trust", self.trust, fail=True)
        self.invoke("approve", "0" * 64, role="reviewer", fail=True)
        self.invoke("release", fail=True)
        self.assertEqual(self.view()["position"], 2)


@unittest.skipUnless(
    os.environ.get("VERIFY_REPOSITORY_SCHEDULER") == "1", "requires an isolated Scheduler checkout and tools"
)
class SchedulerTest(Checkout):
    def setUp(self):
        self.repo = ROOT
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        config = json.loads((ROOT / ".config/trogon/verify.json").read_bytes())
        self.assertEqual(config, {"version": 1, "project": "scheduler-local", "profile": "scheduler"})
        self.assertFalse((ROOT / ".git/trogon-verification").exists(), "Use a fresh disposable clone")
        self.assertTrue((ROOT / ".git").is_dir())
        self.enroll("reviewer", "verifier", "builder")
        keys = self.home / "issuer"
        export = json.loads(
            self.cmd(
                [
                    sys.executable,
                    "-B",
                    CLI.parents[1] / "integrations/products.py",
                    "export",
                    "--atlas",
                    os.environ["ATLAS_CHECKOUT"],
                    "--state",
                    keys,
                    "--project",
                    config["project"],
                ]
            )
        )
        (self.trust / "issuer.sha256").write_text(export["issuer_digest"])
        for name in ("atlas.json", "issuer.pem"):
            shutil.copyfile(keys / name, self.trust / name)

    def test_scheduler(self):
        state = self.invoke("submit", "--trust", self.trust, "--reviewer", "independent", "--port", self.number)
        self.invoke("release", fail=True)
        roles = []
        deadline = time.monotonic() + 7200
        while time.monotonic() < deadline:
            if state.get("request_digest"):
                request = self.cmd([CLI, "verify", "review"])
                self.assertEqual(digest(request), state["request_digest"])
                self.assertEqual(json.loads(request)["head"], state["head"])
                role = state["role"]
                roles.append(role)
                print(state["stage"], state["position"], role, flush=True)
                state = self.invoke(
                    "approve", state["request_digest"], role="verifier" if role == "verifier" else "reviewer"
                )
            elif state["stage"] == "build":
                print("build", state["position"], flush=True)
                self.assertEqual(roles[-1], "code-reviewer")
                state = self.invoke("build", role="builder")
            elif state["stage"] == "complete":
                break
            else:
                self.assertIn(state["stage"], ("processing", "implementation"))
                time.sleep(3)
                state = self.invoke("status")
        self.assertEqual(
            roles,
            [
                "reviewer",
                "verifier",
                "reviewer",
                "reviewer",
                "design-reviewer",
                "reviewer",
                "verifier",
                "reviewer",
                "reviewer",
                "code-reviewer",
                "release-owner",
            ],
        )
        self.assertEqual(state["stage"], "complete")
        receipt = self.invoke("release", "--output", self.home / "release.json")
        self.assertEqual(receipt["scope"], "local-qualification")
        self.assertEqual(receipt["artifact"], self.view()["target"]["artifact_ref"])
        self.assertEqual(receipt["base"], self.cmd(["git", "rev-parse", "HEAD"]).decode().strip())
        self.assertEqual(
            receipt["artifact"],
            digest((Path(receipt["release_file"]).parent / "build/schedules.wasm").read_bytes()),
        )


if __name__ == "__main__":
    unittest.main()
