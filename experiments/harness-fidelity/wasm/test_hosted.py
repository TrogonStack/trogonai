"""Check primitive bindings without starting a provider or opening JetStream."""

import json
import os
import socket
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import patch

import live
from authorization import Authority, Invocation, TestAuthority
from hosted import encode
from prove import Failure


class Boundaries(unittest.TestCase):
    def test_signing_and_policy_replacement(self):
        keys = TestAuthority("ab" * 32)
        private = Path("../../../.trogonai/misc")
        private.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=private) as scratch:
            policy = Path(scratch) / "policy"
            policy.write_text(keys.policy())
            # Keep the socket name within the platform's sockaddr_un limit.
            path = os.path.relpath(policy.parent / "signer")
            authority = Authority(policy, {"caller": path})
            request = {"action": {"op": "resolve", "revision": 1}}

            def respond(server):
                with server.accept()[0] as conn, conn.makefile("rb") as reader:
                    msg = json.loads(reader.readline())["message"]
                    self.assertEqual(
                        msg.splitlines()[0:2], ["trogon.registry.v1", "caller"]
                    )
                    self.assertEqual(msg.splitlines()[-1], encode(request))
                    conn.sendall(keys.sign("caller", msg).encode() + b"\n")
                    return msg

            with socket.socket(socket.AF_UNIX) as server, ThreadPoolExecutor(1) as pool:
                server.bind(path)
                server.listen()
                server.settimeout(5)
                reply = pool.submit(respond, server)
                operation = Invocation(authority, request)
                self.assertEqual(
                    operation.envelope["caller"], keys.sign("caller", reply.result())
                )
            with operation.commit():
                pass
            policy.write_text("{}")
            with self.assertRaises(Failure), operation.commit():
                self.fail("withdrawn policy")

    @patch("http.client.HTTPConnection")
    def test_loopback_refuses_redirects_and_never_forwards_credentials(
        self, connection
    ):
        peer = connection.return_value
        peer.getresponse.return_value.status = 307
        post = live.Transport(8080)
        self.assertEqual(post(b"{}"), b"")
        self.assertEqual(post(b"{}"), b"")
        connection.assert_called_once_with("127.0.0.1", 8080, timeout=45)
        peer.request.assert_called_once()
        self.assertEqual(
            peer.request.call_args.args[:3], ("POST", "/v1/responses", b"{}")
        )
        self.assertNotIn("Authorization", peer.request.call_args.args[3])
        peer.close.assert_called_once()

    @patch("http.client.HTTPConnection")
    def test_truncated_stream_is_never_released(self, connection):
        peer = connection.return_value.getresponse.return_value
        peer.status = 200
        peer.headers.get_content_type.return_value = "text/event-stream"
        peer.read.return_value = b"X" * 2097153
        self.assertEqual(live.Transport(8080)(b"{}"), b"")
        peer.read.assert_called_once_with(2097153)
