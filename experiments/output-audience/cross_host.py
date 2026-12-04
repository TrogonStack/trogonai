"""Run the synthetic output-audience experiment with an SSH-connected receiver."""
import argparse
import asyncio
from contextlib import contextmanager
from enum import Enum
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import socket
import sqlite3
import subprocess
import tempfile
from threading import Thread
import time
from urllib.parse import urlparse
from uuid import uuid4

import nats
from nats.js.api import AckPolicy, ConsumerConfig

from inflight import InFlightPost

SUBJECT = "audience.artifact"
BINARY = "target/debug/examples/output_audience"
REMOTE_PYTHON = "target/output-audience-pull-venv/bin/python"


def add_remote_args(parser):
    parser.add_argument("--runner", required=True,
                        help="runs `RUNNER run [--no-sync] --subdir rsworkspace -- CMD` on $OMARCHY_HOST")
    parser.add_argument("--host", required=True, help="SSH destination of the second host")
    parser.add_argument("--nats-server", default="nats-server")
    parser.add_argument("--guest", default="target/audience-guest.wasm")
    parser.add_argument("--output", type=Path, required=True, help="new evidence directory")


def remote_command(args, *cmd):
    return [args.runner, "run", "--no-sync", "--subdir", "rsworkspace", "--", *cmd]


def remote_env(args):
    return dict(os.environ, OMARCHY_HOST=args.host)


class Scenario(str, Enum):
    RETRY = "retry"
    REVOKE_SAVED = "revoke-saved"
    REVOKE_UNSAVED = "revoke-unsaved"
    REVOKE_UNAVAILABLE = "revoke-unavailable"
    RACE_REVOKE_FIRST = "race-revoke-first"
    RACE_WRITE_FIRST = "race-write-first"
    RACE_RECEIVER_ONLY = "race-receiver-only"


def artifact_server(artifacts, receipts, scenario, race=None):
    with sqlite3.connect(receipts) as db:
        db.executescript("""
            CREATE TABLE requests (destination TEXT, key TEXT, body BLOB);
            CREATE TABLE saved (key TEXT PRIMARY KEY, destination TEXT, body BLOB);
            CREATE TABLE finished_without_write (key TEXT PRIMARY KEY);
            CREATE TABLE lookups (key TEXT, body BLOB, status INTEGER);
        """)

    class Handler(BaseHTTPRequestHandler):
        def send_json(self, value):
            data = json.dumps(value).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def receipt(self):
            key = self.headers.get("Idempotency-Key")
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            with sqlite3.connect(receipts) as db:
                if scenario == Scenario.REVOKE_UNAVAILABLE:
                    status = 503
                elif db.execute("SELECT 1 FROM saved WHERE key=?", (key,)).fetchone():
                    status, state = 200, "saved"
                elif db.execute("SELECT 1 FROM finished_without_write WHERE key=?", (key,)).fetchone():
                    status, state = 200, "not_saved"
                else:
                    status = 404
                db.execute("INSERT INTO lookups VALUES (?,?,?)", (key, body, status))
            if status == 200:
                self.send_json(dict(key=key, state=state))
            else:
                self.send_error(status)

        def do_GET(self):
            if self.path == "/receipts":
                return self.receipt()
            prefix = "/artifacts/"
            if not self.path.startswith(prefix):
                return self.send_error(404)
            with sqlite3.connect(artifacts) as db:
                row = db.execute("SELECT stdout,digest,audience FROM artifacts WHERE id=?",
                                 (self.path[len(prefix):],)).fetchone()
            if row is None:
                return self.send_error(404)
            self.send_json(dict(stdout=row[0], digest=list(row[1]), audience=row[2]))

        def do_POST(self):
            destination = self.path.removeprefix("/")
            key = self.headers.get("Idempotency-Key")
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            if race is not None and destination == "page":
                race.handle(key, body)
                self.close_connection = True
                self.connection.shutdown(socket.SHUT_RDWR)
                return
            with sqlite3.connect(receipts) as db:
                db.execute("INSERT INTO requests VALUES (?,?,?)", (destination, key, body))
                existing = db.execute("SELECT destination,body FROM saved WHERE key=?", (key,)).fetchone()
                if destination not in ("ticket", "page") or not key:
                    status = 400
                elif destination == "page" and scenario == Scenario.REVOKE_UNSAVED:
                    # Explicit terminal evidence: the handler discarded the write before disconnecting.
                    db.execute("INSERT OR IGNORE INTO finished_without_write VALUES (?)", (key,))
                    status = None
                elif existing is None:
                    db.execute("INSERT INTO saved VALUES (?,?,?)", (key, destination, body))
                    status = 201
                else:
                    status = 200 if existing == (destination, body) else 409
            if destination == "page" and status in (201, None):
                self.close_connection = True
                self.connection.shutdown(socket.SHUT_RDWR)
                return
            self.send_response(status)
            self.end_headers()

        def log_message(self, fmt, *args):
            pass

    return ThreadingHTTPServer(("127.0.0.1", 0), Handler)


@contextmanager
def reverse_ports(host, ports):
    # Forward loopback listeners over SSH. Allocate both remote ports on the server.
    with tempfile.TemporaryDirectory(dir="/tmp") as directory:
        base = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-S", f"{directory}/ctl"]
        subprocess.run([*base, "-M", "-fNT", host], check=True, timeout=20)
        try:
            yield [int(subprocess.check_output(
                [*base, "-O", "forward", "-R", f"127.0.0.1:0:127.0.0.1:{port}", host],
                timeout=15)) for port in ports]
        finally:
            subprocess.run([*base, "-O", "exit", host], check=True, timeout=15)


@contextmanager
def serving(http):
    thread = Thread(target=http.serve_forever)
    thread.start()
    try:
        yield
    finally:
        http.shutdown()
        thread.join()
        http.server_close()


@contextmanager
def broker_port(nats_server, directory, extra_args=()):
    with broker_process(nats_server, directory, extra_args) as (port, _):
        yield port


@contextmanager
def broker_process(nats_server, directory, extra_args=()):
    """Start a loopback JetStream broker and yield its client port and process."""
    with tempfile.TemporaryDirectory() as scratch, (directory / "nats.log").open("wb") as log:
        broker = subprocess.Popen([nats_server, "-a", "127.0.0.1", "-p", "-1", "-js", "-sd", scratch,
                                   "--ports_file_dir", scratch, *extra_args], stdout=log, stderr=log)
        try:
            for _ in range(100):
                files = list(Path(scratch).glob("*.ports"))
                if files and files[0].stat().st_size and broker.poll() is None:
                    break
                time.sleep(0.05)
            else:
                raise RuntimeError(f"NATS did not start; see {log.name}")
            client_port = urlparse(json.loads(files[0].read_text())["nats"][0]).port
            yield client_port, broker
        finally:
            broker.terminate()
            broker.wait(timeout=10)


def destination_records(path):
    with sqlite3.connect(path) as db:
        return {table: db.execute(f"SELECT destination,key,body FROM {table} ORDER BY rowid").fetchall()
                for table in ("requests", "saved")}


JOURNAL_QUERY = """
import json, platform, sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    print(json.dumps(dict(host=platform.node(),
        deliveries=list(db.execute('SELECT id,attempt,pid FROM deliveries ORDER BY rowid')),
        outcomes=list(db.execute('SELECT id,destination,result FROM outcomes ORDER BY id,destination')))))
"""


async def drive(args, directory, broker_port, http_port, ids, race=None):
    nc = await nats.connect(f"nats://127.0.0.1:{broker_port}")
    try:
        js = nc.jetstream()
        await js.add_stream(name="AUDIENCE", subjects=[SUBJECT])
        await js.add_consumer("AUDIENCE", ConsumerConfig(durable_name="receiver", ack_policy=AckPolicy.EXPLICIT,
                                                        ack_wait=3, max_ack_pending=1))
        for artifact in ids:
            payload = artifact.encode()
            ack = await js.publish(SUBJECT, payload)
            assert (await js.get_msg("AUDIENCE", seq=ack.seq)).data == payload

        remote_journal = f"target/output-audience-{uuid4()}.sqlite"
        def remote(*cmd, **kwargs):
            return subprocess.run(remote_command(args, *cmd), env=remote_env(args), timeout=90, **kwargs)

        with reverse_ports(args.host, [broker_port, http_port]) as (nats_port, service_port):
            cmd = [BINARY, "receive", str(nats_port), str(service_port), remote_journal]
            private, missing, public = ids
            worker = asyncio.create_task(asyncio.to_thread(remote, *cmd, "3"))
            if race is not None:
                try:
                    assert await asyncio.to_thread(race.at_barrier.wait, 75), "public POST never reached barrier"
                    race.revoke(public)
                finally:
                    race.resume.set()
            first = await worker
            assert first.returncode == 75, f"first receiver exit {first.returncode}, expected ambiguous POST"
            body = b"Total: 42\n"
            posts = [("ticket", f"{private}/ticket", body), ("ticket", f"{public}/ticket", body),
                     ("page", f"{public}/page", body)]
            receipts = directory / "destination.sqlite"
            saved = posts[:-1] if args.scenario in (Scenario.REVOKE_UNSAVED, Scenario.RACE_REVOKE_FIRST) else posts
            at_disconnect = destination_records(receipts)
            assert at_disconnect == {"requests": posts, "saved": saved}
            before = await js.consumer_info("AUDIENCE", "receiver")
            assert before.num_ack_pending == 1 and before.num_pending == 0

            if race is None and args.scenario != Scenario.RETRY:
                with sqlite3.connect(directory / "producer.sqlite") as db:
                    changed = db.execute("UPDATE artifacts SET audience='Finance' WHERE id=? AND audience='Public'",
                                         (public,))
                    assert changed.rowcount == 1
            await asyncio.to_thread(remote, *cmd, "1", check=True)
            journal_result = await asyncio.to_thread(remote, "python3", "-c", JOURNAL_QUERY, remote_journal,
                                                     capture_output=True, text=True, check=True)
            journal = json.loads(journal_result.stdout)
        page_outcome = {
            Scenario.RETRY: "delivered",
            Scenario.REVOKE_SAVED: "prior write confirmed, retry blocked: requires Finance audience",
            Scenario.REVOKE_UNSAVED: "prior attempt finished without a write, retry blocked: requires Finance audience",
            Scenario.REVOKE_UNAVAILABLE: "delivery unknown, retry blocked: requires Finance audience",
            Scenario.RACE_REVOKE_FIRST: "prior attempt finished without a write, retry blocked: requires Finance audience",
            Scenario.RACE_WRITE_FIRST: "prior write confirmed, retry blocked: requires Finance audience",
            Scenario.RACE_RECEIVER_ONLY: "prior write confirmed, retry blocked: requires Finance audience",
        }[args.scenario]
        after_restart = destination_records(receipts)
        if args.scenario == Scenario.RETRY:
            assert after_restart == {"requests": [*posts, posts[-1]], "saved": posts}
        else:
            assert after_restart == at_disconnect
        with sqlite3.connect(receipts) as db:
            lookups = db.execute("SELECT key,body,status FROM lookups ORDER BY rowid").fetchall()
        expected_status = 503 if args.scenario == Scenario.REVOKE_UNAVAILABLE else 200
        assert lookups == ([] if args.scenario == Scenario.RETRY else [(f"{public}/page", b"", expected_status)])
        assert platform.node() != journal["host"], "cross-host verification requires a separate receiver"
        attempts = journal["deliveries"]
        assert [(i, n) for i, n, _ in attempts] == [(private, 1), (missing, 1), (public, 1), (public, 2)]
        assert len({row[2] for row in attempts[:3]}) == 1 and attempts[-1][2] != attempts[0][2]
        assert sorted(map(tuple, journal["outcomes"])) == sorted([
            (private, "ticket", "delivered"), (private, "page", "requires Finance audience"),
            (missing, "ticket", "missing audience"), (missing, "page", "missing audience"),
            (public, "ticket", "delivered"), (public, "page", page_outcome)])
        after = await js.consumer_info("AUDIENCE", "receiver")
        assert after.num_ack_pending == after.num_pending == 0
        evidence = dict(scenario=args.scenario.value, producer=platform.node(), receiver=journal["host"], remote_journal=remote_journal,
                        page_outcome=page_outcome, receipt_lookup_statuses=[row[2] for row in lookups],
                        posts_after_restart=len(after_restart["requests"]) - len(at_disconnect["requests"]),
                        saved_page_writes=sum(dest == "page" for dest, _, _ in after_restart["saved"]),
                        artifact_ids=dict(finance=private, unlabeled=missing, public=public),
                        ack_pending_before_restart=before.num_ack_pending, ack_pending_after_restart=after.num_ack_pending,
                        deliveries=attempts, outcomes=journal["outcomes"])
        if race is not None:
            evidence["commit_order"] = race.verify_order(public)
            evidence["destination_checked_audience"] = race.check_at_destination
            evidence["public_body_bytes_received"] = len(at_disconnect["requests"][-1][2])
        (directory / "run.json").write_text(json.dumps(evidence, indent=2) + "\n")
        print(f"Verified {args.scenario.value}: {page_outcome}. Evidence: {directory}")
    finally:
        await nc.close()


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so the experiment assertions execute")
    parser = argparse.ArgumentParser(description=__doc__)
    add_remote_args(parser)
    parser.add_argument("--scenario", choices=[case.value for case in Scenario], default=Scenario.RETRY.value)
    args = parser.parse_args()
    args.scenario = Scenario(args.scenario)
    directory = args.output.resolve()
    directory.mkdir(mode=0o700)
    artifacts = directory / "producer.sqlite"
    subprocess.run([BINARY, args.guest, "--database", artifacts], check=True, timeout=120)
    with sqlite3.connect(artifacts) as db:
        rows = db.execute("SELECT id,audience,stdout,digest FROM artifacts").fetchall()
    assert len(rows) == 3 and all(text == "Total: 42\n" and hashlib.sha256(text.encode()).digest() == digest
                                  for _, _, text, digest in rows)
    by_audience = {audience: artifact for artifact, audience, _, _ in rows}
    ids = [by_audience["Finance"], by_audience[None], by_audience["Public"]]
    receipts = directory / "destination.sqlite"
    race = None
    if args.scenario in (Scenario.RACE_WRITE_FIRST, Scenario.RACE_REVOKE_FIRST, Scenario.RACE_RECEIVER_ONLY):
        race = InFlightPost(artifacts, receipts, write_first=args.scenario == Scenario.RACE_WRITE_FIRST,
                            check_at_destination=args.scenario != Scenario.RACE_RECEIVER_ONLY)
    http = artifact_server(artifacts, receipts, args.scenario, race)
    with broker_port(args.nats_server, directory) as port, serving(http):
        asyncio.run(drive(args, directory, port, http.server_port, ids, race))


if __name__ == "__main__":
    main()
