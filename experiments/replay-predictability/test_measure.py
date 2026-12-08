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


def done(started=None):
    summary = None if started is None else {"started_at_ms": started}
    return {"turn_completed": {"files": [], "turn_summary": summary}}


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
        lines = []
        for i, e in enumerate(events):
            e, at = e if isinstance(e, tuple) else (e, ts)
            if "turn_completed" in e and not e["turn_completed"].get("turn_summary"):
                # A turn that says when it started; tests that need another start pass their own.
                e = {"turn_completed": {**e["turn_completed"], "turn_summary": {"started_at_ms": at}}}
            lines.append((frame(i + 1, e, at) if "kind" not in e else json.dumps({**e, "seq": i + 1, "timestamp_ms": at})) + "\n")
        path.write_text("".join(lines))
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
        self.assertEqual(turn.steps[0].outcome(), ("success", "failure"))
        self.assertEqual(turn.steps[1].marker, measure.END)

    def test_exit_code_is_part_of_the_outcome(self):
        logs = self.logs()
        path = logs.write("s", [user(), call("a", "shell", {"cmd": "x"}), result("a", "shell", code=2), done()], 1)
        step = measure.read_session(path).turns[0].steps[0]
        self.assertEqual(step.outcome(), ("success:exit2",))

    def test_interrupted_turn_has_no_end_and_torn_line_is_skipped(self):
        logs = self.logs()
        path = logs.write("s", [user(), call("a", "shell", {"cmd": "x"})], 1)
        with path.open("a") as handle:
            handle.write('{"schema_version":4,"seq":3,"ev')
        session = measure.read_session(path)
        self.assertEqual(session.skipped_lines, 1)
        self.assertFalse(session.turns[0].finished)
        self.assertNotIn(measure.END, [s.marker for s in session.turns[0].steps])


class FormatTests(LogsCase):
    def test_native_event_log_turns_are_read(self):
        native = {"kind": "history_turn_committed", "payload": {"turn": {
            "kind": "assistant", "user": {"text": "go"}, "assistant": "done", "provider_replay": None,
            "execution": {"tool_steps": [{
                "assistant": None,
                "tool_calls": [{"id": "a", "name": "shell", "arguments_json": "{\"cmd\":\"x\"}",
                                "provider_result": None}],
                "tool_results": [{"tool_call_id": "a", "tool_name": "shell", "status": "success",
                                  "command_process_presentation": {"kind": "exit_code", "value": 1}}],
            }], "steering": []},
        }}}
        logs = self.logs()
        path = logs.write("s", [{"kind": "session_started", "payload": {}}, native], 1)
        turn, = measure.read_session(path).turns
        self.assertTrue(turn.finished)
        self.assertEqual([s.marker for s in turn.steps], [None, measure.END])
        self.assertEqual(turn.steps[0].outcome(), ("success:exit1",))

    def test_a_turn_ended_by_a_tool_result_has_no_final_model_call(self):
        logs = self.logs()
        path = logs.write("s", [user(), call("a", "ask", {}), result("a", "ask"), done()], 1)
        turn, = measure.read_session(path).turns
        self.assertEqual([s.marker for s in turn.steps], [None])

    def test_a_reply_with_only_provider_calls_is_a_step_that_never_replays(self):
        logs = self.logs()
        provider_call = {"tool_call": {"call_id": "p", "tool_name": "web_search", "arguments_json": "{}",
                                       "provenance": "provider_executed"}}
        path = logs.write("s", [user(), provider_call, result("p", "web_search"), assistant("ok"), done()], 1)
        turn, = measure.read_session(path).turns
        self.assertEqual([s.marker for s in turn.steps], [measure.PROVIDER, measure.END])

    def test_local_calls_beside_a_provider_call_stay_in_the_next_state(self):
        logs = self.logs()
        provider_call = {"tool_call": {"call_id": "p", "tool_name": "web_search", "arguments_json": "{}",
                                       "provenance": "provider_executed"}}

        def turn(code):
            return [user(), provider_call, call("a", "shell", {"cmd": "make test"}), result("a", "shell", code=code),
                    call("b", "read", {"path": "out.log"}), result("b", "read"), assistant("ok"), done()]

        path = logs.write("s", turn(0) + turn(1), 1)
        states = [[state for _, state, _, _ in measure.contexts(t, "exact", 1)][1]
                  for t in measure.read_session(path).turns]
        self.assertNotEqual(states[0], states[1])
        self.assertIn("shell", " ".join(states[1][0]))

    def test_a_file_named_twice_is_read_once(self):
        logs = self.logs()
        path = logs.write("s", routine_turn() + routine_turn(), 1)
        self.assertEqual(len(measure.find_logs([logs.dir.name, str(path)])), 1)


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

    def test_call_order_is_part_of_the_step(self):
        def turn(first, second):
            return [user(), call("a", "write", {"v": first}), call("b", "write", {"v": second}),
                    result("a", "write"), result("b", "write"), done()]

        logs = self.logs()
        for i in range(3):
            logs.write(f"ab{i}", turn(1, 2), ts=1000 + i)
        logs.write("ba", turn(2, 1), ts=2000)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        score, _ = measure.measure(sessions, "exact", order=1, min_support=2, confidence=0.9)
        self.assertEqual(score.wrong, 1)

    def test_steps_recorded_later_never_teach_an_earlier_step(self):
        logs = self.logs()
        # Session "early" starts first, but its routine turns are recorded after "late" runs.
        logs.write("early", [({"component_publication": {}}, 0)] + [(e, 5000) for e in routine_turn() * 3], ts=0)
        logs.write("late", routine_turn(), ts=2000)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        self.assertLess(sessions[0].started_ms, sessions[1].started_ms)
        score, _ = measure.measure(sessions, "exact", order=1, min_support=1, confidence=0.5)
        # "early" may learn from "late" (2 tool steps in each of its 3 turns); "late" learns nothing,
        # though "early" started first. Ordering by session start would also credit "late" with 2.
        self.assertEqual(score.predicted, 6)

    def test_a_turn_learns_nothing_written_after_it_started(self):
        logs = self.logs()
        # Two sessions finish the routine at 2000 and 3000, while "slow" is running:
        # it started at 1000 and was written at 5000.
        logs.write("x", routine_turn(), ts=2000)
        logs.write("y", routine_turn(), ts=3000)
        slow = routine_turn()
        slow[-1] = done(started=1000)
        logs.write("slow", slow, ts=5000)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        self.assertEqual(sessions[0].turns[0].steps[0].score_ts, 1000)
        score, _ = measure.measure(sessions, "exact", order=1, min_support=1, confidence=0.5)
        # Only "y" learns, from "x": its 2 tool steps. "slow" learns nothing.
        self.assertEqual(score.predicted, 2)

    def test_a_turn_without_a_start_time_starts_when_the_previous_turn_ended(self):
        logs = self.logs()
        first = [user(), assistant("hi"), done()]
        second = routine_turn()
        second[-1] = {"turn_completed": {"files": [], "turn_summary": {"started_at_ms": 0}}}
        path = logs.write("s", [(e, 100) for e in first] + [(e, 900) for e in second], 0)
        session = measure.read_session(path)
        self.assertEqual(session.turns[1].steps[0].score_ts, 100)
        self.assertEqual(session.turns[1].steps[0].learn_ts, 900)

    def test_a_parallel_batch_teaches_only_once_its_turn_is_written(self):
        logs = self.logs()
        batch = [user(), call("a", "read", {"path": "x"}), call("b", "read", {"path": "y"}),
                 result("a", "read"), result("b", "read"), assistant("done", standalone=True)]
        logs.write("early", batch + [done()], ts=500)
        # The batch's first call is recorded at 1000, its second at 3000, its turn at 4000.
        times = [1000, 1000, 3000, 3500, 3500, 4000]
        logs.write("spread", list(zip(batch, times)) + [(done(started=1000), 4000)], ts=1000)
        logs.write("probe", batch + [done()], ts=2000)
        sessions = {s.path.parent.name: s for s in (measure.read_session(p) for p in measure.find_logs([logs.dir.name]))}
        step = sessions["spread"].turns[0].steps[0]
        self.assertEqual((step.score_ts, step.learn_ts), (1000, 4000))
        score, _ = measure.measure(list(sessions.values()), "exact", order=1, min_support=2, confidence=0.5)
        # "probe" has support 1, from "early". Learning "spread" from its first call would make it 2.
        self.assertEqual(score.predicted, 0)

    def test_an_overlapping_native_turn_learns_nothing_written_after_it_started(self):
        def native_routine(started):
            def step(cid, name, args, presentation):
                return {"assistant": None,
                        "tool_calls": [{"id": cid, "name": name, "arguments_json": json.dumps(args),
                                        "provider_result": None}],
                        "tool_results": [{"tool_call_id": cid, "tool_name": name, "status": "success",
                                          "command_process_presentation": presentation}]}
            return {"kind": "history_turn_committed", "payload": {"turn": {
                "kind": "assistant", "user": {"text": "nightly check"}, "assistant": "all good",
                "provider_replay": None,
                "execution": {"tool_steps": [
                    step("a", "shell", {"cmd": "make test"}, {"kind": "exit_code", "value": 0}),
                    step("b", "read", {"path": "out.log"}, None),
                ], "steering": [], "turn_summary": {"started_at_ms": started}},
            }}}
        logs = self.logs()
        logs.write("x", routine_turn(), ts=2000)
        logs.write("y", routine_turn(), ts=3000)
        # The native turn started at 1000 and was committed at 5000, while "x" and "y" ran.
        logs.write("slow", [{"kind": "session_started", "payload": {}}, native_routine(1000)], ts=5000)
        sessions = {s.path.parent.name: s for s in (measure.read_session(p) for p in measure.find_logs([logs.dir.name]))}
        step = sessions["slow"].turns[0].steps[0]
        self.assertEqual((step.score_ts, step.learn_ts), (1000, 5000))
        score, _ = measure.measure(list(sessions.values()), "exact", order=1, min_support=1, confidence=0.5)
        # Only "y" learns, from "x". The native turn matches the routine but learns nothing.
        self.assertEqual(score.predicted, 2)

    def test_sessions_with_equal_timestamps_never_teach_each_other(self):
        logs = self.logs()
        logs.write("a", routine_turn() + routine_turn(), ts=1000)
        logs.write("b", routine_turn() + routine_turn(), ts=1000)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        score, _ = measure.measure(sessions, "exact", order=1, min_support=1, confidence=0.5)
        self.assertEqual(score.predicted, 0)

    def test_the_first_step_after_steering_is_never_replayed(self):
        def turn():
            return [user(), {"steering": {"text": "also check"}}, call("a", "read", {"path": "x"}),
                    result("a", "read"), done()]

        logs = self.logs()
        for i in range(4):
            logs.write(f"s{i}", turn(), ts=1000 + i)
        sessions = [measure.read_session(p) for p in measure.find_logs([logs.dir.name])]
        score, _ = measure.measure(sessions, "exact", order=1, min_support=1, confidence=0.5)
        self.assertEqual(score.predicted, 0)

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
