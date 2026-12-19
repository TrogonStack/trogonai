import json
import tempfile
import unittest
from contextlib import nullcontext
from unittest.mock import patch

import observe
from compare_runs import completed, requests
from observations import facts
from variants import CONTINUE_TASK, RESUMES

FREEHAND = "fh.opening.first-user-once"
PI = "pi.session.print-continue"
MARKER = b"TROGONAI_SESSION_ID=sample-123.test_1\n"


class Continuation(unittest.TestCase):
    def capture(self, case, first=(0, MARKER, False), second=(0, False)):
        calls = []
        recorders = []
        make = observe.make_recorder

        def recorder(*args):
            recorders.append(make(*args))
            return recorders[-1]

        def execute(cmd, cwd, env, limit):
            calls.append((cmd, cwd, env))
            server = recorders[0]
            if len(calls) == 1:
                self.assertEqual(cmd[-3:], ["--print-session-id", "--", observe.TASK])
                (cwd / "checkpoint").write_text("saved")
                for _ in range(2 if case == FREEHAND else 1):
                    server.handle("POST", "/v1/responses", b"{}")
                return first[0], b"first", first[1], first[2]

            original, original_cwd, original_env = calls[0]
            self.assertEqual(cmd[:-4], original[:-3])
            self.assertEqual(
                cmd[-4:], ["--resume", "sample-123.test_1", "--", CONTINUE_TASK]
            )
            self.assertEqual(cwd, original_cwd)
            self.assertIs(env, original_env)
            self.assertEqual((cwd / "checkpoint").read_text(), "saved")
            server.handle("POST", "/v1/responses", b"{}")
            return second[0], b"second", b"", second[1]

        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("observe.tempfile.TemporaryDirectory", return_value=nullcontext(tmp)),
            patch("candidate.confined", return_value=["sandbox", "fixture"]) as sandbox,
            patch("observe.make_recorder", recorder),
            patch("observe.execute", execute),
        ):
            row = observe.run(case, "fixture")
            sandbox.assert_called_once()
            self.assertEqual(len(recorders), 1)
            self.assertNotIn("sample-123", json.dumps(row))
        return row, len(calls)

    def test_native_resumes_in_place_and_observes_both_exits(self):
        for case in RESUMES:
            with self.subTest(case=case):
                row, count = self.capture(case, first=(0, b"notice\n" + MARKER, False))
                self.assertEqual(count, 2)
                self.assertEqual(row["answer"], "first")
                self.assertEqual(row["continuation"]["answer"], "second")
                self.assertTrue(completed(case, row))
                row["continuation"]["first_request_count"] += 1
                self.assertFalse(completed(case, row))

    def test_no_resume_on_ambiguous_id_or_failed_first_prompt(self):
        for first in (
            (0, b"", False),
            (0, MARKER + MARKER, False),
            (0, b"prefix " + MARKER, False),
            (0, b"TROGONAI_SESSION_ID=../path\n", False),
            (0, b"TROGONAI_SESSION_ID=..\n", False),
            (0, b"TROGONAI_SESSION_ID=" + b"x" * 256, False),
            (1, MARKER, False),
            (0, MARKER, True),
        ):
            with self.subTest(first=first):
                row, count = self.capture(PI, first=first)
                self.assertEqual(count, 1)
                self.assertFalse(completed(PI, row))
                self.assertNotIn("answer", row["continuation"])
                self.assertIsNone(
                    facts(row, requests(PI, row, "candidate"))[
                        "resumed_with_previous_answer"
                    ]
                )

    def test_failed_continuation_does_not_complete_the_case(self):
        for second in [(1, False), (0, True)]:
            with self.subTest(second=second):
                row, count = self.capture(PI, second=second)
                self.assertEqual(count, 2)
                self.assertFalse(completed(PI, row))

    def test_opening_is_once_and_answer_comes_from_the_actual_response(self):
        row, _ = self.capture(FREEHAND)
        calls = requests(FREEHAND, row, "candidate")
        tree = observe.BASE / "cases/fixtures" / FREEHAND / "tree"
        home, project = [
            (tree / path / "AGENTS.md").read_text().strip()
            for path in ("home", "workspace")
        ]
        user = {"role": "user", "content": f"{home}\n{project}\n{observe.TASK}"}
        answer = {
            "role": "assistant",
            "content": [{"type": "output_text", "text": "observed answer"}],
        }
        follow_up = {"role": "user", "content": CONTINUE_TASK}
        row["events"][-3]["payload"]["body"]["output"] = [answer]
        for request in calls:
            request["body"]["input"] = [user]
            request["body"]["reasoning"] = {"effort": "high"}
        resumed = calls[-1]["body"]["input"]
        resumed.extend([answer, follow_up])
        self.assertTrue(all(facts(row, calls).values()))
        for extra, field in (
            (answer, "resumed_with_previous_answer"),
            (dict(user, content=home), "home_guidance_once"),
            (dict(user, content=project), "project_guidance_once"),
            (dict(user, content=observe.TASK), "opening_task_once"),
            (follow_up, "continuation_prompt_seen"),
        ):
            with self.subTest(field=field):
                resumed.insert(1, extra)
                self.assertFalse(facts(row, calls)[field])
                resumed.pop(1)
        resumed[1] = dict(answer, role="user")
        self.assertFalse(facts(row, calls)["resumed_with_previous_answer"])
        resumed[1] = answer
        row["events"][-3]["payload"]["body"]["output"] = []
        self.assertIsNone(facts(row, calls)["resumed_with_previous_answer"])

    def test_no_guidance_claim_without_fixture_files(self):
        row, _ = self.capture(PI)
        calls = requests(PI, row, "candidate")
        result = facts(row, calls)
        self.assertIsNone(result["home_guidance_once"])
        self.assertIsNone(result["project_guidance_once"])
        self.assertFalse(result["resumed_with_previous_answer"])
        del row["continuation"]["first_request_count"]
        self.assertIsNone(facts(row, calls)["resumed_with_previous_answer"])
        row["side"] = "reference"
        self.assertFalse(facts(row, calls)["resumed_with_previous_answer"])

    def test_resume_preserves_the_requested_effort(self):
        for case, effort in [(PI, "medium"), (FREEHAND, "high")]:
            row, _ = self.capture(case)
            calls = requests(case, row, "candidate")
            key = "resumed_with_expected_effort"
            self.assertFalse(facts(row, calls)[key])
            calls[0]["body"]["reasoning"] = {"effort": effort}
            calls[-1]["body"]["reasoning"] = {"effort": "low"}
            self.assertFalse(facts(row, calls)[key])
            calls[-1]["body"]["reasoning"] = {"effort": effort}
            self.assertTrue(facts(row, calls)[key])
            calls[0]["body"].pop("reasoning")
            self.assertFalse(facts(row, calls)[key])
