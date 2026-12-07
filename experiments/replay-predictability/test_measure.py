"""Checks the step splitting and the no-peeking scoring of measure.py."""

import json
import tempfile
import unittest
from pathlib import Path

import measure


def frame(seq, event, ts=1000):
    return json.dumps({"schema_version": 4, "seq": seq, "timestamp_ms": ts, "event": event})


def user(text="go"):
    return {"user": {"text": text, "images": [], "work_id": None}}


def call(cid, name, args):
    return {"tool_call": {"call_id": cid, "tool_name": name, "arguments_json": json.dumps(args),
                          "provenance": "trogonai_local"}}


def result(cid, name, status="success", code=None):
    process = None if code is None else {"exited": {"code": code}}
    return {"tool_result": {"call_id": cid, "tool_name": name, "status": status,
                            "command_process_presentation": process}}


def done():
    return {"turn_completed": {"files": [], "turn_summary": None}}


def assistant(text, standalone=False):
    payload = {"text": text, "provider_replay": None}
    if standalone:
        payload["standalone_response"] = True
    return {"assistant": payload}


def routine_turn():
    """The same three-step chore every time: run tests, read the log, finish."""
    return [
        user("nightly check"),
        call("a", "shell", {"cmd": "make test"}),
        result("a", "shell", code=0),
        call("b", "read", {"path": "out.log"}),
        result("b", "read"),
        assistant("all good", standalone=True),
        done(),
    ]


class Logs:
    def __init__(self):
        self.dir = tempfile.TemporaryDirectory()

    def write(self, name, events, ts):
        path = Path(self.dir.name) / name / "events.jsonl"
        path.parent.mkdir(parents=True)
        path.write_text("".join(frame(i + 1, e, ts) + "\n" for i, e in enumerate(events)))
        return path


class LogsCase(unittest.TestCase):
    def logs(self):
        logs = Logs()
        self.addCleanup(logs.dir.cleanup)
        return logs


class SplitTests(LogsCase):
    def test_parallel_calls_are_one_step_and_final_text_is_one_end(self):
        logs = self.logs()
        path = logs.write("s", [
            user(),
            call("a", "read", {"path": "x"}),
            call("b", "read", {"path": "y"}),
            result("a", "read"),
            result("b", "read", status="failure"),
            assistant("done", standalone=True),
            done(),
        ], 1)
        turn, = measure.read_session(path).turns
        self.assertEqual(len(turn.steps), 2)
        self.assertEqual(len(turn.steps[0].calls), 2)
        self.assertEqual(turn.steps[0].outcome(), ("failure", "success"))
        self.assertEqual(turn.steps[1].marker, measure.END)

    def test_exit_code_is_part_of_the_outcome(self):
        logs = self.logs()
        path = logs.write("s", [user(), call("a", "shell", {"cmd": "x"}), result("a", "shell", code=2), done()], 1)
        step = measure.read_session(path).turns[0].steps[0]
        self.assertEqual(step.outcome(), ("success:exit_nonzero",))

    def test_interrupted_turn_has_no_end_and_torn_line_is_skipped(self):
        logs = self.logs()
        path = logs.write("s", [user(), call("a", "shell", {"cmd": "x"})], 1)
        with path.open("a") as handle:
            handle.write('{"schema_version":4,"seq":3,"ev')
        session = measure.read_session(path)
        self.assertEqual(session.skipped_lines, 1)
        self.assertFalse(session.turns[0].finished)
        self.assertNotIn(measure.END, [s.marker for s in session.turns[0].steps])


class ScoreTests(LogsCase):
    def test_a_session_never_predicts_itself(self):
        logs = self.logs()
        logs.write("only", routine_turn() + routine_turn(), 1)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        score, _ = measure.measure(sessions, "exact", order=1, min_support=1, confidence=0.5)
        self.assertEqual(score.predicted, 0)

    def test_repeated_routine_is_replayable_after_enough_support(self):
        logs = self.logs()
        for i in range(4):
            logs.write(f"s{i}", routine_turn(), ts=1000 + i)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        score, _ = measure.measure(sessions, "exact", order=1, min_support=2, confidence=0.9)
        # 3 steps a session; sessions 3 and 4 have support 2 and 3.
        # The two tool steps replay; the end of the turn is always the model's.
        self.assertEqual(score.steps, 12)
        self.assertEqual(score.predicted, 4)
        self.assertEqual(score.correct, 4)
        self.assertEqual(score.wrong, 0)

    def test_a_different_argument_is_a_miss_at_exact_but_a_hit_at_name(self):
        logs = self.logs()
        for i in range(3):
            logs.write(f"s{i}", routine_turn(), ts=1000 + i)
        odd = routine_turn()
        odd[3] = call("b", "read", {"path": "other.log"})
        logs.write("odd", odd, ts=2000)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        exact, _ = measure.measure(sessions, "exact", order=1, min_support=2, confidence=0.9)
        name, _ = measure.measure(sessions, "name", order=1, min_support=2, confidence=0.9)
        self.assertEqual(exact.wrong, 1)
        self.assertEqual(name.wrong, 0)

    def test_the_end_of_a_turn_is_never_replayed(self):
        logs = self.logs()
        for i in range(4):
            logs.write(f"s{i}", [user(), assistant("hi", standalone=True), done()], ts=1000 + i)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        score, _ = measure.measure(sessions, "exact", order=1, min_support=1, confidence=0.5)
        self.assertEqual(score.steps, 4)
        self.assertEqual(score.predicted, 0)
        self.assertEqual(score.correct, 0)

    def test_which_parallel_call_failed_is_part_of_the_state(self):
        def turn(failing):
            return [
                user(),
                call("a", "read", {"path": "x"}),
                call("b", "read", {"path": "y"}),
                result("a", "read", status="failure" if failing == "a" else "success"),
                result("b", "read", status="failure" if failing == "b" else "success"),
                call("c", "shell", {"cmd": f"fix {failing}"}),
                result("c", "shell", code=0),
                done(),
            ]

        logs = self.logs()
        for i in range(3):
            logs.write(f"a{i}", turn("a"), ts=1000 + i)
        logs.write("b", turn("b"), ts=2000)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        score, _ = measure.measure(sessions, "exact", order=1, min_support=2, confidence=0.9)
        # Session b's failing read is a state never seen before, so nothing is replayed
        # for its second step, and nothing is replayed wrongly.
        self.assertEqual(score.wrong, 0)

    def test_main_runs_and_writes_json(self):
        logs = self.logs()
        for i in range(3):
            logs.write(f"s{i}", routine_turn(), ts=1000 + i)
        out = Path(logs.dir.name) / "out.json"
        self.assertEqual(measure.main([logs.dir.name, "--json", str(out)]), 0)
        data = json.loads(out.read_text())
        self.assertEqual(data["sessions"], 3)
        self.assertIn("exact", data["levels"])


if __name__ == "__main__":
    unittest.main()
