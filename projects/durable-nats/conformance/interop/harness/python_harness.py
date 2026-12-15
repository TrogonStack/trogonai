#!/usr/bin/env python3
"""Interoperability harness for the Python SDK.

Subcommands:
  worker  --nats URL --http URL --group GROUP
  client  --nats URL --http URL --group GROUP --worker-sdk SDK --scenario SCENARIO --id ID
          [--codec native|standard] [--request-transport connect|nats]
  replay  --nats URL --http URL --root-id ID
  signal  --nats URL --http URL --group GROUP --steps JSON

Every subcommand writes one JSON object to stdout. Worker readiness is a JSON
line; the final client/replay result is a JSON line.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import json
import time
from typing import Any

from durable_nats_sdk.client import Client
from durable_nats_sdk.codec import JsonCodec
from durable_nats_sdk.errors import ServerError, signal_error_code
from durable_nats_sdk.network import NatsNetwork, worker_address
from durable_nats_sdk.signals import Signals
from durable_nats_sdk.wire import Value


def _emit(payload: dict[str, Any]) -> None:
    print(json.dumps(payload, sort_keys=True), flush=True)


class StandardJsonCodec(JsonCodec):
    """JSON followed by padded standard base64, matching the Rust codec."""

    def encode(self, value: Any) -> Value:
        raw = json.dumps(value, separators=(",", ":")).encode("utf-8")
        return Value(data=base64.b64encode(raw).decode("ascii"))

    def decode(self, v: Value) -> Any:
        if v.data is None:
            return None
        return json.loads(base64.b64decode(v.data).decode("utf-8"))


class SignalCodec(JsonCodec):
    """Signal receive codec that also retains the wire Value for evidence."""

    def __init__(self, standard: bool = False) -> None:
        super().__init__()
        self.standard = standard
        self.last_value: Value | None = None

    def decode(self, v: Value) -> Any:
        self.last_value = v
        if self.standard:
            if v.data is None:
                return None
            return json.loads(base64.b64decode(v.data).decode("utf-8"))
        return super().decode(v)


def _signal_value(payload: Any, headers: dict[str, str], codec_mode: str) -> Value:
    raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    if codec_mode == "standard":
        data = base64.b64encode(raw).decode("ascii")
    else:
        data = base64.urlsafe_b64encode(raw).rstrip(b"=").decode()
    value: dict[str, Any] = {"data": data}
    if headers:
        value["headers"] = headers
    return Value.model_validate(value)


def _signal_receipt(receipt: Any) -> dict[str, Any]:
    result = {
        "inbox": receipt.inbox,
        "signal": receipt.signal,
        "messageId": receipt.message_id,
        "sequence": receipt.sequence,
        "state": receipt.state,
        "payloadHash": receipt.payload_hash,
        "acceptedAt": receipt.accepted_at,
        "deliveryCount": receipt.delivery_count,
        "generation": receipt.generation,
    }
    if receipt.timeout_at is not None:
        result["timeoutAt"] = receipt.timeout_at
    if receipt.delivered_at is not None:
        result["deliveredAt"] = receipt.delivered_at
    return result


def _wire_value(value: Value | None) -> Any:
    return value.model_dump_wire() if value is not None else None


def _standard_value(value: Any) -> dict[str, str]:
    raw = json.dumps(value, separators=(",", ":")).encode("utf-8")
    return {"data": base64.b64encode(raw).decode("ascii")}


def _functions():
    async def gate(_ctx: Any) -> None:
        await asyncio.sleep(120)

    def wait(ctx: Any, _value: Any = None):
        yield ctx.lfc.run("gate")
        return "awake"

    async def slow(_ctx: Any, _value: Any = None) -> str:
        await asyncio.sleep(120)
        return "late"

    async def fail(_ctx: Any, _value: Any = None) -> None:
        raise RuntimeError("interop-boom")

    def echo(_ctx: Any, value: Any = None) -> Any:
        return value

    return {"echo": echo, "fail": fail, "gate": gate, "slow": slow, "wait": wait}


async def run_worker(args: argparse.Namespace) -> None:
    client = await Client.connect(args.nats, args.http, group=args.group)
    worker = client.worker()
    for name, fn in _functions().items():
        worker.register(name, fn)
    task = asyncio.create_task(worker.start())
    _emit({"event": "ready", "sdk": "python", "group": args.group})
    try:
        await asyncio.Event().wait()
    finally:
        task.cancel()
        try:
            await task
        except BaseException:
            pass
        await client.close()


def _param_for(worker_sdk: str, fn: str, value: Any, codec_mode: str) -> Any:
    if worker_sdk == "python":
        return {"func": fn, "args": [value], "kwargs": {}}
    if worker_sdk == "rust" and codec_mode == "standard":
        return [_standard_value(value)]
    return [value]


def _child_id(root_id: str, worker_sdk: str) -> str:
    separator = "." if worker_sdk == "typescript" else "/"
    return f"{root_id}{separator}0"


async def _start(
    client: Client,
    worker_sdk: str,
    fn: str,
    root_id: str,
    value: Any,
    codec_mode: str,
):
    if worker_sdk == "python":
        return await client.workflows.start(root_id, fn, [value])
    param = _param_for(worker_sdk, fn, value, codec_mode)
    tags = {
        "workflow:fn": fn,
        "workflow:target": worker_address(client._group),
    }
    await client.promises.create(root_id, param=param, tags=tags)
    return client.promises.handle(root_id)


async def _wait_for_child(client: Client, child_id: str, timeout: float = 15.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            await client.promises.get(child_id)
            return True
        except Exception:
            await asyncio.sleep(0.1)
    return False


async def run_client(args: argparse.Namespace) -> None:
    started = time.monotonic()
    if args.request_transport == "nats":
        network = await NatsNetwork.connect(args.nats, args.group)
        client = Client(network, args.group, "interop-python-client")
    else:
        client = await Client.connect(args.nats, args.http, group=args.group)

    codec_mode = args.codec
    if codec_mode == "standard":
        client.promises._codec = StandardJsonCodec()

    fn = {
        "resolve": "echo",
        "reject": "fail",
        "unknown": "slow",
        "external": "wait",
    }[args.scenario]
    value = "interop-value"

    result: dict[str, Any] = {
        "client": "python",
        "worker": args.worker_sdk,
        "scenario": args.scenario,
        "transport": {
            "request": args.request_transport,
            "delivery": "nats",
        },
        "codec": codec_mode,
        "rootId": args.id,
    }

    try:
        handle = await _start(client, args.worker_sdk, fn, args.id, value, codec_mode)
        if args.scenario == "external":
            child = _child_id(args.id, args.worker_sdk)
            if not await _wait_for_child(client, child):
                result["outcome"] = "error"
                result["error"] = f"wait child {child} did not appear"
                _emit(result)
                return
            await asyncio.sleep(0.25)
            await client.promises.resolve(child, {"approved": True})

        if args.scenario == "unknown":
            try:
                await asyncio.wait_for(handle.result(), timeout=2.0)
                result["outcome"] = "resolved"
            except asyncio.TimeoutError:
                promise = await client.promises.get(args.id)
                result["outcome"] = "unknown" if promise.is_pending else promise.state
                result["observedState"] = promise.state
        else:
            try:
                decoded = await asyncio.wait_for(handle.result(), timeout=20.0)
                result["outcome"] = "resolved"
                result["value"] = decoded
            except ValueError as exc:
                promise = await client.promises.get(args.id)
                result["outcome"] = "rejected" if promise.state == "rejected" else "error"
                result["observedState"] = promise.state
                result["rejectionDetail"] = (promise.value.headers or {}).get("error") or client.promises._codec.decode(promise.value)
                result["error"] = str(exc)
    except Exception as exc:
        result["outcome"] = "error"
        result["error"] = f"{type(exc).__name__}: {exc}"
    finally:
        result["durationMs"] = int((time.monotonic() - started) * 1000)
        await client.close()

    _emit(result)


async def run_replay(args: argparse.Namespace) -> None:
    from durable_nats_sdk.replay import replay

    client = await Client.connect(args.nats, args.http, group=args.group)
    try:
        report = await replay(client._network, _functions(), args.root_id)
        outcome = report.outcome
        _emit(
            {
                "reader": "python",
                "rootId": args.root_id,
                "outcome": type(outcome).__name__,
                "detail": str(outcome),
                "calls": len(report.calls),
            }
        )
    except Exception as exc:
        _emit(
            {
                "reader": "python",
                "rootId": args.root_id,
                "outcome": "error",
                "detail": f"{type(exc).__name__}: {exc}",
            }
        )
    finally:
        await client.close()


async def _signal_step(signals: Signals, codec: SignalCodec, step: dict[str, Any]) -> dict[str, Any]:
    op = step["op"]
    base = {"op": op}
    try:
        if op == "send":
            sent = await signals.send(
                inbox=step["inbox"],
                signal=step["signal"],
                message_id=step["messageId"],
                payload=_signal_value(
                    step.get("payload", {}), step.get("headers") or {}, step.get("codec", "native")
                ),
                generation=step.get("generation"),
            )
            return {
                **base,
                "ok": True,
                "receipt": _signal_receipt(sent.receipt),
                "duplicate": sent.duplicate,
                "activeGeneration": sent.active_generation,
            }
        if op == "receive":
            codec.last_value = None
            received = await signals.receive(
                inbox=step["inbox"],
                signal=step["signal"],
                generation=step.get("generation"),
                cursor=step.get("cursor"),
                task_id=step.get("taskId"),
            )
            message = None
            if received.message is not None:
                message = {
                    "receipt": _signal_receipt(received.message.receipt),
                    "payload": received.message.payload,
                    "wirePayload": _wire_value(codec.last_value),
                }
            return {
                **base,
                "ok": True,
                "message": message,
                "replay": received.replay,
                "activeGeneration": received.active_generation,
                "compacted": received.compacted,
            }
        if op == "bind":
            bound = await signals.bind(
                inbox=step["inbox"],
                generation=step["generation"],
                task_id=step["taskId"],
            )
            return {
                **base,
                "ok": True,
                "inbox": bound.inbox,
                "activeGeneration": bound.active_generation,
                "taskId": bound.task_id,
            }
        if op == "receipt":
            found = await signals.receipt(
                inbox=step["inbox"],
                signal=step["signal"],
                message_id=step["messageId"],
            )
            return {
                **base,
                "ok": True,
                "receipt": _signal_receipt(found.receipt),
                "activeGeneration": found.active_generation,
            }
        if op == "close":
            closed = await signals.close(inbox=step["inbox"])
            return {
                **base,
                "ok": True,
                "inbox": closed.inbox,
                "state": closed.state,
            }
        return {**base, "ok": False, "error": f"unknown op {op}"}
    except ServerError as exc:
        return {
            **base,
            "ok": False,
            "status": exc.status,
            "code": signal_error_code(exc),
            "error": str(exc),
        }
    except Exception as exc:
        return {**base, "ok": False, "error": f"{type(exc).__name__}: {exc}"}


async def run_signal(args: argparse.Namespace) -> None:
    steps = json.loads(args.steps)
    client = await Client.connect(args.nats, args.http, group=args.group)
    results = []
    try:
        for step in steps:
            codec = SignalCodec(standard=step.get("codec") == "standard")
            signals = Signals(client._network, codec)
            results.append(await _signal_step(signals, codec, step))
    finally:
        await client.close()
    _emit({"sdk": "python", "steps": results})


def main() -> None:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="command", required=True)

    worker = sub.add_parser("worker")
    worker.add_argument("--nats", required=True)
    worker.add_argument("--http", required=True)
    worker.add_argument("--group", required=True)
    worker.set_defaults(fn=run_worker)

    client = sub.add_parser("client")
    client.add_argument("--nats", required=True)
    client.add_argument("--http", required=True)
    client.add_argument("--group", required=True)
    client.add_argument("--worker-sdk", required=True)
    client.add_argument(
        "--scenario", required=True, choices=["resolve", "reject", "unknown", "external"]
    )
    client.add_argument("--id", required=True)
    client.add_argument("--codec", default="native", choices=["native", "standard"])
    client.add_argument(
        "--request-transport", default="connect", choices=["connect", "nats"]
    )
    client.set_defaults(fn=run_client)

    replay_parser = sub.add_parser("replay")
    replay_parser.add_argument("--nats", required=True)
    replay_parser.add_argument("--http", required=True)
    replay_parser.add_argument("--group", default="replay")
    replay_parser.add_argument("--root-id", required=True)
    replay_parser.set_defaults(fn=run_replay)

    signal = sub.add_parser("signal")
    signal.add_argument("--nats", required=True)
    signal.add_argument("--http", required=True)
    signal.add_argument("--group", required=True)
    signal.add_argument("--steps", required=True)
    signal.set_defaults(fn=run_signal)

    args = parser.parse_args()
    asyncio.run(args.fn(args))


if __name__ == "__main__":
    main()
