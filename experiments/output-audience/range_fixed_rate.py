"""Paired open-loop read and policy-command schedules for the range experiment."""
import asyncio
from collections import Counter
import time
from uuid import uuid4

from range_control import call, collect_samples, emit_samples, nearest_rank, receive, send

RATES = (100, 250, 400)
ROUNDS = 4
SECONDS = 5
SLOTS = 64
DEADLINE = 2
# The final command leaves the artifact Finance-only. Both event streams use one reader clock.
TICKS = [(500_000_000 + index * 100_000_000, "regrant" if index % 2 else "revoke") for index in range(39)]


def pairs():
    for repeat in range(ROUNDS):
        for index, rate in enumerate(RATES if repeat % 2 == 0 else reversed(RATES)):
            guards = ("writer", "shared") if (repeat + index) % 2 == 0 else ("shared", "writer")
            for guard in guards:
                yield repeat, rate, guard


async def offer_reads(block, rate, verify, emit):
    loop = asyncio.get_running_loop()
    # Schedule relative to one epoch. A slow reply never delays creation of the next offer.
    origin = loop.time() + .05
    samples = []
    slots = asyncio.Semaphore(SLOTS)
    waiting = peak_waiting = 0
    remote_acks = []

    def offset():
        return round((loop.time() - origin) * 1e9)

    async def offer(index, due):
        nonlocal waiting, peak_waiting
        key = f"{block}/{index}"
        created = offset()
        queued = slots.locked()
        if queued:
            waiting += 1
            peak_waiting = max(peak_waiting, waiting)
        dispatched = None
        deadline = origin + due / 1e9 + DEADLINE
        try:
            async with asyncio.timeout_at(deadline):
                try:
                    await slots.acquire()
                finally:
                    if queued:
                        waiting -= 1
                try:
                    if loop.time() >= deadline:
                        raise TimeoutError
                    dispatched = offset()
                    await verify(key)
                    outcome = "verified" if loop.time() <= deadline else "rpc_timeout"
                finally:
                    slots.release()
        except TimeoutError:
            outcome = "queue_timeout" if dispatched is None else "rpc_timeout"
        samples.append(dict(id=key, due_ns=due, created_ns=created, dispatched_ns=dispatched,
                            done_ns=offset(), queued=queued, outcome=outcome))

    async def ticks():
        for index, (due, action) in enumerate(TICKS):
            await asyncio.sleep(max(0, origin + due / 1e9 - loop.time()))
            emit(event="tick", block=block, index=index, action=action, due_ns=due, sent_ns=offset())

    async def observe_acks():
        for index in range(len(TICKS)):
            assert await asyncio.to_thread(input) == f"ack {block}/{index}"
            remote_acks.append(offset())

    async with asyncio.TaskGroup() as tasks:
        tasks.create_task(ticks())
        tasks.create_task(observe_acks())
        for index in range(rate * SECONDS):
            due = index * 1_000_000_000 // rate
            await asyncio.sleep(max(0, origin + due / 1e9 - loop.time()))
            tasks.create_task(offer(index, due))
    emit_samples(emit, samples, block=block, peak_waiting=peak_waiting, remote_acks=remote_acks)


async def fixed_blocks(reader, writer, workers):
    blocks = []
    for block, (repeat, rate, guard) in enumerate(pairs()):
        for proc in workers.values():
            await call(proc, "idle", "idle")
            assert (await call(proc, f"guard {guard}", "guard_selected"))["guard"] == guard
            await call(proc, "listen", "listening")
        if block:
            await call(writer, "regrant", "regranted")

        queue = asyncio.Queue()
        commands = []

        async def process_ticks():
            for _, action in TICKS:
                tick, arrived = await queue.get()
                started = time.monotonic_ns()
                if action == "revoke":
                    operation = str(uuid4())
                    ack = await call(writer, f"revoke {operation}", "revoked_ack")
                    assert ack["operation"] == operation and ack["outcome"] == "applied"
                else:
                    ack = await call(writer, "regrant", "regranted")
                ended = time.monotonic_ns()
                commands.append(dict(**tick, ack=ack, controller_queue_ns=started-arrived,
                                     controller_ack_ns=ended-arrived))
                await send(reader, f"ack {block}/{tick['index']}")

        await send(reader, dict(block=block, rate=rate))
        async with asyncio.TaskGroup() as group:
            group.create_task(process_ticks())
            for index, (due, action) in enumerate(TICKS):
                tick = await receive(reader, "tick")
                arrived = time.monotonic_ns()
                assert (tick["block"], tick["index"], tick["due_ns"], tick["action"]) == (block, index, due, action)
                queue.put_nowait((tick, arrived))

        samples, msg = await collect_samples(reader, block)
        reads = {sample["id"]: sample for sample in samples}
        assert len(reads) == len(samples) == rate * SECONDS
        for index in range(rate * SECONDS):
            assert reads[f"{block}/{index}"]["due_ns"] == index * 1_000_000_000 // rate
        for command, returned in zip(commands, msg["remote_acks"], strict=True):
            command["remote_ack_ns"] = returned - command["sent_ns"]
            assert command["remote_ack_ns"] >= command["controller_ack_ns"]
        probe = await call(reader, "probe", "checked")
        assert probe["block"] == block and probe["finance_bytes"] == 4 and probe["public_bytes"] == 0
        blocks.append(dict(block=block, repeat=repeat, rate=rate, guard=guard, reads=reads, commands=commands,
                           peak_waiting=msg["peak_waiting"], probe=probe,
                           revokes=[c["ack"] for c in commands if c["action"] == "revoke"]))
        print(f"pair {repeat+1}, {rate}/s, {guard}: {len(reads)} offers checked", flush=True)
    return blocks


def stats(blocks):
    def p95ms(values):
        values = sorted(values)
        return round(nearest_rank(values, .95) / 1e6, 3) if values else None

    rows = [r for b in blocks for r in b["reads"].values()]
    commands = [c for b in blocks for c in b["commands"] if c["action"] == "revoke"]
    outcomes = Counter(r["outcome"] for r in rows)
    assert outcomes.keys() <= {"verified", "queue_timeout", "rpc_timeout"}
    verified_in_window = sum(r["outcome"] == "verified" and r["done_ns"] <= SECONDS*1e9 for r in rows)
    elapsed_ns = sum(max(SECONDS*1e9, max(r["done_ns"] for r in b["reads"].values())) for b in blocks)
    return dict(offers=len(rows), verified=outcomes["verified"], verified_in_window=verified_in_window,
                queue_timeouts=outcomes["queue_timeout"], rpc_timeouts=outcomes["rpc_timeout"],
                verified_per_s=round(outcomes["verified"] * 1e9 / elapsed_ns, 2),
                queued=sum(r["queued"] for r in rows), peak_waiting=max(b["peak_waiting"] for b in blocks),
                outstanding_at_window_end=sum(r["done_ns"] > SECONDS*1e9 for r in rows),
                offer_lag_p95_ms=p95ms(r["created_ns"]-r["due_ns"] for r in rows),
                dispatch_lag_p95_ms=p95ms(r["dispatched_ns"]-r["due_ns"] for r in rows if r["dispatched_ns"] is not None),
                verified_latency_p95_ms=p95ms(r["done_ns"]-r["due_ns"] for r in rows if r["outcome"] == "verified"),
                revocations=len(commands), lock_p95_ms=p95ms(c["ack"]["lock_wait_ns"] for c in commands),
                commit_p95_ms=p95ms(c["ack"]["sqlite_commit_ns"] for c in commands),
                ack_p95_ms=p95ms(c["controller_ack_ns"] for c in commands),
                remote_ack_p95_ms=p95ms(c["remote_ack_ns"] for c in commands),
                policy_queue_p95_ms=p95ms(c["controller_queue_ns"] for c in commands),
                tick_lag_p95_ms=p95ms(c["sent_ns"]-c["due_ns"] for c in commands))


def fixed_summary(blocks, flush):
    # Every verified read flushed. A flush may also come from a dispatched read that timed out.
    required, dispatched = {"final_public_probe"}, set()
    for b in blocks:
        required.update({f"{b['block']}/public", f"{b['block']}/finance"})
        required.update(k for k, r in b["reads"].items() if r["outcome"] == "verified")
        dispatched.update(k for k, r in b["reads"].items() if r["dispatched_ns"] is not None)
    assert required <= flush.keys() <= required | dispatched
    summary = []
    for rate in RATES:
        for guard in ("writer", "shared"):
            group = [b for b in blocks if b["rate"] == rate and b["guard"] == guard]
            assert len(group) == ROUNDS
            summary.append(dict(rate=rate, guard=guard, **stats(group), rounds=[stats([b]) for b in group]))
    return summary
