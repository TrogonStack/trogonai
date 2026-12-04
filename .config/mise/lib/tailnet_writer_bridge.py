"""The unix socket Bazel writes to the sunny-go cache through.

Usage:
  tailnet_writer_bridge.py serve LISTEN_SOCK TAILSCALE TAILSCALED_SOCK HOST PORT
  tailnet_writer_bridge.py probe LISTEN_SOCK HOST

Slot users have no root, so the job's tailscaled runs in userspace and gives
Bazel no interface to dial the cache box on. Bazel's --remote_proxy takes a
unix socket and speaks TLS through it to the --remote_cache authority, so
`serve` listens there and hands each connection to its own `tailscale nc` as
stdin and stdout. No bytes pass through Python.

`probe` completes a TLS handshake through the bridge and requires HTTP/2, which
gRPC needs, so a broken path is found before Bazel is pointed at it.
"""

import contextlib
import os
import socket
import ssl
import subprocess
import sys


def serve(listen, tailscale, tailscaled_sock, host, port):
    with contextlib.suppress(FileNotFoundError):
        os.unlink(listen)
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    previous = os.umask(0o077)
    try:
        server.bind(listen)
    finally:
        os.umask(previous)
    server.listen(64)
    command = [tailscale, f"--socket={tailscaled_sock}", "nc", host, port]
    children = []
    while True:
        conn, _ = server.accept()
        with conn:
            children.append(subprocess.Popen(command, stdin=conn, stdout=conn))
        children = [child for child in children if child.poll() is None]


def probe(listen, host):
    context = ssl.create_default_context()
    context.set_alpn_protocols(["h2"])
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as raw:
            raw.settimeout(30)
            raw.connect(listen)
            with context.wrap_socket(raw, server_hostname=host) as tls:
                protocol = tls.selected_alpn_protocol()
    except OSError as error:
        sys.exit(f"TLS to {host} through the bridge failed: {error}")
    if protocol != "h2":
        sys.exit(f"{host} negotiated {protocol!r} instead of h2, which gRPC needs")
    print(f"TLS to {host} through the bridge negotiated h2.")


def main(argv):
    if len(argv) == 7 and argv[1] == "serve":
        serve(*argv[2:])
    elif len(argv) == 4 and argv[1] == "probe":
        probe(*argv[2:])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
