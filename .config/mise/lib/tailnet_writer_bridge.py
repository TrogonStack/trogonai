"""A unix socket that carries Bazel's remote cache traffic over the tailnet.

Usage:
  tailnet_writer_bridge.py serve LISTEN_SOCK TAILSCALE TAILSCALED_SOCK HOST PORT
  tailnet_writer_bridge.py probe LISTEN_SOCK HOST PORT

`serve` listens on LISTEN_SOCK, the socket for Bazel's --remote_proxy, and
hands each connection to its own `tailscale nc` as stdin and stdout.

`probe` makes the first call Bazel makes, through the socket, and requires
HTTP 200 with grpc-status 0. It speaks the little of HTTP/2 and HPACK that one
unary call needs, because the runners' Python has no HTTP/2 library.
"""

import contextlib
import os
import signal
import socket
import ssl
import struct
import subprocess
import sys

PROBE_PATH = "/build.bazel.remote.execution.v2.Capabilities/GetCapabilities"
PREFACE = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"
STREAM = 1
MAX_FRAME = 1 << 20

DATA, HEADERS, RST_STREAM, SETTINGS, PING, GOAWAY, CONTINUATION = 0, 1, 3, 4, 6, 7, 9
END_STREAM, ACK, END_HEADERS, PADDED, PRIORITY = 0x1, 0x1, 0x4, 0x8, 0x20

STATIC_TABLE = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
]

# Code lengths of the HPACK Huffman code (RFC 7541 Appendix B) for symbols 0
# to 256, the last being EOS. The code is canonical, so the lengths fix it.
HUFFMAN_LENGTHS = bytes.fromhex(
    "0d171c1c1c1c1c1c1c181e1c1c1e1c1c1c1c1c1c1c1c1e1c1c1c1c1c1c1c1c1c060a0a0c0d06080b"
    "0a0a080b080606060505050606060606060607080f060c0a0d060707070707070707070707070707"
    "07070707070707070807080d130d0e060f0506050605060606050707060606050607060505060707"
    "0707070f0b0e0d1c1416141416161617161717171717181718181617181717171715161716171718"
    "16151416161717151716161815161717151516151716171714161616171616171a1a141316171619"
    "1a1a1a1b1b1a181913151a1b1b1a1b1815151a1a1c1b1b1b14181415161515171616191918181a17"
    "1a1b1a1a1b1b1b1b1b1c1b1b1b1b1b1a1e"
)
EOS = 256


def huffman_codes():
    order = sorted(
        range(len(HUFFMAN_LENGTHS)),
        key=lambda symbol: (HUFFMAN_LENGTHS[symbol], symbol),
    )
    codes = {}
    code = 0
    previous = HUFFMAN_LENGTHS[order[0]]
    for position, symbol in enumerate(order):
        if position:
            code = (code + 1) << (HUFFMAN_LENGTHS[symbol] - previous)
        previous = HUFFMAN_LENGTHS[symbol]
        codes[symbol] = code
    return codes


HUFFMAN_DECODE = {
    (HUFFMAN_LENGTHS[symbol], code): symbol for symbol, code in huffman_codes().items()
}


class ProtocolError(Exception):
    pass


def huffman_decode(data):
    out = bytearray()
    code = 0
    bits = 0
    for byte in data:
        for shift in range(7, -1, -1):
            code = (code << 1) | ((byte >> shift) & 1)
            bits += 1
            symbol = HUFFMAN_DECODE.get((bits, code))
            if symbol == EOS:
                raise ProtocolError("Huffman string contains EOS")
            if symbol is not None:
                out.append(symbol)
                code = 0
                bits = 0
    if bits > 7 or code != (1 << bits) - 1:
        raise ProtocolError("Huffman string has invalid padding")
    return bytes(out)


def encode_integer(value, prefix_bits, first=0):
    limit = (1 << prefix_bits) - 1
    if value < limit:
        return bytes([first | value])
    out = bytearray([first | limit])
    value -= limit
    while value >= 128:
        out.append((value & 0x7F) | 0x80)
        value >>= 7
    out.append(value)
    return bytes(out)


def encode_string(text):
    raw = text.encode()
    return encode_integer(len(raw), 7) + raw


def encode_literal(name, value):
    """A literal field without indexing and with a literal name."""
    return b"\x00" + encode_string(name) + encode_string(value)


class HpackDecoder:
    def __init__(self, max_size=4096):
        self.dynamic = []
        self.size = 0
        self.max_size = max_size
        self.limit = max_size

    def decode(self, block):
        fields = []
        position = 0
        while position < len(block):
            byte = block[position]
            if byte & 0x80:
                index, position = self.integer(block, position, 7)
                fields.append(self.entry(index))
            elif byte & 0x40:
                field, position = self.literal(block, position, 6)
                self.add(*field)
                fields.append(field)
            elif byte & 0x20:
                size, position = self.integer(block, position, 5)
                if size > self.limit:
                    raise ProtocolError(f"HPACK table size {size} exceeds {self.limit}")
                self.max_size = size
                self.evict()
            else:
                field, position = self.literal(block, position, 4)
                fields.append(field)
        return fields

    def integer(self, block, position, prefix_bits):
        limit = (1 << prefix_bits) - 1
        value = block[position] & limit
        position += 1
        if value < limit:
            return value, position
        shift = 0
        while True:
            if position >= len(block):
                raise ProtocolError("truncated HPACK integer")
            byte = block[position]
            position += 1
            value += (byte & 0x7F) << shift
            shift += 7
            if not byte & 0x80:
                return value, position

    def string(self, block, position):
        if position >= len(block):
            raise ProtocolError("truncated HPACK string")
        huffman = block[position] & 0x80
        length, position = self.integer(block, position, 7)
        if position + length > len(block):
            raise ProtocolError("truncated HPACK string")
        raw = block[position : position + length]
        if huffman:
            raw = huffman_decode(raw)
        return raw.decode("latin-1"), position + length

    def literal(self, block, position, prefix_bits):
        index, position = self.integer(block, position, prefix_bits)
        if index:
            name = self.entry(index)[0]
        else:
            name, position = self.string(block, position)
        value, position = self.string(block, position)
        return (name, value), position

    def entry(self, index):
        if 1 <= index <= len(STATIC_TABLE):
            return STATIC_TABLE[index - 1]
        offset = index - len(STATIC_TABLE) - 1
        if 0 <= offset < len(self.dynamic):
            return self.dynamic[offset]
        raise ProtocolError(f"HPACK index {index} is out of range")

    def add(self, name, value):
        self.dynamic.insert(0, (name, value))
        self.size += len(name) + len(value) + 32
        self.evict()

    def evict(self):
        while self.size > self.max_size:
            name, value = self.dynamic.pop()
            self.size -= len(name) + len(value) + 32


def frame(kind, flags, stream, payload=b""):
    return (
        struct.pack(">I", len(payload))[1:]
        + bytes([kind, flags])
        + struct.pack(">I", stream)
        + payload
    )


def probe_request(authority):
    """The client preface and a unary call with an empty request."""
    block = b"".join(
        [
            b"\x83",  # :method POST
            b"\x87",  # :scheme https
            encode_integer(4, 4) + encode_string(PROBE_PATH),  # :path
            encode_integer(1, 4) + encode_string(authority),  # :authority
            encode_integer(31, 4) + encode_string("application/grpc"),  # content-type
            encode_literal("te", "trailers"),
        ]
    )
    # SETTINGS_ENABLE_PUSH = 0.
    settings = struct.pack(">HI", 2, 0)
    # An uncompressed gRPC message of length 0 is the empty request.
    message = b"\x00" + struct.pack(">I", 0)
    return b"".join(
        [
            PREFACE,
            frame(SETTINGS, 0, 0, settings),
            frame(HEADERS, END_HEADERS, STREAM, block),
            frame(DATA, END_STREAM, STREAM, message),
        ]
    )


def receive_exactly(conn, size):
    chunks = []
    while size:
        chunk = conn.recv(size)
        if not chunk:
            raise ProtocolError("the connection closed before the call finished")
        chunks.append(chunk)
        size -= len(chunk)
    return b"".join(chunks)


def read_frame(conn):
    header = receive_exactly(conn, 9)
    length = int.from_bytes(header[:3], "big")
    kind, flags = header[3], header[4]
    stream = int.from_bytes(header[5:9], "big") & 0x7FFFFFFF
    if length > MAX_FRAME:
        raise ProtocolError(f"frame of {length} bytes is too large")
    return kind, flags, stream, receive_exactly(conn, length)


def strip_padding(flags, payload):
    if flags & PADDED:
        if not payload or payload[0] >= len(payload):
            raise ProtocolError("invalid frame padding")
        payload = payload[1 : len(payload) - payload[0]]
    return payload


def call(conn, authority):
    """Run the probe call over CONN and return the response's header fields.

    The fields of every header block on the stream, including the trailers,
    come back in order. The server's SETTINGS and PINGs are acknowledged.
    """
    conn.sendall(probe_request(authority))
    decoder = HpackDecoder()
    fields = []
    block = None
    block_ends_stream = False
    while True:
        kind, flags, stream, payload = read_frame(conn)
        if kind == SETTINGS and stream == 0 and not flags & ACK:
            conn.sendall(frame(SETTINGS, ACK, 0))
        elif kind == PING and stream == 0 and not flags & ACK:
            conn.sendall(frame(PING, ACK, 0, payload))
        elif kind == GOAWAY and stream == 0:
            last_stream, error = struct.unpack(">II", payload[:8])
            if (last_stream & 0x7FFFFFFF) < STREAM or error:
                raise ProtocolError(f"the server sent GOAWAY with error code {error}")
        elif stream != STREAM:
            continue
        elif kind == RST_STREAM:
            (error,) = struct.unpack(">I", payload[:4])
            raise ProtocolError(f"the server reset the call with error code {error}")
        elif kind == HEADERS:
            payload = strip_padding(flags, payload)
            if flags & PRIORITY:
                payload = payload[5:]
            block = bytearray(payload)
            block_ends_stream = bool(flags & END_STREAM)
        elif kind == CONTINUATION:
            if block is None:
                raise ProtocolError("CONTINUATION without HEADERS")
            block += payload
        elif kind == DATA:
            if flags & END_STREAM:
                return fields
            continue
        else:
            continue
        if (
            block is not None
            and kind in (HEADERS, CONTINUATION)
            and flags & END_HEADERS
        ):
            fields.extend(decoder.decode(bytes(block)))
            block = None
            if block_ends_stream:
                return fields


def verdict(fields):
    """None when FIELDS show a successful gRPC call, otherwise why it failed."""
    status = next((value for name, value in fields if name == ":status"), None)
    grpc_status = next(
        (value for name, value in reversed(fields) if name == "grpc-status"), None
    )
    grpc_message = next(
        (value for name, value in reversed(fields) if name == "grpc-message"), ""
    )
    if status != "200":
        reason = f"the cache answered HTTP {status}"
        if status == "403":
            reason += ", the cache refused the connection"
        return reason
    if grpc_status is None:
        return "the cache answered without a grpc-status"
    if grpc_status != "0":
        return f"the cache answered grpc-status {grpc_status} {grpc_message}".rstrip()
    return None


def serve(listen, tailscale, tailscaled_sock, host, port):
    with contextlib.suppress(FileNotFoundError):
        os.unlink(listen)
    # The cleanup step stops the bridge with SIGTERM; exiting through SystemExit runs the finally
    # below, so the socket file goes away with the bridge.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    command = [tailscale, f"--socket={tailscaled_sock}", "nc", host, port]
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as server:
        try:
            previous = os.umask(0o077)
            try:
                server.bind(listen)
            finally:
                os.umask(previous)
            server.listen(64)
            children = []
            while True:
                conn, _ = server.accept()
                with conn:
                    children.append(subprocess.Popen(command, stdin=conn, stdout=conn))
                # poll() reaps a finished child, so none is left as a zombie.
                children = [child for child in children if child.poll() is None]
        finally:
            with contextlib.suppress(FileNotFoundError):
                os.unlink(listen)


def probe(listen, host, port):
    context = ssl.create_default_context()
    context.set_alpn_protocols(["h2"])
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as raw:
            raw.settimeout(30)
            raw.connect(listen)
            with context.wrap_socket(raw, server_hostname=host) as tls:
                protocol = tls.selected_alpn_protocol()
                if protocol != "h2":
                    sys.exit(
                        f"{host} negotiated {protocol!r} instead of h2, which gRPC needs"
                    )
                fields = call(tls, f"{host}:{port}")
    except (OSError, ProtocolError) as error:
        sys.exit(f"Probe of {host}:{port} through the bridge failed: {error}")
    reason = verdict(fields)
    if reason:
        sys.exit(f"Probe of {host}:{port} through the bridge failed: {reason}")
    print(f"Probe of {host}:{port} through the bridge succeeded.")


def main(argv):
    if len(argv) == 7 and argv[1] == "serve":
        serve(*argv[2:])
    elif len(argv) == 5 and argv[1] == "probe":
        probe(*argv[2:])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
