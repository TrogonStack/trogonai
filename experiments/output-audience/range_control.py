"""Line-delimited JSON control channel shared by the range controllers, workers and remote readers."""
import asyncio
from contextlib import asynccontextmanager
import json
from math import ceil
import signal

from range_wire import encode


async def send(proc, value):
    line = encode(value) if isinstance(value, dict) else value.encode()
    proc.stdin.write(line + b"\n")
    await proc.stdin.drain()


async def receive(proc, event, timeout=60):
    """Read the next event, which must be `event` or one of the events in the set `event`."""
    line = await asyncio.wait_for(proc.stdout.readline(), timeout)
    if not line:
        raise RuntimeError(f"process {proc.pid} exited before {event}")
    value = json.loads(line)
    assert value["event"] in ({event} if isinstance(event, str) else event), (event, value)
    return value


async def call(proc, command, event):
    await send(proc, command)
    return await receive(proc, event)


@asynccontextmanager
async def peer(command, config, env=None, *, expected_exit=0):
    proc = await asyncio.create_subprocess_exec(*command, env=env, stdin=asyncio.subprocess.PIPE,
                                                stdout=asyncio.subprocess.PIPE)
    try:
        if config is not None:
            await send(proc, config)
        yield proc
        proc.stdin.close()
        assert await asyncio.wait_for(proc.wait(), 15) == expected_exit
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


async def dump_stacks(processes):
    """Ask live responders for thread stacks (SIGUSR1) and asyncio task stacks (SIGUSR2)."""
    for sig in (signal.SIGUSR1, signal.SIGUSR2):
        for proc in processes:
            if proc.returncode is None:
                proc.send_signal(sig)
    await asyncio.sleep(1)


def nearest_rank(values, q):
    """Nearest-rank quantile of an already sorted, non-empty sequence."""
    return values[ceil(len(values) * q) - 1]


def emit_samples(emit, samples, **finished):
    for index in range(0, len(samples), 128):
        emit(event="samples", values=samples[index:index+128])
    emit(event="finished", count=len(samples), **finished)


async def collect_samples(proc, block):
    """Read one block's streamed samples and return them with the closing `finished` message."""
    values = []
    while True:
        line = await asyncio.wait_for(proc.stdout.readline(), 60)
        if not line:
            raise RuntimeError("remote reader exited during load measurement")
        message = json.loads(line)
        if message["event"] == "finished":
            assert message["block"] == block and message["count"] == len(values)
            return values, message
        assert message["event"] == "samples"
        values.extend(message["values"])
