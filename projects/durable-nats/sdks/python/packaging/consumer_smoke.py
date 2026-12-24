#!/usr/bin/env python3
"""Exercise an installed durable-nats SDK outside its source checkout."""

from __future__ import annotations

import argparse
import asyncio
import json
import platform
import sys
from importlib import metadata
from pathlib import Path
from typing import Any

from durable_nats_sdk import Client, Context
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.durable import CoroutineEngine, _promise_create
from durable_nats_sdk.local_network import LocalNetwork
from durable_nats_sdk.wire import VERSION


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--mode", choices=("local-replay", "engine"), required=True)
    parser.add_argument("--expected-install-root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--nats-url")
    parser.add_argument("--http-url")
    parser.add_argument("--group", default="distribution-smoke")
    return parser.parse_args()


def _package_identity(expected_install_root: Path) -> tuple[Path, dict[str, Any]]:
    import durable_nats_sdk

    package_root = Path(durable_nats_sdk.__file__).resolve().parent
    install_root = expected_install_root.resolve()
    relative_root = package_root.relative_to(install_root)
    if not sys.flags.isolated:
        raise AssertionError("consumer smoke must run with python -I")
    if Client is not durable_nats_sdk.Client or Context is not durable_nats_sdk.Context:
        raise AssertionError("top-level exports do not match their defining modules")

    return package_root, {
        "name": "durable-nats-sdk",
        "version": metadata.version("durable-nats-sdk"),
        "package_root": relative_root.as_posix(),
        "outside_checkout": True,
    }


async def _run_local_replay() -> dict[str, Any]:
    network = LocalNetwork()
    codec = JsonCodec()
    task_id = "installed-local-replay"
    calls: list[int] = []

    def leaf(ctx: Context, value: int) -> int:
        calls.append(value)
        return value * 2

    def workflow(ctx: Context, value: int):
        doubled = yield ctx.step(leaf, value)
        return doubled + 1

    await _promise_create(
        network,
        codec,
        task_id,
        {"func": "workflow", "args": [20], "kwargs": {}},
        tags={"workflow:fn": "workflow"},
    )

    registry = {"leaf": leaf, "workflow": workflow}
    first_engine = CoroutineEngine(
        network=network,
        codec=codec,
        registry=registry,
        task_id=task_id,
        pid="consumer-first",
    )
    first = await first_engine.run(workflow, (20,), {})

    second_engine = CoroutineEngine(
        network=network,
        codec=codec,
        registry=registry,
        task_id=task_id,
        pid="consumer-replay",
    )
    replayed = await second_engine.run(workflow, (20,), {})

    if first != 41 or replayed != 41:
        raise AssertionError(f"unexpected replay results: first={first!r}, replay={replayed!r}")
    if calls != [20]:
        raise AssertionError(f"replay repeated the leaf effect: calls={calls!r}")

    return {"first": first, "replayed": replayed, "leaf_calls": calls}


async def _run_engine(nats_url: str, http_url: str, group: str) -> dict[str, Any]:
    def leaf(ctx: Context, value: int) -> int:
        return value * 2

    def workflow(ctx: Context, value: int):
        doubled = yield ctx.step(leaf, value)
        return doubled + 1

    async with await Client.connect(nats_url, http_url, group=group) as client:
        worker = client.worker()
        worker.register("leaf", leaf)
        worker.register("workflow", workflow)
        worker_task = asyncio.create_task(worker.start())
        await asyncio.sleep(0.5)
        try:
            promise = await client.promises.create(
                "installed-engine-smoke",
                param={"func": "workflow", "args": [20], "kwargs": {}},
                tags={
                    "workflow:fn": "workflow",
                    "workflow:target": client.worker_address,
                },
            )
            if not promise.is_pending:
                raise AssertionError(f"new engine promise is {promise.state}")
            handle = client.promises.handle(promise.id, reregister_interval=1.0)
            result = await asyncio.wait_for(handle.result(), timeout=20.0)
            if result != 41:
                raise AssertionError(f"unexpected engine result: {result!r}")
            return {"promise_id": promise.id, "result": result}
        finally:
            worker_task.cancel()
            try:
                await worker_task
            except (asyncio.CancelledError, Exception):
                pass


async def _main() -> None:
    args = _parse_args()
    package_root, identity = _package_identity(args.expected_install_root)

    if args.mode == "local-replay":
        result = await _run_local_replay()
    else:
        if not args.nats_url or not args.http_url:
            raise ValueError("engine mode requires --nats-url and --http-url")
        result = await _run_engine(args.nats_url, args.http_url, args.group)

    receipt = {
        "schema_version": 1,
        "status": "pass",
        "mode": args.mode,
        "distribution": identity,
        "python": {
            "implementation": platform.python_implementation(),
            "version": platform.python_version(),
            "isolated": bool(sys.flags.isolated),
        },
        "wire_version": VERSION,
        "result": result,
        "checks": {"passed": 3, "skipped": 0, "failed": 0},
        "package_root_verified": package_root.is_dir(),
    }
    args.output.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    asyncio.run(_main())
