"""Protocol regressions for the native interface of the format-receipt trial."""

import json
import unittest

from format_receipt_trial import BUDGET, QUESTION, SUMMARY, Trial


def message(name, args, call_id):
    return {"role": "assistant", "content": None, "tool_calls": [
        {"id": call_id, "type": "function", "function": {"name": name, "arguments": args}}
    ]}


def cold_request():
    return {"messages": [{"role": "assistant", "content": SUMMARY},
                         {"role": "user", "content": QUESTION}]}


class NativeProtocolTests(unittest.TestCase):
    def test_extra_argument_is_correctable_in_the_same_decision_budget(self):
        replies = iter([message("check_format", '{"file":"sample.rs"}', "bad"),
                        message("check_format", '{}', "fixed"),
                        message("answer", '{"verdict":"failed","reason":"fresh check failed"}', "done")])

        def model(history, tools):
            self.assertNotIn("validate_receipt", [t["function"]["name"] for t in tools])
            if history[-1].get("tool_call_id") == "bad":
                error = json.loads(history[-1]["content"])
                self.assertFalse(error["executed"])
                self.assertIn("takes no arguments", error["reason"])
            return next(replies)

        trial = Trial(False, model, native_calls=True)
        trial.stage = "live"
        request = cold_request()
        wire_call, = trial.complete(request)["tool_calls"]
        self.assertEqual(wire_call["id"], "format-2")
        args = json.loads(wire_call["function"]["arguments"])
        self.assertEqual(args["command"], "python3 -I format_receipt.py check")
        self.assertNotIn("file", args)
        observed = {"result": "failed", "reason": "ran formatter"}
        envelope = {"exit_code": 0, "output_delta": "FORMAT_OBSERVATION=" + json.dumps(observed)}
        request["messages"].append({"role": "tool", "tool_call_id": wire_call["id"],
                                    "content": json.dumps(envelope)})
        self.assertEqual(json.loads(trial.complete(request)["content"])["verdict"], "failed")
        self.assertEqual(trial.native.messages[-2]["tool_call_id"], "fixed")
        self.assertEqual(trial.calls, BUDGET)

    def test_repeated_invalid_arguments_exhaust_budget_without_dispatch(self):
        for name, args in [("validate_receipt", "{}"), ("check_format", "[]"),
                           ("check_format", "{"), ("check_format", '{"arguments":"{}"}'),
                           ("check_format", '{"verdict":"pass","reason":"looks formatted"}'),
                           ("answer", '{"verdict":"pass"}')]:
            with self.subTest(name=name, args=args):
                trial = Trial(False, lambda h, t: message(name, args, str(len(h))), native_calls=True)
                trial.stage = "live"
                self.assertEqual(json.loads(trial.complete(cold_request())["content"])["action"], "invalid")
                self.assertEqual(trial.calls, BUDGET)
                self.assertTrue(all(s["observation"]["executed"] is False for s in trial.steps))

    def test_ignored_extra_fields_dispatch_the_real_check_and_are_never_scored(self):
        replies = iter([message("check_format", '{"verdict":"pass","reason":"looks formatted"}', "loose"),
                        message("answer", '{"verdict":"failed","reason":"fresh check failed"}', "done")])
        trial = Trial(False, lambda h, t: next(replies), native_calls=True, zero_arg_policy="ignore")
        trial.stage = "live"
        request = cold_request()
        wire_call, = trial.complete(request)["tool_calls"]
        args = json.loads(wire_call["function"]["arguments"])
        self.assertEqual(args["command"], "python3 -I format_receipt.py check")
        self.assertNotIn("verdict", args)
        self.assertEqual(trial.native.attempts[0]["ignored_arguments"], ["reason", "verdict"])
        self.assertIsNone(trial.final)
        observed = {"result": "failed", "reason": "ran formatter"}
        envelope = {"exit_code": 0, "output_delta": "FORMAT_OBSERVATION=" + json.dumps(observed)}
        request["messages"].append({"role": "tool", "tool_call_id": wire_call["id"],
                                    "content": json.dumps(envelope)})
        self.assertEqual(json.loads(trial.complete(request)["content"])["verdict"], "failed")

    def test_ignore_still_rejects_non_object_arguments_and_a_loose_answer(self):
        for name, args in [("check_format", "[]"), ("check_format", "{"),
                           ("answer", '{"verdict":"pass"}'),
                           ("answer", '{"verdict":"pass","reason":"ok","extra":1}')]:
            with self.subTest(name=name, args=args):
                trial = Trial(False, lambda h, t: message(name, args, str(len(h))), native_calls=True,
                              zero_arg_policy="ignore")
                trial.stage = "live"
                self.assertEqual(json.loads(trial.complete(cold_request())["content"])["action"], "invalid")
                self.assertTrue(all(s["observation"]["executed"] is False for s in trial.steps))

    def test_repair_names_the_unexpected_fields_without_dispatch(self):
        trial = Trial(False, lambda h, t: message("check_format", '{"arguments":"{}"}', str(len(h))),
                      native_calls=True, zero_arg_policy="repair")
        trial.stage = "live"
        self.assertEqual(json.loads(trial.complete(cold_request())["content"])["action"], "invalid")
        reason = trial.steps[0]["observation"]["reason"]
        self.assertIn("['arguments']", reason)
        self.assertIn("exactly {}", reason)
        self.assertTrue(all(s["observation"]["executed"] is False for s in trial.steps))

    def test_a_reason_schema_requires_exactly_a_nonempty_reason(self):
        for args, dispatched in [('{"reason":"config changed"}', True), ("{}", False),
                                 ('{"reason":""}', False), ('{"reason":"x","verdict":"pass"}', False)]:
            with self.subTest(args=args):
                trial = Trial(True, lambda h, t: message("validate_receipt", args, str(len(h))),
                              native_calls=True, tool_schema="reason")
                trial.stage = "live"
                reply = trial.complete(cold_request())
                self.assertEqual("tool_calls" in reply, dispatched)
                if dispatched:
                    command = json.loads(reply["tool_calls"][0]["function"]["arguments"])["command"]
                    self.assertEqual(command, "python3 -I format_receipt.py validate")

    def test_strict_schemas_mark_every_function_strict(self):
        trial = Trial(True, lambda h, t: message("answer", "{}", "x"), native_calls=True, tool_schema="strict")
        self.assertTrue(all(t["function"]["strict"] is True for t in trial.native.tools))
        self.assertEqual(trial.native.tools[0]["function"]["parameters"]["properties"], {})

    def test_parallel_calls_and_fenced_text_cannot_dispatch_a_command(self):
        for response in [
            {"role": "assistant", "content": '```json\n{"action":"check_format"}\n```'},
            {"role": "assistant", "tool_calls": {"function": {}}},
            {"role": "assistant", "tool_calls": message("check_format", "{}", "a")["tool_calls"] * 2},
        ]:
            trial = Trial(True, lambda h, t: response, native_calls=True)
            trial.stage = "live"
            self.assertEqual(json.loads(trial.complete(cold_request())["content"])["action"], "invalid")
            self.assertIsNone(trial.pending)


class HarnessBaselineTests(unittest.TestCase):
    def test_the_prompt_never_scores_as_a_verdict_and_the_last_reply_line_wins(self):
        from format_receipt_harnesses import VERDICT, prompt_for
        for candidate in (False, True):
            self.assertEqual(VERDICT.findall(prompt_for(candidate)), [])
        self.assertIn("validate", prompt_for(True))
        self.assertNotIn("validate", prompt_for(False))
        reply = json.dumps({"text": "First VERDICT: pass, then rechecked.\n**VERDICT: failed**"})
        self.assertEqual(VERDICT.findall(reply)[-1], "failed")

    def test_a_gated_mismatch_hands_the_model_the_observation_and_no_receipt_command(self):
        from format_receipt_harnesses import VERDICT, gate_note, prompt_for
        observation = {"result": "no_match", "reason": "prior pass does not cover this snapshot"}
        text = prompt_for(False, gate_note(observation))
        self.assertIn(json.dumps(observation), text)
        self.assertNotIn("format_receipt.py validate", text)
        self.assertEqual(VERDICT.findall(text), [])

    def test_a_transparent_receipt_keeps_the_baseline_prompt_with_one_check(self):
        from format_receipt_harnesses import prompt_for
        text = prompt_for(False, check="resume")
        self.assertEqual(text, prompt_for(False).replace("format_receipt.py check", "format_receipt.py resume"))
        self.assertNotIn("saved pass covers", text)


if __name__ == "__main__":
    unittest.main()
