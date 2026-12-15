"""Keep host input selection independent of outputs and trial scoring."""

import base64
import io
import json
import tempfile
import unittest
import zipfile
from pathlib import Path

from build_controlled import WORKSPACE, example
from collect import CONTROL_RUNNER, reference_bundle
from compare_runs import compare, report
from controls import MODE, Controls
from test_tool_outputs import capture

CASE = "fh.bash.exit-footer"


def controlled(label, side, seconds="0.0"):
    controls = Controls(label, CASE)
    row = capture(CASE, f"[exit 7, {seconds}s]", side)
    for event in row["events"][::2]:
        event["payload"]["path"] = "/v1/responses"
    root = str(controls.root / "tree/home")
    row.update(
        home=root,
        freehand_home=root,
        control_mode=MODE,
        pair=label,
        shell_session=controls.session_record(),
        platform="test",
        arch="test",
        image="sha256:" + "a" * 64,
        binary_sha256="b" * 64,
        candidate_revision="c" * 40,
        seconds=1.25,
    )
    return row


class ControlTests(unittest.TestCase):
    def test_fresh_inputs_independent_of_execution_order(self):
        a = Controls("a" * 32, CASE)
        b = Controls("a" * 32, CASE)
        self.assertEqual(a.session_record(), b.session_record())
        for other in (
            Controls("b" * 32, CASE),
            Controls("a" * 32, "fh.bash.login-shell"),
        ):
            self.assertNotEqual(a.root, other.root)
            self.assertNotEqual(a.session_id, other.session_id)
        with self.assertRaises(ValueError):
            Controls("../outside", CASE)
        cmd = a.candidate(["tool", "prompt"], "tool")
        self.assertEqual(cmd[:2], ["tool", "--fixture"])
        bits, name = json.loads(cmd[2])
        self.assertEqual(base64.urlsafe_b64encode(bytes(bits)).decode(), a.session_id)
        self.assertEqual(name, a.recovery_name)
        self.assertEqual(cmd[3:], ["prompt"])

    def test_existing_root_is_never_removed(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = Controls("c" * 32, CASE)
            inputs.root = Path(tmp) / "run"
            with inputs.directory() as root:
                marker = root / "marker"
                marker.write_text("keep")
                with self.assertRaises(FileExistsError), inputs.directory():
                    self.fail("reused root")
                self.assertEqual(marker.read_text(), "keep")
            self.assertFalse(root.exists())

    def test_no_drift_tolerance_on_exact_output(self):
        a = controlled("a" * 32, "reference")
        b = controlled("a" * 32, "candidate")
        self.assertTrue(compare(CASE, a, b)["same_output_items"])
        b = controlled("a" * 32, "candidate", "0.1")
        self.assertFalse(compare(CASE, a, b)["same_output_items"])
        for other in (
            controlled("b" * 32, "candidate"),
            capture(CASE, "[exit 7, 0.0s]", "candidate"),
        ):
            with self.assertRaises(ValueError):
                compare(CASE, a, other)
        b["shell_session"] = None
        with self.assertRaises(ValueError):
            compare(CASE, a, b)

    def test_full_sequences_require_complete_unredacted_inputs_and_one_mode(self):
        left = controlled("b" * 32, "reference")
        right = controlled("b" * 32, "candidate")
        self.assertTrue(compare(CASE, left, right)["same_requests"])
        right["control_mode"] = "paired-host-inputs-v1"
        with self.assertRaises(ValueError):
            compare(CASE, left, right)
        right["control_mode"] = MODE
        body = right["events"][2]["payload"]["body"]
        body["prompt_cache_key"] = "changed"
        self.assertFalse(compare(CASE, left, right)["same_requests"])
        body["prompt_cache_key"] = "[redacted]"
        with self.assertRaisesRegex(ValueError, "redacted"):
            compare(CASE, left, right)
        for row in (left, right):
            row["events"] = row["events"][:2]
            row["audit"]["checked"] = 1
        self.assertFalse(compare(CASE, left, right)["same_requests"])

    def test_report_rejects_repeated_labels_and_keeps_labels_private(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirs = []
            for i in range(4):
                d = Path(tmp) / str(i)
                d.mkdir()
                side = "candidate" if i % 2 else "reference"
                row = controlled("a" * 32, side)
                (d / f"{CASE}.json").write_text(json.dumps(row))
                dirs.append(d)
            with self.assertRaisesRegex(ValueError, "reused control"):
                report(dirs[::2], dirs[1::2])
            single = report([dirs[0]], [dirs[1]], tool_outputs=True)
            self.assertIn(MODE, json.dumps(single))
            self.assertNotIn("a" * 32, json.dumps(single).replace("a" * 64, ""))
            self.assertNotIn(row["home"], json.dumps(single))

    def test_reference_controls_never_ship_to_stock_runs(self):
        for pair in (None, "a" * 32):
            with zipfile.ZipFile(io.BytesIO(reference_bundle(CASE, pair))) as bundle:
                for entry in (*CONTROL_RUNNER, "pair"):
                    self.assertEqual(entry in bundle.namelist(), pair is not None)
                self.assertNotIn("live/native_controls.rs", bundle.namelist())

    def test_controlled_examples_keep_the_actual_prompt_loop(self):
        for style in ("freehand", "pi"):
            path = WORKSPACE / f"crates/harness/trogonai-harness-{style}/src/main.rs"
            main = path.read_text()
            wrapper = example(main)
            self.assertEqual(
                wrapper.split("Ok(reply) =>")[1], main.split("Ok(reply) =>")[1]
            )
            self.assertIn("open_with_host(&deps, launch, id, &host, &style)", wrapper)
            self.assertIn("command.run(&deps.profile.store", wrapper)
            with self.assertRaises(ValueError):
                example("unknown entry")
