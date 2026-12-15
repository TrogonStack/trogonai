import json
import tempfile
import unittest
import urllib.request
from contextlib import nullcontext
from pathlib import Path
from unittest.mock import patch

from observe import check_script, file_state, make_recorder


class LiveTests(unittest.TestCase):
    def test_empty_model_input_budget_is_rejected(self):
        from candidate import model_output_limit

        for window in (8192, 16384):
            with self.subTest(window=window), self.assertRaises(ValueError):
                model_output_limit(window)

    def test_native_model_allows_the_summary_reserve_inside_the_window(self):
        from candidate import native

        for window, expected in ((32000, 16384), (200000, 64000)):
            with (
                self.subTest(window=window),
                tempfile.TemporaryDirectory() as tmp,
                patch("candidate.confined", return_value=["fixture"]),
            ):
                root = Path(tmp)
                record = {
                    "case_id": "fh.prompt.structure",
                    "model": {"context_window": window, "supports_images": False},
                }
                native(
                    "fixture",
                    root,
                    root,
                    root,
                    "http://127.0.0.1:9999/v1",
                    "model",
                    record,
                    {},
                    "task",
                )
                settings = json.loads(
                    (root / ".trogonai-agent/settings.json").read_text()
                )
                metadata = settings["providers"]["loopback"]["model_metadata"]["model"]
                self.assertEqual(metadata["context_window"], window)
                self.assertEqual(metadata["max_output_tokens"], expected)
                self.assertLess(metadata["max_output_tokens"], window)

    def test_both_launchers_record_only_the_synthetic_user(self):
        from observe import run

        for case in ("fh.bash.schema", "pi.tools.default-order"):
            for binary in (None, "fixture"):
                with (
                    self.subTest(case=case, binary=binary),
                    tempfile.TemporaryDirectory() as tmp,
                    patch(
                        "observe.tempfile.TemporaryDirectory",
                        return_value=nullcontext(tmp),
                    ),
                    patch("observe.require_reference_container") as check,
                    patch("candidate.confined", return_value=["fixture"]),
                    patch(
                        "observe.execute", return_value=(0, b"", b"", False)
                    ) as execute,
                    patch.dict(
                        "os.environ", LOGNAME="outer", USER="outer", LNAME="outer"
                    ),
                ):
                    row = run(case, binary)
                    self.assertEqual(check.call_count, int(binary is None))
                    env = execute.call_args.args[2]
                    self.assertEqual((env["LOGNAME"], env["USER"]), ("node", "node"))
                    self.assertNotIn("LNAME", env)
                    self.assertNotIn("USERNAME", env)
                    self.assertEqual(row["fixture_user"], "node")

    def test_private_recovery_snapshot_skips_links_and_unrelated_files(self):
        import hashlib

        from observe import recovery_files

        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            saved = home / "session/.bash-output"
            saved.mkdir(parents=True)
            source = Path(tmp) / "outside"
            source.write_bytes(b"unrelated")
            (home / "link").symlink_to(source.parent, target_is_directory=True)
            (saved / "linked.txt").symlink_to(source)
            (saved / "hard.txt").hardlink_to(source)
            output = saved / "command.txt"
            output.write_bytes(b"captured")
            self.assertEqual(
                recovery_files(home),
                {str(output): hashlib.sha256(b"captured").hexdigest()},
            )

    def test_reference_recovery_hashes_only_expected_regular_files(self):
        import hashlib

        from observe import recovery_files

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for style, relative in (
                ("fh", "sessions/run/log/outputs/t001_c1.txt"),
                ("pi", "pi-bash-run.log"),
            ):
                directory = root / style
                output = directory / relative
                output.parent.mkdir(parents=True)
                output.write_bytes(b"fixture\n")
                (output.parent / "other.log").write_bytes(b"ignore")
                (directory / "nested").symlink_to(root, target_is_directory=True)
                self.assertEqual(
                    recovery_files(directory, style),
                    {str(output): hashlib.sha256(b"fixture\n").hexdigest()},
                )
                output.unlink()
                output.symlink_to(output.parent / "other.log")
                self.assertEqual(recovery_files(directory, style), {})
                output.unlink()
                output.hardlink_to(output.parent / "other.log")
                self.assertEqual(recovery_files(directory, style), {})

    def test_freehand_uses_the_fixture_home_for_config_and_user_guidance(self):
        from observe import reference

        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            work = Path(tmp) / "work"
            home.mkdir()
            (home / "AGENTS.md").write_text("user guidance")
            record = {"trust": "untrusted", "model": {"context_window": 32000}}
            env = {"HOME": str(home)}
            reference("fh", home, work, "http://127.0.0.1:9999/v1", "test", record, env)
            self.assertEqual(env.get("FREEHAND_HOME"), str(home))
            settings = json.loads((home / "config.json").read_text())
            self.assertEqual(settings["projects"], {str(work): "untrusted"})
            self.assertEqual(settings["context_window"], 32000)

    def test_model_listing_does_not_consume_script(self):
        with tempfile.TemporaryDirectory() as tmp:
            recorder = make_recorder(
                "pi.prompt.layout",
                "fixture",
                [{"type": "message", "text": "ok"}],
                Path(tmp),
            )
            base = recorder.start()
            try:
                with urllib.request.urlopen(base + "/v1/models", timeout=2) as result:
                    self.assertEqual(json.load(result)["data"][0]["id"], "fixture")
                self.assertEqual(recorder.events(), [])
                status, _, _ = recorder.handle("POST", "/v1/responses", b"{}")
                self.assertEqual(status, 200)
                self.assertEqual(len(recorder.events()), 2)
            finally:
                recorder.stop()

    def test_unsupported_script_cannot_become_a_success(self):
        for replies in (
            [],
            [{"type": "unimplemented"}],
            [
                {
                    "type": "function_call",
                    "name": "bash",
                    "arguments": {"command": "echo unexpected"},
                }
            ],
        ):
            with self.subTest(replies=replies), self.assertRaises(ValueError):
                check_script(replies)

    def test_workspace_effects_include_changes_without_reading_link_targets(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            p = root / "notes.txt"
            p.write_bytes(b"initial")
            before = file_state(root)
            p.write_bytes(b"changed")
            self.assertNotEqual(before, file_state(root))
            p.unlink()
            p.symlink_to("/does-not-exist")
            self.assertNotEqual(before, file_state(root))


class MultipleCalls(unittest.TestCase):
    def test_two_calls_are_one_streamed_response_with_stable_distinct_ids(self):
        from observe import script_for

        for case in ("pi.tools.parallel", "fh.bash.parallel-serial"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                script = script_for(case, {"reply_script": []})
                recorder = make_recorder(case, "loopback", script, Path(tmp))
                status, _, _ = recorder.handle(
                    "POST", "/v1/responses", b'{"stream":true}'
                )
                self.assertEqual(status, 200)
                payload = recorder.events()[1]["payload"]
                calls = payload["body"]["output"]
                self.assertEqual(len(calls), 2)
                self.assertEqual(len({c["call_id"] for c in calls}), 2)
                self.assertEqual(len({c["id"] for c in calls}), 2)
                done = [
                    e["item"]
                    for e in payload["events"]
                    if e["type"] == "response.output_item.done"
                ]
                self.assertEqual(calls, done)

    def test_unreviewed_nested_calls_are_refused(self):
        with self.assertRaises(ValueError):
            check_script(
                [
                    {
                        "type": "function_calls",
                        "calls": [
                            {
                                "type": "function_call",
                                "name": "bash",
                                "arguments": {"command": "printf ready"},
                            },
                            {
                                "type": "function_call",
                                "name": "bash",
                                "arguments": {"command": "unreviewed"},
                            },
                        ],
                    },
                    {"type": "message", "text": "done"},
                ]
            )


@unittest.skipUnless(__import__("sys").platform == "darwin", "macOS sandbox")
class Isolation(unittest.TestCase):
    def test_native_can_only_reach_its_own_recorder(self):
        import subprocess

        from candidate import confined

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            recorders = [
                make_recorder("pi.prompt.layout", "local", [], root / name)
                for name in ("allowed", "other")
            ]
            try:
                allowed, other = [server.start() for server in recorders]
                command = confined("/usr/bin/curl", root, root, root, allowed)

                def fetch(url):
                    return subprocess.run(
                        [*command, "-q", "-fsS", "--max-time", "3", url + "/v1/models"],
                        check=False,
                        env={"HOME": str(root)},
                        capture_output=True,
                        timeout=5,
                    ).returncode

                self.assertEqual(fetch(allowed), 0)
                self.assertNotEqual(fetch(other), 0)
                with self.assertRaises(ValueError):
                    confined(
                        "/usr/bin/curl", root, root, root, "https://example.org:443"
                    )
            finally:
                for server in recorders:
                    server.stop()


class Recovery(unittest.TestCase):
    def test_cutoff_and_history_are_exercised_on_the_wire(self):
        from observe import script_for

        for case in (
            "fh.loop.empty-and-cutoff",
            "fh.history.fallback-compaction",
            "pi.recovery.overflow-once",
        ):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                script = script_for(case, {"reply_script": []})
                check_script(script)
                recorder = make_recorder(case, "fixture", script, Path(tmp))
                for _ in script:
                    recorder.handle("POST", "/v1/responses", b'{"stream":true}')
                replies = [e["payload"] for e in recorder.events()[1::2]]
                if case.startswith("fh.loop"):
                    self.assertEqual(replies[0]["body"]["output"], [])
                    self.assertEqual(
                        replies[1]["events"][-1]["type"], "response.incomplete"
                    )
                elif case.startswith("pi."):
                    self.assertEqual(replies[3]["status"], 400)
                    self.assertEqual(
                        replies[3]["body"]["error"]["code"], "context_length_exceeded"
                    )
                else:
                    self.assertEqual(replies[2]["body"]["output"][0]["type"], "message")
                    self.assertEqual(
                        [item["type"] for item in replies[1]["body"]["output"]],
                        ["message", "function_call"],
                    )


class Transcript(unittest.TestCase):
    def test_transcript_probes_have_fixed_commands_and_http_failures(self):
        from observe import script_for

        for case in (
            "fh.history.notes",
            "fh.recovery.transcript-restore",
            "fh.loop.tool-pair-repair",
            "fh.history.image-rejection",
        ):
            with self.subTest(case=case):
                replies = script_for(case, {"reply_script": []})
                check_script(replies)
                self.assertIn("transcript.json", replies[0]["arguments"]["command"])
                if case != "fh.history.notes":
                    self.assertEqual(replies[-2]["type"], "http_error")
                replies[0]["arguments"]["command"] += "; echo unexpected"
                with self.assertRaises(ValueError):
                    check_script(replies)


class Budget(unittest.TestCase):
    def test_budget_probe_records_counts_and_digests_without_a_quadratic_log(self):
        from observe import script_for

        case = "fh.loop.max-turns"
        script = script_for(case, {"reply_script": []})
        self.assertEqual(len(script), 1000)
        self.assertTrue(all(reply["type"] == "function_call" for reply in script))
        check_script(script)
        with tempfile.TemporaryDirectory() as tmp:
            server = make_recorder(case, "fixture", script, Path(tmp))
            for count in (1, 2):
                data = {
                    "model": "fixture",
                    "tools": [],
                    "input": [{"role": "user", "content": "private"}] * count,
                }
                server.handle("POST", "/v1/responses", json.dumps(data).encode())
            first, second = [e["payload"] for e in server.events()[::2]]
            self.assertNotIn("private", json.dumps(first))
            self.assertNotEqual(first["body_sha256"], second["body_sha256"])
            self.assertEqual(second["input_count"], 2)


class Variants(unittest.TestCase):
    def test_live_drivers_cover_timeout_values_reads_edits_and_continuation(self):
        from observe import BASE, script_for

        for case, length in {
            "fh.bash.timeout.range": 12,
            "pi.bash.render": 4,
            "pi.read.errors-images-empty": 5,
            "pi.edit.atomic-and-fuzzy": 4,
            "pi.edit.edits-array": 5,
            "fh.opening.first-user-once": 3,
            "pi.session.print-continue": 2,
        }.items():
            with self.subTest(case=case):
                raw = json.loads(
                    (BASE / "cases/fixtures" / case / "run.json").read_text()
                )
                replies = script_for(case, raw)
                self.assertEqual(len(replies), length)
                check_script(replies)

    def test_overlap_probe_targets_two_existing_intersecting_spans(self):
        from observe import BASE, script_for

        case = "pi.edit.atomic-and-fuzzy"
        source = BASE / "cases/fixtures" / case
        raw = json.loads((source / "run.json").read_text())
        args = script_for(case, raw)[1]["arguments"]
        text = (source / "tree/workspace" / args["path"]).read_text()
        first, second = (e["oldText"] for e in args["edits"])
        self.assertIn(first, second)
        self.assertIn(second, text)


@unittest.skipUnless(__import__("sys").platform == "darwin", "macOS command line tools")
class NativeShell(unittest.TestCase):
    def test_both_shell_modes_generate_the_exact_long_fixture(self):
        from candidate import confined, native
        from observe import execute

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            home, work, private = [root / name for name in ("home", "work", "tmp")]
            for directory in (home, work, private):
                directory.mkdir()
            env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "TMPDIR": str(private)}
            api = "http://127.0.0.1:9999/v1"
            for case, mode in (
                ("fh.bash.output-recovery", "-lc"),
                ("pi.bash.tail-recovery", "-c"),
            ):
                record = {
                    "case_id": case,
                    "model": {"context_window": 200000, "supports_images": True},
                }
                native(
                    "/bin/bash",
                    home,
                    private,
                    work,
                    api,
                    "fixture",
                    record,
                    env,
                    "task",
                )
                settings = json.loads(
                    (home / ".trogonai-agent/settings.json").read_text()
                )
                metadata = settings["providers"]["loopback"]["model_metadata"][
                    "fixture"
                ]
                self.assertIs(metadata["supports_vision"], True)
                command = confined("/bin/bash", home, private, work, api)
                code, out, err, expired = execute(
                    [*command, mode, """python3 -c "print('A'*50000)" """], work, env, 5
                )
                self.assertEqual(
                    (code, len(out), len(err), expired), (0, 50001, 0, False)
                )


@unittest.skipUnless(__import__("sys").platform == "darwin", "macOS sandbox")
class NativeProfile(unittest.TestCase):
    def test_responses_limits_and_no_access_to_adjacent_files(self):
        from candidate import native
        from observe import execute

        with tempfile.TemporaryDirectory(dir="/private/tmp") as tmp:
            root = Path(tmp).resolve()
            home, work, private = (
                root / "tree/home",
                root / "tree/workspace",
                root / "tmp",
            )
            for path in (home, work, private):
                path.mkdir(parents=True)
            sibling = root / "tree/unrelated"
            sibling.write_text("unrelated")
            env = {"HOME": str(home), "PATH": "/usr/bin:/bin"}
            command = native(
                "/bin/cat",
                home,
                private,
                work,
                "http://127.0.0.1:9999/v1",
                "test",
                {
                    "case_id": "fh.history.fallback-compaction",
                    "model": {"context_window": 32000, "supports_images": False},
                },
                env,
                str(sibling),
            )
            code, out, _, _ = execute(command, work, env, 5)
            self.assertNotEqual(code, 0)
            self.assertFalse(out)
            settings = json.loads((home / ".trogonai-agent/settings.json").read_text())
            metadata = settings["providers"]["loopback"]["model_metadata"]["test"]
            self.assertIs(metadata["supports_vision"], False)
            self.assertLess(metadata["max_output_tokens"], metadata["context_window"])
