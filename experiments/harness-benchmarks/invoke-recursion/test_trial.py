"""Plumbing checks for the invoke-recursion experiment. No provider is called."""

import json
import shutil
import unittest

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
                    "budget": 4000, "days": 40, "tokens": {"total": total, "estimated": False}}

        meets = [row("baseline", 1, True, 100), row("invoke", 1, True, 70)]
        self.assertTrue(score.verdict(next(iter(score.paired(meets).values())))["meets_bar"])
        too_costly = [row("baseline", 1, True, 100), row("invoke", 1, True, 71)]
        self.assertFalse(score.verdict(next(iter(score.paired(too_costly).values())))["meets_bar"])
        worse = [row("baseline", 1, True, 100), row("invoke", 1, False, 10)]
        self.assertFalse(score.verdict(next(iter(score.paired(worse).values())))["meets_bar"])
        unpaired = [row("baseline", 1, True, 100), row("invoke", 2, True, 10)]
        self.assertIsNone(score.verdict(next(iter(score.paired(unpaired).values()))))


if __name__ == "__main__":
    unittest.main()
