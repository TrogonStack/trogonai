import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import evidence as ev


def lean():
    return "\n".join(
        f"'VerificationJournal.{name}' does not depend on any axioms"
        for name in ev.LAWS
    )


class EvidenceTest(unittest.TestCase):
    def test_lean_inventory(self):
        for output in (
            lean().splitlines()[0],
            "\n".join(lean().splitlines()[:-1]),
            lean().replace("replayReceipt", "otherReceipt"),
            lean() + "\nsorry",
            lean() + "\n" + lean(),
        ):
            with self.assertRaises(ValueError):
                ev.observe("lean", output)

    def test_tlc_checks_named_defects(self):
        output = "\n".join(
            f"ok    {ev.MODEL}/{case}.cfg: {result} (16 distinct states found)"
            for case, result in ev.TLC.items()
        )
        observed = ev.observe("tlc", output)
        self.assertEqual(observed["inventory"], ["ProjectGuard", "WorkGuard"])
        self.assertIn("WitnessTakeover", observed["controls"])
        self.assertNotIn("WorkGuard", observed["controls"])
        self.assertIn(f"{ev.MODEL}/VerificationWork.tla", ev.programs()["journal-tlc"].inputs)
        for bad in (
            output.replace("NoStaleApproval", "Unrelated"),
            output.replace("WithinAllowance", "ExclusiveLease"),
            output.replace("WorkGuard.cfg: pass", "WorkGuard.cfg: violation WithinAllowance"),
            output.replace("NoRecoveredTakeover", "NoRecoveredApproval"),
            output.replace("16 distinct", "0 distinct"),
            output.splitlines()[0],
        ):
            with self.assertRaises(ValueError):
                ev.observe("tlc", bad)

    def test_hydro_refuses_ci_before_launch(self):
        with patch.dict(os.environ, {"CI": "1"}), patch("subprocess.Popen") as launch:
            with self.assertRaises(ValueError):
                ev.execute(ev.programs()["hydro"], 1)
            launch.assert_not_called()

    def test_complete_hydro_orderings_and_producer_inputs(self):
        text = hydro()
        self.assertEqual(ev.observe("hydro", text)["counts"], {
            "removal": 70, "duplicate creation": 20, "missing schedule": 10,
        })
        for mutation in (
            text.replace("70 Hydro", "69 Hydro"),
            text.replace("exhaustive inputs: 20", "exhaustive inputs: 19"),
            text.replace("20 Hydro", "21 Hydro"),
            text.replace("10 Hydro", "2 Hydro"),
            text.replace("0 filtered", "1 filtered"),
            text + "\nother: 9 Hydro executions of production deciders",
            text + "\ntest result: FAILED. 1 failed",
        ):
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                ev.observe("hydro", mutation)
        tracked = ev.programs()["hydro"].inputs
        for path in ("build.rs", "src/lib.rs", ".config/mise/config.toml", "tests/decisions.rs"):
            self.assertIn(f"projects/hydro-verification/{path}", tracked)
        self.assertIn("rsworkspace/crates/decider/trogon-decider/src/lib.rs", tracked)
        self.assertIn("rsworkspace/crates/decider/trogon-decider-engine/src/decision.rs", tracked)
        self.assertIn("rsworkspace/crates/decider/trogon-decider-testing/src/lib.rs", tracked)
        self.assertIn("rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs", tracked)

    def test_hydro_cannot_swap_the_exploration_counts_or_test_names(self):
        text = hydro()
        for first, second in (
            ("exhaustive inputs: 70", "exhaustive inputs: 10"),
            (ev.SCENARIOS["duplicate creation"], ev.SCENARIOS["removal"]),
        ):
            swapped = text.replace(first, "SWAP").replace(second, first).replace("SWAP", second)
            with self.subTest(first=first), self.assertRaises(ValueError):
                ev.observe("hydro", swapped)

    def test_serial_hydro_keeps_cold_build_output_inside_its_test(self):
        self.assertEqual(ev.programs()["hydro"].argv[-1], "--test-threads=1")
        text = hydro()
        for label, test in ev.SCENARIOS.items():
            name = f"test {test} ... "
            log = "Compiling test inputs\n" if label == "removal" else ""
            start = text.index(f"{label}: ")
            index = text.rindex("test <unknown>", 0, start)
            text = text[:index] + name + log + text[index:].replace(name + "ok", "ok", 1)
        self.assertEqual(ev.observe("hydro", text)["counts"], ev.ORDERS)
        with self.assertRaises(ValueError):
            ev.observe("hydro", text.replace("exhaustive inputs: 20", "exhaustive inputs: 10"))
        with self.assertRaises(ValueError):
            ev.observe("hydro", text.replace("Compiling test inputs", "test another_case ... ok"))

    def test_zero_hydro_executions_cannot_pass(self):
        with self.assertRaises(ValueError):
            ev.observe("hydro", "test result: ok. 0 passed; 0 failed;")

    @patch("evidence.execute", return_value=lean().encode())
    def test_readback_and_invalidation(self, _execute):
        with TemporaryDirectory() as folder:
            store = Path(folder)
            key = ev.collect(store, "journal-lean", 1)
            packet = ev.inspect(store, key)
            self.assertEqual(packet["changed"], [])
            inputs = dict(packet["inputs"], **{ev.LEAN: "new"})
            with patch("evidence.fingerprint", return_value=inputs):
                self.assertEqual(ev.inspect(store, key)["changed"], [ev.LEAN])
            (store / packet["output"]).write_bytes(b"changed")
            with self.assertRaises(ValueError):
                ev.inspect(store, key)

    @patch("evidence.execute", return_value=lean().encode())
    def test_changing_inputs_prevent_receipt(self, _execute):
        with (
            TemporaryDirectory() as folder,
            patch("evidence.fingerprint", side_effect=[{"a": "1"}, {"a": "2"}]),
        ):
            with self.assertRaises(ValueError):
                ev.collect(Path(folder), "journal-lean", 1)
            self.assertEqual(list(Path(folder).iterdir()), [])

    def test_keys_are_digests(self):
        with self.assertRaises(ValueError):
            ev.get(Path("."), "../catalog.json")


def hydro():
    cases = {"removal": 70, "duplicate creation": 20, "missing schedule": 10}
    rows = [
        f"test <unknown> ...\trun time: 1ms | exhaustive inputs: {cases[label]}\n"
        f"{label}: {cases[label]} Hydro executions of production deciders\ntest {test} ... ok"
        for label, test in ev.SCENARIOS.items()
    ]
    rows.append("test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished")
    return "\n".join(rows)


def transcript(name):
    group, laws = ev.owner.LAWS[name]
    lines = [f"'{group}.{law}' does not depend on any axioms" for law in laws]
    lines.extend(
        f"ok    {cfg}: {outcome} (16 distinct states found)"
        for cfg, outcome in ev.owner.configs(name).items()
    )
    cases = ev.owner.NATIVE[name]
    for case in cases:
        panic = " - should panic" if case.startswith("suffix_checker_") else ""
        lines.append(f"test suite::{case}{panic} ... ok")
    counts = (4, len(cases) - 4) if name == ev.owner.STORE else (len(cases),)
    lines.extend(
        f"test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished"
        for n in counts
    )
    return "\n".join(lines)


def seal(files):
    files["manifest.json"] = ev.encode(
        {
            "schema": 1,
            "conform_exit": 0,
            "control_exit": 20,
            "sha256": {name: ev.digest(files[name]) for name in ev.owner.ARTIFACTS},
        }
    )
    return files


def exported():
    replies = ["conflict", "committed"]
    trace = [
        {"state": {"history": [0]}},
        {"state": {"history": [0, 3, 4], "reply": replies}},
        {
            "state": {
                "reply": replies,
                "readDone": True,
                "observed": 3,
                "suffix": [3, 4],
            }
        },
    ]
    store = ev.ROOT / "tlaworkspace/decider-store"
    output = transcript(ev.owner.STORE).encode()
    files = {
        "Guarded.cfg": (store / "Guarded.cfg").read_bytes(),
        "DeciderStore.tla": (store / "DeciderStore.tla").read_bytes(),
        "laws": output,
        "stores": output,
        "jetstream.json": ev.encode(trace),
        "conformance": b"Trace conforms: 3 observations matched;",
        "control": b"Error: Trace does not conform to DeciderStore: line 1 (observation 3 of 3) cannot be matched.",
        "lean.version": b"Lean (version 4.35.0-rc4)",
        "everystate.version": b"everystate 0.4.2",
        "rust.version": b"rustc 1.100.1\ncargo 1.100.1",
    }
    trace[-1]["state"]["suffix"] = []
    files["omitted.json"] = ev.encode(trace)
    return seal(files)


class OwnerEvidenceTest(unittest.TestCase):
    def test_mixed_inventory_requires_every_method(self):
        for name in ev.owner.MODELS:
            text = transcript(name)
            files = exported() if name == ev.owner.STORE else {}
            result = ev.observe(name, text, files)
            self.assertEqual(len(result["rust_tests"]), len(ev.owner.NATIVE[name]))
            for missing in (
                ev.owner.LAWS[name][1][0],
                ev.owner.NATIVE[name][-1],
                "AtMostOnce",
                "0 ignored",
            ):
                with (
                    self.subTest(name=name, removed=missing),
                    self.assertRaises(ValueError),
                ):
                    ev.observe(name, text.replace(missing, "unrelated"), files)

    def test_omitted_suffix_must_be_the_only_trace_difference(self):
        files = exported()
        self.assertEqual(ev.owner.verify_export(files)["winner"], 2)
        for changes in (
            {"omitted.json": files["jetstream.json"]},
            {"control": b"timeout"},
            {"Guarded.cfg": b"changed"},
            {"jetstream.json": files["jetstream.json"].replace(b"[3,4]", b"[1,2]")},
            {
                "omitted.json": files["omitted.json"].replace(
                    b'"observed":3', b'"observed":1'
                )
            },
        ):
            with self.assertRaises(ValueError):
                ev.owner.verify_export(seal(files | changes))
        with self.assertRaises(ValueError):
            ev.owner.verify_export(files | {"laws": b"changed"})
        del files["manifest.json"]
        with self.assertRaises(ValueError):
            ev.owner.verify_export(files)

    def test_store_receipt_retains_files_after_producer_cleanup(self):
        def owner(_program, _timeout, export):
            export.mkdir()
            for name, data in exported().items():
                (export / name).write_bytes(data)
            return transcript(ev.owner.STORE).encode()

        with (
            TemporaryDirectory() as folder,
            patch("evidence.execute", side_effect=owner),
        ):
            store = Path(folder)
            key = ev.collect(store, ev.owner.STORE, 1)
            packet = ev.inspect(store, key)
            self.assertEqual(
                packet["observation"]["trace_conformance"]["control_exit"], 20
            )
            with patch(
                "evidence.run_bounded",
                side_effect=[exported()["conformance"], exported()["control"]],
            ) as tool:
                self.assertEqual(ev.recheck_store(store, key)["trace_exit"], 0)
                self.assertEqual(
                    [call.args[-1] for call in tool.call_args_list], [0, 20]
                )
            (store / packet["artifacts"]["omitted.json"]).write_bytes(b"altered")
            with self.assertRaises(ValueError):
                ev.inspect(store, key)

    def test_freshness_is_not_a_new_source_proof(self):
        import re

        name = "scheduler-proof"
        self.assertEqual(ev.programs()[name].argv[-1], "--check")
        self.assertIn("admitDeleted", ev.owner.SCHEDULER_CONTROLS)
        for source in (
            "decider/trogon-decider-engine/src/decider_state.rs",
            "decider/trogon-decider-engine/src/decision.rs",
            "scheduler/trogon-scheduler-domain/src/commands/state.rs",
        ):
            self.assertIn(f"rsworkspace/crates/{source}", ev.programs()[name].inputs)
        path = ev.owner.SOURCES[name] + "/Properties.lean"
        content = (ev.ROOT / path).read_bytes()
        laws = re.findall(r"^theorem (\w+)", content.decode(), re.MULTILINE)
        report = {
            "schema": 2,
            "scope": "scheduler.resume.marshalling",
            "theorems": dict.fromkeys(laws, ()),
            "rejected_variants": dict.fromkeys(ev.owner.SCHEDULER_CONTROLS, "witness"),
            "inputs": {
                "files_sha256": {path: ev.digest(content)},
                "tools_sha256": dict.fromkeys(
                    ("lean", "charon", "charon-driver"), "a" * 64
                ),
            },
            "generated_sha256": dict.fromkeys(
                ("Replay.lean", "domain.llbc", "wire.llbc", "lean.jsonl"), "b" * 64
            ),
            "assumptions": ["ordered history"],
        }

        def check():
            return ev.observe(
                name,
                "Evidence matches current inputs in fixture",
                {"result.json": ev.encode(report)},
            )

        self.assertEqual(check()["mode"], "owner-freshness-only")
        report["theorems"][laws[0]] = ["sorryAx"]
        with self.assertRaises(ValueError):
            check()
        report["theorems"][laws[0]] = []
        del report["rejected_variants"]["rejectAll"]
        with self.assertRaises(ValueError):
            check()

    def test_runner_limits_output_before_exit_and_kills_a_stalled_child(self):
        import sys

        with (
            patch("evidence.MAX_OUTPUT", 1024),
            self.assertRaisesRegex(ValueError, "output too large"),
        ):
            ev.run_bounded(
                [
                    sys.executable,
                    "-c",
                    "print('x'*4096,flush=True);import time;time.sleep(5)",
                ],
                2,
                os.environ,
            )
        with self.assertRaisesRegex(ValueError, "timed out"):
            ev.run_bounded(
                [sys.executable, "-c", "import time;time.sleep(5)"], 0.1, os.environ
            )
