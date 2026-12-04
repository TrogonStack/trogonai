"""Measure SQLite revocation wait while remote Finance reads use the broker flush guard."""
import argparse
import asyncio
from concurrent.futures import ProcessPoolExecutor
from contextlib import AsyncExitStack, closing
import json
from multiprocessing import get_context
from pathlib import Path
import platform
import random
import sqlite3
import sys
import time
from uuid import uuid4

from cross_host import remote_env, reverse_ports
from range_control import call, collect_samples, dump_stacks, nearest_rank, peer, receive, send
from range_experiment import (REVOCATIONS, RangeStore, add_range_args, broker, new_passwords, recipient_command,
                              recipient_config)
from range_fixed_rate import fixed_blocks, fixed_summary
from range_wire import Contract

WORKERS = 4
SAMPLES = 12
# Each level occupies each position once across the four rounds.
LEVELS = [0, 1, 64, 8, 1, 8, 0, 64, 8, 64, 1, 0, 64, 0, 8, 1]


def milliseconds(durations):
    values = sorted(durations)
    if not values:
        return None
    return {label: round(nearest_rank(values, q) / 1e6, 4) for label, q in [("p50", .5), ("p95", .95), ("max", 1)]}


async def result_block(remote, block):
    values, finished = await collect_samples(remote, block)
    samples = dict(values)
    assert len(samples) == len(values)
    assert all(key.startswith(f"{block}/") and duration > 0 for key, duration in values)
    return dict(elapsed_ns=finished["elapsed_ns"], reads=samples)


def summarize(blocks, flush):
    remote_ids = {key for block in blocks for key in block["reads"]}
    assert remote_ids | {"final_public_probe"} == flush.keys()
    summary = []
    for level in sorted(set(LEVELS)):
        selected = [block for block in blocks if block["concurrency"] == level]
        revokes = [sample for block in selected for sample in block["revokes"]]
        reads = {k: v for block in selected for k, v in block["reads"].items()}
        assert len(revokes) == LEVELS.count(level) * SAMPLES and bool(reads) == bool(level)
        summary.append(dict(concurrency=level, revocations=len(revokes), verified_reads=len(reads),
                            verified_reads_per_second=len(reads) * 1e9 / sum(b["elapsed_ns"] for b in selected),
                            busy=sum(r["first_lock_attempt"] == "busy" for r in revokes),
                            lock_wait_ms=milliseconds(r["lock_wait_ns"] for r in revokes),
                            writer_transaction_ms=milliseconds(r["commit_ns"] for r in revokes),
                            controller_ack_ms=milliseconds(r["controller_ack_ns"] for r in revokes),
                            verified_read_ms=milliseconds(reads.values()),
                            broker_flush_ms=milliseconds(flush[k] for k in reads)))
    return summary


def wait_for_pending(database, artifact):
    # SQLite can share an existing POSIX read lock among connections in one process.
    deadline = time.monotonic() + 5
    with closing(sqlite3.connect(database, timeout=0)) as probe:
        while time.monotonic() < deadline:
            try:
                probe.execute("SELECT audience FROM artifacts WHERE id=?", (artifact,)).fetchone()
            except sqlite3.OperationalError as exc:
                if exc.sqlite_errorcode == sqlite3.SQLITE_BUSY:
                    return
                raise
            time.sleep(.001)
    raise RuntimeError("writer did not reach commit while the reader held its transaction")


async def blocked_commit(writer, store, journal):
    operation = str(uuid4())
    ack = None
    with closing(sqlite3.connect(store.database)) as holder, holder:
        holder.execute("BEGIN")
        query = "SELECT audience FROM artifacts WHERE id=?"
        assert holder.execute(query, (store.artifact,)).fetchone() == ("Public",)
        await send(writer, f"revoke {operation}")
        if journal == "wal":
            # A WAL commit does not wait for readers. This open snapshot still sees the old audience.
            ack = await receive(writer, "revoked_ack")
            assert holder.execute(query, (store.artifact,)).fetchone() == ("Public",)
        else:
            # In rollback-journal mode a pending exclusive lock bars new readers while this one finishes.
            with ProcessPoolExecutor(1, mp_context=get_context("spawn")) as pool:
                await asyncio.get_running_loop().run_in_executor(pool, wait_for_pending, store.database, store.artifact)
    if ack is None:
        ack = await receive(writer, "revoked_ack")
    assert ack["operation"] == operation and ack["first_lock_attempt"] == "immediate" and ack["outcome"] == "applied"
    await call(writer, "regrant", "regranted")
    return ack


async def two_reader_control(writer, store, worker_peer, remote, journal):
    trace = []

    async def observe(process, event):
        row = await receive(process, event)
        trace.append(row)
        return row

    async def release(process):
        await send(process, "resume_locked")
        published = await observe(process, "published")
        await observe(process, "released")
        return published

    async with (worker_peer("first", "two_readers", "shared") as first,
                worker_peer("last", "two_readers", "shared") as last):
        first_ready = await observe(first, "ready")
        last_ready = await observe(last, "ready")
        assert first_ready["pid"] != last_ready["pid"] and first_ready["database"] == last_ready["database"]
        await call(first, "listen", "listening")
        async with remote("reader", "two_readers") as reader:
            first_pause = await observe(first, "before_flush")
            await call(last, "listen", "listening")
            await send(reader, "start_last")
            last_pause = await observe(last, "before_flush")
            assert [r["read_id"] for r in (first_pause, last_pause)] == ["first", "last"]
            assert first_pause["content_bytes"] == last_pause["content_bytes"] == 4
            operation = str(uuid4())
            await send(writer, f"revoke {operation}")
            if journal == "wal":
                # Negative control: the commit does not wait, so both public replies flush after the ack.
                ack = await observe(writer, "revoked_ack")
                still_pending = None
                resume = time.monotonic_ns()
                await release(first)
                final_flush = await release(last)
                assert ack["monotonic_ns"] < resume < final_flush["monotonic_ns"]
            else:
                # This controller is a different process from all three lock holders.
                await asyncio.to_thread(wait_for_pending, store.database, store.artifact)
                await release(first)
                await asyncio.to_thread(wait_for_pending, store.database, store.artifact)
                still_pending = time.monotonic_ns()
                await asyncio.sleep(.25)
                await asyncio.to_thread(wait_for_pending, store.database, store.artifact)
                resume = time.monotonic_ns()
                final_flush = await release(last)
                ack = await observe(writer, "revoked_ack")
                assert still_pending < resume < final_flush["monotonic_ns"] < ack["monotonic_ns"]
            assert ack["operation"] == operation and ack["outcome"] == "applied"
            public = await call(reader, "after_ack", "checked")
            assert public["verified_bytes"] == [4, 4] and public["after_ack_bytes"] == 0
        async with remote("finance", "worker_ordering") as finance:
            ready = await receive(finance, "ready")
            allowed = await call(finance, "finance", "received")
            assert public["host"] == ready["host"] != platform.node() and allowed["wire_content_bytes"] == 4
    await call(writer, "regrant", "regranted")
    return dict(trace=trace, pending_after_first_ns=still_pending, resume_last_ns=resume,
                public=public, finance=allowed, ack=ack)


async def closed_loop(reader, writer):
    blocks = []
    jitter = random.Random(7431)
    for block, level in enumerate(LEVELS):
        assert (await call(reader, "start", "running"))["block"] == block
        revokes = []
        for index in range(SAMPLES):
            if block or index:
                await call(writer, "regrant", "regranted")
            await asyncio.sleep(jitter.uniform(.06, .14))
            operation = str(uuid4())
            start = time.monotonic_ns()
            await send(writer, f"revoke {operation}")
            ack = await receive(writer, "revoked_ack")
            ack["controller_ack_ns"] = time.monotonic_ns() - start
            assert ack["operation"] == operation and ack["outcome"] == "applied"
            revokes.append(ack)
        await send(reader, "stop")
        measured = await result_block(reader, block)
        blocks.append(dict(concurrency=level, revokes=revokes, **measured))
        print(f"block {block+1}/{len(LEVELS)}: concurrency {level}, {len(measured['reads'])} verified reads", flush=True)
    return blocks


async def run(args):
    args.output.mkdir(mode=0o700)
    store = RangeStore(args, Contract(args.descriptor))
    with closing(sqlite3.connect(store.database)) as db:
        db.execute(REVOCATIONS)
        # The journal mode is a property of the database file, so every connection inherits it.
        assert db.execute(f"PRAGMA journal_mode={args.journal}").fetchone() == (args.journal,)
    passwords = new_passwords()
    identities = []
    with broker(args, passwords) as port, reverse_ports(args.host, [port]) as (remote_port,):
        def remote(caller, experiment):
            cfg = recipient_config(store, caller, remote_port, passwords[caller], anchor=store.anchor,
                                   experiment=experiment, levels=LEVELS, read_ids=["finance"])
            if experiment == "fixed_rate":
                cfg["public_password"] = passwords["reader"]
            return peer(recipient_command(args), cfg, env=remote_env(args))

        def worker_peer(name, schedule, guard=args.guard):
            cfg = dict(directory=str(args.output), descriptor=args.descriptor, schedule=schedule, guard=guard,
                       journal=args.journal, lock_wait=args.lock_wait, worker=name,
                       password=passwords["service"], port=port)
            return peer([sys.executable, str(Path(__file__).with_name("range_ordering.py")), "worker"], cfg)

        async with AsyncExitStack() as stack:
            writer = await stack.enter_async_context(worker_peer("B", "contention"))
            identities.append(await receive(writer, "ready"))
            shared_control = None
            if args.guard == "shared" or args.fixed_rate:
                shared_control = await two_reader_control(writer, store, worker_peer, remote, args.journal)
                print("Two-reader control: WAL acknowledged revocation before both public flushes"
                      if args.journal == "wal" else "Two-reader cutoff and delayed flush passed", flush=True)
            workers = {}
            for index in range(WORKERS):
                name = f"read-{index}"
                process = await stack.enter_async_context(worker_peer(name, "contention"))
                identities.append(await receive(process, "ready"))
                workers[name] = process
                await call(process, "listen", "listening")
            try:
                commit_control = await blocked_commit(writer, store, args.journal)
                async with remote("finance", "fixed_rate" if args.fixed_rate else "contention") as reader:
                    client = await receive(reader, "ready")
                    assert client["host"] != platform.node()
                    if args.fixed_rate:
                        blocks = await fixed_blocks(reader, writer, workers)
                    else:
                        blocks = await closed_loop(reader, writer)
                async with remote("reader", "contention_revoked") as reader:
                    probe = await receive(reader, "hidden")
                    assert probe["host"] == client["host"] and probe["content_bytes"] == 0
                for process in workers.values():
                    await call(process, "drain", "drained")
            except Exception:
                # A lost reply or failed check leaves evidence of where each responder was waiting.
                await dump_stacks([writer, *workers.values()])
                raise

    flush = {}
    served = {}
    for name in workers:
        samples = json.loads((args.output / f"flush-{name}.json").read_text())
        assert not flush.keys() & samples.keys()
        flush.update(samples)
        served[name] = len(samples)
    assert all(count > 0 for count in served.values())
    with closing(sqlite3.connect(store.database)) as db:
        rows = db.execute("SELECT operation, receipt FROM revocations WHERE artifact=?", (store.artifact,)).fetchall()
        all_acks = [commit_control] + [r for b in blocks for r in b["revokes"]]
        if shared_control:
            all_acks.append(shared_control["ack"])
        assert sorted(rows) == sorted((r["operation"], r["receipt"]) for r in all_acks)
        assert db.execute("SELECT audience FROM artifacts WHERE id=?", (store.artifact,)).fetchone() == ("Finance",)
    summary = fixed_summary(blocks, flush) if args.fixed_rate else summarize(blocks, flush)
    evidence = dict(guard="paired" if args.fixed_rate else args.guard, journal=args.journal,
                    lock_wait=args.lock_wait, two_readers=shared_control,
                    producer_host=platform.node(), responders=identities, client=client, final_public_probe=probe,
                    served=served, commit_control=commit_control, blocks=blocks, summary=summary)
    (args.output / "run.json").write_text(json.dumps(evidence) + "\n")
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to check assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    add_range_args(parser)
    load = parser.add_mutually_exclusive_group()
    load.add_argument("--fixed-rate", action="store_true", help="run adjacent writer/shared fixed-rate pairs")
    load.add_argument("--guard", choices=("writer", "shared"), default="writer", help="closed-loop guard")
    parser.add_argument("--journal", choices=("delete", "wal"), default="delete",
                        help="SQLite journal mode for the policy database")
    parser.add_argument("--lock-wait", choices=("busy-handler", "poll"), default="poll",
                        help="wait for SQLite locks in its blocking busy handler or in short async retries")
    asyncio.run(run(parser.parse_args()))
