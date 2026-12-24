"""Opt-in signed release integration. Disposable identities never authorize an operator release."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
try:
    from local import ROOT, digest, port, run
    from promote_test import promote
    from test_build import builder
finally:
    sys.path.pop(0)


@unittest.skipUnless(os.environ.get("VERIFY_SIGNED_RELEASE") == "1", "requires offline model, proof tools and Atlas")
class SignedRelease(unittest.TestCase):
    def setUp(self):
        root = ROOT / ".trogonai/verification"
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.session = Path(self.enterContext(tempfile.TemporaryDirectory(dir=root)))
        self.project = "signed-test"
        self.atlas = os.environ["ATLAS_CHECKOUT"]
        self.evidence = self.session / "candidate-evidence"
        self.url = f"http://127.0.0.1:{port()}"
        self.providers = os.environ.get("VERIFY_DASHBOARD_PROVIDERS") == "1"
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("NATS_", "SSH_"))}
        self.agents = {}
        for name in ("reviewer", "verifier", "builder", "publisher"):
            public = self.enterContext(builder())
            self.agents[name] = os.environ["SSH_AUTH_SOCK"]
            shutil.copyfile(public, self.session / f"{name}.pub")
        keys = self.session / "issuer"
        published = json.loads(run([sys.executable, "-B", HERE / "products.py", "export", "--atlas", self.atlas,
                                    "--state", keys, "--project", self.project], env=self.env, timeout=240))
        (self.session / "issuer.sha256").write_text(published["issuer_digest"])
        for name in ("atlas.json", "issuer.pem"):
            shutil.copyfile(keys / name, self.session / name)

    def start(self):
        command = [sys.executable, "-Bu", HERE.parent / "release.py", "--project", self.project,
                   "--reviewer", "independent", "--release-dir", self.session, "--model-file",
                   os.environ["VERIFY_MODEL_FILE"], "--atlas", self.atlas, "--port", self.url.split(":")[-1]]
        if self.providers:
            command.append("--providers")
        self.process = subprocess.Popen(command, cwd=ROOT, env=self.env)
        self.addCleanup(self.stop)
        return self.wait(lambda view: not view["busy"], 240)

    def stop(self):
        if self.process.poll() is None:
            self.process.terminate()
        self.process.wait(timeout=60)

    def wait(self, check, seconds=180, *, advancing=False):
        end = time.monotonic() + seconds
        seen = None
        while time.monotonic() < end:
            self.assertIsNone(self.process.poll(), f"operator stopped at {seen}")
            try:
                with urlopen(self.url + "/api/project", timeout=15) as response:
                    view = json.load(response)
            except (OSError, URLError):
                time.sleep(1)
                continue
            self.assertEqual(view["mode"], "operator")
            self.assertEqual(view["project"], self.project)
            step = view.get("progress") or {}
            seen = (view["position"], step.get("stage"), view["busy"])
            if not view["busy"] and not step and advancing:
                self.fail(f"workflow stopped at {seen}")
            if not view["busy"] and check(view):
                return view
            time.sleep(1)
        self.fail(f"no release progress after {seen}")

    def post(self, path, data, expected):
        req = Request(self.url + path, data=json.dumps(data).encode(), headers={
            "Origin": self.url, "Content-Type": "application/json", "X-Verification-Action": "review",
        })
        try:
            with urlopen(req, timeout=240) as response:
                self.assertEqual(response.status, expected)
        except HTTPError as error:
            self.assertEqual(error.code, expected)

    def action(self, view, intent, expected):
        self.post("/api/action", {"project": self.project, "incarnation": view["incarnation"], "intent": intent,
                                  "position": view["position"], "stage": (view["progress"] or {}).get("stage", "")},
                  expected)

    def sign(self, view):
        step = view["progress"]
        doc = json.loads(step["review"])
        self.assertEqual(doc["head"], view["head"])
        self.assertEqual(doc["policy"], view["policy"])
        self.assertEqual(doc["incarnation"], view["incarnation"])
        self.assertEqual(doc["actor"], step["reviewer"])
        self.assertEqual(doc["role"], step["role"])
        signer = "verifier" if step["role"] == "verifier" else "reviewer"
        key = self.session / f"{signer}.pub"
        signed = run(["ssh-keygen", "-Y", "sign", "-n", "trogon-verification-review-v1", "-f", key],
                     env=dict(self.env, SSH_AUTH_SOCK=self.agents[signer]), data=step["review"].encode())
        path = self.session / "reviews" / f"{doc['command']['id']}-{doc['head']}.json.sig"
        temp = path.with_suffix(".incoming")
        temp.write_bytes(signed)
        temp.rename(path)

    def test_signed_source_to_runtime(self):
        view = self.start()
        self.assertEqual(view["position"], 0)
        self.action(view, "approve", 403)
        self.action(view, "resume", 204)
        reviews = []
        for _ in range(14):
            position = view["position"]
            view = self.wait(lambda v, position=position: v["position"] > position and v["progress"]
                             and v["progress"]["position"] == v["position"]
                             and (v["progress"].get("review") or v["progress"]["stage"] in {"build", "complete"}), 3000, advancing=True)
            step = view["progress"]
            print("Reached", step["stage"], "at", view["position"], flush=True)
            if step["stage"] == "complete":
                break
            if step["stage"] == "build":
                self.assertEqual(reviews[-1], "code-reviewer")
                request = step["build"]
                self.assertEqual(request["source"], (self.session / "source.receipt").read_text().strip())
                self.assertEqual(request["candidate_digest"], digest((self.session / "products/candidate.rs").read_bytes()))
                self.assertIsNone(view["target"])
                run([sys.executable, "-B", HERE / "build.py", "compile",
                     "--products", self.session / "products", "--evidence", self.evidence,
                     "--checkout", self.session / "candidate", "--output", self.session / "build",
                     "--builder-key", self.session / "builder.pub", "--request", "-"],
                    env=dict(self.env, SSH_AUTH_SOCK=self.agents["builder"]), data=json.dumps(request).encode(),
                    timeout=3000)
            else:
                self.action(view, "approve", 403)
                if not reviews:
                    run(["node", ROOT / "tsworkspace/apps/console/test/verification-dashboard.mjs",
                         self.url.split(":")[-1], "review"], env=self.env, timeout=90)
                reviews.append(step["role"])
                self.sign(view)
        self.assertEqual(reviews, ["reviewer", "verifier", "reviewer", "reviewer", "design-reviewer",
                                   "reviewer", "verifier", "reviewer", "reviewer", "code-reviewer", "release-owner"])
        self.assertEqual(view["progress"]["stage"], "complete")
        target = view["target"]
        self.assertEqual(target["artifact_ref"], digest((self.session / "build/schedules.wasm").read_bytes()))
        pin = {"project":self.project, "incarnation":view["incarnation"], "position":view["position"],
               "artifact":target["artifact_ref"], "deployment":target["deployment_ref"],
               "generation":target["generation"], "expires_at":target["expires_at"]}
        self.post("/api/scheduler/route", pin, 204)
        self.post("/api/scheduler/route", dict(pin, generation=2), 409)
        if self.providers:
            view = self.wait(lambda v: len(v["reports"]) == 2 and (self.session / "reports/finished").is_file(), 1200)
            self.assertEqual({r["provider"] for r in view["reports"]}, {"wasmcloud", "kubernetes"})
            for report in view["reports"]:
                self.assertTrue(report["cleaned"] and report["result"] and report["comparison"]["routed"])
                self.assertEqual(report["comparison"]["artifact"], pin["artifact"])
                self.assertEqual(report["phase"], "completed")
        run(["node", ROOT / "tsworkspace/apps/console/test/verification-dashboard.mjs", self.url.split(":")[-1]],
            env=self.env, timeout=90)
        self.stop()
        # Copy a closed journal only. Never retain an agent, a live route or a candidate checkout.
        if archive := os.environ.get("VERIFY_SIGNED_ARCHIVE"):
            output = Path(archive)
            output.mkdir(mode=0o700)
            for entry in ("data", "target", "reports"):
                if (self.session / entry).exists():
                    shutil.copytree(self.session / entry, output / entry)
            shutil.copyfile(self.session / "journal.json", output / "journal.json")
        restarted = self.start()
        self.assertEqual(restarted["head"], view["head"])
        self.post("/api/scheduler/route", pin, 409)
        self.action(restarted, "resume", 204)
        self.post("/api/scheduler/route", pin, 204)
        self.assertEqual(self.wait(lambda v: v["progress"])["head"], view["head"])
        with (self.session / "build/schedules.wasm").open("ab") as out:
            out.write(b"changed")
        self.action(view, "resume", 409)
        self.post("/api/scheduler/route", pin, 409)
        if os.environ.get("VERIFY_SIGNED_ROUTE") == "1":
            self.stop()
            promote(self, pin)


if __name__ == "__main__":
    unittest.main()
