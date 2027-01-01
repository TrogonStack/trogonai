"""Acceptance for a Board assignment implemented by a local tool-using model."""

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from contextlib import nullcontext
from pathlib import Path
from unittest.mock import Mock, patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
try:
    import candidate
    import design
    import implementation
    import products
    from local import ROOT, digest, read, write
finally:
    sys.path.pop(0)


class Implementation(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.state = self.root / "products"

    def test_rehearsal_packets_cannot_enter_real_projects(self):
        self.state.mkdir()
        journal = products.load(self.state, "rehearsal-assignment", initialize=True)
        self.assertEqual(journal["format"], 1)
        self.assertIs(products.adapter(journal["project"]), candidate)
        journal["project"] = "assignment"
        write(self.state / products.MANIFEST, journal)
        with self.assertRaisesRegex(ValueError, "wrong product format"):
            products.load(self.state)
        self.assertIs(products.adapter(journal["project"]), implementation)

    def test_scope_checked_before_compiling_generated_rust(self):
        base = b"#[derive(Debug, Clone)]\npub struct ResumeSchedule {\n    pub id: ScheduleId,\n}\n"
        accepted = base.replace(b"Clone", b"Clone, PartialEq, Eq")
        implementation.check_scope(base, accepted)
        implementation.check_scope(base, accepted.replace(b"PartialEq, Eq", b"Eq, PartialEq"))
        for refused in (base, accepted.replace(b"Debug, ", b""), accepted.replace(b"Eq)", b"ExternalTrait)"),
                        accepted.replace(b"Clone", b"Clone, Clone"), accepted.replace(b"ScheduleId", b"String"),
                        accepted + b"\nfn other() {}\n", accepted + accepted):
            with self.assertRaises(ValueError):
                implementation.regress(self.root / "unused", {}, base, refused)
            self.assertFalse((self.root / "unused").exists())

    def test_prompt_is_bound_to_one_declaration_without_a_reference_solution(self):
        # The signed task predates codegen. Pin the relevant Rust from e7f0b3299e
        # because the generated ResumeSchedule already derives equality.
        source = b"""use super::domain::ScheduleId;

#[derive(Debug, Clone)]
pub struct ResumeSchedule {
    pub id: ScheduleId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResumeScheduleError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
}

impl Decider for ResumeSchedule {
    type DecideError = ResumeScheduleError;
}
"""
        text = implementation.edit_prompt(source, implementation.DERIVE_TASK)
        self.assertIn(implementation.DERIVE_TASK, text)
        self.assertIn("#[derive(Debug, Clone)]", text)
        self.assertIn("pub id: ScheduleId,", text)
        self.assertNotIn("ResumeScheduleError", text)
        self.assertNotIn("impl Decider", text)
        self.assertNotIn("PartialEq, Eq", text)
        for changed in (source + source, source.replace(b"pub struct ResumeSchedule", b"struct Other")):
            with self.assertRaises(ValueError):
                implementation.edit_prompt(changed, implementation.DERIVE_TASK)
        self.assertNotEqual(implementation.derive_contract(), implementation.original_contract())

    def test_generated_command_assignment_executes_and_inspects_the_real_decider(self):
        self.state.mkdir()
        base = candidate.SOURCE.read_bytes()
        anchor = b"impl Decider for ResumeSchedule {"
        assertion = b"""const _: () = {
    const fn assert_eq<T: Eq>() {}
    assert_eq::<ResumeSchedule>();
};

"""
        accepted = base.replace(anchor, assertion + anchor)
        profile = dict.fromkeys(("model_digest", "server", "harness", "edit_tool", "read_tool"), "a" * 64)
        profile.update(provider=implementation.PROVIDER, model=implementation.MODEL, contract=implementation.contract())
        task = implementation.TASK
        source = {"resume_digest": digest(base), "test_digest": digest(candidate.TESTS.read_bytes()),
                  "request": {"profile": profile, "task": task}, "path": str(candidate.INPUT),
                  "revision": "a" * 40, "tree": "b" * 40}
        self.assertEqual(implementation.task_for(base), task)
        self.assertEqual(implementation.scope("project", "design", source)["task"], task)

        def ask(argv, *, cwd, **kwargs):
            if argv[0] == "rustfmt":
                self.assertEqual((cwd / candidate.DECIDE).read_bytes(), accepted)
                return b""
            prompt = argv[-1]
            self.assertIn(task, prompt)
            self.assertIn(anchor.decode(), prompt)
            self.assertNotIn(assertion.decode(), prompt)
            self.assertIn("edit_file:resume_schedule.rs", argv)
            path = cwd / implementation.FILE
            self.assertEqual(path.read_bytes(), base)
            path.write_bytes(accepted)
            return json.dumps({"tool_calls": [{"name": "edit_file", "status": "success"}],
                               "exit_code": 0, "model": implementation.MODEL, "session_id": "test"})

        def prepare(workspace):
            decider = workspace / candidate.DECIDE
            tests = decider.with_suffix("") / "tests.rs"
            tests.parent.mkdir(parents=True)
            decider.write_bytes(base)
            tests.write_bytes(candidate.TESTS.read_bytes())

        def regression(workspace, variant):
            decider = workspace / candidate.DECIDE
            tests = decider.with_suffix("") / "tests.rs"
            self.assertEqual(decider.read_bytes(), accepted)
            self.assertEqual(tests.read_bytes(), candidate.TESTS.read_bytes() + implementation.ORACLE)
            return dict.fromkeys(re.findall(r"(?m)^#\[test\]\nfn (\w+)\(", tests.read_text()), "ok")

        process = Mock()
        process.poll.return_value = None
        authorize = Mock()
        with (
            patch.object(implementation, "profile", return_value=profile),
            patch.object(implementation, "port", return_value=1234),
            patch.object(implementation, "server_binary", return_value=self.root),
            patch.object(implementation, "service", return_value=nullcontext(process)),
            patch.object(implementation, "wait_for_model"),
            patch.object(implementation, "run", side_effect=ask),
            patch.object(candidate, "prepare", side_effect=prepare),
            patch.object(candidate, "regression", side_effect=regression),
        ):
            implementation.execute(self.state, "launch", authorize, source, self.root)
        authorize.assert_called_once()
        result = implementation.inspect(self.state, "launch", source)
        self.assertEqual(result["candidate_digest"], digest(accepted))
        self.assertNotEqual(result["candidate_digest"], source["resume_digest"])
        for refused in (base, accepted.replace(b"T: Eq", b"T: PartialEq"), accepted + b"fn extra() {}",
                        accepted.replace(b"assert_eq::<ResumeSchedule>();", b""),
                        accepted.replace(b"Lifecycle::Missing", b"Lifecycle::PresentEnabled")):
            self.assertNotEqual(refused, accepted)
            with self.assertRaises(ValueError):
                implementation.regress(self.root / "unused", source, base, refused)
            self.assertFalse((self.root / "unused").exists())
        (self.state / "candidate.rs").write_bytes(accepted + b"fn extra() {}")
        with self.assertRaises(ValueError):
            implementation.inspect(self.state, "launch", source)

    def test_generated_assignment_rejects_old_briefs_and_mismatched_contracts(self):
        base = candidate.SOURCE.read_bytes()
        profile = dict.fromkeys(("model_digest", "server", "harness", "edit_tool", "read_tool"), "a" * 64)
        profile.update(provider=implementation.PROVIDER, model=implementation.MODEL)
        for task, contract in ((implementation.TASK, implementation.derive_contract()),
                               (implementation.TASK, implementation.original_contract()),
                               (implementation.ORIGINAL_TASK, implementation.original_contract()),
                               (implementation.DERIVE_TASK, implementation.derive_contract()),
                               (implementation.DERIVE_TASK, implementation.contract())):
            request = {"task": task, "profile": dict(profile, contract=contract)}
            with self.assertRaises(ValueError):
                implementation.scope("project", "design", {"request": request})
        for changed in (base + base, base.replace(b"impl Decider", b"impl Other"),
                        b"#[derive(Debug, Clone)]\npub struct ResumeSchedule {\n    pub id: ScheduleId,\n}\n"):
            with self.assertRaises(ValueError):
                implementation.edit_prompt(changed, implementation.TASK)

    def test_signed_contract_cannot_change_command_fields(self):
        manifests = """kind: Command
metadata:
  name: resume-schedule
  namespace: scheduler
spec:
  schema:
    fields:
    - name: schedule_id
      type:
        uuid: {}
    - name: tenant_id
      type:
        uuid: {}
  swimlane: schedule
"""
        with self.assertRaisesRegex(ValueError, "exactly one UUID field"):
            design.check_resume_contract(manifests)

    def test_request_is_bound_to_board_brief(self):
        self.state.mkdir()
        brief = {"project": "scheduler"}
        first = implementation.bound_scope(self.state, brief, "1" * 64)
        write(self.state / "issue.json", {"body": json.dumps(first)})
        self.assertEqual(implementation.bound_scope(self.state, brief), first)
        self.assertNotEqual(implementation.bound_scope(self.state, brief, "2" * 64), first)
        for invalid in ("", "wrong", "A" * 64, "0" * 65, True):
            with self.assertRaises(ValueError):
                implementation.bound_scope(self.state, brief, invalid)

    def test_no_substitute_for_identity_or_full_regression(self):
        cases = {candidate.REMOVED: "ok", candidate.REPLAYED: "ok", candidate.PAUSED: "ok"}
        with self.assertRaisesRegex(ValueError, "missing Scheduler regression"):
            implementation.check_regressions(cases)
        cases[implementation.IDENTITY_TEST] = "ok"
        with self.assertRaisesRegex(ValueError, "missing Scheduler regression"):
            implementation.check_regressions(cases)

    @unittest.skipUnless(os.environ.get("VERIFY_OFFLINE_HARNESS") == "1",
                         "requires the built product owners and a local GGUF")
    def test_signed_model_through_real_harness_and_board(self):
        keyring = self.root / "issuer"
        project = "scheduler-implementation"
        model = os.environ["VERIFY_MODEL_FILE"]
        atlas = os.environ["ATLAS_CHECKOUT"]
        request = digest(b"isolated product integration, no release authorization")

        def invoke(operation, *args, succeeds=True):
            path = keyring if operation == "export" else self.state
            result = subprocess.run([sys.executable, "-B", HERE / "products.py", operation,
                                     "--state", path, "--project", project, *args],
                                    cwd=ROOT, capture_output=True, timeout=1300, check=False)
            self.assertEqual(result.returncode, 0 if succeeds else 1, result.stderr.decode())
            if succeeds:
                return json.loads(result.stdout)
            self.assertEqual(result.stdout, b"")

        published = invoke("export", "--atlas", atlas)
        scope = invoke("design", "--atlas", atlas, "--model-file", model,
                       "--bundle", keyring / "atlas.json", "--issuer", keyring / "issuer.pem")
        self.assertFalse(scope["complete"] or scope["rehearsal"])
        self.assertEqual(scope["provider"], "harness")
        self.assertEqual(scope["issuer_digest"], published["issuer_digest"])
        self.assertEqual(scope["design_ref"], published["design_ref"])
        invoke("issue", succeeds=False)
        invoke("run", "--request", request, "--model-file", keyring / "atlas.json", succeeds=False)
        self.assertFalse((self.state / "issue.json").exists())
        issued = invoke("issue", "--request", request)
        invoke("run", "--request", "3" * 64, "--model-file", model, succeeds=False)
        self.assertFalse((self.state / "launch.json").exists())
        packet = invoke("run", "--request", request, "--model-file", model)
        self.assertTrue(packet["complete"])
        self.assertEqual(packet["issue_ref"], issued["issue_ref"])
        self.assertEqual(packet["request_ref"], request)
        self.assertEqual(packet["source_ref"], scope["source_ref"])
        self.assertNotEqual(packet["candidate_digest"], packet["resume_digest"])
        self.assertEqual(packet["candidate_digest"], digest((self.state / "candidate.rs").read_bytes()))
        self.assertRegex(packet["candidate_ref"], "^[a-f0-9]{64}$")
        self.assertEqual(packet, invoke("inspect", "--request", request))
        self.assertEqual(packet, invoke("run", "--request", request))
        invoke("inspect", "--request", "4" * 64, succeeds=False)
        receipt = read(self.state / "harness.json")
        self.assertGreater(receipt["edits"], 0)
        receipt["provider"] = candidate.PROVIDER
        write(self.state / "harness.json", receipt)
        journal = read(self.state / products.MANIFEST)
        journal["files"] = products.hashes(self.state, journal["stages"])
        write(self.state / products.MANIFEST, journal)
        invoke("inspect", succeeds=False)
