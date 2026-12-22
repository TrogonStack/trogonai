"""Exercise real Git comparisons and receipt validation without launching proof tools."""

import os
import re
import shutil
import subprocess
import unittest
from contextlib import redirect_stderr
from dataclasses import replace
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import evidence as ev
import merged
import test_evidence as fixtures


def source_proof(name, revision):
    journal = name == "journal-source-proof"
    files = {merged.RESUME: revision.candidate}
    laws = {}
    for path in (ev.ROOT / ev.owner.SOURCES[name]).glob("*Properties.lean"):
        files[str(path.relative_to(ev.ROOT))] = ev.digest(path.read_bytes())
        laws.update(
            {
                key: []
                for key in re.findall(r"^theorem (\w+)", path.read_text(), re.MULTILINE)
            }
        )
    report = {
        "inputs": {
            "files_sha256": files,
            "tools_sha256": dict.fromkeys(
                ("lean", "charon", "charon-driver"), "a" * 64
            ),
        },
        "theorems": laws,
        "assumptions": ["ordered history"],
    }
    if journal:
        controls = {
            key: {"stage": "projection", "mutated_compiler_sha256": "b" * 64}
            for key in ev.owner.JOURNAL_CONTROLS
        }
        generated = [
            "record.llbc",
            "inspect.llbc",
            "Source.lean",
            "Inspect.lean",
            "Caller.lean",
            "Recovery.lean",
            "scheduler.mir",
            "runtime.mir",
            "axioms.jsonl",
            *(key + "/mutant.llbc" for key in controls),
        ]
        report.update(
            schema=1,
            scope="scheduler.journal.source",
            verified_revision=revision.merged,
            rejected_rust_source_mutations=controls,
            rejected_lean_checker_controls=dict.fromkeys(
                ["falseTheorem", "domainAxiom", "sorry"], True
            ),
        )
        output = b"Journal proof evidence matches current source, dependency, tool and projector inputs"
    else:
        generated = ["Replay.lean", "domain.llbc", "wire.llbc", "lean.jsonl"]
        report.update(
            schema=2,
            scope="scheduler.resume.marshalling",
            rejected_variants=dict.fromkeys(ev.owner.SCHEDULER_CONTROLS, "witness"),
        )
        report["inputs"]["revision"] = revision.merged
        output = b"Evidence matches current inputs in fixture"
    report["generated_sha256"] = dict.fromkeys(generated, "b" * 64)
    return output, report


class MergedTest(unittest.TestCase):
    def git(self, *args):
        return (
            subprocess.check_output(
                [
                    "git",
                    "-c",
                    "user.name=fixture",
                    "-c",
                    "user.email=fixture",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                    *args,
                ],
                cwd=self.root,
                env={k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
            )
            .decode()
            .strip()
        )

    def commit(self):
        self.git("add", "--all")
        self.git("commit", "-q", "-m", "fixture")
        return self.git("rev-parse", "HEAD")

    def setUp(self):
        folder = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.root = folder / "checkout"
        self.store = folder / "store"
        self.root.mkdir()
        self.git("init", "-q")
        for path in (
            ev.RUNNER,
            "projects/verification-platform/owner_evidence.py",
            merged.candidate.TESTS.relative_to(ev.ROOT),
            "projects/scheduler-proof/Properties.lean",
            "projects/scheduler-journal-proof/Properties.lean",
            "projects/scheduler-journal-proof/RecoveryProperties.lean",
            "tlaworkspace/decider-store/DeciderStore.tla",
            "tlaworkspace/decider-store/Guarded.cfg",
        ):
            (self.root / path).parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(ev.ROOT / path, self.root / path)
        self.source = self.root / merged.RESUME
        self.source.write_bytes(
            b"#[derive(Debug, Clone)]\npub struct ResumeSchedule {\n    pub id: ScheduleId,\n}\n"
        )
        base = self.commit()
        raw = self.source.read_bytes().replace(
            b"derive(Debug, Clone)", b"derive(Debug, Clone, PartialEq, Eq)", 1
        )
        self.source.write_bytes(raw)
        self.revision = merged.Revision(base, self.commit(), ev.digest(raw))
        tests = self.root / merged.candidate.TESTS.relative_to(ev.ROOT)
        cases = re.findall(r"(?m)^#\[test\]\nfn (\w+)\(", tests.read_text())
        self.outcomes = dict.fromkeys(
            [*cases, merged.implementation.IDENTITY_TEST], "ok"
        )
        programs = {
            k: replace(p, inputs=(merged.RESUME,) if k == "scheduler-proof" else ())
            for k, p in ev.programs().items()
        }
        self.enterContext(patch.object(ev, "ROOT", self.root))
        self.enterContext(patch.object(ev.owner, "ROOT", self.root))
        self.enterContext(patch.object(merged.candidate, "TESTS", tests))
        self.enterContext(patch.object(ev, "programs", return_value=programs))
        self.enterContext(
            patch.object(merged.candidate, "prepare", side_effect=self.prepare)
        )
        self.enterContext(
            patch.object(merged.candidate, "regression", side_effect=self.regression)
        )
        self.enterContext(patch.object(merged, "run", return_value=b""))
        self.enterContext(patch.object(ev, "capture", side_effect=self.capture))
        self.tools = self.enterContext(
            patch.object(ev, "run_bounded", side_effect=self.tool)
        )
        self.enterContext(
            patch.dict(
                os.environ,
                {"CI": "", "GITHUB_ACTIONS": "", "BUILD_WORKSPACE_DIRECTORY": ""},
            )
        )
        self.enterContext(redirect_stderr(StringIO()))
        self.proofs = {
            name: source_proof(name, self.revision) for name in ev.owner.SOURCES
        }

    def prepare(self, workspace):
        source = workspace / merged.candidate.DECIDE
        tests = source.with_suffix("") / "tests.rs"
        tests.parent.mkdir(parents=True)
        shutil.copyfile(self.source, source)
        shutil.copyfile(merged.candidate.TESTS, tests)

    def regression(self, workspace, variant):
        source = workspace / merged.candidate.DECIDE
        self.assertEqual(source.read_bytes(), self.source.read_bytes())
        tests = source.with_suffix("") / "tests.rs"
        self.assertEqual(
            tests.read_bytes(),
            merged.candidate.TESTS.read_bytes() + merged.implementation.ORACLE,
        )
        self.assertEqual(variant, "candidate")
        return self.outcomes

    def tool(self, argv, timeout, env, expected=0):
        if argv[1] == "run":
            return b""
        return fixtures.exported()["control" if expected else "conformance"]

    def capture(self, program, timeout):
        name = program.method
        if name in self.proofs:
            output, report = self.proofs[name]
            return output, {"result.json": ev.encode(report)}
        if name in ev.owner.MODELS:
            return fixtures.transcript(
                name
            ).encode(), fixtures.exported() if name == ev.owner.STORE else {}
        if name == "lean":
            return fixtures.lean().encode(), {}
        if name == "tlc":
            return "\n".join(
                f"ok    {ev.MODEL}/{case}.cfg: {outcome} (16 distinct states found)"
                for case, outcome in ev.TLC.items()
            ).encode(), {}
        self.assertEqual(name, "hydro")
        rows = [
            f"test {case} ... ok\n{label}: 4 Hydro executions of production deciders"
            for label, case in ev.SCENARIOS.items()
        ]
        rows.append(
            "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished"
        )
        return "\n".join(rows).encode(), {}

    def test_plan_rejects_wrong_revision_digest_extra_file_and_hidden_changes(self):
        plan = self.revision.plan()
        self.assertEqual(plan["direct"], ["scheduler-proof"])
        self.assertEqual(plan["required"], list(merged.REQUIRED))
        for revised in (
            replace(self.revision, base=self.revision.merged),
            replace(self.revision, merged=self.revision.base),
            replace(self.revision, candidate="0" * 64),
        ):
            with self.assertRaises(ValueError):
                revised.plan()
        self.git("update-index", "--assume-unchanged", merged.RESUME)
        with self.assertRaisesRegex(ValueError, "hidden"):
            self.revision.plan()
        self.git("update-index", "--no-assume-unchanged", merged.RESUME)
        (self.root / "extra").write_text("changed")
        with self.assertRaisesRegex(ValueError, "clean checkout"):
            self.revision.plan()
        with self.assertRaisesRegex(ValueError, "only the reviewed"):
            replace(self.revision, merged=self.commit()).plan()

    def test_only_reviewed_trait_changes_are_accepted(self):
        self.source.write_bytes(self.source.read_bytes() + b"// extra change\n")
        with self.assertRaisesRegex(ValueError, "identity traits"):
            replace(
                self.revision,
                merged=self.commit(),
                candidate=ev.digest(self.source.read_bytes()),
            ).plan()

    def test_merge_publishes_only_the_bound_receipt(self):
        binding = ev.digest(ev.encode(self.revision.plan()))
        key = merged.collect(self.store, "journal-lean", binding)
        packet = ev.inspect(self.store, key)
        self.assertEqual(packet["qualification"], binding)
        packets = [
            path.name
            for path in self.store.iterdir()
            if path.is_file() and path.read_bytes().startswith(b'{"artifacts":')
        ]
        self.assertEqual(packets, [key])

    def test_merge_is_bound_to_every_receipt_and_the_exact_report(self):
        report = merged.qualify(self.revision, self.store)
        key = report.pop("receipt")
        self.assertEqual(
            self.tools.call_args_list[0].args[0],
            ("mise", "run", "verification:scheduler-proof"),
        )
        self.assertEqual(
            self.tools.call_args_list[1].args[0],
            ("mise", "run", "verification:journal-source-proof"),
        )
        self.assertEqual(
            merged.qualify(self.revision, self.store, key), dict(report, receipt=key)
        )
        for field in (
            "candidate",
            "merged",
            "base",
            "tree",
            "required",
            "fingerprints",
        ):
            changed = ev.put(self.store, ev.encode(dict(report, **{field: None})))
            with self.assertRaisesRegex(ValueError, "required checks"):
                merged.qualify(self.revision, self.store, changed)
        for replacement in (
            None,
            report["receipts"]["journal-lean"],
            ev.collect(self.store, "hydro", 1),
        ):
            receipts = dict(report["receipts"])
            if replacement is None:
                del receipts["hydro"]
            else:
                receipts["hydro"] = replacement
            changed = ev.put(self.store, ev.encode(dict(report, receipts=receipts)))
            with self.assertRaises(ValueError):
                merged.qualify(self.revision, self.store, changed)
        raw = self.store / report["receipts"]["hydro"]
        raw.write_bytes(b"corrupt")
        with self.assertRaisesRegex(ValueError, "corrupt"):
            merged.qualify(self.revision, self.store, key)
        raw.unlink()
        with self.assertRaises(ValueError):
            merged.qualify(self.revision, self.store, key)

    def test_wrong_owner_revision_candidate_or_missing_control(self):
        self.proofs["journal-source-proof"][1]["verified_revision"] = self.revision.base
        with self.assertRaisesRegex(ValueError, "another revision"):
            merged.qualify(self.revision, self.store)
        scheduler = self.proofs["scheduler-proof"][1]
        scheduler["inputs"]["files_sha256"][merged.RESUME] = "f" * 64
        with self.assertRaisesRegex(ValueError, "another revision"):
            merged.qualify(self.revision, self.store)
        del scheduler["rejected_variants"]["acceptDeleted"]
        with self.assertRaisesRegex(ValueError, "missing mutation"):
            merged.qualify(self.revision, self.store)

    def test_check_repeats_owner_freshness_and_refuses_replaced_receipt(self):
        result = merged.qualify(self.revision, self.store)
        self.proofs["scheduler-proof"][1]["assumptions"].append("different")
        with self.assertRaisesRegex(ValueError, "owner proof was replaced"):
            merged.qualify(self.revision, self.store, result["receipt"])

    def test_dirty_inputs_during_collection_block_the_report(self):
        def collect_then_modify(*args):
            self.source.write_bytes(self.source.read_bytes() + b"\n")
            return ev.collect(self.store, "hydro", 1)

        with (
            patch.object(merged, "collect", side_effect=collect_then_modify),
            self.assertRaisesRegex(ValueError, "clean checkout"),
        ):
            merged.qualify(self.revision, self.store)

    def test_failed_positive_case_and_ci_block_qualification(self):
        with (
            patch.dict(os.environ, {"CI": "1"}),
            self.assertRaisesRegex(ValueError, "local only"),
        ):
            merged.qualify(self.revision, self.store)
        self.store.mkdir()
        self.store.chmod(0o755)
        with self.assertRaisesRegex(ValueError, "private evidence"):
            merged.qualify(self.revision, self.store)
        self.store.chmod(0o700)
        self.tools.assert_not_called()
        self.outcomes[merged.candidate.PAUSED] = "FAILED"
        with self.assertRaisesRegex(ValueError, "regression"):
            merged.qualify(self.revision, self.store)


if __name__ == "__main__":
    unittest.main()
