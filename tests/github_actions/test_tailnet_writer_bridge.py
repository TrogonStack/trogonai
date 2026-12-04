"""Run the tailnet writer probe's GetCapabilities call against scripted servers."""

import importlib.util
import socket
import struct
import subprocess
import sys
import threading
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / ".config/mise/lib/tailnet_writer_bridge.py"
SPEC = importlib.util.spec_from_file_location("tailnet_writer_bridge", SCRIPT)
bridge = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(bridge)

AUTHORITY = "cache.example.ts.net:9443"
# The call ignores flow control frames; the response is far below any window.
WINDOW_UPDATE = 8


def huffman(text):
    codes = bridge.huffman_codes()
    value = 0
    bits = 0
    for byte in text.encode():
        value = (value << bridge.HUFFMAN_LENGTHS[byte]) | codes[byte]
        bits += bridge.HUFFMAN_LENGTHS[byte]
    padding = -bits % 8
    value = (value << padding) | ((1 << padding) - 1)
    return value.to_bytes((bits + padding) // 8, "big")


def huffman_string(text):
    encoded = huffman(text)
    return bridge.encode_integer(len(encoded), 7, 0x80) + encoded


def indexed_literal(name, value):
    """A literal field with incremental indexing and Huffman strings."""
    return b"\x40" + huffman_string(name) + huffman_string(value)


def headers(block, flags=bridge.END_HEADERS):
    return bridge.frame(bridge.HEADERS, flags, bridge.STREAM, block)


def grpc_status(code, flags=bridge.END_HEADERS | bridge.END_STREAM):
    return headers(bridge.encode_literal("grpc-status", str(code)), flags)


OK_HEADERS = headers(
    b"\x88" + bridge.encode_integer(31, 4) + bridge.encode_string("application/grpc")
)
SERVER_SETTINGS = bridge.frame(bridge.SETTINGS, 0, 0, struct.pack(">HI", 3, 100))
CAPABILITIES = bridge.frame(
    bridge.DATA, 0, bridge.STREAM, b"\x00" + struct.pack(">I", 2) + b"\x0a\x00"
)


class ScriptedServer:
    """Reads the client's request, then sends RESPONSE and records what came back."""

    def __init__(self, response):
        self.client, self.server = socket.socketpair()
        self.client.settimeout(5)
        self.server.settimeout(5)
        self.response = response
        self.request = b""
        self.replies = []
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def run(self):
        with self.server:
            expected = len(bridge.get_capabilities_request(AUTHORITY))
            while len(self.request) < expected:
                self.request += self.server.recv(expected - len(self.request))
            self.server.sendall(self.response)
            self.server.shutdown(socket.SHUT_WR)
            while True:
                try:
                    self.replies.append(bridge.read_frame(self.server))
                except (bridge.ProtocolError, OSError):
                    return

    def call(self):
        try:
            return bridge.call(self.client, AUTHORITY)
        finally:
            self.client.close()
            self.thread.join(5)


def run(response):
    return ScriptedServer(response).call()


class HpackTests(unittest.TestCase):
    def test_huffman_decodes_rfc_example(self):
        self.assertEqual(
            bridge.huffman_decode(bytes.fromhex("f1e3c2e5f23a6ba0ab90f4ff")),
            b"www.example.com",
        )

    def test_huffman_rejects_bad_padding(self):
        with self.assertRaises(bridge.ProtocolError):
            bridge.huffman_decode(bytes.fromhex("f1e3c2e5f23a6ba0ab90f4fe"))

    def test_decoder_follows_rfc_response_examples(self):
        # RFC 7541 C.6.1 and C.6.2: Huffman strings and the dynamic table.
        decoder = bridge.HpackDecoder(256)
        first = decoder.decode(
            bytes.fromhex(
                "488264025885aec3771a4b6196d07abe941054d444a8200595040b8166e082a62d1bff"
                "6e919d29ad171863c78f0b97c8e9ae82ae43d3"
            )
        )
        self.assertEqual(
            first,
            [
                (":status", "302"),
                ("cache-control", "private"),
                ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                ("location", "https://www.example.com"),
            ],
        )
        second = decoder.decode(bytes.fromhex("4883640effc1c0bf"))
        self.assertEqual(second[0], (":status", "307"))
        self.assertEqual(second[1:], first[1:])

    def test_integer_round_trips_past_the_prefix(self):
        decoder = bridge.HpackDecoder()
        for value in [0, 14, 15, 16, 127, 1337, 1 << 20]:
            self.assertEqual(
                decoder.integer(bridge.encode_integer(value, 4), 0, 4),
                (value, len(bridge.encode_integer(value, 4))),
            )

    def test_request_is_a_unary_get_capabilities_call(self):
        request = bridge.get_capabilities_request(AUTHORITY)
        self.assertTrue(request.startswith(bridge.PREFACE))
        client, server = socket.socketpair()
        with client, server:
            client.sendall(request[len(bridge.PREFACE) :])
            client.shutdown(socket.SHUT_WR)
            frames = []
            while True:
                try:
                    frames.append(bridge.read_frame(server))
                except bridge.ProtocolError:
                    break
        kinds = [(kind, flags, stream) for kind, flags, stream, _ in frames]
        self.assertEqual(
            kinds,
            [
                (bridge.SETTINGS, 0, 0),
                (bridge.HEADERS, bridge.END_HEADERS, 1),
                (bridge.DATA, bridge.END_STREAM, 1),
            ],
        )
        fields = bridge.HpackDecoder().decode(frames[1][3])
        self.assertEqual(
            fields,
            [
                (":method", "POST"),
                (":scheme", "https"),
                (
                    ":path",
                    "/build.bazel.remote.execution.v2.Capabilities/GetCapabilities",
                ),
                (":authority", AUTHORITY),
                ("content-type", "application/grpc"),
                ("te", "trailers"),
            ],
        )
        self.assertEqual(frames[2][3], b"\x00\x00\x00\x00\x00")


class CallTests(unittest.TestCase):
    def test_success_with_trailers(self):
        fields = run(SERVER_SETTINGS + OK_HEADERS + CAPABILITIES + grpc_status(0))
        self.assertIsNone(bridge.verdict(fields))

    def test_acknowledges_settings_and_pings(self):
        ping = bridge.frame(bridge.PING, 0, 0, b"12345678")
        server = ScriptedServer(
            SERVER_SETTINGS + ping + OK_HEADERS + CAPABILITIES + grpc_status(0)
        )
        server.call()
        replies = [(kind, flags, payload) for kind, flags, _, payload in server.replies]
        self.assertIn((bridge.SETTINGS, bridge.ACK, b""), replies)
        self.assertIn((bridge.PING, bridge.ACK, b"12345678"), replies)

    def test_success_with_huffman_dynamic_table_and_continuation(self):
        block = b"\x88" + indexed_literal("content-type", "application/grpc") + b"\xbe"
        padded = bytes([3]) + block[:4] + b"\x00\x00\x00"
        response = (
            headers(padded, bridge.PADDED)
            + bridge.frame(
                bridge.CONTINUATION, bridge.END_HEADERS, bridge.STREAM, block[4:]
            )
            + bridge.frame(WINDOW_UPDATE, 0, 0, struct.pack(">I", 1024))
            + CAPABILITIES
            + headers(
                indexed_literal("grpc-status", "0")
                + indexed_literal("grpc-message", ""),
                bridge.END_HEADERS | bridge.END_STREAM,
            )
        )
        fields = run(response)
        self.assertEqual(fields.count(("content-type", "application/grpc")), 2)
        self.assertIsNone(bridge.verdict(fields))

    def test_gate_403_fails(self):
        block = (
            b"\x48"
            + bridge.encode_string("403")
            + bridge.encode_literal("content-type", "text/html")
        )
        body = bridge.frame(
            bridge.DATA, bridge.END_STREAM, bridge.STREAM, b"<html>403 Forbidden</html>"
        )
        fields = run(SERVER_SETTINGS + headers(block) + body)
        reason = bridge.verdict(fields)
        self.assertIn("HTTP 403", reason)
        self.assertIn("writer capability", reason)

    def test_grpc_error_in_trailers_fails(self):
        trailers = bridge.encode_literal("grpc-status", "16") + bridge.encode_literal(
            "grpc-message", "unauthenticated"
        )
        fields = run(
            OK_HEADERS
            + CAPABILITIES
            + headers(trailers, bridge.END_HEADERS | bridge.END_STREAM)
        )
        self.assertEqual(
            bridge.verdict(fields), "the cache answered grpc-status 16 unauthenticated"
        )

    def test_trailers_only_error_fails(self):
        block = b"\x88" + bridge.encode_literal("grpc-status", "7")
        fields = run(headers(block, bridge.END_HEADERS | bridge.END_STREAM))
        self.assertEqual(bridge.verdict(fields), "the cache answered grpc-status 7")

    def test_missing_grpc_status_fails(self):
        fields = run(
            OK_HEADERS
            + bridge.frame(bridge.DATA, bridge.END_STREAM, bridge.STREAM, b"")
        )
        self.assertEqual(
            bridge.verdict(fields), "the cache answered without a grpc-status"
        )

    def test_reset_stream_fails(self):
        with self.assertRaisesRegex(
            bridge.ProtocolError, "reset the call with error code 7"
        ):
            run(bridge.frame(bridge.RST_STREAM, 0, bridge.STREAM, struct.pack(">I", 7)))

    def test_goaway_before_the_call_fails(self):
        with self.assertRaisesRegex(bridge.ProtocolError, "GOAWAY with error code 11"):
            run(bridge.frame(bridge.GOAWAY, 0, 0, struct.pack(">II", 0, 11)))

    def test_closed_connection_fails(self):
        with self.assertRaisesRegex(bridge.ProtocolError, "connection closed"):
            run(OK_HEADERS + CAPABILITIES)


class VerdictTests(unittest.TestCase):
    def test_success(self):
        self.assertIsNone(bridge.verdict([(":status", "200"), ("grpc-status", "0")]))

    def test_last_grpc_status_wins(self):
        fields = [(":status", "200"), ("grpc-status", "0"), ("grpc-status", "14")]
        self.assertEqual(bridge.verdict(fields), "the cache answered grpc-status 14")

    def test_non_200_fails_even_with_grpc_status_zero(self):
        self.assertEqual(
            bridge.verdict([(":status", "502"), ("grpc-status", "0")]),
            "the cache answered HTTP 502",
        )


class CommandLineTests(unittest.TestCase):
    def test_probe_fails_without_a_bridge(self):
        result = subprocess.run(
            [
                sys.executable,
                SCRIPT,
                "probe",
                "/nonexistent/bridge.sock",
                "cache.example.ts.net",
                "9443",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "GetCapabilities on cache.example.ts.net:9443 through the bridge failed",
            result.stderr,
        )

    def test_usage_on_wrong_arguments(self):
        result = subprocess.run(
            [sys.executable, SCRIPT, "probe", "only-a-socket"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Usage:", result.stderr)


if __name__ == "__main__":
    unittest.main()
