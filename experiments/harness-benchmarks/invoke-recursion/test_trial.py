"""Plumbing checks for the invoke-recursion experiment. No provider is called."""

import io
import itertools
import json
import shutil
import time
import unittest
from unittest import mock

import score
import trial
import workload


def script(agent, code):
    return json.loads(agent.run_script(code))


def silent_model(messages, tools):
    return {"role": "assistant", "content": "ok"}


@unittest.skipIf(shutil.which("node") is None, "node runs the programs")
class TrialTests(unittest.TestCase):
    def test_every_question_kind_is_answerable_from_its_logbook(self):
        kinds = set()
        for seed in range(12):
            task = workload.make_task(seed, days=20)
            kinds.add(task.kind)
            rows = workload.parse(" ".join(task.days))
            self.assertEqual(workload.answer_for(task.question, rows), task.expected)
            self.assertEqual(task, workload.make_task(seed, days=20))
        self.assertEqual(kinds, set(workload.KINDS))

    def test_both_arms_answer_under_compaction_when_played_as_intended(self):
        for seed in range(3):
            task = workload.make_task(seed, days=24)
            for arm in trial.ARMS:
                with self.subTest(seed=seed, arm=arm):
                    row = trial.run_task(task, arm, trial.control_model(arm), budget=600)
                    self.assertIsNone(row["error"])
                    self.assertTrue(row["correct"], row)
                    self.assertGreater(row["compactions"], 0)
                    self.assertEqual(row["invokes"], 1 if arm == "invoke" else 0)
                    self.assertFalse(row["tokens"]["estimated"])

    def test_a_baseline_program_keeps_nothing_and_cannot_invoke(self):
        agent = trial.Agent("baseline", silent_model, trial.Ledger(), 4000, {})
        script(agent, "globalThis.kept = 1; return 1;")
        self.assertEqual(script(agent, "return [typeof kept, typeof store, typeof history, typeof invoke];")["result"],
                         ["undefined"] * 4)

    def test_the_store_lasts_for_the_session_and_history_cannot_be_changed(self):
        agent = trial.Agent("invoke", silent_model, trial.Ledger(), 4000, {})
        agent.run_turn("Logbook, day 1: crate A-100 to Oslo, 5 kg.")
        script(agent, "store.count = 41;")
        self.assertEqual(script(agent, "store.count += 1; return store.count;")["result"], 42)
        self.assertEqual(agent.store, {"count": 42})
        outcome = script(agent, "'use strict'; history.push({});")
        self.assertIn("TypeError", outcome["error"])
        self.assertEqual(script(agent, "return history[0].content;")["result"],
                         "Logbook, day 1: crate A-100 to Oslo, 5 kg.")

    def test_history_still_holds_turns_that_compaction_removed(self):
        agent = trial.Agent("invoke", silent_model, trial.Ledger(), 120, {})
        for day in range(1, 8):
            agent.run_turn(f"Logbook, day {day}: crate A-{100 + day} to Oslo, 5 kg.")
        self.assertGreater(agent.ledger.compactions, 0)
        self.assertNotIn("day 1:", json.dumps(agent.messages))
        self.assertTrue(script(agent, "return history.some(h => h.content.includes('day 1:'));")["result"])

    def test_a_store_over_the_cap_is_refused_and_the_old_store_kept(self):
        agent = trial.Agent("invoke", silent_model, trial.Ledger(), 4000, {})
        script(agent, "store.small = true;")
        outcome = script(agent, f"store.big = 'x'.repeat({trial.STORE_CAP_BYTES});")
        self.assertIn("over the cap", outcome["store_error"])
        self.assertEqual(agent.store, {"small": True})

    def test_a_store_larger_than_a_pipe_buffer_arrives_whole(self):
        agent = trial.Agent("invoke", silent_model, trial.Ledger(), 4000, {})
        outcome = script(agent, "store.big = 'x'.repeat(200000); return 'saved';")
        self.assertEqual(outcome["result"], "saved")
        self.assertEqual(len(agent.store["big"]), 200000)

    def test_a_store_that_cannot_be_serialized_is_refused_without_losing_the_result(self):
        agent = trial.Agent("invoke", silent_model, trial.Ledger(), 4000, {})
        script(agent, "store.kept = 1;")
        for code in ("store.self = store;", "store.n = 1n;",
                     "store.toJSON = () => { throw new Error('nope'); };",
                     "store.toJSON = () => { for (;;) {} };"):
            with self.subTest(code=code):
                outcome = script(agent, f"console.log('ran'); {code} return 'result';")
                self.assertEqual((outcome["result"], outcome["console"]), ("result", ["ran"]))
                self.assertIn("nothing was saved", outcome["store_error"])
                self.assertEqual(agent.store, {"kept": 1})

    def test_compaction_does_not_summarize_a_summary_when_one_turn_is_over_budget(self):
        steps = iter(range(100))

        def busy_model(messages, tools):
            if tools is None:
                return {"role": "assistant", "content": "summary"}
            if messages[-1]["role"] == "user" or next(steps) % 4:
                return {"role": "assistant", "content": None, "tool_calls": [{
                    "id": f"c{next(steps)}", "type": "function",
                    "function": {"name": "read_file", "arguments": json.dumps({"path": "big"})}}]}
            return {"role": "assistant", "content": "done"}

        agent = trial.Agent("baseline", busy_model, trial.Ledger(), 400, {"big": "y" * 4000})
        agent.run_turn("Logbook, day 1: crate A-101 to Oslo, 5 kg.")
        agent.run_turn("Logbook, day 2: crate A-102 to Oslo, 5 kg.")
        before = agent.ledger.compactions
        agent.run_turn("Logbook, day 3: crate A-103 to Oslo, 5 kg.")
        self.assertLessEqual(agent.ledger.compactions - before, 1)

    def test_a_result_whose_tojson_never_returns_is_stopped_by_the_timeout(self):
        agent = trial.Agent("baseline", silent_model, trial.Ledger(), 4000, {})
        started = time.monotonic()
        outcome = script(agent, "return {toJSON() { for (;;) {} }};")
        self.assertLess(time.monotonic() - started, 20)
        self.assertIn("timed out", outcome["error"])

    def test_a_program_that_loops_after_an_await_is_stopped(self):
        agent = trial.Agent("invoke", silent_model, trial.Ledger(), 4000, {})
        slice_s, trial.PROGRAM_SLICE_S = trial.PROGRAM_SLICE_S, 3
        try:
            started = time.monotonic()
            outcome = script(agent, "await invoke('Say ok.'); for (;;) {}")
        finally:
            trial.PROGRAM_SLICE_S = slice_s
        self.assertLess(time.monotonic() - started, 20)
        self.assertIn("without waiting on invoke", outcome["error"])
        self.assertEqual(agent.ledger.refused, {"program_slice": 1})

    def test_a_program_that_loops_while_its_child_runs_is_stopped(self):
        calls = itertools.count()

        def slow_model(messages, tools):
            if next(calls):
                time.sleep(15)
            return {"role": "assistant", "content": "ok"}

        fired = []

        class Timed(trial.Watchdog):
            def _fire(self):
                fired.append(time.monotonic())
                super()._fire()

        agent = trial.Agent("invoke", slow_model, trial.Ledger(), 4000, {})
        slice_s, trial.PROGRAM_SLICE_S = trial.PROGRAM_SLICE_S, 3
        watchdog, trial.Watchdog = trial.Watchdog, Timed
        try:
            started = time.monotonic()
            # After an await, so vm's own timeout no longer applies.
            outcome = script(agent, "await invoke('Say ok.'); invoke('Say ok.'); for (;;) {}")
        finally:
            trial.PROGRAM_SLICE_S = slice_s
            trial.Watchdog = watchdog
        # The driver still waits for the child, but the program is killed
        # about 3 s in, not after the child's 15 s.
        self.assertIn("without waiting on invoke", outcome["error"])
        self.assertEqual(agent.ledger.refused, {"program_slice": 1})
        self.assertEqual(len(fired), 1)
        self.assertLess(fired[0] - started, 10)

    def test_answers_to_a_program_that_never_yields_do_not_restart_its_slice(self):
        fired = []

        class Timed(trial.Watchdog):
            def _fire(self):
                fired.append(time.monotonic())
                super()._fire()

        agent = trial.Agent("invoke", silent_model, trial.Ledger(), 4000, {})
        saved = trial.PROGRAM_SLICE_S, trial.SCRIPT_DEADLINE_S, trial.Watchdog
        trial.PROGRAM_SLICE_S, trial.SCRIPT_DEADLINE_S, trial.Watchdog = 3, 25, Timed
        try:
            started = time.monotonic()
            # Each fast answer arrives while the program is still running.
            outcome = script(agent, "await invoke('Say ok.');\n"
                                    "for (;;) { invoke('Say ok.'); const end = Date.now() + 1000;"
                                    " while (Date.now() < end) {} }")
        finally:
            trial.PROGRAM_SLICE_S, trial.SCRIPT_DEADLINE_S, trial.Watchdog = saved
        self.assertIn("without waiting on invoke", outcome["error"])
        self.assertEqual(len(fired), 1)
        self.assertLess(fired[0] - started, 10)

    def test_waiting_on_a_slow_child_does_not_count_against_the_program(self):
        def slow_model(messages, tools):
            time.sleep(5)
            return {"role": "assistant", "content": "ok"}

        agent = trial.Agent("invoke", slow_model, trial.Ledger(), 4000, {})
        slice_s, trial.PROGRAM_SLICE_S = trial.PROGRAM_SLICE_S, 2
        try:
            code = "const a = invoke('Say ok.'); const b = invoke('Say ok.'); return [await a, await b];"
            outcome = script(agent, code)
        finally:
            trial.PROGRAM_SLICE_S = slice_s
        self.assertEqual(outcome["result"], ["ok", "ok"])
        self.assertEqual(agent.ledger.refused, {})

    def test_a_program_that_ends_while_its_child_runs_still_reports(self):
        def slow_model(messages, tools):
            time.sleep(3)
            return {"role": "assistant", "content": "ok"}

        agent = trial.Agent("invoke", slow_model, trial.Ledger(), 4000, {})
        outcome = script(agent, "invoke('Say ok.'); return 7;")
        self.assertEqual(outcome["result"], 7)

    def test_tool_arguments_that_are_not_an_object_are_refused_not_fatal(self):
        agent = trial.Agent("baseline", silent_model, trial.Ledger(), 4000, {})
        for arguments in ("null", "[]", "3", '"code"'):
            with self.subTest(arguments=arguments):
                reply = agent.dispatch({"id": "c", "function": {"name": "read_file", "arguments": arguments}})
                self.assertIn("must be a JSON object", reply)
        self.assertEqual(agent.ledger.refused, {"malformed_arguments": 4})

    def test_the_default_workload_needs_recall_even_from_a_model_that_keeps_nothing(self):
        for seed in range(3):
            task = workload.make_task(seed)
            with self.subTest(kind=task.kind):
                row = trial.run_task(task, "baseline", silent_model, 2000)
                self.assertTrue(row["beyond_window"], row)

    def test_the_control_model_answers_a_long_logbook_without_passing_the_output_cap(self):
        kinds = {}
        for seed in range(105000, 105020):
            kinds.setdefault(workload.make_task(seed, days=10).kind, seed)
        self.assertEqual(len(kinds), 3)
        for seed in kinds.values():
            task = workload.make_task(seed, days=400)
            for arm in trial.ARMS:
                with self.subTest(kind=task.kind, arm=arm):
                    longest = [0]
                    control = trial.control_model(arm)

                    def watched(messages, tools):
                        for m in messages:
                            if m["role"] == "tool":
                                longest[0] = max(longest[0], len(m["content"]))
                        return control(messages, tools)

                    row = trial.run_task(task, arm, watched, budget=2000)
                    self.assertIsNone(row["error"])
                    self.assertTrue(row["correct"], row)
                    self.assertLess(longest[0], trial.TOOL_OUTPUT_CHARS)

    def test_invoke_runs_a_child_and_is_refused_past_the_depth_limit(self):
        ledger = trial.Ledger()
        agent = trial.Agent("invoke", silent_model, ledger, 4000, {})
        self.assertEqual(script(agent, "return await invoke('Say ok.', {a: 1});")["result"], "ok")
        deepest = trial.Agent("invoke", silent_model, ledger, 4000, {}, depth=trial.MAX_DEPTH)
        self.assertIn("not available at depth", script(deepest, "return await invoke('Say ok.');")["error"])
        self.assertEqual(ledger.invokes, 1)
        self.assertEqual(ledger.refused, {"invoke_depth": 1})

    def test_the_bar_needs_both_pass_rate_and_a_thirty_percent_saving(self):
        def row(arm, task, correct, total):
            return {"arm": arm, "task": task, "correct": correct, "mode": "live", "model": "m",
                    "budget": 4000, "days": 40, "beyond_window": True,
                    "tokens": {"total": total, "estimated": False}}

        meets = [row("baseline", 1, True, 100), row("invoke", 1, True, 70)]
        self.assertTrue(score.verdict(next(iter(score.paired(meets).values())))["meets_bar"])
        too_costly = [row("baseline", 1, True, 100), row("invoke", 1, True, 71)]
        self.assertFalse(score.verdict(next(iter(score.paired(too_costly).values())))["meets_bar"])
        worse = [row("baseline", 1, True, 100), row("invoke", 1, False, 10)]
        self.assertFalse(score.verdict(next(iter(score.paired(worse).values())))["meets_bar"])
        unpaired = [row("baseline", 1, True, 100), row("invoke", 2, True, 10)]
        self.assertIsNone(score.verdict(next(iter(score.paired(unpaired).values()))))


class ScoreTests(unittest.TestCase):
    @staticmethod
    def row(arm, task, total, estimated=False, beyond=True):
        return {"arm": arm, "task": task, "correct": True, "mode": "live", "model": "m",
                "budget": 2000, "days": 60, "beyond_window": beyond,
                "tokens": {"total": total, "estimated": estimated}}

    def verdict(self, rows):
        return score.verdict(next(iter(score.paired(rows).values())))

    def test_a_task_run_twice_in_one_arm_is_refused_rather_than_overwritten(self):
        rows = [self.row("baseline", 1, 100), self.row("invoke", 1, 90), self.row("invoke", 1, 60)]
        with self.assertRaisesRegex(score.DuplicateRun, "task 1 ran twice in the invoke arm"):
            score.paired(rows)
        # The arms of one pair may still come from separate files.
        self.assertEqual(len(next(iter(score.paired(rows[:2]).values()))), 1)

    def test_estimated_token_counts_leave_the_verdict_open(self):
        result = self.verdict([self.row("baseline", 1, 100), self.row("invoke", 1, 70, estimated=True)])
        self.assertIsNone(result["meets_bar"])
        self.assertTrue(self.verdict([self.row("baseline", 1, 100), self.row("invoke", 1, 70)])["meets_bar"])

    def test_a_pair_whose_question_never_left_the_context_does_not_count(self):
        rows = [self.row("baseline", 1, 100), self.row("invoke", 1, 70),
                self.row("baseline", 2, 100, beyond=False), self.row("invoke", 2, 100)]
        result = self.verdict(rows)
        self.assertEqual((result["tasks"], result["excluded"]), (1, 1))
        self.assertTrue(result["meets_bar"])
        self.assertIsNone(self.verdict(rows[2:]))

    def test_a_run_that_failed_counts_as_a_failure_not_as_left_out(self):
        failed = dict(self.row("invoke", 1, 40, beyond=None), correct=False, error="RuntimeError: down")
        result = self.verdict([self.row("baseline", 1, 100), failed])
        self.assertEqual((result["tasks"], result["excluded"]), (1, 0))
        self.assertEqual(result["invoke_pass"], 0)
        self.assertFalse(result["meets_bar"])

    def test_a_run_that_fails_at_its_question_still_records_the_window(self):
        def failing_at_question(messages, tools):
            if any((m.get("content") or "").startswith("Question:") for m in messages):
                raise RuntimeError("provider down")
            return silent_model(messages, tools)

        task = workload.make_task(105000)
        row = trial.run_task(task, "baseline", failing_at_question, budget=2000)
        self.assertEqual(row["error"], "RuntimeError: provider down")
        self.assertIs(row["beyond_window"], True)
        self.assertFalse(row["correct"])


class LiveModelTests(unittest.TestCase):
    """The request side of live runs, against a stubbed opener. No provider is called."""

    def stub_opener(self, replies):
        sent = []

        class Opener:
            def open(self, req, timeout):
                sent.append(json.loads(req.data))
                reply = replies.pop(0)
                if isinstance(reply, Exception):
                    raise reply
                return io.BytesIO(json.dumps(reply).encode())

        for patcher in (mock.patch.object(trial.request, "build_opener", lambda *handlers: Opener()),
                        mock.patch.object(trial.time, "sleep")):
            patcher.start()
            self.addCleanup(patcher.stop)
        return sent

    def http_error(self, code, body):
        return trial.error.HTTPError("https://x", code, "err", {}, io.BytesIO(body))

    def test_a_refused_request_reports_the_providers_reason_and_is_not_retried(self):
        sent = self.stub_opener([self.http_error(400, b"'temperature' must be 1")])
        call = trial.live_model("https://x", "k", "m", 0.0)
        with self.assertRaisesRegex(RuntimeError, "HTTP 400: 'temperature' must be 1"):
            call([{"role": "user", "content": "hi"}], None)
        self.assertEqual(len(sent), 1)

    def test_a_dropped_or_rate_limited_request_is_retried_and_temperature_none_is_left_out(self):
        ok = {"choices": [{"message": {"role": "assistant", "content": "hi"}}], "usage": {}}
        sent = self.stub_opener([TimeoutError("read timed out"), self.http_error(429, b"slow down"),
                                self.http_error(502, b"bad gateway"), ok])
        call = trial.live_model("https://x", "k", "m", temperature=trial.temperature_arg("none"))
        self.assertEqual(call([{"role": "user", "content": "hi"}], None)["content"], "hi")
        self.assertEqual(len(sent), 4)
        self.assertNotIn("temperature", sent[0])


if __name__ == "__main__":
    unittest.main()

