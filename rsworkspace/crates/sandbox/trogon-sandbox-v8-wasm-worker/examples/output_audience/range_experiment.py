"""Run the example's schema-backed range service and its cross-host acceptance checks."""
import argparse
import asyncio
from contextlib import closing, contextmanager
import json
from pathlib import Path
import platform
import secrets
import sqlite3
import subprocess
import tempfile
from uuid import uuid4

import nats
from google.protobuf.json_format import ParseError

from cross_host import BINARY, REMOTE_PYTHON, add_remote_args, broker_port, remote_command, remote_env, reverse_ports
from range_control import receive, send
from range_wire import Contract, METHODS, encode, sha, subject, wire

CHUNK, CAP = 4, 8
TENANTS = {"reader": "acme", "finance": "acme", "visitor": "other"}
RECIPIENT = "crates/sandbox/trogon-sandbox-v8-wasm-worker/examples/output_audience/range_recipient.py"
REVOCATIONS = "CREATE TABLE revocations (operation TEXT PRIMARY KEY, artifact TEXT NOT NULL, receipt TEXT NOT NULL)"


def add_range_args(parser):
    add_remote_args(parser)
    parser.add_argument("--descriptor", default="target/range-contract.bin")


def new_passwords():
    return {name: secrets.token_urlsafe(32) for name in [*TENANTS, "service"]}


def recipient_config(store, caller, port, password, **extra):
    return dict(caller=caller, tenant=TENANTS[caller], password=password, port=port, session=store.session,
                artifact=store.artifact, descriptor="target/range-contract.bin", **extra)


def recipient_command(args):
    return remote_command(args, REMOTE_PYTHON, RECIPIENT)


@contextmanager
def broker(args, passwords):
    # The broker binds credentials to caller-specific subjects and isolated reply inboxes.
    users = []
    for caller, tenant in TENANTS.items():
        users.append(dict(user=caller, password=passwords[caller], permissions=dict(
            publish=[subject(tenant, caller, method) for method in METHODS], subscribe=[f"_INBOX.{tenant}.{caller}.>"])))
    users.append(dict(user="service", password=passwords["service"], permissions=dict(
        subscribe=["*.session.v1.caller.agent.*.*"], publish=[], allow_responses=True)))
    with tempfile.TemporaryDirectory() as temp:
        config = Path(temp) / "broker.conf"
        config.write_text(json.dumps(dict(authorization=dict(users=users, timeout=15))))
        with broker_port(args.nats_server, args.output, ["-c", str(config)]) as port:
            yield port


class RequestError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


class RangeStore:
    def __init__(self, args, schema, recording=None):
        self.schema = schema
        # All policy writes in this single-process fixture share this lock with reply publication.
        self.release_lock = asyncio.Lock()
        self.database = args.output / "producer.sqlite"
        self.artifact = (recording["artifact"] if recording else
                         subprocess.check_output([BINARY, "produce", args.guest, self.database], text=True).strip())
        self.session = recording["session"] if recording else str(uuid4())
        with sqlite3.connect(self.database) as db:
            text, digest = db.execute("SELECT stdout,digest FROM artifacts WHERE id=?", (self.artifact,)).fetchone()
        self.body = text.encode()
        assert sha(self.body) == digest
        # The recording precedes serving. The responder never supplies this trust anchor to the reader.
        self.anchor = dict(artifact=self.artifact, session=self.session, size=len(self.body), chunk=CHUNK,
                           root=sha(b"".join(self.digests())).hex())
        self.recording = args.output / "recording.json"
        if recording is None:
            self.recording.write_text(json.dumps(self.anchor, indent=2) + "\n")
        elif recording != self.anchor:
            raise ValueError("producer recording disagrees with stored artifact")

    def digests(self, body=None):
        body = self.body if body is None else body
        return [sha(body[o:o+CHUNK]) for o in range(0, len(body), CHUNK)]

    def answer(self, caller, tenant, method, request, db=None):
        if tenant != "acme" or request.session_id != self.session:
            raise RequestError("SESSION_NOT_FOUND", "Session not found")
        if request.artifact_id != self.artifact:
            raise RequestError("ARTIFACT_NOT_FOUND", "Artifact not found")
        if db is None:
            with closing(sqlite3.connect(self.database)) as connection:
                audience, = connection.execute("SELECT audience FROM artifacts WHERE id=?", (self.artifact,)).fetchone()
            body = self.body
        else:
            audience, content = db.execute("SELECT audience, stdout FROM artifacts WHERE id=?", (self.artifact,)).fetchone()
            body = content.encode()
        allowed = audience == "Public" or (caller == "finance" and audience == "Finance")
        if method == "GetChunkManifest":
            if not allowed:
                raise PermissionError("Manifest access denied")
            return self.schema.message("GetChunkManifestResponse", artifact_id=self.artifact, algorithm="sha256",
                                       chunk_size_bytes=CHUNK, size_bytes=len(body), chunk_digests=self.digests(body))
        result = self.schema.message("ReadArtifactRangeResponse", artifact_id=self.artifact,
                                     availability="ARTIFACT_AVAILABILITY_HIDDEN", content=b"", offset=0, size_bytes=0,
                                     verifiability="RANGE_VERIFIABILITY_UNSPECIFIED")
        result.observed_at.GetCurrentTime()
        if not allowed:
            return result
        start, length, size = request.offset, request.length, len(body)
        if length == 0 or start >= size:
            raise RequestError("RANGE_NOT_SATISFIABLE", "Invalid range")
        end = min(start + length, size)
        if request.verification not in (0, 1, 2):
            raise RequestError("INVALID_ARGUMENT", "Unknown verification requirement")
        if request.verification != 2:
            start = start // CHUNK * CHUNK
            end = min((end + CHUNK - 1) // CHUNK * CHUNK, size)
        if length > CAP or end - start > CAP:
            raise RequestError("RANGE_TOO_LARGE", f"Maximum served range is {CAP} bytes")
        result.availability = 1
        result.size_bytes, result.offset = size, start
        result.content = body[start:end]
        result.verifiability = 1 if start % CHUNK == 0 and (end == size or end % CHUNK == 0) else 3
        return result

    async def revoke(self):
        async with self.release_lock:
            with sqlite3.connect(self.database) as db:
                changed = db.execute("UPDATE artifacts SET audience='Finance' WHERE id=? AND audience='Public'", (self.artifact,))
                assert changed.rowcount == 1


async def serve(client, schema, store, pending_reads=None, *, release_guard=None, published=None, queue=""):
    async def handle(msg):
        tenant, _, _, _, _, caller, terminal = msg.subject.split(".")
        if TENANTS.get(caller) != tenant or not msg.reply.startswith(f"_INBOX.{tenant}.{caller}."):
            return
        rpc_id = None
        try:
            payload = json.loads(msg.data)
            if not isinstance(payload, dict):
                raise ValueError("invalid envelope")
            rpc_id = payload["id"]
            method = payload["method"]
            headers = msg.headers or {}
            if (type(rpc_id) not in (str, int) or payload["jsonrpc"] != "2.0" or METHODS.get(method) != terminal
                    or ("Jsonrpc-Id" in headers and json.loads(headers["Jsonrpc-Id"]) != rpc_id)
                    or "Jsonrpc-Error-Code" in headers or not isinstance(payload["params"], dict)):
                raise ValueError("invalid binding")
            request = schema.parse(method + "Request", payload["params"])
            if not request.session_id or not request.artifact_id:
                raise RequestError("INVALID_ARGUMENT", "Empty identifier")
            if pending_reads is not None and caller == "reader" and method == "ReadArtifactRange":
                prepared = store.answer(caller, tenant, method, request)
                if prepared.content:
                    # Test-only barrier, controlled locally. No provisional bytes go to NATS.
                    resume = asyncio.Event()
                    await pending_reads.put((request.offset, request.length, len(prepared.content), resume))
                    await asyncio.wait_for(resume.wait(), timeout=15)
            guard = store.release_lock if release_guard is None else release_guard(rpc_id)
            async with guard as db:
                result = store.answer(caller, tenant, method, request, db)
                await client.publish(msg.reply, encode(dict(jsonrpc="2.0", id=rpc_id, result=wire(result))),
                                     headers={"Jsonrpc-Id": json.dumps(rpc_id)})
                if published is not None:
                    await published(caller, rpc_id, result)
            return
        except PermissionError as error:
            reply = dict(error=dict(code=-32000, message=str(error)))
        except RequestError as error:
            detail = schema.message("ArtifactError", code=f"ARTIFACT_ERROR_CODE_{error.code}", message=str(error))
            reply = dict(error=dict(code=-32000, message=str(error), data=wire(detail)))
        except (ValueError, KeyError, TypeError, ParseError):
            reply = dict(error=dict(code=-32600, message="Invalid request"))
        headers = {"Jsonrpc-Id": json.dumps(rpc_id)}
        if "error" in reply:
            headers["Jsonrpc-Error-Code"] = str(reply["error"]["code"])
        await client.publish(msg.reply, encode(dict(jsonrpc="2.0", id=rpc_id, **reply)), headers=headers)
    subscription = await client.subscribe("*.session.v1.caller.agent.*.*", queue=queue, cb=handle)
    await client.flush()
    return subscription


async def run_reader(args, store, port, caller, password, pending_reads):
    proc = await asyncio.create_subprocess_exec(*recipient_command(args), env=remote_env(args),
                                                stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE)
    try:
        config = recipient_config(store, caller, port, password, unknown_session=str(uuid4()))
        if caller != "visitor":
            config["anchor"] = json.loads(store.recording.read_text())
        await send(proc, config)
        pauses = []
        if caller == "reader":
            for expected_offset, action in [(1, "keep_public"), (5, "revoke")]:
                offset, length, prepared_bytes, resume = await asyncio.wait_for(pending_reads.get(), timeout=90)
                try:
                    assert (offset, length, prepared_bytes) == (expected_offset, 1, CHUNK)
                    if action == "revoke":
                        await store.revoke()
                    pauses.append(dict(offset=offset, length=length, prepared_content_bytes=prepared_bytes,
                                       action_before_release=action))
                finally:
                    resume.set()
        elif caller == "finance":
            await receive(proc, "before_corruption", 90)
            # Keep the recorded anchor untouched while the store changes both bytes and manifest.
            store.body = store.body[:CHUNK] + bytes([store.body[CHUNK] ^ 1]) + store.body[CHUNK+1:]
            await send(proc, "changed")
        evidence = await receive(proc, "complete", 90)
        if caller == "reader":
            evidence["responder_pauses"] = pauses
        assert evidence["host"] != platform.node()
        assert await asyncio.wait_for(proc.wait(), timeout=30) == 0
        return evidence
    finally:
        proc.stdin.close()
        if proc.returncode is None:
            proc.terminate()
            await proc.wait()


async def run(args):
    args.output.mkdir(mode=0o700)
    schema = Contract(args.descriptor)
    store = RangeStore(args, schema)
    pending_reads = asyncio.Queue()
    passwords = new_passwords()
    with broker(args, passwords) as port, reverse_ports(args.host, [port]) as (remote_port,):
        client = await nats.connect(f"nats://127.0.0.1:{port}", user="service", password=passwords["service"])
        try:
            await serve(client, schema, store, pending_reads)
            evidence = {}
            # Check tenant isolation while the artifact itself is still public.
            for caller in ("visitor", "reader", "finance"):
                evidence[caller] = await run_reader(args, store, remote_port, caller, passwords[caller], pending_reads)
        finally:
            await client.close()
    (args.output/"run.json").write_text(json.dumps(evidence, indent=2) + "\n")
    print(json.dumps(evidence, indent=2))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to check assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    add_range_args(parser)
    asyncio.run(run(parser.parse_args()))
