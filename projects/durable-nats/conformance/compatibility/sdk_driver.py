#!/usr/bin/env python3
"""Run one compatibility operation in an isolated Python SDK source tree."""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
from pathlib import Path
from typing import Any


sys.dont_write_bytecode = True


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk-source", required=True)
    parser.add_argument(
        "--role",
        required=True,
        choices=(
            "echo-worker",
            "retained-worker",
            "run-echo",
            "start-retained",
            "inspect-retained",
            "settle-wait",
            "await-result",
        ),
    )
    parser.add_argument("--nats-url", required=True)
    parser.add_argument("--http-url", required=True)
    parser.add_argument("--group", required=True)
    parser.add_argument("--pid", required=True)
    parser.add_argument("--root-id")
    parser.add_argument("--wait-id")
    parser.add_argument("--value-json", default="null")
    parser.add_argument("--worker-label")
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    if args.role.endswith("worker") and not args.worker_label:
        parser.error("--worker-label is required for worker roles")
    if args.role in {"run-echo", "start-retained", "inspect-retained", "await-result"}:
        if not args.root_id:
            parser.error("--root-id is required for this role")
    if args.role in {"start-retained", "inspect-retained", "settle-wait"}:
        if not args.wait_id:
            parser.error("--wait-id is required for this role")
    return args


def load_sdk(source: Path) -> tuple[Any, Any, str | None]:
    sys.path.insert(0, str(source))
    from durable_nats_sdk import wire
    from durable_nats_sdk.client import Client
    from durable_nats_sdk.durable import _make_envelope

    return Client, _make_envelope, getattr(wire, "PYTHON_SDK_VERSION", None)


def emit(payload: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(payload, sort_keys=True) + "\n")
    sys.stdout.flush()


async def connect(args: argparse.Namespace) -> tuple[Any, Any, str | None]:
    Client, make_envelope, version = load_sdk(Path(args.sdk_source))
    client = await Client.connect(
        args.nats_url,
        args.http_url,
        group=args.group,
        pid=args.pid,
    )
    return client, make_envelope, version


async def task_state(client: Any, make_envelope: Any, task_id: str) -> str:
    response = await client._network.send(
        make_envelope("task.get", {"id": task_id})
    )
    return str(response.data["task"]["state"])


async def wait_for_task_state(
    client: Any,
    make_envelope: Any,
    task_id: str,
    expected: str,
    timeout: float,
) -> str:
    deadline = asyncio.get_running_loop().time() + timeout
    state = await task_state(client, make_envelope, task_id)
    while state != expected:
        if state in {"resolved", "fulfilled", "rejected"}:
            raise AssertionError(f"task reached terminal state {state}")
        if asyncio.get_running_loop().time() >= deadline:
            raise TimeoutError(f"task did not reach {expected}: {state}")
        await asyncio.sleep(0.05)
        state = await task_state(client, make_envelope, task_id)
    return state


async def run_worker(args: argparse.Namespace) -> None:
    client, _make_envelope, version = await connect(args)
    worker = client.worker()
    if args.role == "echo-worker":

        def echo(_ctx: Any, value: Any) -> Any:
            return {"worker": args.worker_label, "value": value}

        worker.register("compat_old_sdk_echo", echo)
    else:

        def retained(ctx: Any, wait_id: str) -> Any:
            decision = yield ctx.lfc.run("compat_remote_decision")
            return {"decision": decision, "completedBy": args.worker_label}

        worker.register("compat_old_sdk_retained", retained)

    task = asyncio.create_task(worker.start())
    try:
        deadline = asyncio.get_running_loop().time() + args.timeout
        while getattr(worker, "_subscription", None) is None:
            if task.done():
                raise RuntimeError(f"worker failed to start: {task.exception()}")
            if asyncio.get_running_loop().time() >= deadline:
                raise TimeoutError("worker did not subscribe")
            await asyncio.sleep(0.05)
        emit({"event": "ready", "role": args.role, "sdkVersion": version})
        await task
    finally:
        if not task.done():
            task.cancel()
        await asyncio.gather(task, return_exceptions=True)
        await client.close()


async def run_echo(args: argparse.Namespace) -> None:
    client, make_envelope, version = await connect(args)
    try:
        value = json.loads(args.value_json)
        handle = await client.workflows.start(
            args.root_id, "compat_old_sdk_echo", [value]
        )
        result = await asyncio.wait_for(handle.result(), timeout=args.timeout)
        final_task_state = await task_state(client, make_envelope, args.root_id)
        final_promise = await client.workflows.get(args.root_id)
        assert final_promise.state == "resolved", final_promise.state
        assert final_task_state in {"resolved", "fulfilled"}, final_task_state
        emit(
            {
                "role": args.role,
                "sdkVersion": version,
                "result": result,
                "finalState": final_promise.state,
                "taskState": final_task_state,
            }
        )
    finally:
        await client.close()


async def start_retained(args: argparse.Namespace) -> None:
    client, make_envelope, version = await connect(args)
    try:
        wait = await client.promises.create(
            args.wait_id,
            tags={"workflow:external": "true"},
        )
        assert wait.tags.get("workflow:external") == "true", wait.tags
        await client.workflows.start(
            args.root_id,
            "compat_old_sdk_retained",
            [args.wait_id],
        )
        state = await wait_for_task_state(
            client,
            make_envelope,
            args.root_id,
            "suspended",
            args.timeout,
        )
        retained_wait = await client.promises.get(args.wait_id)
        workflow = await client.workflows.get(args.root_id)
        assert retained_wait.is_pending, retained_wait.state
        assert workflow.is_pending, workflow.state
        emit(
            {
                "role": args.role,
                "sdkVersion": version,
                "taskState": state,
                "waitState": retained_wait.state,
                "workflowState": workflow.state,
            }
        )
    finally:
        await client.close()


async def inspect_retained(args: argparse.Namespace) -> None:
    client, make_envelope, version = await connect(args)
    try:
        state = await task_state(client, make_envelope, args.root_id)
        workflow = await client.workflows.get(args.root_id)
        wait = await client.promises.get(args.wait_id)
        emit(
            {
                "role": args.role,
                "sdkVersion": version,
                "taskState": state,
                "waitState": wait.state,
                "workflowState": workflow.state,
            }
        )
    finally:
        await client.close()


async def settle_wait(args: argparse.Namespace) -> None:
    client, _make_envelope, version = await connect(args)
    try:
        wait = await client.promises.resolve(
            args.wait_id,
            json.loads(args.value_json),
        )
        assert wait.is_resolved, wait.state
        emit(
            {
                "role": args.role,
                "sdkVersion": version,
                "waitState": wait.state,
            }
        )
    finally:
        await client.close()


async def await_result(args: argparse.Namespace) -> None:
    client, make_envelope, version = await connect(args)
    try:
        handle = client.promises.handle(args.root_id)
        result = await asyncio.wait_for(handle.result(), timeout=args.timeout)
        final_task_state = await task_state(client, make_envelope, args.root_id)
        final_promise = await client.workflows.get(args.root_id)
        assert final_promise.state == "resolved", final_promise.state
        assert final_task_state in {"resolved", "fulfilled"}, final_task_state
        emit(
            {
                "role": args.role,
                "sdkVersion": version,
                "result": result,
                "finalState": final_promise.state,
                "taskState": final_task_state,
            }
        )
    finally:
        await client.close()


async def run(args: argparse.Namespace) -> None:
    if args.role in {"echo-worker", "retained-worker"}:
        await run_worker(args)
    elif args.role == "run-echo":
        await run_echo(args)
    elif args.role == "start-retained":
        await start_retained(args)
    elif args.role == "inspect-retained":
        await inspect_retained(args)
    elif args.role == "settle-wait":
        await settle_wait(args)
    elif args.role == "await-result":
        await await_result(args)
    else:
        raise ValueError(args.role)


def main() -> int:
    args = parse_args()
    asyncio.run(run(args))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
