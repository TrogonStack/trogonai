"""Public-API checks for the loopback recording provider."""

from __future__ import annotations

import json
import tempfile
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from unittest.mock import patch

from provider import RecordingProvider
from runner import SYNTHETIC_API_KEY, prepare_fixture, run_synthetic_case, synthetic_env


def read_sse(url: str, body: dict) -> list[dict]:
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        method="POST",
        headers={"Content-Type": "application/json"},
    )
    events = []
    with urllib.request.urlopen(request, timeout=5) as response:
        data_lines: list[str] = []
        for raw in response:
            line = raw.decode().rstrip("\r\n")
            if not line:
                if data_lines:
                    payload = json.loads("\n".join(data_lines))
                    events.append(payload)
                data_lines = []
                continue
            field, _, value = line.partition(":")
            value = value.removeprefix(" ")
            if field == "data":
                data_lines.append(value)
        if data_lines:
            events.append(json.loads("\n".join(data_lines)))
    return events


def post_json(url: str, body: dict, headers: dict | None = None) -> tuple[int, dict]:
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        method="POST",
        headers={"Content-Type": "application/json", **(headers or {})},
    )
    try:
        with urllib.request.urlopen(request, timeout=5) as response:
            return response.status, json.loads(response.read().decode())
    except urllib.error.HTTPError as error:
        try:
            return error.code, json.loads(error.read().decode())
        finally:
            error.close()


class OrderedCaptureTest(unittest.TestCase):
    def test_records_request_then_response_with_zero_based_seq(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_path = Path(tmp) / "trace.jsonl"
            provider = RecordingProvider(
                case_id="capture",
                script=[{"type": "message", "text": "ok"}],
                log_path=log_path,
            )
            base_url = provider.start()
            try:
                body = json.dumps(
                    {
                        "model": "synthetic-fidelity",
                        "input": [
                            {"type": "message", "role": "user", "content": "hello"}
                        ],
                        "stream": False,
                    }
                ).encode()
                request = urllib.request.Request(
                    f"{base_url}/v1/responses",
                    data=body,
                    method="POST",
                    headers={"Content-Type": "application/json"},
                )
                with urllib.request.urlopen(request, timeout=5) as response:
                    payload = json.loads(response.read().decode())
                self.assertEqual(payload["status"], "completed")
                self.assertEqual(payload["output"][0]["content"][0]["text"], "ok")

                lines = [
                    json.loads(line)
                    for line in log_path.read_text().splitlines()
                    if line
                ]
                self.assertEqual(len(lines), 2)
                self.assertEqual(lines[0]["case_id"], "capture")
                self.assertEqual(lines[0]["seq"], 0)
                self.assertEqual(lines[0]["kind"], "request")
                self.assertEqual(
                    lines[0]["payload"]["body"]["model"], "synthetic-fidelity"
                )
                self.assertEqual(lines[1]["case_id"], "capture")
                self.assertEqual(lines[1]["seq"], 1)
                self.assertEqual(lines[1]["kind"], "response")
                self.assertEqual(lines[1]["payload"]["status"], 200)
                self.assertEqual(
                    lines[1]["payload"]["body"]["output"][0]["content"][0]["text"], "ok"
                )
            finally:
                provider.stop()


class ScriptedRepliesTest(unittest.TestCase):
    def test_tool_call_then_follow_up_then_terminal(self) -> None:
        script = [
            {
                "type": "function_call",
                "name": "bash",
                "arguments": {"command": "printf hi", "description": "print hi"},
            },
            {"type": "message", "text": "the command printed hi"},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            log_path = Path(tmp) / "trace.jsonl"
            provider = RecordingProvider(
                case_id="tool-follow-up", script=script, log_path=log_path
            )
            base_url = provider.start()
            try:
                first_status, first = post_json(
                    f"{base_url}/v1/responses",
                    {
                        "model": "synthetic-fidelity",
                        "input": [
                            {"type": "message", "role": "user", "content": "run it"}
                        ],
                        "stream": False,
                    },
                )
                self.assertEqual(first_status, 200)
                call = first["output"][0]
                self.assertEqual(call["type"], "function_call")
                self.assertEqual(call["name"], "bash")
                self.assertEqual(json.loads(call["arguments"])["command"], "printf hi")
                self.assertTrue(call["call_id"])

                second_status, second = post_json(
                    f"{base_url}/v1/responses",
                    {
                        "model": "synthetic-fidelity",
                        "input": [
                            {"type": "message", "role": "user", "content": "run it"},
                            call,
                            {
                                "type": "function_call_output",
                                "call_id": call["call_id"],
                                "output": "hi",
                            },
                        ],
                        "stream": False,
                    },
                )
                self.assertEqual(second_status, 200)
                self.assertEqual(second["status"], "completed")
                self.assertEqual(second["output"][0]["type"], "message")
                self.assertEqual(
                    second["output"][0]["content"][0]["text"], "the command printed hi"
                )

                events = provider.events()
                self.assertEqual([event["seq"] for event in events], [0, 1, 2, 3])
                self.assertEqual(
                    [event["kind"] for event in events],
                    ["request", "response", "request", "response"],
                )
                self.assertEqual(
                    events[1]["payload"]["body"]["output"][0]["type"], "function_call"
                )
                self.assertEqual(
                    events[3]["payload"]["body"]["output"][0]["content"][0]["text"],
                    "the command printed hi",
                )
                follow_up_input = events[2]["payload"]["body"]["input"]
                self.assertEqual(follow_up_input[-1]["type"], "function_call_output")
            finally:
                provider.stop()


class ResetAndSafetyTest(unittest.TestCase):
    def test_reset_replays_the_same_script_from_seq_zero(self) -> None:
        script = [
            {"type": "message", "text": "first"},
            {"type": "message", "text": "second"},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            log_path = Path(tmp) / "trace.jsonl"
            provider = RecordingProvider(
                case_id="reset", script=script, log_path=log_path
            )
            base_url = provider.start()
            try:
                _, first = post_json(
                    f"{base_url}/v1/responses",
                    {"model": "synthetic-fidelity", "input": "one"},
                )
                _, second = post_json(
                    f"{base_url}/v1/responses",
                    {"model": "synthetic-fidelity", "input": "two"},
                )
                self.assertEqual(first["output"][0]["content"][0]["text"], "first")
                self.assertEqual(second["output"][0]["content"][0]["text"], "second")
                provider.reset()
                _, replay = post_json(
                    f"{base_url}/v1/responses",
                    {"model": "synthetic-fidelity", "input": "one"},
                )
                self.assertEqual(replay["output"][0]["content"][0]["text"], "first")
                events = provider.events()
                self.assertEqual([event["seq"] for event in events], [0, 1])
                self.assertEqual(events[0]["payload"]["body"]["input"], "one")
            finally:
                provider.stop()

    def test_log_omits_headers_and_authorization_values(self) -> None:
        secret = "sk-live-must-not-appear"
        with tempfile.TemporaryDirectory() as tmp:
            log_path = Path(tmp) / "trace.jsonl"
            provider = RecordingProvider(
                case_id="redact",
                script=[{"type": "message", "text": "ok"}],
                log_path=log_path,
            )
            base_url = provider.start()
            try:
                status, _ = post_json(
                    f"{base_url}/v1/responses",
                    {
                        "model": "synthetic-fidelity",
                        "input": "hello",
                        "api_key": secret,
                    },
                    headers={"Authorization": f"Bearer {secret}"},
                )
                self.assertEqual(status, 200)
                raw = log_path.read_text()
                self.assertNotIn(secret, raw)
                self.assertNotIn("Authorization", raw)
                self.assertNotIn("Bearer", raw)
                events = provider.events()
                self.assertEqual(events[0]["payload"]["body"]["api_key"], "[redacted]")
            finally:
                provider.stop()

    def test_refuses_a_non_loopback_bind(self) -> None:
        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(ValueError):
            RecordingProvider(
                case_id="bind",
                script=[{"type": "message", "text": "ok"}],
                log_path=Path(tmp) / "trace.jsonl",
                host="0.0.0.0",
            )

    def test_error_script_malformed_json_and_exhausted_script(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            log_path = Path(tmp) / "trace.jsonl"
            provider = RecordingProvider(
                case_id="failures",
                script=[
                    {
                        "type": "error",
                        "status": 500,
                        "code": "server_error",
                        "message": "synthetic provider failure",
                    }
                ],
                log_path=log_path,
            )
            base_url = provider.start()
            try:
                status, body = post_json(
                    f"{base_url}/v1/responses",
                    {"model": "synthetic-fidelity", "input": "fail"},
                )
                self.assertEqual(status, 500)
                self.assertEqual(body["error"]["code"], "server_error")
                self.assertEqual(body["error"]["message"], "synthetic provider failure")

                request = urllib.request.Request(
                    f"{base_url}/v1/responses",
                    data=b"{not-json",
                    method="POST",
                    headers={"Content-Type": "application/json"},
                )
                with self.assertRaises(urllib.error.HTTPError) as raised:
                    urllib.request.urlopen(request, timeout=5)
                try:
                    self.assertEqual(raised.exception.code, 400)
                    raised.exception.read()
                finally:
                    raised.exception.close()

                exhausted_status, exhausted = post_json(
                    f"{base_url}/v1/responses",
                    {"model": "synthetic-fidelity", "input": "again"},
                )
                self.assertEqual(exhausted_status, 409)
                self.assertEqual(exhausted["error"]["code"], "script_exhausted")

                events = provider.events()
                self.assertEqual(
                    [event["seq"] for event in events], list(range(len(events)))
                )
                self.assertEqual(events[1]["payload"]["status"], 500)
                self.assertEqual(events[3]["payload"]["status"], 400)
                self.assertEqual(events[5]["payload"]["status"], 409)
            finally:
                provider.stop()

    def test_streamed_failure_matches_the_recorded_events(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            provider = RecordingProvider(
                case_id="failure",
                script=[{"type": "error", "code": "server_error"}],
                log_path=Path(tmp) / "trace.jsonl",
            )
            base_url = provider.start()
            try:
                events = read_sse(f"{base_url}/v1/responses", {"stream": True})
                self.assertEqual(events[-1]["type"], "response.failed")
                self.assertEqual(
                    events[-1]["response"]["error"]["code"], "server_error"
                )
                self.assertEqual(provider.events()[1]["payload"]["events"], events)
            finally:
                provider.stop()

    def test_stream_emits_tool_call_and_terminal_events(self) -> None:
        script = [
            {
                "type": "function_call",
                "name": "bash",
                "arguments": {"command": "printf hi"},
            },
            {"type": "message", "text": "done"},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            provider = RecordingProvider(
                case_id="stream",
                script=script,
                log_path=Path(tmp) / "trace.jsonl",
            )
            base_url = provider.start()
            try:
                first = read_sse(
                    f"{base_url}/v1/responses",
                    {"model": "synthetic-fidelity", "input": "run", "stream": True},
                )
                types = [event["type"] for event in first]
                self.assertIn("response.created", types)
                self.assertIn("response.output_item.done", types)
                self.assertEqual(types[-1], "response.completed")
                done_item = next(
                    event["item"]
                    for event in first
                    if event["type"] == "response.output_item.done"
                )
                self.assertEqual(done_item["type"], "function_call")
                self.assertEqual(done_item["name"], "bash")

                second = read_sse(
                    f"{base_url}/v1/responses",
                    {"model": "synthetic-fidelity", "input": "result", "stream": True},
                )
                self.assertEqual(second[-1]["type"], "response.completed")
                self.assertEqual(second[-1]["response"]["status"], "completed")
                events = provider.events()
                self.assertTrue(events[1]["payload"]["stream"])
                self.assertEqual(
                    events[1]["payload"]["events"][-1]["type"], "response.completed"
                )
            finally:
                provider.stop()


class FixtureRunnerTest(unittest.TestCase):
    def test_fixture_refuses_preexisting_home_link(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            outside = root / "outside"
            outside.mkdir()
            fixture = root / "fixture"
            fixture.mkdir()
            (fixture / "home").symlink_to(outside, target_is_directory=True)
            with self.assertRaises(ValueError):
                prepare_fixture(fixture)
            self.assertEqual(list(outside.iterdir()), [])

    def test_runner_ignores_process_proxy_configuration(self) -> None:
        script = Path(__file__).parent / "scripts/provider_error.json"
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch(
                "urllib.request.urlopen",
                side_effect=AssertionError("global URL opener"),
            ),
        ):
            events = run_synthetic_case(Path(tmp), script)
            self.assertEqual(events[-1]["payload"]["status"], 500)

    def test_runner_builds_disposable_home_and_refuses_the_real_home(self) -> None:
        real_home = Path.home().resolve()
        with tempfile.TemporaryDirectory() as tmp:
            fixture = prepare_fixture(Path(tmp))
            home = Path(fixture["home"]).resolve()
            self.assertTrue(home.is_dir())
            self.assertNotEqual(home, real_home)
            self.assertTrue(home.is_relative_to(Path(tmp).resolve()))
            self.assertEqual(fixture["api_key"], SYNTHETIC_API_KEY)
            self.assertTrue(str(fixture["api_key"]).startswith("sk-fidelity-"))
            settings = Path(fixture["settings"]).read_text()
            self.assertNotIn(str(real_home), settings)
            self.assertIn(SYNTHETIC_API_KEY, settings)
            with self.assertRaises(ValueError):
                prepare_fixture(real_home)

    def test_synthetic_runner_replays_scripts_inside_the_fixture(self) -> None:
        scripts = Path(__file__).resolve().parent / "scripts"
        real_home = Path.home().resolve()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tool_events = run_synthetic_case(
                root / "tool", scripts / "tool_follow_up.json"
            )
            self.assertEqual(
                [event["kind"] for event in tool_events],
                ["request", "response", "request", "response"],
            )
            self.assertEqual(tool_events[0]["seq"], 0)
            self.assertEqual(
                tool_events[1]["payload"]["body"]["output"][0]["type"], "function_call"
            )
            self.assertEqual(
                tool_events[3]["payload"]["body"]["output"][0]["content"][0]["text"],
                "the command printed hi",
            )
            self.assertEqual(
                tool_events[2]["payload"]["body"]["input"][-1]["type"],
                "function_call_output",
            )

            error_events = run_synthetic_case(
                root / "error", scripts / "provider_error.json"
            )
            self.assertEqual(error_events[1]["payload"]["status"], 500)
            self.assertEqual(
                error_events[1]["payload"]["body"]["error"]["code"], "server_error"
            )

            fixture = prepare_fixture(root / "env")
            env = synthetic_env(fixture)
            self.assertEqual(
                Path(env["HOME"]).resolve(), Path(fixture["home"]).resolve()
            )
            self.assertNotEqual(Path(env["HOME"]).resolve(), real_home)
            self.assertEqual(env["OPENAI_API_KEY"], SYNTHETIC_API_KEY)
            log_text = (root / "tool" / "logs" / "trace.jsonl").read_text()
            self.assertNotIn(SYNTHETIC_API_KEY, log_text)
            self.assertNotIn(str(real_home), log_text)


class ElapsedEvidenceTests(unittest.TestCase):
    def test_exchange_times_are_separate_from_payloads_and_reset(self):
        with tempfile.TemporaryDirectory() as tmp:
            server = RecordingProvider(
                case_id="clock",
                script=[{"type": "message", "text": "done"}] * 3,
                log_path=Path(tmp) / "events.jsonl",
            )
            with patch(
                "provider.time.monotonic_ns", side_effect=[10, 20, 45, 50, 90, 100]
            ):
                for _ in range(3):
                    self.assertEqual(server.handle("POST", "/responses", b"{}")[0], 200)
            self.assertEqual(server.exchange_elapsed_ns(), [25, 40])
            self.assertNotIn("elapsed", json.dumps(server.events()))
            server.reset()
            self.assertEqual(server.exchange_elapsed_ns(), [])
            server.handle("POST", "/responses", b"{}")
            self.assertEqual(server.exchange_elapsed_ns(), [])


if __name__ == "__main__":
    unittest.main()
