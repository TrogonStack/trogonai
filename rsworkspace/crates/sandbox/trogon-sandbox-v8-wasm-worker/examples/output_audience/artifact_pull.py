"""Cross-host, ID-only handoff followed by an authenticated artifact download."""
import argparse
import asyncio
from enum import Enum
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import platform
import secrets
import sqlite3
import subprocess
from threading import Event
from uuid import UUID

import nats

from cross_host import BINARY, REMOTE_PYTHON, add_remote_args, broker_port, remote_command, remote_env, reverse_ports, serving

# A deliberately small chunk makes the boundary observable in the ten-byte Wasm fixture.
CHUNK = 4
RECIPIENT = "crates/sandbox/trogon-sandbox-v8-wasm-worker/examples/output_audience/artifact_recipient.py"


class Trial(Enum):
    BEFORE_FETCH = "before-fetch"
    DURING_DOWNLOAD = "during-download"
    STILL_PUBLIC = "still-public"


def gateway(database, credentials, pause_public, resume):
    class Handler(BaseHTTPRequestHandler):
        def headers_for(self, status, length):
            self.send_response(status)
            self.send_header("Content-Length", str(length))
            self.send_header("Cache-Control", "no-store")
            if status == 401:
                self.send_header("WWW-Authenticate", "Bearer")
            self.end_headers()

        def do_GET(self):
            prefix = "/artifacts/"
            if not self.path.startswith(prefix):
                return self.headers_for(404, 0)
            artifact = self.path[len(prefix):]
            supplied = self.headers.get("Authorization", "").encode()
            recipient = next((name for name, token in credentials.items()
                              if secrets.compare_digest(supplied, f"Bearer {token}".encode())), None)
            if recipient is None:
                return self.headers_for(401, 0)

            self.connection.settimeout(5)
            offset = 0
            while True:
                # Serialize the current policy check and this bounded socket write with revocation.
                # Release the SQLite lock before waiting at the test barrier or starting a new chunk.
                with sqlite3.connect(database) as db:
                    db.execute("BEGIN IMMEDIATE")
                    row = db.execute("SELECT audience,stdout,digest FROM artifacts WHERE id=?", (artifact,)).fetchone()
                    if row is None or row[0] not in ("Public", recipient):
                        if offset == 0:
                            self.headers_for(404 if row is None else 403, 0)
                        return  # Closing a started response leaves an observable Content-Length mismatch.
                    body = row[1].encode()
                    if hashlib.sha256(body).digest() != row[2]:
                        if offset == 0:
                            self.headers_for(500, 0)
                        return
                    if offset == 0:
                        self.headers_for(200, len(body))
                    chunk = body[offset:offset + CHUNK]
                    self.wfile.write(chunk)
                    self.wfile.flush()
                    offset += len(chunk)
                if offset == len(body):
                    return
                if pause_public and recipient == "Public" and offset == CHUNK:
                    if not resume.wait(20):
                        return

        def log_message(self, fmt, *args):
            pass

    return ThreadingHTTPServer(("127.0.0.1", 0), Handler)


def revoke(database, artifact):
    with sqlite3.connect(database) as db:
        changed = db.execute("UPDATE artifacts SET audience='Finance' WHERE id=? AND audience='Public'", (artifact,))
        assert changed.rowcount == 1


async def recipient_fetch(args, client, ports, artifact, credential, *, on_handoff=None, on_prefix=None):
    process = await asyncio.create_subprocess_exec(
        *remote_command(args, REMOTE_PYTHON, RECIPIENT), env=remote_env(args), stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE)

    async def event(expected):
        line = await asyncio.wait_for(process.stdout.readline(), timeout=60)
        if not line:
            raise RuntimeError(f"recipient exited before {expected}")
        message = json.loads(line)
        assert message["event"] == expected, message
        return message

    try:
        subject = "audience.handoff." + secrets.token_hex(12)
        config = dict(nats_port=ports[0], gateway_port=ports[1], subject=subject, credential=credential,
                      measure_prefix=CHUNK if on_prefix else 0)
        process.stdin.write(json.dumps(config).encode() + b"\n")
        await process.stdin.drain()
        host = (await event("subscribed"))["host"]
        assert host != platform.node()
        await client.publish(subject, artifact.encode())
        await client.flush()
        assert (await event("handoff"))["artifact_id"] == artifact
        if on_handoff:
            on_handoff()
        process.stdin.write(b"fetch\n")
        await process.stdin.drain()
        if on_prefix:
            assert (await event("prefix"))["received"] == CHUNK
            on_prefix()
        result = await event("result")
        assert await asyncio.wait_for(process.wait(), timeout=30) == 0
        return dict(host=host, **result)
    finally:
        process.stdin.close()
        if process.returncode is None:
            process.terminate()
            await process.wait()


async def trial(args, case, directory, local_port, remote_nats):
    database = directory / "producer.sqlite"
    output = subprocess.check_output([BINARY, "produce", args.guest, database], text=True, timeout=60)
    artifact = str(UUID(output.strip()))
    with sqlite3.connect(database) as db:
        audience, text, digest = db.execute("SELECT audience,stdout,digest FROM artifacts WHERE id=?", (artifact,)).fetchone()
    body = text.encode()
    assert audience == "Public" and body == b"Total: 42\n" and hashlib.sha256(body).digest() == digest
    midway = case != Trial.BEFORE_FETCH
    tokens = {name: secrets.token_urlsafe(32) for name in ("Public", "Finance")}
    resume = Event()
    http = gateway(database, tokens, midway, resume)
    nc = await nats.connect(f"nats://127.0.0.1:{local_port}")
    chronology = []

    def narrow():
        revoke(database, artifact)
        chronology.append("Finance-only policy committed")
        resume.set()

    try:
        with serving(http), reverse_ports(args.host, [http.server_port]) as (remote_http,):
            ports = (remote_nats, remote_http)
            async def fetch(token, **kwargs):
                return await recipient_fetch(args, nc, ports, artifact, token, **kwargs)

            anonymous = await fetch(None)
            if midway:
                def received_prefix():
                    chronology.append(f"Public recipient read {CHUNK} bytes")
                    if case == Trial.DURING_DOWNLOAD:
                        narrow()
                    else:
                        chronology.append("Audience remains Public")
                        resume.set()
                public = await fetch(tokens["Public"], on_prefix=received_prefix)
            else:
                def received_id():
                    chronology.append("Public recipient acknowledged ID before fetch")
                    narrow()
                public = await fetch(tokens["Public"], on_handoff=received_id)
            chronology.append("Public fetch finished")
            finance = await fetch(tokens["Finance"])
    finally:
        resume.set()
        await nc.close()
    public_expectation = {Trial.BEFORE_FETCH: (403, b"", True), Trial.DURING_DOWNLOAD: (200, body[:CHUNK], False),
                          Trial.STILL_PUBLIC: (200, body, True)}[case]
    for observed, status, expected, complete in [
        (anonymous, 401, b"", True), (public, *public_expectation), (finance, 200, body, True)]:
        assert observed["status"] == status and observed["complete"] == complete, observed
        assert observed["received"] == len(expected) and observed["sha256"] == hashlib.sha256(expected).hexdigest(), observed
    evidence = dict(producer=platform.node(), artifact=artifact, report_bytes=len(body), chunk_bytes=CHUNK,
                    chronology=chronology, id_only=anonymous, public_recipient=public, finance_recipient=finance)
    (directory / "run.json").write_text(json.dumps(evidence, indent=2) + "\n")
    print(f"{directory.name}: public received {public['received']}/{len(body)} bytes; Finance received {finance['received']}.",
          flush=True)


def main():
    if not __debug__:
        raise RuntimeError("Run without -O to execute the experiment assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    add_remote_args(parser)
    args = parser.parse_args()
    directory = args.output.resolve()
    directory.mkdir(mode=0o700)
    with broker_port(args.nats_server, directory) as port, reverse_ports(args.host, [port]) as (remote_nats,):
        for case in Trial:
            output = directory / case.value
            output.mkdir()
            asyncio.run(trial(args, case, output, port, remote_nats))


if __name__ == "__main__":
    main()
