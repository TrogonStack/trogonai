"""Check which policy stores keep the range-reader revocation cutoff, including when a reader stalls.

The cutoff: once a change that hides an artifact is acknowledged, no reply authorized under the
earlier policy is handed to the transport afterwards. Each scenario starts one reader process that
decides under the Public policy and then waits. The controller revokes, and the reader publishes
once it is released. An observer on the broker records whether a Public reply arrived after the
revocation was acknowledged.

A stall freezes the reader's event loop with a blocking read, the way a paused process or a long
GC pause would. Its heartbeats, watches and broker pings stop while server-side timers keep running.
"""
import argparse
import asyncio
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

import nats

from cross_host import broker_process
from range_control import peer, receive, send

LEASE_S = 1.0
FINISHED = {"published", "publish_failed"}


@dataclass(frozen=True)
class Scenario:
    store: str  # "kv" or "pg"
    expected: str  # "kept" or "violated"
    stall: bool = False
    client: str = "nats-py"  # "async-nats" runs the output_audience example's stalled-reply reader
    barrier: bool = False  # KV readers keep a lease, watch the policy and re-decide before publishing
    fence: str | None = None  # "kick" closes a stalled reader's connection, "credentials" also removes its user
    reconnect: bool = False  # the reader's client reconnects, and yields once after waking
    pg_lock: bool = False  # the Postgres read takes FOR SHARE and holds it through the publication
    pg_timeout: str | None = None  # "session" ends the idle reader's session, "lock" bounds the revoker's wait


SCENARIOS = {
    "kv-snapshot": Scenario("kv", "violated"),
    "kv-barrier": Scenario("kv", "kept", barrier=True),
    "kv-barrier-stall": Scenario("kv", "violated", stall=True, barrier=True),
    "kv-barrier-stall-kick": Scenario("kv", "kept", stall=True, barrier=True, fence="kick"),
    # nats-py 2.12 drops a publish it buffered while reconnecting, so its kick still fences.
    "kv-barrier-stall-kick-reconnect-nats-py": Scenario("kv", "kept", stall=True, barrier=True, fence="kick",
                                                         reconnect=True),
    # async-nats, the platform's client, keeps queued commands across a reconnect.
    "kv-stall-kick-reconnect-async-nats": Scenario("kv", "violated", stall=True, client="async-nats",
                                                   fence="kick", reconnect=True),
    # Removing the reader's credentials first makes the broker refuse its reconnect.
    "kv-stall-revoke-credentials-async-nats": Scenario("kv", "kept", stall=True, client="async-nats",
                                                       fence="credentials", reconnect=True),
    "pg-snapshot": Scenario("pg", "violated"),
    "pg-share": Scenario("pg", "kept", pg_lock=True),
    "pg-share-stall-session-timeout": Scenario("pg", "violated", stall=True, pg_lock=True, pg_timeout="session"),
    "pg-share-stall-lock-timeout": Scenario("pg", "kept", stall=True, pg_lock=True, pg_timeout="lock"),
}


def emit(**fields):
    print(json.dumps(fields), flush=True)


class Broker:
    """A local nats-server whose `reader` user can be removed with a live config reload."""

    def __init__(self, config, port, proc, sys_nc):
        self.config, self.url, self.proc, self.sys_nc = config, f"nats://127.0.0.1:{port}", proc, sys_nc
        self.server_id = sys_nc._server_info["server_id"]
        self.admitted = True

    @staticmethod
    def write(config, *, reader):
        users = [{"user": "app", "password": "app"}] + ([{"user": "reader", "password": "reader"}] if reader else [])
        config.write_text(json.dumps({
            "accounts": {"APP": {"jetstream": "enabled", "users": users},
                         "SYS": {"users": [{"user": "sys", "password": "sys"}]}},
            "system_account": "SYS",
        }))

    async def admit_reader(self, admitted):
        if admitted == self.admitted:
            return
        loaded = await self.config_load_time()
        Broker.write(self.config, reader=admitted)
        self.proc.send_signal(signal.SIGHUP)
        while await self.config_load_time() == loaded:
            await asyncio.sleep(.01)
        self.admitted = admitted

    async def config_load_time(self):
        reply = await self.sys_nc.request(f"$SYS.REQ.SERVER.{self.server_id}.VARZ", b"", timeout=5)
        return json.loads(reply.data)["data"]["config_load_time"]

    async def kick(self, client):
        reply = await self.sys_nc.request(f"$SYS.REQ.SERVER.{self.server_id}.KICK",
                                          json.dumps({"cid": client}).encode(), timeout=5)
        error = json.loads(reply.data).get("error")
        # A reload that removed the reader's user has already closed its connection.
        assert error is None or "no such client" in error["description"], reply.data


@asynccontextmanager
async def nats_broker(binary, directory):
    config = directory / "nats.conf"
    Broker.write(config, reader=True)
    with broker_process(binary, directory, ["-c", str(config)]) as (port, proc):
        sys_nc = await nats.connect(f"nats://127.0.0.1:{port}", user="sys", password="sys")
        try:
            yield Broker(config, port, proc, sys_nc)
        finally:
            await sys_nc.close()


@asynccontextmanager
async def postgres(image):
    import psycopg
    name = f"store-cutoff-{time.monotonic_ns()}"
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "-e", "POSTGRES_PASSWORD=pw",
                    "-p", "127.0.0.1::5432", image], check=True, stdout=subprocess.DEVNULL)
    try:
        port = subprocess.check_output(["docker", "port", name, "5432"], text=True).split(":")[-1].strip()
        dsn = f"postgresql://postgres:pw@127.0.0.1:{port}/postgres"
        deadline = time.monotonic() + 60
        while True:
            try:
                async with await psycopg.AsyncConnection.connect(dsn, connect_timeout=2) as db:
                    await db.execute("SELECT 1")
                break
            except psycopg.OperationalError:
                if time.monotonic() > deadline:
                    raise
                await asyncio.sleep(.5)
        yield dsn
    finally:
        subprocess.run(["docker", "rm", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


async def reader():
    cfg = json.loads(sys.stdin.readline())
    s = Scenario(**cfg["scenario"])
    nc = await nats.connect(cfg["nats"], user="reader", password="reader", allow_reconnect=s.reconnect,
                            max_reconnect_attempts=-1)

    async def release():
        if s.stall:
            # A blocking read freezes the event loop: no heartbeat, watch update or ping runs.
            assert sys.stdin.readline().strip() == "go"
        else:
            assert (await asyncio.to_thread(sys.stdin.readline)).strip() == "go"
        if s.reconnect:
            # Yield once after waking. The client then sees that the broker closed its connection
            # and starts reconnecting, while the watch on that connection cannot deliver anything.
            await asyncio.sleep(.5)

    async def publish(audience):
        try:
            await nc.publish("reply", json.dumps(dict(audience=audience)).encode())
            await nc.flush(timeout=10)
            emit(event="published", audience=audience)
        except Exception as error:
            emit(event="publish_failed", error=type(error).__name__)

    if s.store == "kv":
        kv = await nc.jetstream().key_value("policy")
        entry = await kv.get("audience")
        latest = entry.revision
        tasks = []
        if s.barrier:
            lease = f"lease.{nc.client_id}"
            await kv.put(lease, str(time.time()).encode())
            watcher = await kv.watch("audience", include_history=False)

            async def heartbeat():
                while True:
                    await asyncio.sleep(LEASE_S / 4)
                    await kv.put(lease, str(time.time()).encode())

            async def watch():
                nonlocal latest
                while True:
                    # Iterating a KeyWatcher stops at its initial-values marker; updates() keeps going.
                    try:
                        update = await watcher.updates(timeout=60)
                    except nats.errors.TimeoutError:
                        continue
                    if update is None or update.revision is None:
                        continue
                    latest = max(latest, update.revision)
                    await nc.publish("seen", json.dumps(dict(client=nc.client_id, revision=latest)).encode())

            tasks = [asyncio.create_task(heartbeat()), asyncio.create_task(watch())]
        emit(event="decided", audience=entry.value.decode(), client=nc.client_id)
        await release()
        # The barrier: a reply decided under an older revision is re-decided, never published.
        await publish("Hidden" if latest != entry.revision else entry.value.decode())
        for task in tasks:
            task.cancel()
    else:
        import psycopg
        try:
            async with await psycopg.AsyncConnection.connect(cfg["pg"]) as db:
                if s.pg_timeout == "session":
                    await db.execute("SET idle_in_transaction_session_timeout = '1s'")
                async with db.transaction():
                    lock = " FOR SHARE" if s.pg_lock else ""
                    row = await (await db.execute(f"SELECT audience FROM policy WHERE id = 1{lock}")).fetchone()
                    emit(event="decided", audience=row[0], client=nc.client_id)
                    await release()
                    await publish(row[0])
        except psycopg.Error as error:
            # The reader learns that the server ended its transaction only after publishing.
            emit(event="commit_failed", error=type(error).__name__)
    if nc.is_connected:
        await nc.close()


async def revoke_kv(nc, broker, s, client):
    kv = await nc.jetstream().key_value("policy")
    waits = s.barrier or s.fence
    # Subscribe before writing, so a reader that sees the change at once is not missed.
    seen = await nc.subscribe("seen") if waits else None
    start = time.monotonic_ns()
    revision = await kv.put("audience", b"Finance")
    outcome = "acknowledged"
    if waits:
        try:
            while True:
                try:
                    lease = float((await kv.get(f"lease.{client}")).value)
                except nats.js.errors.KeyNotFoundError:
                    lease = 0.0  # A reader that keeps no lease is treated as stalled.
                remaining = lease + LEASE_S - time.time()
                if remaining <= 0:
                    # The reader is gone or stalled. Either fence it at the broker or stop waiting.
                    if s.fence == "credentials":
                        await broker.admit_reader(False)
                    if s.fence:
                        await broker.kick(client)
                        outcome = "acknowledged after fencing a stalled reader"
                    else:
                        outcome = "acknowledged after a reader's lease expired"
                    break
                try:
                    update = json.loads((await seen.next_msg(timeout=remaining)).data)
                    if update["client"] == client and update["revision"] >= revision:
                        break
                except nats.errors.TimeoutError:
                    pass  # Read the lease again: a live reader has renewed it.
        finally:
            await seen.unsubscribe()
    now = time.monotonic_ns()
    return outcome, now, now - start


async def revoke_pg(dsn, s):
    import psycopg
    start = time.monotonic_ns()
    async with await psycopg.AsyncConnection.connect(dsn) as db:
        if s.pg_timeout == "lock":
            await db.execute("SET lock_timeout = '2s'")
        try:
            async with db.transaction():
                await db.execute("UPDATE policy SET audience = 'Finance' WHERE id = 1")
        except psycopg.errors.LockNotAvailable:
            return "refused: lock timeout", None, time.monotonic_ns() - start
    now = time.monotonic_ns()
    return "acknowledged", now, now - start


async def reset(nc, s, dsn):
    if s.store == "kv":
        js = nc.jetstream()
        try:
            await js.delete_key_value("policy")
        except nats.js.errors.NotFoundError:
            pass
        await (await js.create_key_value(bucket="policy", history=1)).put("audience", b"Public")
    else:
        import psycopg
        async with await psycopg.AsyncConnection.connect(dsn, autocommit=True) as db:
            await db.execute("DROP TABLE IF EXISTS policy")
            await db.execute("CREATE TABLE policy (id int PRIMARY KEY, audience text NOT NULL)")
            await db.execute("INSERT INTO policy VALUES (1, 'Public')")


async def scenario(name, args, broker, dsn):
    s = SCENARIOS[name]
    await broker.admit_reader(True)
    nc = await nats.connect(broker.url, user="app", password="app")
    replies = []

    async def observe(msg):
        replies.append((time.monotonic_ns(), json.loads(msg.data)))

    sub = await nc.subscribe("reply", cb=observe)
    await reset(nc, s, dsn)
    if s.client == "async-nats":
        command, config = [args.example, "stalled-reply", broker.url, "reader", "reader"], None
    else:
        command, config = [sys.executable, __file__, "reader"], dict(scenario=asdict(s), nats=broker.url, pg=dsn)
    try:
        async with peer(command, config) as proc:
            decided = await receive(proc, "decided")
            assert decided["audience"] == "Public"
            revoke = asyncio.create_task(revoke_kv(nc, broker, s, decided["client"]) if s.store == "kv"
                                         else revoke_pg(dsn, s))
            # A held Postgres lock makes the revocation wait for the reader, so release the reader first.
            release_first = s.pg_lock and not s.stall
            if release_first:
                await asyncio.sleep(.5)
                assert not revoke.done()
                await send(proc, "go")
            outcome, acked_ns, revoke_ns = await asyncio.wait_for(revoke, 30)
            if not release_first:
                await send(proc, "go")
            finished = await receive(proc, FINISHED, timeout=30)
            # The reader flushed before reporting, so one observer round trip delivers its reply.
            await nc.flush()
        late = [r for t, r in replies if r["audience"] == "Public" and acked_ns is not None and t > acked_ns]
        return dict(scenario=name, store=s.store, verdict="violated" if late else "kept", expected=s.expected,
                    revocation=outcome, revoke_ms=round(revoke_ns / 1e6, 1), reader=finished,
                    late_public_replies=len(late))
    finally:
        await sub.unsubscribe()
        await nc.close()


async def run(args):
    names = args.scenario or list(SCENARIOS)
    results = []
    with tempfile.TemporaryDirectory() as directory:
        async with AsyncExitStack() as stack:
            broker = await stack.enter_async_context(nats_broker(args.nats_server, Path(directory)))
            dsn = None
            if any(SCENARIOS[name].store == "pg" for name in names):
                dsn = await stack.enter_async_context(postgres(args.postgres_image))
            for name in names:
                results.append(await scenario(name, args, broker, dsn))
                print(json.dumps(results[-1]), flush=True)
    if args.output:
        args.output.write_text(json.dumps(results, indent=2) + "\n")
    unexpected = [r["scenario"] for r in results if r["verdict"] != r["expected"]]
    assert not unexpected, f"unexpected verdicts: {unexpected}"


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "reader":
        asyncio.run(reader())
        sys.exit()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--nats-server", required=True)
    parser.add_argument("--postgres-image", default="postgres:17.2")
    parser.add_argument("--example", default="target/debug/examples/output_audience",
                        help="output_audience example binary, which provides the async-nats reader")
    parser.add_argument("--scenario", action="append", choices=list(SCENARIOS))
    parser.add_argument("--output", type=Path)
    asyncio.run(run(parser.parse_args()))
