"""Replay both publication/revocation orders across two cooperating range responders."""
import argparse
import asyncio
from contextlib import AsyncExitStack, asynccontextmanager, closing
import faulthandler
import json
from pathlib import Path
import os
import platform
import signal
import sqlite3
import sys
import time
import traceback
from uuid import UUID, uuid4

import nats

from cross_host import remote_env, reverse_ports
from range_control import call, peer, receive, send
from range_experiment import (CHUNK, REVOCATIONS, RangeStore, add_range_args, broker, new_passwords,
                              recipient_command, recipient_config, serve)
from range_wire import Contract, wire

CRASH_SCHEDULES = ("crash_before_publish", "crash_after_flush")
WRITER_CRASHES = ("writer_before_commit", "writer_after_commit")
REGRANT = "replay_after_regrant"
SCHEDULES = ("revoke_first", "publish_first", *CRASH_SCHEDULES, *WRITER_CRASHES, REGRANT)


async def worker():
    cfg = json.loads(input())
    directory = Path(cfg["directory"])
    schema = Contract(cfg["descriptor"])
    recording = json.loads((directory / "recording.json").read_text())
    store = RangeStore(argparse.Namespace(output=directory), schema, recording)
    async def handler_error(error):
        # nats-py drops subscription callback exceptions unless an error callback is set.
        traceback.print_exception(error, file=sys.stderr)

    nc = await nats.connect(f"nats://127.0.0.1:{cfg['port']}", user="service",
                            password=cfg["password"], allow_reconnect=False, error_cb=handler_error)

    def emit(event, **fields):
        print(json.dumps(dict(event=event, worker=cfg["worker"], pid=os.getpid(),
                              connection=nc.client_id, monotonic_ns=time.monotonic_ns(), **fields)), flush=True)

    def dump_tasks():
        for task in asyncio.all_tasks():
            task.print_stack(file=sys.stderr)

    # A controller that loses a reply asks every responder for its thread and task stacks.
    faulthandler.register(signal.SIGUSR1, all_threads=True)
    asyncio.get_running_loop().add_signal_handler(signal.SIGUSR2, dump_tasks)

    async def until_free(statement):
        # Poll mode retries SQLITE_BUSY in short asynchronous sleeps instead of SQLite's busy
        # handler, which backs off to 25-100 ms sleeps and blocks the event loop while it waits.
        if not poll:
            return statement()
        deadline = time.monotonic() + 15
        while True:
            try:
                return statement()
            except sqlite3.OperationalError as exc:
                if exc.sqlite_errorcode != sqlite3.SQLITE_BUSY or time.monotonic() > deadline:
                    raise
            await asyncio.sleep(.0002)

    pending = asyncio.Queue() if cfg["worker"] == "A" else None
    resume_locked = asyncio.Event()
    resume_prepared = asyncio.Event()
    benchmark = cfg["schedule"] == "contention"
    shared = cfg.get("guard") == "shared"
    journal = cfg.get("journal", "delete")
    poll = cfg["lock_wait"] == "poll"
    two_readers = cfg["schedule"] == "two_readers"
    flush_samples = {}

    async def pause_first():
        offset, length, count, resume = await pending.get()
        emit("prepared", offset=offset, length=length, prepared_bytes=count)
        await asyncio.wait_for(resume_prepared.wait(), 15)
        resume.set()

    @asynccontextmanager
    async def guard(read_id):
        with closing(sqlite3.connect(store.database, timeout=0 if poll else 15)) as db:
            if shared:
                db.execute("BEGIN")
                if poll:
                    # The first read takes the SHARED lock that a pending writer can refuse.
                    await until_free(lambda: db.execute("SELECT 1 FROM artifacts LIMIT 1").fetchone())
            else:
                await until_free(lambda: db.execute("BEGIN IMMEDIATE"))
            if shared or benchmark:
                mode, = db.execute("PRAGMA journal_mode").fetchone()
                if mode != journal:
                    raise RuntimeError(f"this comparison requires SQLite {journal.upper()} journal mode, found {mode}")
            if read_id == "in_flight" and cfg["schedule"] in ("publish_first", *CRASH_SCHEDULES):
                emit("release_locked")
                if cfg["schedule"] == "crash_before_publish":
                    await asyncio.Future()  # Only process death releases this reservation.
                else:
                    await asyncio.wait_for(resume_locked.wait(), 15)
            yield db
            # An exception skips this commit, and closing the connection rolls the transaction back.
            await until_free(db.commit)
        if two_readers and read_id in ("first", "last"):
            emit("released", read_id=read_id)

    async def published(caller, read_id, result):
        # A PONG on this connection confirms the preceding publication reached the broker.
        if two_readers and read_id in ("first", "last"):
            emit("before_flush", read_id=read_id, content_bytes=len(result.content))
            await asyncio.wait_for(resume_locked.wait(), 12)
        start = time.monotonic_ns()
        await nc.flush(timeout=5)
        flushed = time.monotonic_ns()
        if result.DESCRIPTOR.name != "ReadArtifactRangeResponse":
            return
        if benchmark:
            assert read_id not in flush_samples
            flush_samples[read_id] = flushed - start
            return
        emit("published", caller=caller, read_id=read_id, content_bytes=len(result.content),
             availability=wire(result)["availability"])
        if read_id == "in_flight" and cfg["schedule"] == "crash_after_flush":
            await asyncio.Future()  # Keep the transaction open after the broker PONG.

    async def revoke(operation):
        with closing(sqlite3.connect(store.database, timeout=0)) as db, db:
            start = time.monotonic_ns()
            lock = "immediate"
            try:
                db.execute("BEGIN IMMEDIATE")
            except sqlite3.OperationalError as exc:
                if exc.sqlite_errorcode != sqlite3.SQLITE_BUSY:
                    raise
                lock = "busy"
                if not benchmark:
                    emit("writer_busy")
                if not poll:
                    db.execute("PRAGMA busy_timeout=15000")
                await until_free(lambda: db.execute("BEGIN IMMEDIATE"))
            acquired = time.monotonic_ns()
            # An immediate reservation can still meet an existing reader when upgrading at COMMIT.
            if not poll:
                db.execute("PRAGMA busy_timeout=15000")
            row = db.execute("SELECT artifact, receipt FROM revocations WHERE operation=?", (operation,)).fetchone()
            if row is None:
                changed = db.execute("UPDATE artifacts SET audience='Finance' WHERE id=? AND audience='Public'",
                                     (store.artifact,))
                if changed.rowcount != 1:
                    raise RuntimeError("revocation requires a public artifact")
                receipt = str(uuid4())
                db.execute("INSERT INTO revocations VALUES (?,?,?)", (operation, store.artifact, receipt))
                outcome = "applied"
            else:
                artifact, receipt = row
                if artifact != store.artifact:
                    raise ValueError("operation already bound to another artifact")
                outcome = "replayed"
            if cfg.get("fault") == "writer_before_commit":
                emit("transaction_staged", operation=operation, receipt=receipt)
                await asyncio.Future()
            commit_start = time.monotonic_ns()
            await until_free(db.commit)
            sqlite_commit_ns = time.monotonic_ns() - commit_start
        if cfg.get("fault") == "writer_after_commit":
            emit("transaction_committed", operation=operation, receipt=receipt)
            await asyncio.Future()
        emit("revoked_ack", operation=operation, receipt=receipt, outcome=outcome,
             first_lock_attempt=lock, lock_wait_ns=acquired-start, commit_ns=time.monotonic_ns()-acquired,
             sqlite_commit_ns=sqlite_commit_ns)

    pause = asyncio.create_task(pause_first()) if pending is not None else None
    subscription = None
    stat = store.database.stat()
    with closing(sqlite3.connect(store.database)) as db:
        audience, = db.execute("SELECT audience FROM artifacts WHERE id=?", (store.artifact,)).fetchone()
    emit("ready", database=[stat.st_dev, stat.st_ino], artifact=store.artifact,
         session=store.session, audience=audience)
    try:
        while command := (await asyncio.to_thread(sys.stdin.readline)).strip():
            if command == "listen":
                assert subscription is None
                subscription = await serve(nc, schema, store, pending, release_guard=guard, published=published,
                                           queue="range_benchmark" if benchmark else "")
                if two_readers and cfg["worker"] == "first":
                    # Manifest plus first read. Route the next request to the other responder.
                    await subscription.unsubscribe(limit=2)
                    await nc.flush()
                emit("listening")
            elif command == "unlisten":
                await subscription.unsubscribe()
                await nc.flush()
                subscription = None
                emit("unsubscribed")
            elif command == "drain" and benchmark:
                await subscription.drain()
                emit("drained")
            elif command == "idle" and benchmark:
                await subscription.drain()
                subscription = None
                emit("idle")
            elif command == "resume_prepared":
                resume_prepared.set()
            elif command == "resume_locked":
                resume_locked.set()
            elif benchmark and command in ("guard writer", "guard shared"):
                assert subscription is None
                shared = command == "guard shared"
                emit("guard_selected", guard=command.split()[1])
            elif command.startswith("revoke "):
                assert cfg["worker"] == "B"
                await revoke(str(UUID(command.removeprefix("revoke "))))
            elif command == "regrant" and cfg["worker"] == "B" and cfg["schedule"] in (REGRANT, "contention", "two_readers"):
                # Polling responders would starve a regrant left in SQLite's backing-off busy handler.
                with closing(sqlite3.connect(store.database, timeout=0 if poll else 5)) as db:
                    changed = await until_free(lambda: db.execute(
                        "UPDATE artifacts SET audience='Public' WHERE id=? AND audience='Finance'", (store.artifact,)))
                    assert changed.rowcount == 1
                    await until_free(db.commit)
                emit("regranted", artifact=store.artifact)
            else:
                raise ValueError("unknown control command")
    finally:
        if pause:
            pause.cancel()
            await asyncio.gather(pause, return_exceptions=True)
        await nc.close()
        if benchmark and subscription is not None:
            (directory / f"flush-{cfg['worker']}.json").write_text(json.dumps(flush_samples))


async def trial(args, schedule, port, remote_port, passwords):
    directory = args.output / schedule
    directory.mkdir()
    schema = Contract(args.descriptor)
    store = RangeStore(argparse.Namespace(output=directory, guest=args.guest), schema)
    revoke_command = f"revoke {uuid4()}"
    with closing(sqlite3.connect(store.database)) as db, db:
        db.execute(REVOCATIONS)
    trace = []
    observations = {}
    readers = {}

    def recipient(caller, ids):
        config = recipient_config(store, caller, remote_port, passwords[caller], experiment="worker_ordering",
                                  anchor=store.anchor, read_ids=ids)
        return peer(recipient_command(args), config, env=remote_env(args))

    async def observe(proc, event):
        row = await receive(proc, event)
        trace.append(row)
        return row

    async def check_delivery(proc, reader, read_id, publication=None):
        if publication is None:
            publication = await observe(proc, "published")
        delivery = await receive(reader, "received")
        assert publication["read_id"] == delivery["read_id"] == read_id
        assert publication["content_bytes"] == delivery["wire_content_bytes"]
        assert publication["availability"] == delivery["availability"]
        observations[read_id] = delivery

    async with AsyncExitStack() as stack:
        async def start(name, expected_exit=0, fault=None):
            cfg = dict(worker=name, schedule=schedule, lock_wait="busy-handler", port=port, directory=str(directory),
                       descriptor=args.descriptor, password=passwords["service"], fault=fault)
            proc = await stack.enter_async_context(peer([sys.executable, __file__, "worker"], cfg,
                                                         expected_exit=expected_exit))
            ready = await observe(proc, "ready")
            assert ready["pid"] == proc.pid
            return proc

        async def crash_process(proc):
            ready = next(r for r in trace if r["event"] == "ready" and r["pid"] == proc.pid)
            dispatched = time.monotonic_ns()
            proc.kill()
            status = await asyncio.wait_for(proc.wait(), 5)
            assert status == -signal.SIGKILL and await proc.stdout.read() == b""
            trace.append(dict(worker=ready["worker"], event="sigkill_sent", pid=proc.pid, connection=ready["connection"],
                              monotonic_ns=dispatched, exit_code=status))

        crash = schedule in CRASH_SCHEDULES
        writer_crash = schedule in WRITER_CRASHES
        a = await start("A", -signal.SIGKILL if crash else 0)
        b = await start("B", -signal.SIGKILL if writer_crash else 0, schedule if writer_crash else None)
        await call(a, "listen", "listening")
        reads = ["in_flight", "after_a", "after_b"]
        if schedule == REGRANT:
            reads.extend(["regranted", "after_replay", "after_fresh"])
        async with recipient("reader", reads) as reader:
            readers["reader"] = await receive(reader, "ready")
            await send(reader, "in_flight")
            await observe(a, "prepared")
            publication = None
            if schedule in ("revoke_first", REGRANT):
                await send(b, revoke_command)
                await observe(b, "revoked_ack")
                await send(a, "resume_prepared")
            elif writer_crash:
                await send(b, revoke_command)
                await observe(b, "transaction_staged" if schedule == "writer_before_commit" else "transaction_committed")
                await crash_process(b)
                b = await start("B")
                await send(a, "resume_prepared")
            else:
                await send(a, "resume_prepared")
                await observe(a, "release_locked")
                await send(b, revoke_command)
                await observe(b, "writer_busy")
                if schedule != "crash_before_publish":
                    await send(a, "resume_locked")
                    publication = await observe(a, "published")
                if crash:
                    await crash_process(a)
                await observe(b, "revoked_ack")
            if schedule == "crash_before_publish":
                observations["in_flight"] = await receive(reader, "request_timeout")
            else:
                await check_delivery(a, reader, "in_flight", publication)
            if writer_crash:
                # Observe the recovered policy before retrying, then repeat the acknowledged command once.
                for _ in range(2):
                    await send(b, revoke_command)
                    await observe(b, "revoked_ack")
            if crash:
                a = await start("A")
                await call(a, "listen", "listening")
            await send(reader, "after_a")
            await check_delivery(a, reader, "after_a")
            # Switch subscriptions between probes so both responders see the identical caller and subject.
            await call(a, "unlisten", "unsubscribed")
            await call(b, "listen", "listening")
            await send(reader, "after_b")
            await check_delivery(b, reader, "after_b")
            if schedule == REGRANT:
                for command, ack, read_id in [
                    ("regrant", "regranted", "regranted"),
                    (revoke_command, "revoked_ack", "after_replay"),
                    (f"revoke {uuid4()}", "revoked_ack", "after_fresh"),
                ]:
                    await send(b, command)
                    await observe(b, ack)
                    await send(reader, read_id)
                    await check_delivery(b, reader, read_id)
        async with recipient("finance", ["finance"]) as finance:
            readers["finance"] = await receive(finance, "ready")
            await send(finance, "finance")
            await check_delivery(b, finance, "finance")

    with closing(sqlite3.connect(store.database)) as db:
        receipts = [list(row) for row in db.execute("SELECT operation, artifact, receipt FROM revocations")]
    return dict(schedule=schedule, responders_host=platform.node(), trace=trace,
                recipients=readers, deliveries=observations, receipts=receipts)


def verify(run):
    schedule = run["schedule"]
    assert schedule in SCHEDULES
    crash = schedule in CRASH_SCHEDULES
    rows = run["trace"]
    expected = [("A", "ready"), ("B", "ready"), ("A", "prepared")]
    if schedule in ("revoke_first", REGRANT):
        expected += [("B", "revoked_ack"), ("A", "published")]
    elif schedule in WRITER_CRASHES:
        barrier = "transaction_staged" if schedule == "writer_before_commit" else "transaction_committed"
        expected += [("B", barrier), ("B", "sigkill_sent"), ("B", "ready"), ("A", "published"),
                     ("B", "revoked_ack"), ("B", "revoked_ack")]
    else:
        expected += [("A", "release_locked"), ("B", "writer_busy")]
        if schedule != "crash_before_publish":
            expected.append(("A", "published"))
        if crash:
            expected.append(("A", "sigkill_sent"))
        expected.append(("B", "revoked_ack"))
        if crash:
            expected.append(("A", "ready"))
    expected += [("A", "published"), ("B", "published")]
    if schedule == REGRANT:
        for event in ("regranted", "revoked_ack", "revoked_ack"):
            expected += [("B", event), ("B", "published")]
    expected.append(("B", "published"))
    assert [(r["worker"], r["event"]) for r in rows] == expected
    assert all(x["monotonic_ns"] < y["monotonic_ns"] for x, y in zip(rows, rows[1:]))
    a, b, prepared = rows[:3]
    assert a["pid"] != b["pid"] and a["connection"] != b["connection"]
    identity = {r["worker"]: (r["pid"], r["connection"]) for r in (a, b)}
    for row in rows[2:]:
        key = (row["pid"], row["connection"])
        if row["event"] == "sigkill_sent":
            assert row["exit_code"] == -signal.SIGKILL
        if row["event"] == "ready":
            assert row["worker"] == ("A" if crash else "B")
            assert all(row["pid"] != pid and row["connection"] != conn for pid, conn in identity.values())
            assert all(a[k] == b[k] == row[k] for k in ("database", "artifact", "session"))
            assert a["audience"] == b["audience"] == "Public"
            assert row["audience"] == ("Public" if schedule == "writer_before_commit" else "Finance")
            identity[row["worker"]] = key
        assert key == identity[row["worker"]]
    assert (prepared["offset"], prepared["length"], prepared["prepared_bytes"]) == (5, 1, CHUNK)
    if schedule in WRITER_CRASHES:
        attempt = next(r for r in rows if r["event"] in ("transaction_staged", "transaction_committed"))
        retry, duplicate = [r for r in rows if r["event"] == "revoked_ack"]
        committed = schedule == "writer_after_commit"
        assert retry["outcome"] == ("replayed" if committed else "applied") and duplicate["outcome"] == "replayed"
        assert attempt["operation"] == retry["operation"] == duplicate["operation"]
        assert (attempt["receipt"] == retry["receipt"]) == committed
        assert retry["receipt"] == duplicate["receipt"]
        assert run["receipts"] == [[retry["operation"], a["artifact"], retry["receipt"]]]
    publications = [r for r in rows if r["event"] == "published"]
    ids = ["in_flight", "after_a", "after_b"]
    counts = [0, 0]
    if schedule == REGRANT:
        original, replay, fresh = [r for r in rows if r["event"] == "revoked_ack"]
        assert [r["outcome"] for r in (original, replay, fresh)] == ["applied", "replayed", "applied"]
        assert original["operation"] == replay["operation"] != fresh["operation"]
        assert original["receipt"] == replay["receipt"] != fresh["receipt"]
        assert next(r["artifact"] for r in rows if r["event"] == "regranted") == b["artifact"]
        assert sorted(run["receipts"]) == sorted([r["operation"], b["artifact"], r["receipt"]] for r in (original, fresh))
        ids.extend(["regranted", "after_replay", "after_fresh"])
        counts.extend([CHUNK, CHUNK, 0])
    ids.append("finance")
    counts.append(CHUNK)
    assert set(run["deliveries"]) == set(ids)
    if schedule == "crash_before_publish":
        lost = run["deliveries"]["in_flight"]
        assert lost == dict(event="request_timeout", read_id="in_flight", connection=run["recipients"]["reader"]["connection"])
        ids = ids[1:]
    else:
        counts.insert(0, 0 if schedule in ("revoke_first", "writer_after_commit", REGRANT) else CHUNK)
    for row, read_id, count in zip(publications, ids, counts, strict=True):
        caller = "finance" if read_id == "finance" else "reader"
        receiver = run["recipients"][caller]
        delivery = run["deliveries"][read_id]
        assert delivery["event"] == "received"
        assert receiver["host"] != run["responders_host"] and receiver["connection"] == delivery["connection"]
        assert row["caller"] == caller and row["read_id"] == delivery["read_id"] == read_id
        assert row["content_bytes"] == delivery["wire_content_bytes"] == count
        expected_availability = "ARTIFACT_AVAILABILITY_" + ("AVAILABLE" if count else "HIDDEN")
        assert row["availability"] == delivery["availability"] == expected_availability


async def run(args):
    args.output.mkdir(mode=0o700)
    passwords = new_passwords()
    with broker(args, passwords) as port, reverse_ports(args.host, [port]) as (remote_port,):
        for schedule in SCHEDULES:
            result = await trial(args, schedule, port, remote_port, passwords)
            verify(result)
            path = args.output / schedule / "trace.json"
            path.write_text(json.dumps(result, indent=2) + "\n")
            print(f"{schedule} passed: {path}", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to check assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("worker", help=argparse.SUPPRESS)
    check = commands.add_parser("verify")
    check.add_argument("traces", nargs="+", type=Path)
    start = commands.add_parser("run")
    add_range_args(start)
    arguments = parser.parse_args()
    if arguments.command == "worker":
        asyncio.run(worker())
    elif arguments.command == "verify":
        for path in arguments.traces:
            verify(json.loads(path.read_text()))
            print(f"verified {path}")
    else:
        asyncio.run(run(arguments))
