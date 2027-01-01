import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from types import SimpleNamespace
import tempfile
import threading
import unittest
from unittest.mock import patch

from compare import digest, main, paired_results, run_trials, summarize, TrialServer, extends, matches_workload, totals, usage_total, verify_supervisor, INSTRUCTIONS


class EvidenceTests(unittest.TestCase):
    def test_each_condition_runs_first_and_reuses_only_its_own_opening(self):
        args = SimpleNamespace(rounds=3, concurrency=2, live_port=None, isolated_image=None)
        def record(_, name, case, history, prompt, initial, index):
            seed = (history[0]["text"] if history else prompt).split(".")[0]
            if case in ("extended", "edited"):
                self.assertEqual(initial, (name, seed, index))
            return dict(case=case, harness=name), (name, seed, index)
        names = ["native", "pi", "embedded"]
        with patch("compare.trial", side_effect=record), patch("builtins.print"):
            rows = list(run_trials(args, names))
        first = [r["harness"] for r in rows if r["case"] == "initial" and r["client"] == 0]
        self.assertEqual(first[::3], names)

    def test_failures_keep_their_cost_and_batch_time_but_do_not_improve_latency(self):
        rows = [
            dict(round=0, case="initial", passed=True, batch_seconds=2, first_text_ms=10, terminal_ms=30,
                 initialize_ms=6, exit_ms=50, input_tokens=150, cached_tokens=80, priced_usd=0.3),
            dict(round=0, case="initial", passed=False, batch_seconds=2, first_text_ms=1, terminal_ms=5,
                 initialize_ms=1, exit_ms=6, input_tokens=50, cached_tokens=20, priced_usd=0.2),
            dict(round=1, case="initial", passed=True, batch_seconds=3, first_text_ms=20, terminal_ms=50,
                 initialize_ms=8, exit_ms=70, input_tokens=200, cached_tokens=100, priced_usd=0.5),
        ]
        report = summarize(rows)
        self.assertEqual(report["answers_per_active_second"], 2 / 5)
        self.assertEqual(report["median_ms"], 15)
        self.assertEqual(report["startup"]["p95_ms"], 8)
        self.assertEqual(report["completion"]["median_ms"], 40)
        self.assertEqual(report["shutdown_included"]["p95_ms"], 70)
        self.assertEqual(report["by_case"]["initial"]["usd_per_success"], 0.5)
        self.assertEqual(report["cache_read_fraction"], 0.5)
        self.assertEqual(report["uncached_tokens"], 200)
        del rows[0]["cached_tokens"]
        self.assertIsNone(summarize(rows)["cache_read_fraction"])
        self.assertIsNone(summarize(rows)["uncached_tokens"])

    def test_scripted_faults_stay_out_of_answer_latency_and_throughput(self):
        report = summarize([dict(case="cancel", passed=True, first_text_ms=11, cancel_to_terminal_ms=8),
                            dict(case="disconnect", passed=False)])
        self.assertEqual(report["cancellation"]["median_ms"], 8)
        self.assertEqual(report["samples"], 0)
        self.assertIsNone(report["answers_per_active_second"])
        self.assertIsNone(report["usd_per_success"])
        self.assertEqual(report["passed"], 1)

    def test_failed_worker_isolation_prevents_any_trial(self):
        with (patch("sys.argv", ["compare", "agent", "--isolated-image", "image"]),
              patch("compare.isolated_worker", return_value={"outbound_unreachable": False}),
              patch("compare.run_trials") as run, patch("builtins.print")):
            self.assertEqual(main(), 1)
            run.assert_not_called()

    def test_release_rejects_emulation_or_wrong_artifacts_before_exec(self):
        with tempfile.TemporaryDirectory() as directory:
            agent = Path(directory) / "agent"
            guest = Path(directory) / "guest"
            agent.write_bytes(b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00")
            guest.write_bytes(b"guest")
            for machine, actual, agent_hash, guest_hash, valid in [
                ("x86_64", "x86_64", digest(agent), digest(guest), True),
                ("x86_64", "aarch64", digest(agent), digest(guest), False),
                ("aarch64", "aarch64", digest(agent), digest(guest), False),
                ("x86_64", "x86_64", "0" * 64, digest(guest), False),
                ("x86_64", "x86_64", digest(agent), "0" * 64, False),
            ]:
                with (self.subTest(machine=machine, actual=actual, valid=valid),
                      patch("sys.argv", ["compare", str(agent), "--isolated-image", "image",
                                         "--component", str(guest), "--verify-supervisor",
                                         "--native-release", machine, "--expected-agent", agent_hash,
                                         "--expected-component", guest_hash]),
                      patch("compare.isolated_worker", return_value={"loopback_only": True}),
                      patch("compare.platform.machine", return_value=actual),
                      patch("compare.verify_supervisor", return_value=False) as supervisor,
                      patch("compare.run_trials") as run, patch("builtins.print")):
                    self.assertEqual(main(), 1)
                    self.assertEqual(supervisor.called, valid)
                    run.assert_not_called()

    def test_surviving_process_fails_the_run_even_if_the_answer_is_correct(self):
        with (patch("sys.argv", ["compare", __file__, "--isolated-image", "image", "--rounds", "1"]),
              patch("compare.isolated_worker", return_value={"loopback_only": True}),
              patch("compare.remaining_worker_processes", side_effect=[1, 0, 0, 0, 0, 0, 0]),
              patch("compare.trial", side_effect=lambda *args: (dict(case=args[2], harness="native",
                    passed=True, round=0), None)), patch("builtins.print")):
            self.assertEqual(main(), 1)

    def test_paired_latency_excludes_an_unmatched_or_failed_peer(self):
        names = ["native", "pi", "embedded"]
        rows = [dict(harness=name, round=index, client=0, case="initial", workload_sha256="shared",
                     first_text_ms=10 + index, passed=True) for name in names for index in range(3)]
        rows[1]["passed"] = False
        rows[2]["workload_sha256"] = "different"
        result = paired_results(rows, names)
        self.assertEqual(result["pi"]["matched"], 2)
        self.assertEqual(result["pi"]["all_correct"], 1)
        self.assertEqual(result["pi"]["first_text"]["median_ms"], 10)
        with self.assertRaisesRegex(ValueError, "duplicate harness"):
            paired_results(rows + [rows[0]], names)

    def test_live_gate_fails_if_the_proxy_omits_usage_even_when_the_answer_passes(self):
        with (patch("sys.argv", ["compare", __file__, "--model", "test", "--live-port", "8080",
                                "--prices", "4", "2", "6", "--require-usage", "--rounds", "1",
                                "--pi-root", ".", "--embedded", "--max-live-requests", "12"]),
              patch.dict(os.environ, BENCHMARK_PROXY_KEY="fixture"),
              patch("compare.subprocess.check_output", return_value="node"),
              patch("compare.shutil.which", return_value="node"),
              patch("compare.run_trials", return_value=[dict(case=case, harness=name, workload_sha256=case,
                    passed=True, round=0, client=0, batch_seconds=1, dispatches=1, usage_missing=True)
                    for name in ("native", "pi", "embedded") for case in ("initial", "extended", "edited", "trimmed")]), patch("builtins.print")):
            self.assertEqual(main(), 1)

    def test_supervisor_requires_a_timely_exit_without_output(self):
        args = SimpleNamespace(agent=Path("agent"), model="sample", component=None, embedded=True)
        for elapsed, code, output, expected in [
            (0.15, 124, b"", True), (1.2, 124, b"", False), (0.01, 124, b"", False),
            (0.15, 0, b"", False), (0.15, 124, b"frame", False),
        ]:
            with (patch("compare.subprocess.Popen") as launch,
                  patch("compare.time.monotonic", side_effect=[0, elapsed]), patch("builtins.print")):
                process = launch.return_value.__enter__.return_value
                process.wait.return_value = code
                process.stdout.read.return_value = output
                self.assertEqual(verify_supervisor(args), expected)
                self.assertEqual(launch.call_args.kwargs["env"]["TROGONAI_HOSTED_COMPONENT"], "embedded")

    def test_prefix_includes_every_earlier_field(self):
        first = dict(model="same", messages=[{"role": "user", "content": "one"}])
        later = dict(first, messages=[*first["messages"], {"role": "assistant", "content": "two"}])
        self.assertTrue(extends(first, later))
        self.assertFalse(extends(first, dict(later, model="different")))
        self.assertFalse(extends(first, dict(later, messages=later["messages"][1:])))
        self.assertFalse(extends(first, dict(later, messages=[{"role": "user", "content": "one!"}, {}])))

    def test_no_invented_cache_savings(self):
        usage = dict(prompt_tokens=100, completion_tokens=10)
        prices = [5, 1, 10]
        self.assertIsNone(usage_total(usage, prices)["priced_usd"])
        usage["prompt_tokens_details"] = {"cached_tokens": 80}
        self.assertAlmostEqual(usage_total(usage, prices)["priced_usd"], 280 / 1e6)
        self.assertIsNone(usage_total(usage, None)["priced_usd"])
        usage["prompt_tokens_details"] = {"cached_tokens": 101}
        with self.assertRaises(ValueError):
            usage_total(usage, prices)

    def test_failed_attempts_count_and_incomplete_price_stays_unknown(self):
        rows = [dict(passed=True, priced_usd=0.25, cached_tokens=10),
                dict(passed=False, priced_usd=0.5, cached_tokens=2)]
        self.assertEqual(totals(rows)["usd_per_success"], 0.75)
        self.assertEqual(totals(rows)["cached_tokens"], 12)
        rows.append(dict(passed=False))
        self.assertIsNone(totals(rows)["usd_per_success"])
        self.assertIsNone(totals(rows)["cached_tokens"])

    def test_null_token_details_do_not_imply_a_cache_miss(self):
        usage = dict(prompt_tokens=100, completion_tokens=10, prompt_tokens_details=None)
        self.assertIsNone(usage_total(usage, [5, 1, 10])["priced_usd"])
        for value in (True, 1.5, None, -1):
            with self.assertRaises(ValueError):
                usage_total(dict(usage, prompt_tokens=value), None)

    def test_forwarded_usage_survives_a_separate_last_chunk(self):
        expected = dict(prompt_tokens=100, completion_tokens=10, prompt_tokens_details=dict(cached_tokens=80))

        class Provider(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_POST(self):
                self.server.received = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                self.send_response(200)
                self.end_headers()
                for event in [{"choices": [{"delta": {"content": "OK"}}]}, {"choices": [], "usage": expected}]:
                    self.wfile.write(b"data: " + json.dumps(event).encode() + b"\n\n")
                self.wfile.write(b"data: [DONE]\n\n")

        with (ThreadingHTTPServer(("127.0.0.1", 0), Provider) as upstream,
              TrialServer(dict(model="sample", history=[], prompt="plain"), upstream.server_port, 5) as proxy,
              patch.dict(os.environ, BENCHMARK_PROXY_KEY="fixture")):
            for server in (upstream, proxy):
                server.timeout = 5
                threading.Thread(target=server.handle_request, daemon=True).start()
            request = dict(model="sample", stream=True, stream_options=dict(include_usage=True), max_tokens=128, messages=[
                dict(role="system", content=INSTRUCTIONS), dict(role="user", content="plain")])
            client = http.client.HTTPConnection("127.0.0.1", proxy.server_port, timeout=5)
            try:
                client.request("POST", "/v1/chat/completions", json.dumps(request))
                self.assertIn(b"[DONE]", client.getresponse().read())
            finally:
                client.close()
            self.assertEqual(upstream.received, request)
            self.assertEqual(proxy.trial["usage"], expected)

    def test_wire_encodings_must_carry_the_same_text_and_limits(self):
        trial = dict(model="sample", history=[], prompt="plain")
        body = dict(stream=True, model="sample", max_tokens=128, messages=[
            dict(role="system", content=INSTRUCTIONS), dict(role="user", content=[dict(type="text", text="plain")])
        ])
        self.assertTrue(matches_workload(body, trial))
        self.assertFalse(matches_workload(dict(body, max_tokens=1024), trial))
        self.assertFalse(matches_workload(body, dict(trial, prompt="edited")))


if __name__ == "__main__":
    unittest.main()
