"""Exercise live accounting with a local fixture. No external provider is contacted."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, redirect_stderr, redirect_stdout
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import compare


USAGE = dict(prompt_tokens=100, completion_tokens=2, prompt_tokens_details=dict(cached_tokens=60))
PRICES = [4, 1, 8]
COST = (40 * 4 + 60 + 2 * 8) / 1e6


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.requests.append(body)
        if self.path != compare.ROUTE or self.headers.get("Authorization") != "Bearer fixture":
            self.send_error(401)
            return
        scenario = self.server.scenario
        if scenario in ("refused", "nonstream"):
            self.send_response(429 if scenario == "refused" else 200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(dict(error="private diagnostic", usage=USAGE)).encode())
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        model = "different" if scenario == "mismatch" else json.loads(body)["model"]

        def event(choices, **fields):
            chunk = dict(id="chatcmpl-test", object="chat.completion.chunk", created=1,
                         model=model, choices=choices, **fields)
            if scenario == "unidentified":
                del chunk["model"]
            self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")

        event([dict(index=0, delta=dict(role="assistant", content="OK"), finish_reason=None)])
        event([dict(index=0, delta={}, finish_reason="stop")])
        if scenario == "timeout":
            event([], usage=USAGE)
            self.server.release.wait(8)
            return
        if scenario == "late":
            self.server.release.wait(2)
        if scenario == "error":
            event([], error=dict(message="private diagnostic"), usage=USAGE)
        elif scenario == "uncached_unknown":
            event([], usage=dict(prompt_tokens=100, completion_tokens=2))
        elif scenario != "missing":
            event([], usage=USAGE)
        if scenario == "ambiguous":
            event([], usage=USAGE)
        if scenario != "truncated":
            self.wfile.write(b"data: [DONE]\n\n")


@contextmanager
def fixture(scenario):
    with (ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider,
          patch.dict(os.environ, BENCHMARK_PROXY_KEY="fixture")):
        provider.requests = []
        provider.scenario = scenario
        provider.release = threading.Event()
        thread = threading.Thread(target=provider.serve_forever, args=(0.01,))
        thread.start()
        try:
            yield provider
        finally:
            provider.release.set()
            provider.shutdown()
            thread.join()


def arguments(provider):
    return SimpleNamespace(model="test", timeout=5, live_port=provider.server_port, prices=PRICES)


def post(server, request):
    client = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=5)
    try:
        client.request("POST", compare.ROUTE, json.dumps(request))
        response = client.getresponse()
        return response.status, response.read()
    finally:
        client.close()


class LiveTests(unittest.TestCase):
    def test_budget_rejects_entire_schedule_before_launch(self):
        with (patch.dict(os.environ, BENCHMARK_PROXY_KEY="fixture"), patch("compare.run_trials") as run,
              patch("compare.shutil.which", return_value="node"), redirect_stderr(io.StringIO())):
            for extra in [[], ["--max-live-requests", "71"], ["--max-live-requests", "72", "--isolated-image", "image"]]:
                with patch("sys.argv", ["compare", __file__, "--pi-root", ".", "--embedded", "--model", "test",
                                        "--live-port", "1234", "--rounds", "3", "--concurrency", "2", *extra]):
                    with self.assertRaises(SystemExit):
                        compare.main()
            run.assert_not_called()

    def test_fixed_width_partitions_rotate_and_pair_by_round_client_case(self):
        args = SimpleNamespace(live_port=1, rounds=3, concurrency=2, isolated_image=None, model="test")
        names = ["native", "pi", "embedded"]

        def record(_, name, case, history, prompt, initial, index):
            return dict(harness=name, case=case, round=index), None

        with patch("compare.trial", side_effect=record), patch("builtins.print"):
            rows = list(compare.run_trials(args, names))
        self.assertEqual(len(rows), 72)
        openings = [row for row in rows if row["case"] == "initial"]
        self.assertEqual(len({row["workload_seed"] for row in openings}), 18)
        self.assertEqual(len({len(row["workload_seed"]) for row in openings}), 1)
        for name in names:
            self.assertEqual({row["order"] for row in openings if row["harness"] == name}, {0, 1, 2})
        for row in rows:
            peers = [peer for peer in rows if all(peer[key] == row[key] for key in ("round", "client", "case"))]
            self.assertEqual(len({peer["workload_sha256"] for peer in peers}), 1)
            self.assertEqual(len({peer["workload_seed"] for peer in peers}), 3)

    def test_changed_settings_never_reach_upstream(self):
        state = dict(model="test", history=[], prompt="hello")
        request = compare.expected_request(**state)
        for change in [dict(n=2), dict(temperature=1), dict(max_completion_tokens=4096),
                       dict(stream_options=dict(include_usage=1)), dict(tools=[{}]), dict(model="other")]:
            self.assertFalse(compare.matches_workload(dict(request, **change), state, live=True))

    def run_trial(self, scenario, *, duplicate=False):
        def launch(args, server, name, history, prompt):
            server.trial["start"] = time.monotonic()
            request = compare.expected_request(args.model, history, prompt)
            if duplicate:
                with ThreadPoolExecutor(2) as clients:
                    statuses = list(clients.map(lambda _: post(server, request)[0], range(2)))
                self.assertEqual(sorted(statuses), [200, 400])
            else:
                post(server, request)
            return True

        with fixture(scenario) as provider, patch("compare.run_process", side_effect=launch):
            args = arguments(provider)
            if scenario == "timeout":
                args.timeout = 0.3
            row, _ = compare.trial(args, "native", "initial", [], "hello", None, 0)
            self.assertEqual(len(provider.requests), 1)
            self.assertEqual(row["request_sha256"], hashlib.sha256(provider.requests[0]).hexdigest())
            return row

    def test_competing_attempts_do_not_double_charge_or_pass(self):
        row = self.run_trial("success", duplicate=True)
        self.assertFalse(row["passed"])
        self.assertEqual(row["failure"], "duplicate_attempt")
        self.assertEqual(row["attempts"], 2)
        self.assertEqual(row["dispatches"], 1)
        self.assertEqual(compare.totals([row])["failed_usd"], COST)

    def test_billable_failures_and_incomplete_streams(self):
        for scenario, failure in [("refused", "http_error"), ("nonstream", "non_stream_response"),
                                  ("error", "stream_error"),
                                  ("truncated", "incomplete_stream"),
                                  ("timeout", "timeout")]:
            with self.subTest(scenario=scenario):
                row = self.run_trial(scenario)
                self.assertFalse(row["passed"])
                self.assertEqual(row["failure"], failure)
                self.assertEqual(row["priced_usd"], COST)
                self.assertNotIn("private diagnostic", json.dumps(row))

    def test_stream_needs_model_identity_to_apply_the_rate_card(self):
        for scenario, failure in [("mismatch", "model_mismatch"), ("unidentified", "model_missing")]:
            with self.subTest(scenario=scenario):
                row = self.run_trial(scenario)
                self.assertFalse(row["passed"])
                self.assertEqual(row["failure"], failure)
                self.assertEqual(row["input_tokens"], USAGE["prompt_tokens"])
                self.assertIsNone(row["priced_usd"])
                self.assertIsNone(compare.totals([row])["failed_usd"])

    def test_unavailable_usage_cannot_be_priced(self):
        for scenario, reason in [("missing", "usage_missing"), ("ambiguous", "usage_invalid"),
                                 ("uncached_unknown", "cache_unavailable")]:
            row = self.run_trial(scenario)
            self.assertTrue(row[reason])
            self.assertIsNone(row["priced_usd"])
            self.assertIsNone(compare.totals([row])["cache_read_fraction"])

    def test_process_deadline_covers_a_blocked_stdin_write(self):
        launch = subprocess.Popen

        def stalled_child(command, **settings):
            self.assertNotIn("BENCHMARK_PROXY_KEY", settings["env"])
            return launch([sys.executable, "-B", "-c", "import time; time.sleep(5)"], **settings)

        with fixture("success") as provider, patch("compare.subprocess.Popen", side_effect=stalled_child):
            args = arguments(provider)
            args.timeout = 0.25
            args.pi_root = Path(".")
            start = time.monotonic()
            row, _ = compare.trial(args, "pi", "initial", [], "x" * 2**20, None, 0)
            self.assertLess(time.monotonic() - start, 3)
            self.assertEqual(row["failure"], "timeout")
            self.assertEqual(row["dispatches"], 0)
            self.assertIsNone(row["priced_usd"])
            self.assertEqual(provider.requests, [])

    def test_receipt_after_client_exit_is_retained(self):
        with fixture("late") as provider:
            def launch(args, server, name, history, prompt):
                server.trial["start"] = time.monotonic()
                client = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=3)
                client.request("POST", compare.ROUTE, json.dumps(compare.expected_request(args.model, history, prompt)))
                with client.getresponse() as response:
                    self.assertIn(b"OK", response.readline())
                client.close()
                provider.release.set()
                return False

            with patch("compare.run_process", side_effect=launch):
                row, _ = compare.trial(arguments(provider), "native", "initial", [], "hello", None, 0)
            self.assertFalse(row["passed"])
            self.assertEqual(row["priced_usd"], COST)


@unittest.skipUnless(os.getenv("COMPARE_AGENT") and os.getenv("COMPARE_PI_ROOT"),
                     "set COMPARE_AGENT and COMPARE_PI_ROOT to exercise local binaries")
class BinaryTests(unittest.TestCase):
    def test_strict_comparison_on_loopback(self):
        with fixture("success") as provider, redirect_stdout(io.StringIO()) as output:
            with patch("sys.argv", ["compare", os.environ["COMPARE_AGENT"], "--embedded", "--pi-root",
                                    os.environ["COMPARE_PI_ROOT"], "--model", "test", "--live-port",
                                    str(provider.server_port), "--rounds", "1", "--timeout", "10",
                                    "--max-live-requests", "12", "--require-usage", "--prices", *map(str, PRICES)]):
                exit_code = compare.main()
            self.assertNotIn("fixture", output.getvalue())
            header, *rows = map(json.loads, output.getvalue().splitlines())
            self.assertEqual(header["planned_live_requests"], 12)
            self.assertEqual(exit_code, 0, [(row.get("harness"), row.get("case"), row.get("failure"))
                                            for row in rows if row.get("passed") is False])
            self.assertEqual(len(provider.requests), 12)
            self.assertEqual(len(rows), 15)
            for row in rows[:-3]:
                self.assertEqual(row["priced_usd"], COST)
                self.assertEqual(row["prefix"], row["case"] == "extended")
                self.assertEqual(row["attempts"], 1)
            for summary in rows[-3:]:
                self.assertEqual(summary["cache_read_fraction"], 0.6)
                self.assertEqual(summary["usd_per_success"], COST)
                self.assertEqual(summary["samples"], 4)

    def test_http_error_charge_on_every_binary(self):
        with fixture("refused") as provider:
            args = arguments(provider)
            args.agent = Path(os.environ["COMPARE_AGENT"])
            args.pi_root = Path(os.environ["COMPARE_PI_ROOT"])
            args.component = None
            for name in ("native", "pi", "embedded"):
                row, _ = compare.trial(args, name, "initial", [], "hello", None, 0)
                self.assertFalse(row["passed"])
                self.assertEqual(row["http_status"], 429)
                self.assertEqual(row["attempts"], 1)
                self.assertEqual(row["priced_usd"], COST)
            self.assertEqual(len(provider.requests), 3)
