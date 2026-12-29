import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from types import SimpleNamespace
import threading
import unittest
from unittest.mock import patch

from compare import Route, extends, matches_workload, totals, usage_total, verify_supervisor, INSTRUCTIONS


class EvidenceTests(unittest.TestCase):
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
              ThreadingHTTPServer(("127.0.0.1", 0), Route) as proxy,
              patch.dict(os.environ, BENCHMARK_PROXY_KEY="fixture")):
            proxy.trial = dict(model="sample", history=[], prompt="plain")
            proxy.live_port = upstream.server_port
            for server in (upstream, proxy):
                server.timeout = 5
                threading.Thread(target=server.handle_request, daemon=True).start()
            request = dict(model="sample", stream=True, max_tokens=128, messages=[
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
