"""Opt-in integration across Git, proof tools, detached reviews, JetStream and the live dashboard."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import textwrap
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
    submit_timeout = 240

    def cmd(self, args, role=None, fail=False, *, cwd=None):
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(("SSH_", "NATS_", "VERIFY_SHARED_", "VERIFY_DASHBOARD_"))
        }
        if role:
            env["SSH_AUTH_SOCK"] = self.agents[role]
        timeout = 240
        if args[0] == CLI:
            if "submit" in args or "recheck" in args:
                timeout = self.submit_timeout
            elif "build" in args:
                timeout = 3300
        p = subprocess.run(
            args,
            cwd=cwd or self.repo,
            env=env,
            capture_output=True,
            check=False,
            timeout=timeout,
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

    def clone_examples(self, *examples):
        self.home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        original = self.home / "project"
        original.mkdir()
        self.repo = original
        self.cmd(["git", "init", "--quiet"])
        self.invoke("init", "--project", "repo-test", *examples)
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

    def independent_recheck(self, state, request, claim):
        clone = self.home / "independent"
        if not clone.exists():
            self.cmd(["git", "clone", "-q", "--no-local", self.repo, clone])
        path = self.home / "request.json"
        path.write_bytes(request)
        command = [CLI, "verify", "--repo", clone, "recheck", path, "--digest"]
        self.assertIn(b"digest", self.cmd([*command, "0" * 64], fail=True))
        result = json.loads(self.cmd([*command, state["request_digest"], "--json"]))
        self.assertEqual(result["stage"], "reproduced")
        self.assertEqual(result["commit"], state["commit"])
        self.assertEqual(result["claim"], claim)
        self.assertEqual(result["request_digest"], state["request_digest"])
        private = Path(".git/trogon-verification") / state["commit"]
        report = (self.repo / private / "submission/report.json").read_bytes()
        self.assertEqual(result["report_digest"], digest(report))
        self.assertEqual(result["checks"], json.loads(report)["checks"])
        self.assertFalse((clone / private).exists())
        self.assertFalse((clone / ".git/trogon-verification/checks").exists())
        self.assertEqual(self.invoke("status"), state)
        self.assertEqual(path.read_bytes(), request)


@unittest.skipUnless(os.environ.get("VERIFY_REPOSITORY") == "1", "requires the native service, Lean and NATS")
class RepositoryTest(Checkout):
    def setUp(self):
        self.clone_examples("--example", "--requirements", "--github")

    def test_publish(self):
        options = ("--trust", self.trust, "--port", self.number)
        state = self.invoke("submit", *options)
        self.assertEqual(state["stage"], "admission")
        self.assertEqual(state["position"], 2)
        self.assertEqual(self.view()["mode"], "observe")
        self.assertIn("removal", self.view()["claims"])
        evidence = self.invoke("explain", "--submission", "--only", "removal")
        self.assertEqual(evidence["commit"], state["commit"])
        packet_digest = evidence["observations"][0]["digest"]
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
                self.independent_recheck(state, request, "removal")
                changed = json.loads(request)
                support = changed["command"]["action"]["proof"]["action"]["record_support"]
                support["controls"] = []
                path = self.home / "changed.json"
                path.write_bytes(json.dumps(changed, indent=2).encode())
                self.assertIn(
                    b"Fresh evidence",
                    self.invoke("recheck", path, "--digest", digest(path.read_bytes()), fail=True),
                )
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
        original = output.read_bytes()
        verified = self.invoke("confirm", "../receipt.json")
        self.assertEqual(verified["stage"], "verified")
        self.assertEqual(verified["guarantees"], released["guarantees"])
        self.assertEqual(verified["head"], state["head"])
        self.assertNotIn("trace", verified)
        confirmed = self.invoke("confirm", output, "--requirements")
        trace = confirmed.pop("trace")
        self.assertEqual(confirmed, verified)
        self.assertEqual(len(trace["requirements"]), 2)
        for rule in trace["requirements"]:
            (check,) = rule["checks"]
            self.assertEqual(check["publication"], released["guarantees"]["removal"])
            self.assertEqual(check["digest"], packet_digest)
            self.assertEqual(rule["status"], "unproved")
        self.assertEqual(self.invoke("status"), state)
        output.write_bytes(original.replace(b'"schema":1', b'"schema":true'))
        self.assertIn(b"Receipt differs", self.invoke("confirm", output, fail=True))
        self.assertIn(b"Receipt differs", self.invoke("confirm", output, "--requirements", fail=True))
        self.assertEqual(Path(released["release_file"]).read_bytes(), original)
        output.write_bytes(original)
        self.invoke("stop")
        self.invoke("confirm", output, fail=True)
        self.assertEqual(self.invoke("submit", *options), state)
        self.assertEqual(self.invoke("confirm", output), verified)
        self.assertEqual(
            json.loads(output.read_bytes())["commit"], self.cmd(["git", "rev-parse", "HEAD"]).decode().strip()
        )
        self.assertEqual(self.invoke("submit", *options), state)
        self.assertFalse(self.cmd(["git", "status", "--porcelain"]))
        (self.repo / "verification/Removal.lean").write_text("changed")
        self.invoke("confirm", output, fail=True)
        self.invoke("submit", *options, fail=True)
        self.invoke("release", fail=True)
        self.cmd(["git", "restore", "verification/Removal.lean"])
        packet = self.repo / ".git/trogon-verification" / state["commit"] / "submission/evidence" / packet_digest
        self.assertEqual(digest(packet.read_bytes()), packet_digest)
        packet.write_bytes(b"changed")
        self.invoke("release", fail=True)
        self.invoke("confirm", output, fail=True)

    def github_check(self):
        project = self.home / "project"
        checked = self.invoke("github", "--check", cwd=project)
        revision = self.cmd(["git", "-C", ROOT, "rev-parse", "HEAD"]).decode().strip()
        self.assertEqual(checked["revision"], revision)
        template = self.cmd(
            ["git", "-C", ROOT, "show", f"{revision}:projects/verification-platform/examples/repository/verify.yml"]
        )
        workflow = template.replace(b"__TROGON_REVISION__", revision.encode())
        self.assertEqual((project / ".github/workflows/trogon-verify.yml").read_bytes(), workflow)
        step = textwrap.dedent(workflow.decode().rsplit("        run: |\n", 1)[1])
        self.assertIn("check --markdown", step)
        (self.home / "tools").symlink_to(ROOT, target_is_directory=True)
        summary = self.home / "summary.md"
        ci = ["env", "CI=true", "GITHUB_ACTIONS=true", "MISE_AUTO_INSTALL=false", f"GITHUB_STEP_SUMMARY={summary}"]
        self.cmd([*ci, "bash", "-eu", "-c", step], cwd=self.home)
        state = project / ".git/trogon-verification"
        self.assertFalse((state / checked["commit"]).exists())
        report = (state / "checks" / checked["commit"] / "report.json").read_bytes()
        return summary.read_text(), report

    def test_proposal_only(self):
        summary, report = self.github_check()
        result = self.invoke("submit", "--port", self.number)
        self.assertEqual(result["stage"], "submitted")
        self.assertFalse(result["trusted"])
        plan = self.invoke("plan", "--submission")
        work = self.view()["repository_work"]
        self.assertEqual(plan["commit"], result["commit"])
        self.assertEqual(work["project"], result["project"])
        self.assertEqual(work["report"], digest(report))
        self.assertEqual(work["manifest"], plan["manifest"]["sha256"])
        self.assertEqual(work["requirements"], len(plan["requirements"]))
        self.assertEqual(work["questions"], len(plan["human_questions"]))
        self.assertEqual(work["proposals"], len(plan["engineering_work"]))
        self.assertIn(f"Commit `{plan['commit']}`", summary)
        self.assertIn(f"Manifest `{work['manifest']}`", summary)
        self.assertIn(f"| {work['requirements']} | {work['questions']} | {work['proposals']} |", summary)
        self.assertIn(json.loads(report)["checks"][0]["digest"], summary)
        self.assertIn(b"independent review", self.invoke("confirm", self.home / "receipt.json", fail=True))
        self.invoke("submit", "--trust", self.trust, fail=True)
        self.invoke("approve", "0" * 64, role="reviewer", fail=True)
        self.invoke("release", fail=True)
        self.assertEqual(self.view()["position"], 2)


@unittest.skipUnless(
    os.environ.get("VERIFY_REPOSITORY_MIXED") == "1" and not (os.getenv("CI") or os.getenv("GITHUB_ACTIONS")),
    "requires local Lean, TLC, Docker, Hydro, the native service and NATS",
)
class MixedRepositoryTest(Checkout):
    # The first submission runs the Lean, TLC and Cargo producers serially.
    submit_timeout = 5700

    def dashboard(self, state, phase):
        self.cmd(
            [
                "node",
                ROOT / "tsworkspace/apps/console/test/verification-repository-dashboard.mjs",
                self.number,
                state["commit"],
                phase,
            ]
        )

    def test_publish_all(self):
        self.clone_examples("--example", "lean", "--example", "tlc", "--example", "hydro", "--requirements")
        for command in ("requirements", "plan"):
            self.assertIn(b"No retained submit report", self.invoke(command, "--submission", fail=True))
        options = ("--trust", self.trust, "--port", self.number)
        state = self.invoke("submit", *options)
        claims = ["removal", "journal", "scheduler-interleavings"]
        self.assertEqual(state["position"], 1 + len(claims))
        self.assertEqual(set(self.view()["claims"]), set(claims))
        evidence = self.invoke("explain", "--submission")
        facts = {item["id"]: item["observation"] for item in evidence["observations"]}
        self.assertEqual(list(facts), claims)
        self.assertEqual(facts["removal"]["refuted"], "removalPreventsResume")
        self.assertEqual(facts["journal"]["violation"], "AtMostOnce")
        self.assertGreater(facts["journal"]["states"], 0)
        self.assertEqual(
            facts["scheduler-interleavings"]["executions"],
            {"removal_stays_terminal": 6, "resurrection_is_detected": 6},
        )
        trace = self.invoke("requirements", "--submission")
        self.assertEqual(trace["source"], "submit")
        self.assertEqual(trace["commit"], state["commit"])
        self.assertEqual(len(trace["requirements"]), 2)
        for rule in trace["requirements"]:
            (check,) = rule["checks"]
            self.assertEqual(check["id"], "removal")
            self.assertEqual(check["status"], "retained")
            self.assertEqual(check["digest"], evidence["observations"][0]["digest"])
            self.assertEqual(rule["status"], "unproved")
        plan = self.invoke("plan", "--submission")
        self.assertEqual(plan["source"], "submit")
        self.assertEqual(plan["manifest"], trace["manifest"])
        report_file = self.repo / ".git/trogon-verification" / state["commit"] / "submission/report.json"
        work_summary = {
            "project": self.view()["project"],
            "report": digest(report_file.read_bytes()),
            "manifest": plan["manifest"]["sha256"],
            "requirements": len(plan["requirements"]),
            "questions": len(plan["human_questions"]),
            "proposals": len(plan["engineering_work"]),
        }
        self.assertEqual(self.view()["repository_work"], work_summary)
        work = {item["kind"] for item in plan["engineering_work"]}
        self.assertIn("prove-correspondence", work)
        self.assertNotIn("run-check", work)
        self.assertIn("run-check", {item["kind"] for item in self.invoke("plan")["engineering_work"]})
        for index, claim in enumerate(claims):
            if index == 1:
                self.dashboard(state, "partial")
            if index:
                self.invoke("release", fail=True)
                self.invoke("stop")
                self.assertEqual(self.invoke("requirements", "--submission"), trace)
                self.assertEqual(self.invoke("plan", "--submission"), plan)
                self.assertEqual(self.invoke("submit", *options), state)
                self.assertEqual(self.view()["repository_work"], work_summary)
            for stage in ("admission", "support", "acceptance", "publication"):
                role = "verifier" if stage == "support" else "reviewer"
                print(claim, stage, state["position"], flush=True)
                self.assertEqual((state["claim"], state["stage"], state["role"]), (claim, stage, role))
                request = self.cmd([CLI, "verify", "review"])
                self.assertEqual(digest(request), state["request_digest"])
                self.assertEqual(json.loads(request)["head"], state["head"])
                if stage == "support" and claim == "scheduler-interleavings":
                    self.independent_recheck(state, request, claim)
                state = self.invoke("approve", state["request_digest"], role=role)
            rows = self.view()["proof"]["claims"]
            self.assertEqual({name for name, row in rows.items() if row["reusable"]}, set(claims[: index + 1]))
        self.assertEqual(state["stage"], "complete")
        self.dashboard(state, "mixed")
        released = self.invoke("release", "--output", self.home / "receipt.json")
        self.assertEqual(set(released["guarantees"]), set(claims))
        self.assertEqual(len(set(released["guarantees"].values())), len(claims))
        self.assertEqual(released["head"], self.view()["head"])
        self.assertEqual(released["commit"], evidence["commit"])
        verified = self.invoke("confirm", self.home / "receipt.json")
        self.assertEqual(verified["guarantees"], released["guarantees"])
        confirmed = self.invoke("confirm", self.home / "receipt.json", "--requirements")
        publications = confirmed.pop("trace")
        self.assertEqual(confirmed, verified)
        self.assertEqual(publications["manifest"], trace["manifest"])
        self.assertFalse(publications["mathematical_verification"])
        self.assertEqual(publications["source_correspondence"], "unproved")
        for row, rule in zip(publications["requirements"], trace["requirements"], strict=True):
            self.assertEqual(row["id"], rule["id"])
            self.assertEqual(row["status"], "unproved")
            self.assertIn("missing-implementation", row["gaps"])
            (check,) = row["checks"]
            self.assertEqual(check["id"], "removal")
            self.assertEqual(check["publication"], self.view()["proof"]["claims"]["removal"]["publication"])
            self.assertEqual(check["digest"], rule["checks"][0]["digest"])
        self.assertEqual(self.invoke("status"), state)
        self.assertEqual(self.invoke("requirements", "--submission"), trace)
        self.invoke("stop")
        # Even an unlinked Hydro packet belongs to the same full submission.
        artifact = self.repo / ".git" / evidence["observations"][-1]["artifact"]
        artifact.write_bytes(b"changed")
        for command in ("requirements", "plan"):
            self.assertIn(b"evidence changed", self.invoke(command, "--submission", fail=True))
        self.assertFalse(self.cmd(["git", "status", "--porcelain"]))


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
