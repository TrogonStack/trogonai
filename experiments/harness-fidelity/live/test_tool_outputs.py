"""Exercise the evidence checks separately from exact JSON equality."""

import copy
import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from collect import selected
from compare_runs import compare, expected, output_diagnostics, report


def capture(case, text, side="reference"):
    row, script = expected(case)
    assert len(script) == 2
    call = script[0]
    result = {"type": "function_call_output", "call_id": "test", "output": text}
    response = {
        "type": "function_call",
        "call_id": "test",
        "name": call["name"],
        "arguments": json.dumps(call["arguments"]),
    }
    row.update(
        side=side,
        before={},
        after={},
        home="/fixture",
        freehand_home="/fixture",
        answer="done",
        returncode=0,
        timeout=False,
        audit={"checked": 2, "blocked": 0},
        exchange_elapsed_ns=[60_000_000],
        events=[],
    )
    for content, replies in (([], [response]), ([result], [])):
        for kind, payload in (
            ("request", {"body": {"input": content}}),
            ("response", {"status": 200, "body": {"output": replies}}),
        ):
            row["events"].append(
                {
                    "case_id": case,
                    "seq": len(row["events"]),
                    "kind": kind,
                    "payload": payload,
                }
            )
    return row


def item(row):
    return row["events"][2]["payload"]["body"]["input"][0]


def check(a, b):
    return output_diagnostics(a, b, expected(a["case_id"])[1])


class OutputTests(unittest.TestCase):
    def test_scope_does_not_shrink_when_every_file_is_missing(self):
        cases = list(selected(tool_outputs=True))
        self.assertEqual(len(cases), 33)
        self.assertNotIn("fh.loop.max-turns", cases)
        with (
            tempfile.TemporaryDirectory() as left,
            tempfile.TemporaryDirectory() as right,
        ):
            result = report([Path(left)], [Path(right)], tool_outputs=True)
        self.assertEqual(set(result["cases"]), set(cases))
        self.assertEqual(
            sorted(s["cases"] for s in result["styles"].values()), [15, 18]
        )
        for style in result["styles"].values():
            self.assertEqual(style["verified_output_items"], 0)

    def test_only_a_bounded_terminal_duration_can_differ(self):
        case = "fh.bash.exit-footer"
        a = capture(case, "text\n[exit 7, 0.0s]")
        b = capture(case, "text\n[exit 7, 0.1s]", "candidate")
        self.assertEqual(check(a, b), {"verified": True, "differences": ["elapsed"]})
        self.assertFalse(compare(case, a, b)["same_output_items"])
        for changed in (
            "text\n[exit 0, 0.1s]",
            "text\n[exit 7, 0.2s]",
            "text\n[exit 7, 0.1s]\n",
            "other\n[exit 7, 0.1s]",
            "text\n[exit 7, 00.1s]",
        ):
            item(b)["output"] = changed
            b["exchange_elapsed_ns"] = [500_000_000]
            self.assertFalse(check(a, b)["verified"])
        item(b)["output"] = "text\n[exit 7, 0.1s]"
        for bounds in (None, [], [-1], [True], [49_999_999]):
            b["exchange_elapsed_ns"] = bounds
            self.assertFalse(check(a, b)["verified"])

    def test_no_waiver_for_embedded_text_unissued_calls_or_metadata(self):
        a = capture("fh.bash.exit-footer", "[exit 7, 0.0s]\n[exit 7, 0.0s]")
        b = copy.deepcopy(a)
        item(b)["output"] = "[exit 7, 0.1s]\n[exit 7, 0.0s]"
        self.assertFalse(check(a, b)["verified"])
        item(b)["output"] = "[exit 7, 0.0s]\n[exit 7, 0.1s]"
        for field, value in (
            ("call_id", "other"),
            ("extra", None),
            ("type", "message"),
        ):
            other = copy.deepcopy(b)
            item(other)[field] = value
            self.assertFalse(check(a, other)["verified"])
        item(a)["call_id"] = item(b)["call_id"] = "invented"
        self.assertFalse(check(a, b)["verified"])

    def test_parallel_results_keep_the_issued_order_and_call_identity(self):
        case = "fh.bash.parallel-serial"
        _, script = expected(case)
        a = capture("fh.bash.exit-footer", "one\n[exit 0, 0.0s]")
        a["case_id"] = case
        a["events"][1]["payload"]["body"]["output"] = [
            {**call, "arguments": json.dumps(call["arguments"]), "call_id": key}
            for key, call in zip(("test", "other"), script[0]["calls"], strict=True)
        ]
        a["events"][2]["payload"]["body"]["input"].append(
            {**item(a), "output": "two\n[exit 0, 0.0s]", "call_id": "other"}
        )
        b = copy.deepcopy(a)
        self.assertTrue(check(a, b)["verified"])
        b["events"][2]["payload"]["body"]["input"].reverse()
        self.assertFalse(check(a, b)["verified"])
        b = copy.deepcopy(a)
        b["events"][1]["payload"]["body"]["output"][0]["name"] = "read"
        self.assertFalse(check(a, b)["verified"])

    def test_duration_must_cover_the_scripted_sleep(self):
        a = capture("fh.history.transcript-write", "startmid\n[exit 0, 0.9s]")
        a["exchange_elapsed_ns"] = [1_100_000_000]
        self.assertFalse(check(a, a)["verified"])
        item(a)["output"] = "startmid\n[exit 0, 1.0s]"
        self.assertTrue(check(a, a)["verified"])

    def test_images_remain_structurally_exact_and_duplicates_fail(self):
        a = capture("pi.read.head-continuation", [{"type": "input_image", "n": 1}])
        b = copy.deepcopy(a)
        self.assertTrue(check(a, b)["verified"])
        item(b)["output"][0]["n"] = True
        self.assertFalse(check(a, b)["verified"])
        b = copy.deepcopy(a)
        b["events"][2]["payload"]["body"]["input"].append(item(b))
        self.assertFalse(check(a, b)["verified"])

    def test_path_must_refer_to_the_captured_session(self):
        a, b = [
            capture("fh.bash.login-shell", f"/fixture/{name}\n[exit 0, 0.0s]")
            for name in ("one", "two")
        ]
        self.assertFalse(check(a, a)["verified"])
        a["shell_session"] = {"path": "/fixture/one"}
        b["shell_session"] = {"path": "/fixture/two"}
        self.assertEqual(check(a, b)["differences"], ["session_path"])
        self.assertTrue(check(a, b)["verified"])
        b["shell_session"] = a["shell_session"]
        self.assertFalse(check(a, b)["verified"])

    def test_only_order_and_backed_session_fields_can_differ_in_env(self):
        def env(name, reverse):
            row = capture("pi.bash.session-env", "")
            path = f"/fixture/{name}/log"
            row["shell_session"] = {"path": path, "id": name}
            lines = [
                "PI_CODING_AGENT=true",
                f"PI_MODEL={row['model']}",
                "PI_PROVIDER=loopback",
                "PI_REASONING_LEVEL=medium",
                "PI_OFFLINE=1",
                "PI_SKIP_VERSION_CHECK=1",
                f"PI_SESSION_ID={name}",
                f"PI_SESSION_FILE={path}",
            ]
            item(row)["output"] = (
                "\n".join(reversed(lines) if reverse else lines) + "\n"
            )
            return row

        a, b = env("one", False), env("two", True)
        self.assertEqual(
            check(a, b),
            {
                "verified": True,
                "differences": ["environment_order", "session_id", "session_path"],
            },
        )
        text = item(b)["output"]
        for other in (
            text.rstrip(),
            text.replace("\n", "\r\n"),
            text + "PI_OFFLINE=1\n",
            text.replace("medium", "high"),
            text.replace("ID=two", "ID=t"),
        ):
            item(b)["output"] = other
            self.assertFalse(check(a, b)["verified"])

    def test_recovery_requires_full_bytes_and_unchanged_surroundings(self):
        def recovered(path):
            row = capture(
                "pi.bash.tail-recovery",
                f"line\n[Showing lines 2-3. Full output: {path}]",
            )
            row["session_recovery"] = {
                path: hashlib.sha256(b"line\n" * 2500 + b"\n").hexdigest()
            }
            return row

        a, b = recovered("/one"), recovered("/two")
        self.assertEqual(
            check(a, b), {"verified": True, "differences": ["recovery_path"]}
        )
        text = item(b)["output"]
        for other in (
            text + "\n",
            text.replace("2-3", "1-3"),
            text + text,
            text.replace("/two", "/bad"),
        ):
            item(b)["output"] = other
            self.assertFalse(check(a, b)["verified"])
        item(b)["output"] = text
        b["session_recovery"]["/two"] = "bad"
        self.assertFalse(check(a, b)["verified"])
