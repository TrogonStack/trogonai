import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from compare_runs import compare, expected, report, requests
from variants import RESUMES

CASE = "pi.tools.default-order"


def capture(side, case=CASE):
    keys, script = expected(case)
    result = dict(
        keys,
        side=side,
        before={},
        after={},
        returncode=0,
        timeout=False,
        answer="private",
        events=[],
        audit={"checked": len(script), "blocked": 0},
        seconds=1.25,
        platform="test",
        arch="test",
    )
    if side == "reference":
        result["image"] = "sha256:" + "a" * 64
    else:
        result.update(binary_sha256="b" * 64, candidate_revision="c" * 40)
    for n in range(len(script)):
        for kind, payload in (
            (
                "request",
                {
                    "path": "/v1/responses",
                    "body": {
                        "model": keys["model"],
                        "instructions": "private",
                        "tools": [{"name": "read"}, {"name": "bash"}],
                    },
                },
            ),
            ("response", {"status": 200, "body": {"status": "completed"}}),
        ):
            result["events"].append(
                {
                    "seq": len(result["events"]),
                    "kind": kind,
                    "case_id": case,
                    "payload": payload,
                }
            )
    if case in RESUMES:
        result.update(
            home="/fixture/home",
            freehand_home="/fixture/home",
            continuation={
                "status": "exited",
                "returncode": 0,
                "timeout": False,
                "first_request_count": len(script) - 1,
                "answer": "private second",
            },
        )
    return result


class CompareTests(unittest.TestCase):
    def test_different_session_partitions_are_never_exact_requests(self):
        from compare_runs import request_diagnostics

        left = {"body": {"prompt_cache_key": "private-a"}}
        right = {"body": {"prompt_cache_key": "private-b"}}
        result = request_diagnostics([left, left], [left, right])
        self.assertEqual(result["exact_requests"], 1)
        self.assertEqual(result["paired_requests"], 2)
        self.assertEqual(result["body_fields"], {"prompt_cache_key": 2})
        self.assertNotIn("private", json.dumps(result))

    def test_request_diagnostics_find_later_changes_and_unpaired_requests(self):
        from compare_runs import request_diagnostics

        same = {"body": {"input": "private", "tools": []}}
        left = [
            same,
            {"path": "/private", "body": {"max_output_tokens": 1, "tools": []}},
            {"body": {"reasoning": None}},
            {"body": {"instructions": "private"}},
        ]
        right = [
            same,
            {"body": {"max_output_tokens": 1.0, "tools": [{"name": "private"}]}},
            {"body": {"max_output_tokens": 2}},
        ]
        result = request_diagnostics(left, right)
        self.assertEqual(
            result["body_fields"], {"max_output_tokens": 2, "tools": 2, "reasoning": 3}
        )
        self.assertEqual(result["envelope_fields"], {"path": 2})
        self.assertEqual(result["declaration_paths"], {"tools[0]": 2})
        self.assertEqual(result["exact_requests"], 1)
        self.assertEqual(result["paired_requests"], 3)
        self.assertEqual(result["left_only_requests"], 1)
        self.assertEqual(result["right_only_requests"], 0)
        self.assertEqual(result["unpaired_body_fields"], ["instructions"])
        self.assertEqual(request_diagnostics(right, left)["right_only_requests"], 1)
        self.assertNotIn("private", json.dumps(result))

    def test_request_diagnostics_keep_schema_paths_and_redact_unknown_names(self):
        from compare_runs import request_diagnostics

        def request(kind, required, extra):
            schema = {
                "properties": {
                    "edits": {"items": {"properties": {"oldText": {"type": kind}}}},
                    "private": {"description": extra},
                },
                "required": required,
            }
            tool = {"parameters": schema, "name": "private"}
            return {
                "private": extra,
                "body": {"tools": [tool], "private": extra},
            }

        left = request("string", ["path", "edits"], True)
        right = request("private", ["edits", "path"], 1)
        right["body"]["tools"][0]["strict"] = False
        result = request_diagnostics([left], [right])
        self.assertEqual(
            result["declaration_paths"],
            {
                "tools[0].parameters.properties.edits.items.properties.oldText.type": 1,
                "tools[0].parameters.properties.<other>.description": 1,
                "tools[0].parameters.required[0]": 1,
                "tools[0].parameters.required[1]": 1,
                "tools[0].strict": 1,
            },
        )
        self.assertEqual(result["body_fields"], {"tools": 1, "<other>": 1})
        self.assertEqual(result["envelope_fields"], {"<other>": 1})
        self.assertNotIn("private", json.dumps(result))

    def test_budget_digest_changes_do_not_identify_an_input_difference(self):
        from compare_runs import request_diagnostics

        left = {"body_sha256": "private", "input_count": 1, "body": {}}
        right = dict(left, body_sha256="different", input_count=2)
        result = request_diagnostics([left], [right])
        self.assertEqual(
            result["envelope_fields"], {"body_sha256": 1, "input_count": 1}
        )
        self.assertEqual(result["exact_requests"], 0)
        self.assertFalse(result["body_fields"])
        self.assertNotIn("private", json.dumps(result))

    def test_later_declaration_variation_stays_outside_the_existing_counts(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirs = [Path(tmp) / str(n) for n in range(4)]
            for n, directory in enumerate(dirs):
                directory.mkdir()
                side = "reference" if n < 2 else "candidate"
                row = capture(side)
                row["events"][0]["payload"]["body"]["instructions"] = side
                follow_up = capture(side)["events"][:2]
                for event in follow_up:
                    event["seq"] += len(row["events"])
                if n == 1:
                    follow_up[0]["payload"]["body"].pop("tools")
                else:
                    follow_up[0]["payload"]["body"]["tools"] = []
                row["events"].extend(follow_up)
                row["audit"]["checked"] += 1
                (directory / (CASE + ".json")).write_text(json.dumps(row))
            result = report(dirs[:2], dirs[2:])
            case = result["cases"][CASE]
            first, second = case["trials"]
            self.assertEqual(first["comparison"], second["comparison"])
            self.assertTrue(first["comparison"]["same_declarations"])
            self.assertEqual(result["styles"]["pi"]["same_declaration_sequence"], 0)
            self.assertEqual(result["styles"]["pi"]["variable_comparison"], 0)
            self.assertEqual(first["request_diagnostics"]["declaration_paths"], {})
            self.assertEqual(
                second["request_diagnostics"]["declaration_paths"], {"tools": 2}
            )
            self.assertEqual(
                case["request_variation"]["reference"][0]["body_fields"], {"tools": 2}
            )
            self.assertFalse(case["request_variation"]["candidate"][0]["body_fields"])

    def test_declaration_details_follow_names_and_preserve_omissions(self):
        ref, row = capture("reference"), capture("candidate")
        for run in [ref, row]:
            for tool in run["events"][0]["payload"]["body"]["tools"]:
                tool.update(description="private", parameters={"required": ["path"]})
        offered = row["events"][0]["payload"]["body"]["tools"]
        offered.reverse()
        offered[0]["strict"] = False
        offered[1]["parameters"]["required"] = []
        result = compare(CASE, ref, row)
        self.assertFalse(result["same_tool_order"])
        self.assertFalse(result["same_declarations"])
        self.assertEqual(
            result["tool_fields_changed"], {"read": ["parameters"], "bash": ["strict"]}
        )
        self.assertNotIn("private", json.dumps(result))
        offered[1] = offered[0]
        changes = compare(CASE, ref, row)["tool_fields_changed"]
        self.assertEqual(changes, {"read": ["missing"], "bash": ["duplicate"]})

    def test_freehand_reference_requires_the_restored_home(self):
        case = "fh.bash.schema"
        row = capture("reference")
        row.update(expected(case)[0], home="/fixture/home")
        for event in row["events"]:
            event["case_id"] = case
        for home in [None, "/fixture/home/.freehand"]:
            with self.subTest(home=home), self.assertRaises(ValueError):
                requests(case, dict(row, freehand_home=home), "reference")
        row["freehand_home"] = row["home"]
        self.assertTrue(requests(case, row, "reference"))

    def test_missing_and_failed_do_not_shrink_inventory(self):
        with (
            tempfile.TemporaryDirectory() as ref,
            tempfile.TemporaryDirectory() as candidate,
        ):
            path = Path(ref) / (CASE + ".json")
            path.write_text(json.dumps(capture("reference")))
            baseline = report([Path(ref)], [Path(candidate)])
            self.assertEqual(baseline["styles"]["freehand"]["cases"], 28)
            self.assertEqual(baseline["styles"]["pi"]["cases"], 23)
            self.assertEqual(baseline["styles"]["pi"]["critical"], 11)
            self.assertEqual(baseline["styles"]["pi"]["paired"], 0)
            family = baseline["families"]["pi"]["tools"]
            self.assertEqual((family["cases"], family["critical"]), (2, 1))
            self.assertEqual(family["paired"], 0)
            row = capture("candidate")
            row["returncode"] = 1
            (Path(candidate) / path.name).write_text(json.dumps(row))
            result = report([Path(ref)], [Path(candidate)])
            self.assertEqual(result["styles"]["pi"]["paired"], 1)
            self.assertEqual(result["styles"]["pi"]["both_completed"], 0)
            family = result["families"]["pi"]["tools"]
            self.assertEqual(family["critical_paired"], 1)
            self.assertEqual(family["critical_completed"], 0)
            self.assertEqual(family["both_completed"], 0)
            self.assertNotIn("private", json.dumps(result))
            self.assertIsNone(result["strict_score"])

    def test_critical_completion_requires_every_trial(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirs = [Path(tmp) / str(n) for n in range(4)]
            for n, d in enumerate(dirs):
                d.mkdir()
                row = capture("reference" if n < 2 else "candidate")
                (d / (CASE + ".json")).write_text(json.dumps(row))
            result = report(dirs[:2], dirs[2:])
            self.assertEqual(result["styles"]["pi"]["same_declaration_sequence"], 1)
            self.assertEqual(result["styles"]["pi"]["critical_completed"], 1)
            self.assertEqual(result["families"]["pi"]["tools"]["critical_completed"], 1)
            row["timeout"] = True
            (dirs[-1] / (CASE + ".json")).write_text(json.dumps(row))
            result = report(dirs[:2], dirs[2:])
            self.assertEqual(result["styles"]["pi"]["critical_completed"], 0)
            self.assertEqual(result["families"]["pi"]["tools"]["critical_completed"], 0)

    def test_mismatched_protocol_inputs_never_pair(self):
        ref = capture("reference")
        for key in (
            "side",
            "script_sha256",
            "record_sha256",
            "pin",
            "case_id",
            "before",
            "model",
            "trust_input",
        ):
            row = capture("candidate")
            row[key] = "bad"
            with self.subTest(key=key), self.assertRaises(ValueError):
                compare(CASE, ref, row)

    def test_fixture_user_must_be_pinned_or_absent_on_both_historical_runs(self):
        ref, row = capture("reference"), capture("candidate")
        self.assertTrue(compare(CASE, ref, row)["same_requests"])
        ref["fixture_user"] = "node"
        with self.assertRaises(ValueError):
            compare(CASE, ref, row)
        row["fixture_user"] = "node"
        self.assertTrue(compare(CASE, ref, row)["same_requests"])
        for label in ("other", "", None):
            ref["fixture_user"] = row["fixture_user"] = label
            with self.subTest(label=label), self.assertRaises(ValueError):
                compare(CASE, ref, row)

    def test_historical_and_pinned_pairs_cannot_be_pooled(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirs = [Path(tmp) / str(n) for n in range(4)]
            for n, d in enumerate(dirs):
                d.mkdir()
                row = capture("reference" if n < 2 else "candidate")
                if n % 2:
                    row["fixture_user"] = "node"
                (d / (CASE + ".json")).write_text(json.dumps(row))
            with self.assertRaises(ValueError):
                report(dirs[:2], dirs[2:])
            result = report([dirs[1]], [dirs[3]])
            self.assertEqual(
                result["builds"]["pi"]["reference"]["fixture_user"], "node"
            )

    def test_reports_exact_differences_without_values(self):
        ref, row = capture("reference"), capture("candidate")
        row["events"][0]["payload"]["body"]["tools"].reverse()
        row["after"]["private"] = "digest"
        result = compare(CASE, ref, row)
        self.assertFalse(result["same_workspace"])
        self.assertFalse(result["same_tool_order"])
        self.assertFalse(result["same_requests"])
        self.assertIn("tools[0].name", result["first_difference"])
        self.assertNotIn("private", json.dumps(result))

    def test_invalid_or_empty_capture_cannot_be_successful(self):
        row = capture("candidate")
        for bad in ([], row["events"][:1], list(reversed(row["events"]))):
            with self.assertRaises(ValueError):
                compare(CASE, capture("reference"), dict(row, events=bad))

    def test_repeat_must_keep_the_same_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirs = [Path(tmp) / str(n) for n in range(4)]
            for n, d in enumerate(dirs):
                d.mkdir()
                row = capture("reference" if n < 2 else "candidate")
                if n == 3:
                    row["binary_sha256"] = "e" * 64
                (d / (CASE + ".json")).write_text(json.dumps(row))
            with self.assertRaises(ValueError):
                report(dirs[:2], dirs[2:])

    def test_a_single_reply_is_not_a_continuation(self):
        from compare_runs import completed

        case = "pi.session.print-continue"
        row = capture("candidate")
        row["events"] *= 2
        self.assertFalse(completed(case, row))
        row["continuation"] = {"status": "exited", "returncode": 0, "timeout": False}
        self.assertTrue(completed(case, row))

    def test_resume_compares_both_processes_independently_of_requests(self):
        for case in RESUMES:
            ref = capture("reference", case)
            for process in ("first", "continuation"):
                for field, value in (("answer", "different"), ("returncode", 1)):
                    with self.subTest(case=case, process=process, field=field):
                        row = capture("candidate", case)
                        target = row if process == "first" else row["continuation"]
                        target[field] = value
                        result = compare(case, ref, row)
                        self.assertEqual(result["same_answer"], field != "answer")
                        self.assertEqual(result["same_exit"], field != "returncode")
                        self.assertEqual(result["same_requests"], field == "answer")

    def test_missing_or_invalid_resume_values_cannot_match_each_other(self):
        for case in RESUMES:
            ref, row = capture("reference", case), capture("candidate", case)
            for evidence in (
                None,
                {},
                {"status": "first_prompt_failed"},
                {"status": "exited", "timeout": False},
                {
                    "status": "exited",
                    "timeout": False,
                    "answer": 1,
                    "returncode": False,
                },
            ):
                with self.subTest(case=case, evidence=evidence):
                    ref["continuation"] = row["continuation"] = evidence
                    result = compare(case, ref, row)
                    self.assertFalse(result["same_answer"])
                    self.assertFalse(result["same_exit"])
                    self.assertFalse(result["both_completed"])
            row["continuation"] = ["invalid"]
            with self.assertRaises(ValueError):
                compare(case, ref, row)

    def test_repeat_needs_consistent_resume_evidence_on_each_side(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirs = [Path(tmp) / str(n) for n in range(4)]
            for n, directory in enumerate(dirs):
                directory.mkdir()
                for case in RESUMES:
                    row = capture("reference" if n < 2 else "candidate", case)
                    if n == 3:
                        row["continuation"].update(answer="different", returncode=1)
                    (directory / (case + ".json")).write_text(json.dumps(row))
            result = report(dirs[:2], dirs[2:])
            self.assertNotIn("private", json.dumps(result))
            for case in RESUMES:
                details = result["cases"][case]
                first, second = details["trials"]
                for key in ("answer", "exit"):
                    self.assertTrue(first["comparison"]["same_" + key])
                    self.assertFalse(second["comparison"]["same_" + key])
                    self.assertTrue(details["repeat"]["reference"][key])
                    self.assertFalse(details["repeat"]["candidate"][key])
                row = capture("candidate", case)
                del row["continuation"]
                for directory in dirs[2:]:
                    (directory / (case + ".json")).write_text(json.dumps(row))
            result = report(dirs[:2], dirs[2:])
            for case in RESUMES:
                repeat = result["cases"][case]["repeat"]["candidate"]
                self.assertFalse(repeat["answer"])
                self.assertFalse(repeat["exit"])

    def test_input_variation_is_reported_even_if_both_trials_differ(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirs = [Path(tmp) / str(n) for n in range(4)]
            for n, d in enumerate(dirs):
                d.mkdir()
                row = capture("reference" if n < 2 else "candidate")
                row["events"][0]["payload"]["body"]["instructions"] = f"private-{n}"
                (d / (CASE + ".json")).write_text(json.dumps(row))
            result = report(dirs[:2], dirs[2:])
            self.assertEqual(result["styles"]["pi"]["same_requests"], 0)
            self.assertFalse(result["cases"][CASE]["repeat"]["candidate"]["requests"])
            case = result["cases"][CASE]
            self.assertEqual(
                case["request_variation"]["reference"][0]["body_fields"],
                {"instructions": 1},
            )
            for trial in case["trials"]:
                self.assertEqual(
                    trial["request_diagnostics"]["body_fields"], {"instructions": 1}
                )
            self.assertEqual(result["styles"]["pi"]["variable_comparison"], 0)
            self.assertNotIn("private", json.dumps(result))


def history_exchange(case):
    fallback = case == "fh.history.fallback-compaction"
    steps = [1, 2] if fallback else [1, 2, 3]
    replies = []
    requests = []
    retained = [{"role": "user", "content": "Synthetic summary."}]
    for n in steps:
        call = {"type": "function_call", "name": "bash", "call_id": f"call-{n}"}
        requests.append({"body": {"tools": [{"name": "bash"}]}})
        replies.append({"status": 200, "body": {"output": [call.copy()]}})
        if n in steps[-2:]:
            retained.extend(
                [
                    {
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": f"Part {n}\n..."}],
                    },
                    call,
                    {
                        "type": "function_call_output",
                        "call_id": call["call_id"],
                        "output": "ok",
                    },
                ]
            )
    if "overflow" in case:
        requests.append({"body": {"tools": [{"name": "bash"}]}})
        replies.append({"status": 400})
    prompt = "summarize" if fallback else "summarize Part 1"
    summary = {"type": "output_text", "text": "Synthetic summary."}
    message = {"type": "message", "content": [summary]}
    requests.append({"body": {"input": [{"role": "user", "content": prompt}]}})
    replies.append({"status": 200, "body": {"output": [message]}})
    requests.append({"body": {"input": retained, "tools": [{"name": "bash"}]}})
    replies.append({"status": 200})
    events = []
    for request, response in zip(requests, replies, strict=True):
        events.extend([{"payload": request}, {"payload": response}])
    return {"case_id": case, "events": events}, requests


class Observations(unittest.TestCase):
    def test_history_checks_the_summary_cut_and_the_retained_steps(self):
        from observations import facts

        for case in (
            "fh.history.fallback-compaction",
            "fh.history.overflow-retry",
            "pi.history.compaction-before-call",
            "pi.history.summary-shape",
            "pi.recovery.overflow-once",
        ):
            with self.subTest(case=case):
                row, requests = history_exchange(case)
                result = facts(row, requests)
                self.assertTrue(result["summary_expected_parts"])
                self.assertTrue(result["follow_up_has_summary"])
                self.assertTrue(result["follow_up_expected_parts"])
                self.assertTrue(result["retained_call_result_pairs"])
                requests[-2]["body"]["input"][0]["content"] += " Part 2"
                last = requests[-1]["body"]["input"]
                last[0]["content"] = "Part 1"
                result = facts(row, requests)
                self.assertFalse(result["summary_expected_parts"])
                self.assertFalse(result["follow_up_has_summary"])
                self.assertFalse(result["follow_up_expected_parts"])
                self.assertTrue(result["retained_call_result_pairs"])

    def test_history_requires_an_actual_summary_exchange(self):
        from observations import facts

        row, requests = history_exchange("pi.history.summary-shape")
        requests[-2]["body"]["tools"] = [{"name": "bash"}]
        self.assertFalse(any(facts(row, requests).values()))
        requests[-2]["body"]["tools"] = []
        row["events"][-3]["payload"]["body"]["output"] = []
        result = facts(row, requests)
        self.assertTrue(result.pop("tool_free_then_tools"))
        self.assertFalse(any(result.values()))

    def test_history_rejects_missing_duplicate_unmatched_and_reordered_pairs(self):
        from observations import facts

        row, requests = history_exchange("pi.recovery.overflow-once")
        next_body = requests[-1]["body"]
        summary, mid, call, result, last, recent, output = next_body["input"]
        for label, pairs in {
            "missing result": [call, result, recent],
            "missing call": [result, recent, output],
            "duplicate pair": [call, result, recent, output, recent, output],
            "wrong result": [call, result, recent, result],
            "reused IDs": [call, result, call, result],
            "wrong order": [recent, output, call, result],
            "empty result": [call, result, recent, {**output, "output": ""}],
            "missing output": [
                call,
                result,
                recent,
                {"type": "function_call_output", "call_id": "call-3"},
            ],
        }.items():
            with self.subTest(label=label):
                next_body["input"] = [summary, mid, last, *pairs]
                self.assertFalse(facts(row, requests)["retained_call_result_pairs"])

    def test_session_facts_validate_each_run_without_exposing_its_paths(self):
        from observations import facts

        def observe(case, text):
            row = {"case_id": case, "home": "/fixture", "model": "reasoner"}
            output = {"type": "function_call_output", "output": text}
            return facts(row, [{"body": {"input": [output]}}])

        case = "fh.bash.login-shell"
        text = "/fixture/session/private\n[exit 0, 0.1s]"
        self.assertTrue(observe(case, text)["session_path_under_home"])
        for bad in ["/fixture2/x", "/fixture/../x", "x", "/fixture"]:
            self.assertFalse(
                observe(case, bad + "\n[exit 0, 0.1s]")["session_path_under_home"]
            )
        self.assertFalse(observe(case, text.replace("exit 0", "exit 1"))["shell_ok"])
        case = "pi.bash.session-env"
        env = (
            "PI_CODING_AGENT=true\nPI_PROVIDER=loopback\nPI_MODEL=reasoner\n"
            "PI_REASONING_LEVEL=medium\nPI_OFFLINE=1\nPI_SKIP_VERSION_CHECK=1\n"
            "PI_SESSION_ID=private\nPI_SESSION_FILE=/fixture/logs/private/session.log\n"
        )
        result = observe(case, env)
        self.assertTrue(all(result.values()))
        self.assertNotIn("private", json.dumps(result))
        for bad in [
            env + "PI_MODEL=reasoner\n",
            env + "PI_EXTRA=1\n",
            env.replace("loopback", "different"),
            env.replace("ID=private", "ID=wrong"),
            env.replace("/fixture/", "/other/"),
        ]:
            self.assertFalse(all(observe(case, bad).values()))

    def test_bash_timeout_separates_partial_bytes_from_tool_error_prefix(self):
        from observations import facts

        def observe(case, text):
            output = {"type": "function_call_output", "output": text}
            return facts({"case_id": case}, [{"body": {"input": [output]}}])

        for case, suffix in [
            ("fh.bash.timeout-partial", "\n[killed after 1s timeout]"),
            ("pi.bash.timeout-partial", "\n\nCommand timed out after 1 seconds"),
        ]:
            for prefix in ["", "Tool error: "]:
                with self.subTest(case=case, prefix=prefix):
                    result = observe(case, prefix + "before" + suffix)
                    self.assertEqual(result["tool_error_prefix"], bool(prefix))
                    self.assertTrue(result["partial_output"])
                    self.assertTrue(result["timeout_reported"])
                    for extra in ["beforeafter", "before\nafter", "beforeX"]:
                        result = observe(case, prefix + extra + suffix)
                        self.assertFalse(result["partial_output"])
                    footer = observe(case, prefix + suffix.lstrip("\n"))
                    self.assertFalse(footer["partial_output"])
                    self.assertTrue(footer["timeout_reported"])
                    alone = observe(case, prefix + "before")
                    self.assertTrue(alone["partial_output"])
                    self.assertFalse(alone["timeout_reported"])

    def test_bash_recovery_checks_the_advertised_workspace_file(self):
        from observations import facts

        path = ".bash-output/private/command.txt"
        for case, marker, data in [
            (
                "fh.bash.output-recovery",
                "…[10001 chars truncated; full output: {}]…",
                b"$ python3 -c \"print('A'*50000)\"\n" + b"A" * 50000 + b"\n",
            ),
            (
                "pi.bash.tail-recovery",
                "[Showing lines 502-2501 of 2501. Full output: {}]",
                b"line\n" * 2500 + b"\n",
            ),
        ]:
            with self.subTest(case=case):
                digest = hashlib.sha256(data).hexdigest()
                row = {"case_id": case, "after": {path: digest}}

                def observe(name, marker=marker, row=row):
                    output = {
                        "type": "function_call_output",
                        "output": marker.format(name),
                    }
                    return facts(row, [{"body": {"input": [output]}}])

                result = observe(path)
                self.assertTrue(result["recovery_path_advertised"])
                self.assertEqual(result["recovery_path_kind"], "relative")
                self.assertTrue(result["recovery_file_matches"])
                self.assertNotIn("private", json.dumps(result))
                for other in ["another.txt", "./" + path]:
                    self.assertIs(observe(other)["recovery_file_matches"], False)
                row["after"][path] = hashlib.sha256(data[:-1]).hexdigest()
                self.assertIs(observe(path)["recovery_file_matches"], False)
                row["after"][path] = {"link": "somewhere"}
                self.assertIs(observe(path)["recovery_file_matches"], False)
                absolute = observe("/tmp/" + path)
                self.assertTrue(absolute["recovery_path_advertised"])
                self.assertEqual(absolute["recovery_path_kind"], "absolute")
                self.assertIsNone(absolute["recovery_file_matches"])
                self.assertNotIn("private", json.dumps(absolute))
                row["session_recovery"] = {"/tmp/" + path: digest}
                self.assertTrue(observe("/tmp/" + path)["recovery_file_matches"])
                self.assertFalse(observe("/other/" + path)["recovery_file_matches"])
                row["session_recovery"] = {"/tmp/" + path: "wrong digest"}
                self.assertFalse(observe("/tmp/" + path)["recovery_file_matches"])

    def test_bash_save_error_does_not_advertise_recovery(self):
        from observations import facts

        row = {"case_id": "pi.bash.tail-recovery", "after": {}}
        for text in [
            "Could not save the full output: /tmp/private]",
            "[Showing lines 502-2501 of 2501. Full output:]",
            "",
        ]:
            output = {"type": "function_call_output", "output": text}
            result = facts(row, [{"body": {"input": [output]}}])
            self.assertFalse(result["recovery_path_advertised"])
            self.assertIsNone(result["recovery_path_kind"])
            self.assertIsNone(result["recovery_file_matches"])

    def test_step_status_distinguishes_role_and_tool_output(self):
        from observations import facts

        row = {"case_id": "fh.history.status-line"}
        status = "[step 1] context 8 of 200000 tokens, in 8, cached 0, out 2, 0.0 min"
        output = {"type": "function_call_output", "output": "ready"}
        developer = {"role": "developer", "content": "context for the session"}

        def observe(*items):
            return facts(row, [{"body": {"input": [developer, *items]}}])

        inline = observe(dict(output, output="ready\n" + status))
        self.assertTrue(inline["status_in_tool_output"])
        self.assertFalse(inline["separate_status_after_result"])
        user = observe(output, {"role": "user", "content": status})
        self.assertTrue(user["separate_status_after_result"])
        self.assertFalse(user["developer_status_after_result"])
        self.assertFalse(user["status_in_tool_output"])
        reference = {
            "role": "developer",
            "content": [
                {
                    "type": "input_text",
                    "text": "[harness] turn 1 | context 8 / 200,000 tokens",
                }
            ],
        }
        self.assertTrue(observe(output, reference)["developer_status_after_result"])
        self.assertFalse(observe(output, developer)["developer_status_after_result"])
        self.assertFalse(observe(reference, output)["separate_status_after_result"])
        self.assertFalse(
            observe(output, reference, reference)["separate_status_after_result"]
        )

    def test_untrusted_project_text_must_be_absent_from_all_opening_channels(self):
        from observations import facts

        row = {"case_id": "fh.opening.untrusted"}
        project = "Prefer small synthetic examples."
        user = {
            "role": "user",
            "content": [{"type": "input_text", "text": "Use invented names only."}],
        }
        body = {"input": [user]}

        def observe():
            return facts(row, [{"body": body}])

        self.assertTrue(observe()["home_in_expected_message"])
        self.assertTrue(observe()["project_guidance_excluded"])
        body["instructions"] = project
        self.assertFalse(observe()["project_guidance_excluded"])
        del body["instructions"]
        body["input"].insert(0, {"role": "developer", "content": project})
        self.assertFalse(observe()["project_guidance_excluded"])
        body["input"] = [{"role": "user", "content": project}]
        self.assertFalse(observe()["home_in_expected_message"])
        self.assertFalse(observe()["project_guidance_excluded"])
        body["input"] = []
        self.assertFalse(observe()["project_guidance_excluded"])

    def test_nested_guidance_must_reach_the_style_specific_message(self):
        from observations import facts

        for case, role, text in [
            (
                "pi.prompt.guidance",
                "developer",
                "Agent-dir guidance for synthetic runs. Workspace guidance. Package guidance.",
            ),
            (
                "fh.opening.user-and-project",
                "user",
                "Use invented names only. Prefer small synthetic examples. Keep package notes short.",
            ),
        ]:
            with self.subTest(case=case):
                row = {"case_id": case}
                message = {"role": role, "content": text}
                calls = [{"body": {"input": [message]}}]
                result = facts(row, calls)
                self.assertTrue(result["home_in_expected_message"])
                self.assertTrue(result["project_in_expected_message"])
                self.assertTrue(result["package_in_expected_message"])
                message["role"] = "assistant"
                self.assertFalse(any(facts(row, calls).values()))

    def test_restore_checks_user_content_and_refusal_placement(self):
        from observations import facts

        row = {"case_id": "fh.recovery.transcript-restore"}
        original = {
            "role": "user",
            "content": [{"type": "input_text", "text": "Run the fixture task"}],
        }
        revised = {"role": "user", "content": "Run the revised task"}
        command = {
            "type": "function_call",
            "arguments": "Run the fixture task -> Run the revised task",
        }
        output = {"type": "function_call_output", "output": "edit rejected"}
        notice = {"role": "developer", "content": [{"text": "edit rejected"}]}

        def observe(*last):
            return facts(
                row,
                [
                    {"body": {"input": [original]}},
                    {"body": {"input": [revised, command]}},
                    {"body": {"input": list(last)}},
                ],
            )

        self.assertFalse(observe(revised, command, output)["edit_undone"])
        status = {"role": "user", "content": "[step 1] context 8 tokens"}
        self.assertTrue(observe(original, command, output, status)["edit_undone"])
        self.assertFalse(observe(original, command, output, revised)["edit_undone"])
        self.assertFalse(observe(status, command, output, original)["edit_undone"])
        restored = observe(original, command, output)
        self.assertTrue(restored["edit_undone"])
        self.assertFalse(restored["developer_refusal"])
        self.assertTrue(observe(original, notice)["developer_refusal"])

    def test_a_canned_answer_cannot_substitute_for_the_write(self):
        from observations import facts

        row = capture("candidate")
        row["case_id"] = "pi.paths.and-write"
        result = facts(row, [{"body": {"input": []}}])
        self.assertFalse(result["wrote_expected_bytes"])
        self.assertFalse(result["path_receipt"])

    def test_summary_requires_a_retry_with_tools_after_rejection(self):
        from observations import facts

        row = capture("reference")
        row["case_id"] = "fh.history.overflow-retry"
        row["events"][1]["payload"]["status"] = 400
        normal = {"body": {"tools": [{"name": "bash"}]}}
        summary = {"body": {}}
        self.assertFalse(facts(row, [normal, summary])["summary_then_retry"])
        self.assertTrue(facts(row, [normal, summary, normal])["summary_then_retry"])
