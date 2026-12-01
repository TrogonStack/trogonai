"""Check which policy stores keep the range-reader revocation cutoff, including when a reader stalls.

The cutoff: once a change that hides an artifact is acknowledged, no reply authorized under the
earlier policy is handed to the transport afterwards. Each scenario starts one reader process that
decides under the Public policy and then waits. The controller revokes, and the reader publishes
once it is released. The caller, a separate broker user subscribed to the replies, records whether
a Public reply arrived after the revocation was acknowledged. An audit subscriber in the
controller's own account also counts the Public replies that reached the broker late, so a fence
on the caller's side can be told apart from a reader that never published.

A stall freezes the reader's event loop with a blocking read, the way a paused process or a long
GC pause would. Its heartbeats, watches and broker pings stop while server-side timers keep running.
"""
import argparse
import asyncio
import base64
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import asdict, dataclass
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

import nats
import nkeys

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
    broker: str = "config"  # "operator" authenticates users with JWTs and revokes them in the account JWT
    barrier: bool = False  # KV readers keep a lease, watch the policy and re-decide before publishing
    # "kick" closes a stalled reader's connection. "credentials" first removes the reader's user (in operator
    # mode, revokes its JWT). "recipient" first denies the caller its subscription to the reply subject.
    fence: str | None = None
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
    # In operator mode, a kick alone still lets the reader reconnect with its JWT and deliver.
    "kv-stall-kick-reconnect-async-nats-operator": Scenario("kv", "violated", stall=True, client="async-nats",
                                                            broker="operator", fence="kick", reconnect=True),
    # Revoking the reader's user JWT in its account JWT does what removing its user does.
    "kv-stall-revoke-jwt-async-nats": Scenario("kv", "kept", stall=True, client="async-nats", broker="operator",
                                               fence="credentials", reconnect=True),
    # Fencing the caller instead: the reader's queued reply still reaches the broker after it reconnects,
    # but the caller's subscription to the reply subject is gone.
    "kv-stall-fence-recipient-async-nats": Scenario("kv", "kept", stall=True, client="async-nats",
                                                    fence="recipient", reconnect=True),
    "pg-snapshot": Scenario("pg", "violated"),
    "pg-share": Scenario("pg", "kept", pg_lock=True),
    "pg-share-stall-session-timeout": Scenario("pg", "violated", stall=True, pg_lock=True, pg_timeout="session"),
    "pg-share-stall-lock-timeout": Scenario("pg", "kept", stall=True, pg_lock=True, pg_timeout="lock"),
}


def emit(**fields):
    print(json.dumps(fields), flush=True)


class Broker:
    """A local nats-server whose reader and caller can be fenced while it runs."""

    # How each fence changes what the broker admits, before the stalled reader is kicked.
    FENCES = dict(kick={}, credentials=dict(reader=False), recipient=dict(caller=False))
    # The async-nats reader's flag for each nats-py connect option.
    READER_FLAGS = dict(user="--user", password="--password", user_credentials="--credentials")

    def __init__(self, directory):
        self.directory = directory
        self.state = dict(reader=True, caller=True)

    async def start(self, port, proc):
        self.url, self.proc = f"nats://127.0.0.1:{port}", proc
        self.sys_nc = await nats.connect(self.url, **self.auth("sys"))
        self.server_id = self.sys_nc._server_info["server_id"]

    def reader_args(self):
        return [arg for option, value in self.auth("reader").items() for arg in (self.READER_FLAGS[option], value)]

    async def admit(self, reader=True, caller=True):
        state = dict(reader=reader, caller=caller)
        if state != self.state:
            await self.apply(**state)
            self.state = state

    async def kick(self, client):
        reply = await self.sys_nc.request(f"$SYS.REQ.SERVER.{self.server_id}.KICK",
                                          json.dumps({"cid": client}).encode(), timeout=5)
        error = json.loads(reply.data).get("error")
        # Removing or revoking the reader's user has already closed its connection.
        assert error is None or "no such client" in error["description"], reply.data


class ConfigBroker(Broker):
    """Users with passwords, changed by rewriting the config and reloading it."""

    def __init__(self, directory):
        super().__init__(directory)
        self.config = directory / "nats.conf"
        self.write(reader=True, caller=True)

    def write(self, *, reader, caller):
        users = [{"user": "app", "password": "app"},
                 {"user": "caller", "password": "caller",
                  **({} if caller else {"permissions": {"subscribe": {"deny": ["reply"]}}})}]
        users += [{"user": "reader", "password": "reader"}] if reader else []
        self.config.write_text(json.dumps({
            "accounts": {"APP": {"jetstream": "enabled", "users": users},
                         "SYS": {"users": [{"user": "sys", "password": "sys"}]}},
            "system_account": "SYS",
        }))

    def auth(self, user):
        return dict(user=user, password=user)

    async def apply(self, reader, caller):
        loaded = await self.config_load_time()
        self.write(reader=reader, caller=caller)
        self.proc.send_signal(signal.SIGHUP)
        while await self.config_load_time() == loaded:
            await asyncio.sleep(.01)

    async def config_load_time(self):
        reply = await self.sys_nc.request(f"$SYS.REQ.SERVER.{self.server_id}.VARZ", b"", timeout=5)
        return json.loads(reply.data)["data"]["config_load_time"]


def new_key(prefix):
    return nkeys.from_seed(nkeys.encode_seed(os.urandom(32), prefix))


def encode_jwt(issuer, subject, name, nats_claims, issued_at):
    """Sign NATS v2 claims the way the nats-io jwt library does."""
    def b64(data):
        return base64.urlsafe_b64encode(data).rstrip(b"=").decode()

    claims = dict(iat=issued_at, iss=issuer.public_key.decode(), name=name, sub=subject.public_key.decode(),
                  nats={**nats_claims, "version": 2})
    claims["jti"] = base64.b32encode(hashlib.sha256(json.dumps(claims).encode()).digest()).rstrip(b"=").decode()
    unsigned = b64(json.dumps(dict(typ="JWT", alg="ed25519-nkey")).encode()) + "." + b64(json.dumps(claims).encode())
    return unsigned + "." + b64(issuer.sign(unsigned.encode()))


UNLIMITED_USER = dict(pub={}, sub={}, subs=-1, data=-1, payload=-1, type="user")
# An account JWT's missing limits are zero. Only the APP account gets JetStream.
UNLIMITED_ACCOUNT = dict(subs=-1, data=-1, payload=-1, imports=-1, exports=-1, wildcards=True, conn=-1, leaf=-1)
JETSTREAM = dict(mem_storage=-1, disk_storage=-1, streams=-1, consumer=-1)


class OperatorBroker(Broker):
    """Users authenticate with JWTs. Fencing pushes a new account JWT that revokes the user."""

    def __init__(self, directory):
        super().__init__(directory)
        self.config, self.keys = self.setup(directory)
        self.issued_at = int(time.time())

    @staticmethod
    def setup(directory):
        """Write the operator config and a credentials file per user. Returns the config path and keys."""
        keys = dict(operator=new_key(nkeys.PREFIX_BYTE_OPERATOR), SYS=new_key(nkeys.PREFIX_BYTE_ACCOUNT),
                    APP=new_key(nkeys.PREFIX_BYTE_ACCOUNT))
        # Users predate any revocation, which revokes JWTs issued at or before its timestamp.
        issued = int(time.time()) - 60
        for user, account in [("sys", "SYS"), ("app", "APP"), ("caller", "APP"), ("reader", "APP")]:
            keys[user] = new_key(nkeys.PREFIX_BYTE_USER)
            jwt = encode_jwt(keys[account], keys[user], user, UNLIMITED_USER, issued)
            (directory / f"{user}.creds").write_text(
                f"-----BEGIN NATS USER JWT-----\n{jwt}\n------END NATS USER JWT------\n\n"
                f"-----BEGIN USER NKEY SEED-----\n{keys[user].seed.decode()}\n------END USER NKEY SEED------\n")
        operator, system = keys["operator"], keys["SYS"].public_key.decode()
        accounts = {keys[name].public_key.decode(): OperatorBroker.account_jwt(keys, name, issued)
                    for name in ("SYS", "APP")}
        config = directory / "operator.conf"
        config.write_text(json.dumps({
            "operator": encode_jwt(operator, operator, "operator", dict(type="operator", system_account=system),
                                   issued),
            "system_account": system,
            "resolver": {"type": "full", "dir": str(directory / "jwt"), "allow_delete": False},
            "resolver_preload": accounts,
        }))
        return config, keys

    @staticmethod
    def account_jwt(keys, name, issued_at, revocations=None):
        limits = {**UNLIMITED_ACCOUNT, **(JETSTREAM if name == "APP" else {})}
        claims = dict(limits=limits, type="account", **({"revocations": revocations} if revocations else {}))
        return encode_jwt(keys["operator"], keys[name], name, claims, issued_at)

    def auth(self, user):
        return dict(user_credentials=str(self.directory / f"{user}.creds"))

    async def apply(self, reader, caller):
        assert caller, "the operator broker only fences the reader"
        # An account JWT replaces an older one only if it was issued later.
        self.issued_at = max(self.issued_at + 1, int(time.time()))
        revocations = None if reader else {self.keys["reader"].public_key.decode(): self.issued_at}
        jwt = self.account_jwt(self.keys, "APP", self.issued_at, revocations)
        reply = json.loads((await self.sys_nc.request("$SYS.REQ.CLAIMS.UPDATE", jwt.encode(), timeout=5)).data)
        assert reply.get("data", {}).get("code") == 200, reply


@asynccontextmanager
async def nats_broker(kind, binary, directory):
    directory.mkdir()
    broker = BROKERS[kind](directory)
    with broker_process(binary, directory, ["-c", str(broker.config)]) as (port, proc):
        await broker.start(port, proc)
        try:
            yield broker
        finally:
            await broker.sys_nc.close()


BROKERS = dict(config=ConfigBroker, operator=OperatorBroker)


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
    nc = await nats.connect(cfg["nats"], **cfg["auth"], allow_reconnect=s.reconnect, max_reconnect_attempts=-1)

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
                    if s.fence:
                        await broker.admit(**broker.FENCES[s.fence])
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
    await broker.admit()
    nc = await nats.connect(broker.url, **broker.auth("app"))
    errors = []

    async def caller_error(error):
        errors.append(str(error))

    caller = await nats.connect(broker.url, **broker.auth("caller"), error_cb=caller_error)
    replies, audited = [], []

    def recorder(into):
        async def record(msg):
            into.append((time.monotonic_ns(), json.loads(msg.data)))
        return record

    subs = [await caller.subscribe("reply", cb=recorder(replies)), await nc.subscribe("reply", cb=recorder(audited))]
    await caller.flush()
    await reset(nc, s, dsn)
    if s.client == "async-nats":
        command, config = [args.example, "stalled-reply", broker.url, *broker.reader_args()], None
    else:
        command, config = [sys.executable, __file__, "reader"], dict(scenario=asdict(s), nats=broker.url, pg=dsn,
                                                                     auth=broker.auth("reader"))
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
            # The reader flushed before reporting, so one round trip per observer delivers its reply.
            await nc.flush()
            if caller.is_connected:
                await caller.flush()

        def late(observed):
            return sum(r["audience"] == "Public" and acked_ns is not None and t > acked_ns for t, r in observed)

        late_public, late_at_broker = late(replies), late(audited)
        verdict = "violated" if late_public else "kept"
        if s.fence == "recipient" and not late_at_broker:
            # The caller's fence is only shown to work if the late reply reached the broker.
            verdict = "inconclusive: the late reply never reached the broker"
        return dict(scenario=name, store=s.store, broker=s.broker, verdict=verdict,
                    expected=s.expected, revocation=outcome, revoke_ms=round(revoke_ns / 1e6, 1), reader=finished,
                    late_public_replies=late_public, late_public_at_broker=late_at_broker, caller_errors=errors)
    finally:
        for sub in subs:
            await sub.unsubscribe()
        await caller.close()
        await nc.close()


async def run(args):
    names = args.scenario or list(SCENARIOS)
    results = []
    with tempfile.TemporaryDirectory() as directory:
        async with AsyncExitStack() as stack:
            kinds = dict.fromkeys(SCENARIOS[name].broker for name in names)
            brokers = {kind: await stack.enter_async_context(
                           nats_broker(kind, args.nats_server, Path(directory) / kind)) for kind in kinds}
            dsn = None
            if any(SCENARIOS[name].store == "pg" for name in names):
                dsn = await stack.enter_async_context(postgres(args.postgres_image))
            for name in names:
                results.append(await scenario(name, args, brokers[SCENARIOS[name].broker], dsn))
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
