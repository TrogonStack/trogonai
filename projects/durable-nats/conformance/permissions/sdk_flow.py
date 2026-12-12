#!/usr/bin/env python3
"""Public Python SDK flows used by the broker permission check."""

from __future__ import annotations

import argparse
import asyncio
import json
import logging
from typing import Any

import nats

from durable_nats_sdk import Client
from durable_nats_sdk.network import NatsNetwork


def emit(payload: dict[str, Any]) -> None:
    print(json.dumps(payload, sort_keys=True), flush=True)


async def connect_nats(url: str, origin: str, pid: str) -> Client:
    network = await NatsNetwork.connect(url, origin)
    return Client(network, origin, pid)


async def connect_http(url: str, http_url: str, group: str, pid: str) -> Client:
    return await Client.connect(url, http_url, group=group, pid=pid)


async def wait_subscribed(worker: Any, task: asyncio.Task[Any]) -> None:
    for _ in range(300):
        if worker._subscription is not None:
            return
        if task.done():
            await task
            raise RuntimeError("worker stopped before subscribing")
        await asyncio.sleep(0.1)
    raise TimeoutError("worker did not subscribe")


async def run_worker(args: argparse.Namespace) -> None:
    if args.transport == "nats":
        client = await connect_nats(args.nats_url, args.group, "permission-worker")
    else:
        client = await connect_http(
            args.nats_url, args.http_url, args.group, "permission-worker"
        )
    worker = client.worker()

    async def echo(_ctx: Any, value: Any) -> Any:
        return value

    async def paced(_ctx: Any) -> str:
        await asyncio.sleep(args.work_seconds)
        return "heartbeat-observed"

    worker.register("permission_echo", echo)
    worker.register("permission_paced", paced)
    task = asyncio.create_task(worker.start())
    try:
        await wait_subscribed(worker, task)
        emit({"event": "ready", "transport": args.transport})
        await asyncio.Event().wait()
    finally:
        task.cancel()
        try:
            await task
        except BaseException:
            pass
        await client.close()


async def run_client(args: argparse.Namespace) -> None:
    started = asyncio.get_running_loop().time()
    if args.transport == "nats":
        client = await connect_nats(args.nats_url, args.group, "permission-client")
    else:
        client = await connect_http(
            args.nats_url, args.http_url, args.group, "permission-client"
        )

    result: dict[str, Any] = {
        "event": "client-result",
        "transport": args.transport,
        "pollingOnly": bool(args.poll),
    }
    try:
        root_id = f"{args.id}-echo"
        handle = await client.workflows.start(
            root_id, "permission_echo", ["broker-boundary"]
        )
        if args.poll:
            deadline = asyncio.get_running_loop().time() + 90
            while True:
                promise = await client.workflows.get(root_id)
                if promise.is_settled:
                    if not promise.is_resolved:
                        raise AssertionError(f"polled promise state: {promise.state}")
                    value = client.promises._codec.decode(promise.value)
                    break
                if asyncio.get_running_loop().time() >= deadline:
                    raise TimeoutError("polled workflow did not settle")
                await asyncio.sleep(0.2)
        else:
            value = await asyncio.wait_for(handle.result(), timeout=90)
        if value != "broker-boundary":
            raise AssertionError(f"unexpected echo result: {value!r}")
        result["echo"] = value

        await client.promises.create(f"{args.id}-settle", {"purpose": "permission-check"})
        await client.promises.resolve(f"{args.id}-settle", {"approved": True})
        settled = await client.promises.get(f"{args.id}-settle")
        if not settled.is_resolved:
            raise AssertionError(f"client settlement state: {settled.state}")
        result["clientSettlement"] = settled.state

        if args.exercise_heartbeat:
            paced = await client.workflows.start(
                f"{args.id}-paced", "permission_paced", []
            )
            paced_value = await asyncio.wait_for(paced.result(), timeout=90)
            if paced_value != "heartbeat-observed":
                raise AssertionError(f"unexpected paced result: {paced_value!r}")
            result["paced"] = paced_value

        result["passed"] = True
    except Exception as exc:
        result["passed"] = False
        result["error"] = f"{type(exc).__name__}: {exc}"
    finally:
        result["durationMs"] = int((asyncio.get_running_loop().time() - started) * 1000)
        await client.close()
    emit(result)


async def run_negative(args: argparse.Namespace) -> None:
    errors: list[str] = []

    async def on_error(error: Exception) -> None:
        errors.append(str(error))

    nc = await nats.connect(args.nats_url, error_cb=on_error)
    subject = "$JS.API.STREAM.CREATE.PERMISSION_PROBE"
    try:
        payload = json.dumps(
            {"name": "PERMISSION_PROBE", "subjects": ["permission.probe"]}
        ).encode()
        await nc.publish(subject, payload)
        await nc.flush()
        for _ in range(100):
            if any("Permissions Violation" in error for error in errors):
                break
            await asyncio.sleep(0.1)
    finally:
        await nc.close()

    lowered_subject = subject.lower()
    denied = any(
        "permissions violation" in error.lower() and lowered_subject in error.lower()
        for error in errors
    )
    emit(
        {
            "event": "negative-result",
            "subject": subject,
            "denied": denied,
            "errors": errors,
            "passed": denied,
        }
    )


def main() -> None:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)

    worker = sub.add_parser("worker")
    worker.add_argument("--transport", choices=["nats", "connect"], required=True)
    worker.add_argument("--nats-url", required=True)
    worker.add_argument("--http-url", required=True)
    worker.add_argument("--group", required=True)
    worker.add_argument("--work-seconds", type=float, default=17.0)
    worker.set_defaults(fn=run_worker)

    client = sub.add_parser("client")
    client.add_argument("--transport", choices=["nats", "connect"], required=True)
    client.add_argument("--nats-url", required=True)
    client.add_argument("--http-url", required=True)
    client.add_argument("--group", required=True)
    client.add_argument("--id", required=True)
    client.add_argument("--exercise-heartbeat", action="store_true")
    client.add_argument("--poll", action="store_true")
    client.set_defaults(fn=run_client)

    negative = sub.add_parser("negative-stream-create")
    negative.add_argument("--nats-url", required=True)
    negative.set_defaults(fn=run_negative)

    args = parser.parse_args()
    logging.basicConfig(level=logging.DEBUG, stream=__import__("sys").stderr)
    asyncio.run(args.fn(args))


if __name__ == "__main__":
    main()
